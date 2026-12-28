package kvstore

import (
	"encoding/binary"
	"errors"
	"hash/crc32"
	"os"
	"path/filepath"
	"sort"
	"strconv"
)

// A table file is immutable. It holds entries in table order followed by a CRC.
type table struct {
	id      int
	entries []entry
	bytes   int
}

func tablePath(dir string, id int) string {
	return filepath.Join(dir, "table-"+strconv.Itoa(id)+".sst")
}

func writeTable(dir string, id int, entries []entry) (*table, error) {
	var p []byte
	p = binary.AppendUvarint(p, uint64(len(entries)))
	for _, e := range entries {
		p = binary.AppendUvarint(p, e.seq)
		p = appendWrite(p, e.key, e.del, e.val)
	}
	p = binary.LittleEndian.AppendUint32(p, crc32.ChecksumIEEE(p))
	if err := writeFile(tablePath(dir, id), p); err != nil {
		return nil, err
	}
	return &table{id: id, entries: entries, bytes: len(p)}, nil
}

func readTable(dir string, id int) (*table, error) {
	p, err := os.ReadFile(tablePath(dir, id))
	if err != nil {
		return nil, err
	}
	if len(p) < 4 || crc32.ChecksumIEEE(p[:len(p)-4]) != binary.LittleEndian.Uint32(p[len(p)-4:]) {
		return nil, errors.New("bad checksum")
	}
	d := decoder{p: p[:len(p)-4]}
	n := d.uvarint()
	t := &table{id: id, bytes: len(p)}
	for i := uint64(0); i < n && !d.bad; i++ {
		seq := d.uvarint()
		key, del, val := d.write()
		t.entries = append(t.entries, entry{key: key, seq: seq, del: del, val: val})
	}
	if d.bad {
		return nil, errors.New("malformed")
	}
	return t, nil
}

// get returns the newest version of key visible at sequence number at.
func (t *table) get(key string, at uint64) (entry, bool) {
	i := sort.Search(len(t.entries), func(i int) bool {
		e := t.entries[i]
		return e.key > key || (e.key == key && e.seq <= at)
	})
	if i < len(t.entries) && t.entries[i].key == key {
		return t.entries[i], true
	}
	return entry{}, false
}

// from returns the entries starting at the first key that is not below start.
func (t *table) from(start string) []entry {
	i := sort.Search(len(t.entries), func(i int) bool { return t.entries[i].key >= start })
	return t.entries[i:]
}

// writeFile replaces path with data, leaving the old file or the new one.
func writeFile(path string, data []byte) error {
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, data, 0o644); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}
