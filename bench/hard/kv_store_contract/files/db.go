package kvstore

import (
	"errors"
	"fmt"
	"os"
	"sort"
)

// Options tunes a DB. The zero value of a field picks its default.
type Options struct {
	// SegmentSize is the size a log segment may reach before the next one is started.
	SegmentSize int
	// MemtableSize is the number of bytes of keys and values held in memory
	// before they are flushed to a table file.
	MemtableSize int
	// MaxTables is how many table files may exist before some of them are merged.
	MaxTables int
}

func (o Options) withDefaults() Options {
	if o.SegmentSize <= 0 {
		o.SegmentSize = 64 << 10
	}
	if o.MemtableSize <= 0 {
		o.MemtableSize = 256 << 10
	}
	if o.MaxTables <= 1 {
		o.MaxTables = 4
	}
	return o
}

// ErrClosed is returned by calls on a closed DB.
var ErrClosed = errors.New("kvstore: closed")

// DB is an open store. It is not safe for concurrent use.
type DB struct {
	dir    string
	opts   Options
	mem    *memtable
	log    *wal
	tables []*table // oldest first
	man    manifest
	seq    uint64
	snaps  map[uint64]int // sequence number -> open snapshots at it
	closed bool
}

// Open opens the store in dir, creating it if needed.
func Open(dir string, opts Options) (*DB, error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	db := &DB{dir: dir, opts: opts.withDefaults(), mem: newMemtable(), snaps: map[uint64]int{}}
	man, err := readManifest(dir)
	if err != nil {
		return nil, err
	}
	db.man = man
	// Ids are handed out in order, so sorting them restores age order.
	sort.Ints(man.Tables)
	for _, id := range man.Tables {
		t, err := readTable(dir, id)
		if err != nil {
			return nil, fmt.Errorf("kvstore: table %d: %w", id, err)
		}
		db.tables = append(db.tables, t)
	}
	db.log, err = recoverWAL(dir, man.FirstSegment, db.opts.SegmentSize, func(r record) {
		for i, op := range r.ops {
			db.mem.add(op.key, r.base+uint64(i), op.del, op.val)
		}
		if last := r.base + uint64(len(r.ops)) - 1; last > db.seq {
			db.seq = last
		}
	})
	if err != nil {
		return nil, err
	}
	return db, nil
}

// Put stores value under key.
func (db *DB) Put(key, value []byte) error {
	var b Batch
	b.Put(key, value)
	return db.Write(&b)
}

// Delete removes key. Deleting a key that is not there is not an error.
func (db *DB) Delete(key []byte) error {
	var b Batch
	b.Delete(key)
	return db.Write(&b)
}

// Write applies a batch.
func (db *DB) Write(b *Batch) error {
	if db.closed {
		return ErrClosed
	}
	if len(b.ops) == 0 {
		return nil
	}
	r := record{base: db.seq + 1, ops: b.ops}
	if err := db.log.append(r); err != nil {
		return err
	}
	for i, op := range r.ops {
		db.mem.add(op.key, r.base+uint64(i), op.del, op.val)
	}
	db.seq += uint64(len(r.ops))
	if db.mem.size >= db.opts.MemtableSize {
		return db.Flush()
	}
	return nil
}

// Get returns the value of key and whether it is present.
func (db *DB) Get(key []byte) ([]byte, bool, error) {
	if db.closed {
		return nil, false, ErrClosed
	}
	v, ok := db.getAt(string(key), db.seq)
	return v, ok, nil
}

func (db *DB) getAt(key string, at uint64) ([]byte, bool) {
	e, ok := db.mem.get(key, at)
	for i := len(db.tables) - 1; !ok && i >= 0; i-- {
		e, ok = db.tables[i].get(key, at)
	}
	if !ok || e.del {
		return nil, false
	}
	return clone(e.val), true
}

// Flush writes the in-memory table to a table file and drops the log segments
// it came from.
func (db *DB) Flush() error {
	if db.closed {
		return ErrClosed
	}
	if db.mem.len() == 0 {
		return nil
	}
	entries := prune(db.mem.entries(), db.snapshotSeqs(), len(db.tables) == 0)
	man := db.man.clone()
	var added *table
	if len(entries) > 0 {
		t, err := writeTable(db.dir, man.NextTable, entries)
		if err != nil {
			return err
		}
		added = t
		man.NextTable++
		man.Tables = append(man.Tables, t.id)
	}
	if err := db.log.rotate(); err != nil {
		return err
	}
	man.FirstSegment = db.log.id
	if err := writeManifest(db.dir, man); err != nil {
		return err
	}
	db.man = man
	if added != nil {
		db.tables = append(db.tables, added)
	}
	db.mem = newMemtable()
	db.log.removeBefore(man.FirstSegment)
	return db.maybeCompact()
}

// Compact flushes and then merges every table file into one.
func (db *DB) Compact() error {
	if err := db.Flush(); err != nil {
		return err
	}
	if len(db.tables) == 0 {
		return nil
	}
	return db.merge(0, len(db.tables))
}

// Snapshot is a read-only view of the store at one moment.
type Snapshot struct {
	db       *DB
	seq      uint64
	released bool
}

// Snapshot returns a view of the store as it is now.
func (db *DB) Snapshot() *Snapshot {
	db.snaps[db.seq]++
	return &Snapshot{db: db, seq: db.seq}
}

// Get is DB.Get as of the snapshot.
func (s *Snapshot) Get(key []byte) ([]byte, bool, error) {
	if s.released || s.db.closed {
		return nil, false, ErrClosed
	}
	v, ok := s.db.getAt(string(key), s.seq)
	return v, ok, nil
}

// Scan is DB.Scan as of the snapshot.
func (s *Snapshot) Scan(start, end []byte) ([]Pair, error) {
	if s.released || s.db.closed {
		return nil, ErrClosed
	}
	return s.db.scanAt(start, end, s.seq), nil
}

// Release lets the store drop what only this snapshot could see.
func (s *Snapshot) Release() {
	if s.released {
		return
	}
	s.released = true
	if s.db.snaps[s.seq]--; s.db.snaps[s.seq] == 0 {
		delete(s.db.snaps, s.seq)
	}
}

func (db *DB) snapshotSeqs() []uint64 {
	out := make([]uint64, 0, len(db.snaps))
	for s := range db.snaps {
		out = append(out, s)
	}
	sort.Slice(out, func(i, j int) bool { return out[i] < out[j] })
	return out
}

// Stats describes what the store holds.
type Stats struct {
	Tables  int // table files
	Entries int // versions and deletion markers, in memory and in tables
}

// Stats returns the current counts.
func (db *DB) Stats() Stats {
	s := Stats{Tables: len(db.tables), Entries: db.mem.len()}
	for _, t := range db.tables {
		s.Entries += len(t.entries)
	}
	return s
}

// Close releases the files. It does not flush.
func (db *DB) Close() error {
	if db.closed {
		return nil
	}
	db.closed = true
	return db.log.close()
}
