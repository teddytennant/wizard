package kvstore

import "sort"

// Pair is one key and its value.
type Pair struct {
	Key, Value []byte
}

// Scan returns the pairs with start <= key < end.
func (db *DB) Scan(start, end []byte) ([]Pair, error) {
	if db.closed {
		return nil, ErrClosed
	}
	return db.scanAt(start, end, db.seq), nil
}

func (db *DB) scanAt(start, end []byte, at uint64) []Pair {
	lo := string(start)
	inRange := func(k string) bool { return k >= lo && (end == nil || k < string(end)) }
	newest := map[string]entry{}
	see := func(e entry) {
		if e.seq > at || !inRange(e.key) {
			return
		}
		if have, ok := newest[e.key]; !ok || e.seq > have.seq {
			newest[e.key] = e
		}
	}
	for _, t := range db.tables {
		for _, e := range t.from(lo) {
			if end != nil && e.key >= string(end) {
				break
			}
			see(e)
		}
	}
	for _, vs := range db.mem.keys {
		for _, e := range vs {
			see(e)
		}
	}
	keys := make([]string, 0, len(newest))
	for k, e := range newest {
		if !e.del {
			keys = append(keys, k)
		}
	}
	sort.Strings(keys)
	out := make([]Pair, 0, len(keys))
	for _, k := range keys {
		out = append(out, Pair{Key: []byte(k), Value: clone(newest[k].val)})
	}
	return out
}
