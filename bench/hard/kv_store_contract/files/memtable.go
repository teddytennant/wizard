package kvstore

import "sort"

// entry is one version of one key.
type entry struct {
	key string
	seq uint64
	del bool
	val []byte
}

// memtable holds the versions that are in the log but not yet in a table file.
type memtable struct {
	keys map[string][]entry // versions of a key, oldest first
	n    int
	size int
}

func newMemtable() *memtable {
	return &memtable{keys: map[string][]entry{}}
}

func (m *memtable) add(key string, seq uint64, del bool, val []byte) {
	m.keys[key] = append(m.keys[key], entry{key: key, seq: seq, del: del, val: val})
	m.n++
	m.size += len(key) + len(val)
}

// get returns the newest version of key visible at sequence number at.
func (m *memtable) get(key string, at uint64) (entry, bool) {
	vs := m.keys[key]
	for i := len(vs) - 1; i >= 0; i-- {
		if vs[i].seq <= at {
			return vs[i], true
		}
	}
	return entry{}, false
}

func (m *memtable) len() int { return m.n }

// entries returns every version in table order.
func (m *memtable) entries() []entry {
	out := make([]entry, 0, m.n)
	for _, vs := range m.keys {
		out = append(out, vs...)
	}
	sortEntries(out)
	return out
}

// sortEntries puts entries in table order: by key, newest version first.
func sortEntries(es []entry) {
	sort.Slice(es, func(i, j int) bool {
		if es[i].key != es[j].key {
			return es[i].key < es[j].key
		}
		return es[i].seq > es[j].seq
	})
}
