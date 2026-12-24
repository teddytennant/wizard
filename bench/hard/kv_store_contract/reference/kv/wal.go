package kvstore

import (
	"encoding/binary"
	"errors"
	"hash/crc32"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
)

// A log record is a 4 byte payload length, a 4 byte CRC of the payload and the
// payload: the sequence number of its first write, the number of writes, and
// then each write.
const headerSize = 8

type record struct {
	base uint64
	ops  []op
}

type wal struct {
	dir   string
	id    int
	f     *os.File
	size  int
	limit int
}

func segmentPath(dir string, id int) string {
	return filepath.Join(dir, "wal-"+strconv.Itoa(id)+".log")
}

// segments lists the ids of the log segments in dir in the order they were written.
func segments(dir string) ([]int, error) {
	names, err := filepath.Glob(filepath.Join(dir, "wal-*.log"))
	if err != nil {
		return nil, err
	}
	var ids []int
	for _, n := range names {
		s := strings.TrimSuffix(strings.TrimPrefix(filepath.Base(n), "wal-"), ".log")
		id, err := strconv.Atoi(s)
		if err != nil {
			continue
		}
		ids = append(ids, id)
	}
	sort.Ints(ids)
	return ids, nil
}

// recoverWAL replays every record from segment first onwards and returns the log
// ready for appending.
func recoverWAL(dir string, first, limit int, apply func(record)) (*wal, error) {
	ids, err := segments(dir)
	if err != nil {
		return nil, err
	}
	w := &wal{dir: dir, id: first, limit: limit}
	for _, id := range ids {
		if id < first {
			os.Remove(segmentPath(dir, id))
			continue
		}
		good, err := replay(segmentPath(dir, id), apply)
		if err != nil {
			return nil, err
		}
		// Cut off a torn record so that new ones are not written behind it.
		if err := os.Truncate(segmentPath(dir, id), int64(good)); err != nil {
			return nil, err
		}
		w.id = id
	}
	if err := w.open(); err != nil {
		return nil, err
	}
	return w, nil
}

// replay applies the whole records of one segment and returns how many bytes
// they take.
func replay(path string, apply func(record)) (int, error) {
	f, err := os.Open(path)
	if err != nil {
		return 0, err
	}
	defer f.Close()
	var head [headerSize]byte
	var buf []byte
	good := 0
	for {
		if _, err := io.ReadFull(f, head[:]); err != nil {
			return good, tail(err)
		}
		n := int(binary.LittleEndian.Uint32(head[0:4]))
		if n > 1<<28 {
			return good, nil
		}
		if cap(buf) < n {
			buf = make([]byte, n)
		}
		buf = buf[:n]
		if _, err := io.ReadFull(f, buf); err != nil {
			return good, tail(err)
		}
		if crc32.ChecksumIEEE(buf) != binary.LittleEndian.Uint32(head[4:8]) {
			return good, nil
		}
		r, ok := decodeRecord(buf)
		if !ok {
			return good, nil
		}
		apply(r)
		good += headerSize + n
	}
}

// tail turns the errors that mean "the file ends here" into nil.
func tail(err error) error {
	if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) {
		return nil
	}
	return err
}

func encodeRecord(r record) []byte {
	p := make([]byte, headerSize, 64)
	p = binary.AppendUvarint(p, r.base)
	p = binary.AppendUvarint(p, uint64(len(r.ops)))
	for _, o := range r.ops {
		p = appendWrite(p, o.key, o.del, o.val)
	}
	binary.LittleEndian.PutUint32(p[0:4], uint32(len(p)-headerSize))
	binary.LittleEndian.PutUint32(p[4:8], crc32.ChecksumIEEE(p[headerSize:]))
	return p
}

func decodeRecord(p []byte) (record, bool) {
	d := decoder{p: p}
	r := record{base: d.uvarint()}
	n := d.uvarint()
	for i := uint64(0); i < n && !d.bad; i++ {
		key, del, val := d.write()
		r.ops = append(r.ops, op{key: key, del: del, val: val})
	}
	return r, !d.bad && n > 0
}

func (w *wal) open() error {
	f, err := os.OpenFile(segmentPath(w.dir, w.id), os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o644)
	if err != nil {
		return err
	}
	st, err := f.Stat()
	if err != nil {
		f.Close()
		return err
	}
	w.f, w.size = f, int(st.Size())
	return nil
}

func (w *wal) append(r record) error {
	if w.size >= w.limit {
		if err := w.rotate(); err != nil {
			return err
		}
	}
	n, err := w.f.Write(encodeRecord(r))
	w.size += n
	return err
}

func (w *wal) rotate() error {
	if err := w.f.Close(); err != nil {
		return err
	}
	w.id++
	return w.open()
}

func (w *wal) removeBefore(id int) {
	ids, err := segments(w.dir)
	if err != nil {
		return
	}
	for _, i := range ids {
		if i < id {
			os.Remove(segmentPath(w.dir, i))
		}
	}
}

func (w *wal) close() error { return w.f.Close() }
