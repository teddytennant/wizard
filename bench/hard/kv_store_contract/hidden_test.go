package kvstore

import (
	"bytes"
	"fmt"
	"math/rand"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"testing"
)

var tiny = Options{SegmentSize: 90, MemtableSize: 260, MaxTables: 3}
var oneMem = Options{SegmentSize: 40, MemtableSize: 1 << 20, MaxTables: 3}

func open(t *testing.T, dir string, o Options) *DB {
	t.Helper()
	db, err := Open(dir, o)
	if err != nil {
		t.Fatalf("Open: %v", err)
	}
	return db
}

func ok(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

type getter interface {
	Get([]byte) ([]byte, bool, error)
	Scan(a, b []byte) ([]Pair, error)
}

func check(t *testing.T, g getter, want map[string]string, keys []string, lo, hi []byte, what string) {
	t.Helper()
	for _, k := range keys {
		v, found, err := g.Get([]byte(k))
		ok(t, err)
		w, has := want[k]
		if found != has || string(v) != w {
			t.Fatalf("%s: Get(%q) = %q, %v; want %q, %v", what, k, v, found, w, has)
		}
	}
	ps, err := g.Scan(lo, hi)
	ok(t, err)
	var exp []string
	for k := range want {
		if k >= string(lo) && (hi == nil || k < string(hi)) {
			exp = append(exp, k)
		}
	}
	sort.Strings(exp)
	var got []string
	for _, p := range ps {
		got = append(got, string(p.Key))
		if string(p.Value) != want[string(p.Key)] {
			t.Fatalf("%s: Scan value of %q = %q, want %q", what, p.Key, p.Value, want[string(p.Key)])
		}
	}
	if strings.Join(got, ",") != strings.Join(exp, ",") {
		t.Fatalf("%s: Scan(%q,%q) keys %v, want %v", what, lo, hi, got, exp)
	}
}

func newestSegment(t *testing.T, dir string) string {
	names, _ := filepath.Glob(filepath.Join(dir, "wal-*.log"))
	best, path := -1, ""
	for _, n := range names {
		id, err := strconv.Atoi(strings.TrimSuffix(strings.TrimPrefix(filepath.Base(n), "wal-"), ".log"))
		if err == nil && id > best {
			best, path = id, n
		}
	}
	return path
}

func TestManySegments(t *testing.T) {
	dir := t.TempDir()
	db := open(t, dir, oneMem)
	want := map[string]string{}
	var keys []string
	for i := 0; i < 60; i++ {
		k := fmt.Sprintf("k%d", i%7)
		v := fmt.Sprintf("value-%03d-padding-padding", i)
		ok(t, db.Put([]byte(k), []byte(v)))
		want[k] = v
		keys = append(keys, k)
		if i%13 == 12 {
			ok(t, db.Close())
			db = open(t, dir, oneMem)
			check(t, db, want, keys, nil, nil, "reopen with many segments")
		}
	}
}

func TestTornTailTwice(t *testing.T) {
	for _, junk := range [][]byte{{7}, {200, 0, 0, 0, 1, 2, 3, 4, 5}, {3, 0, 0, 0, 9, 9, 9, 9, 1, 1, 1}} {
		dir := t.TempDir()
		db := open(t, dir, Options{})
		ok(t, db.Put([]byte("a"), []byte("1")))
		db.Close()
		f, err := os.OpenFile(newestSegment(t, dir), os.O_APPEND|os.O_WRONLY, 0)
		ok(t, err)
		f.Write(junk)
		f.Close()
		db = open(t, dir, Options{})
		check(t, db, map[string]string{"a": "1"}, []string{"a"}, nil, nil, "torn tail")
		ok(t, db.Put([]byte("b"), []byte("2")))
		db.Close()
		db = open(t, dir, Options{})
		check(t, db, map[string]string{"a": "1", "b": "2"}, []string{"a", "b"}, nil, nil, "write after torn tail")
		db.Close()
	}
}

func TestDeletedStaysDeleted(t *testing.T) {
	for _, pad := range []int{1, 40, 150} {
		dir := t.TempDir()
		db := open(t, dir, Options{MaxTables: 3})
		want := map[string]string{}
		put := func(k, v string) {
			ok(t, db.Put([]byte(k), []byte(v)))
			ok(t, db.Flush())
			want[k] = v
		}
		put("gone", strings.Repeat("x", 500))
		for i := 0; i < 12; i++ {
			if i == 2 {
				ok(t, db.Delete([]byte("gone")))
				ok(t, db.Flush())
				delete(want, "gone")
			}
			put(fmt.Sprintf("k%02d", i), strings.Repeat("y", pad))
			check(t, db, want, []string{"gone"}, nil, nil, "after automatic compaction")
		}
	}
}

func TestOrderAfterReopen(t *testing.T) {
	// Which tables get merged depends on their sizes, so try several shapes.
	rng := rand.New(rand.NewSource(5))
	for trial := 0; trial < 60; trial++ {
		dir := t.TempDir()
		o := Options{MaxTables: 3 + trial%3}
		db := open(t, dir, o)
		want := map[string]string{}
		for i := 0; i < 14; i++ {
			k := fmt.Sprintf("k%d", rng.Intn(3))
			v := fmt.Sprintf("%d-%s", i, strings.Repeat("z", rng.Intn(3)*150))
			ok(t, db.Put([]byte(k), []byte(v)))
			want[k] = v
			ok(t, db.Flush())
			db.Close()
			db = open(t, dir, o)
			check(t, db, want, []string{"k0", "k1", "k2"}, nil, nil, "reopen after compaction")
		}
		db.Close()
	}
}

func TestSnapshots(t *testing.T) {
	for _, auto := range []bool{false, true} {
		dir := t.TempDir()
		db := open(t, dir, Options{MaxTables: 3})
		var snaps []*Snapshot
		var wants []string
		for i := 0; i < 12; i++ {
			v := fmt.Sprintf("v%d", i)
			ok(t, db.Put([]byte("k"), []byte(v)))
			if i%2 == 0 {
				snaps, wants = append(snaps, db.Snapshot()), append(wants, v)
			}
			if auto {
				ok(t, db.Flush())
			}
		}
		ok(t, db.Delete([]byte("k")))
		ok(t, db.Compact())
		if n := db.Stats().Tables; n > 1 {
			t.Fatalf("Compact with open snapshots left %d tables", n)
		}
		for i, s := range snaps {
			check(t, s, map[string]string{"k": wants[i]}, []string{"k"}, nil, nil, "snapshot after Compact")
		}
		for _, i := range []int{0, 3, 5} {
			snaps[i].Release()
		}
		ok(t, db.Compact())
		for _, i := range []int{1, 2, 4} {
			check(t, snaps[i], map[string]string{"k": wants[i]}, []string{"k"}, nil, nil, "snapshot after release of others")
			snaps[i].Release()
		}
		ok(t, db.Compact())
		if s := db.Stats(); s.Entries != 0 {
			t.Fatalf("after releasing all snapshots, %d entries remain for no live keys", s.Entries)
		}
		db.Close()
	}
}

func TestOwnership(t *testing.T) {
	dir := t.TempDir()
	db := open(t, dir, Options{})
	k, v := []byte("key"), []byte("value")
	ok(t, db.Put(k, v))
	var b Batch
	bk, bv := []byte("bat"), []byte("cherr")
	b.Put(bk, bv)
	ok(t, db.Write(&b))
	copy(k, "XXX")
	copy(v, "XXXXX")
	copy(bk, "XXX")
	copy(bv, "XXXXX")
	want := map[string]string{"key": "value", "bat": "cherr"}
	keys := []string{"key", "bat"}
	check(t, db, want, keys, nil, nil, "caller overwrote its buffers")
	got, _, _ := db.Get([]byte("key"))
	copy(got, "?????")
	ps, _ := db.Scan(nil, nil)
	for _, p := range ps {
		copy(p.Value, "?????")
		copy(p.Key, "???")
	}
	check(t, db, want, keys, nil, nil, "caller modified results")
	db.Close()
	db = open(t, dir, Options{})
	check(t, db, want, keys, nil, nil, "after recovery")
}

func TestEmptyValue(t *testing.T) {
	dir := t.TempDir()
	db := open(t, dir, Options{})
	ok(t, db.Put([]byte("e"), nil))
	ok(t, db.Put([]byte("f"), []byte{}))
	want := map[string]string{"e": "", "f": ""}
	keys := []string{"e", "f"}
	check(t, db, want, keys, nil, nil, "in memory")
	db.Close()
	db = open(t, dir, Options{})
	check(t, db, want, keys, nil, nil, "recovered")
	ok(t, db.Flush())
	check(t, db, want, keys, nil, nil, "flushed")
	ok(t, db.Compact())
	db.Close()
	db = open(t, dir, Options{})
	check(t, db, want, keys, nil, nil, "compacted and reopened")
}

func TestRandomHistories(t *testing.T) {
	keys := []string{"a", "aa", "ab", "b", "c", "d", "e", "f"}
	for seed := 0; seed < 250; seed++ {
		rng := rand.New(rand.NewSource(int64(seed)))
		dir := t.TempDir()
		o := tiny
		if seed%3 == 1 {
			o = oneMem
		} else if seed%3 == 2 {
			o = Options{SegmentSize: 500, MemtableSize: 80, MaxTables: 2 + seed%4}
		}
		db := open(t, dir, o)
		want := map[string]string{}
		type held struct {
			s    *Snapshot
			want map[string]string
		}
		var snaps []held
		val := func(i int) []byte {
			if rng.Intn(8) == 0 {
				return []byte{}
			}
			return bytes.Repeat([]byte{byte('A' + i%26)}, 1+rng.Intn(3)*rng.Intn(60))
		}
		for i := 0; i < 160; i++ {
			what := fmt.Sprintf("seed %d step %d", seed, i)
			k := keys[rng.Intn(len(keys))]
			switch r := rng.Intn(100); {
			case r < 40:
				v := val(i)
				ok(t, db.Put([]byte(k), v))
				want[k] = string(v)
			case r < 55:
				ok(t, db.Delete([]byte(k)))
				delete(want, k)
			case r < 62:
				var b Batch
				for j := 0; j < 1+rng.Intn(4); j++ {
					k := keys[rng.Intn(len(keys))]
					if rng.Intn(3) == 0 {
						b.Delete([]byte(k))
						delete(want, k)
					} else {
						v := val(i + j)
						b.Put([]byte(k), v)
						want[k] = string(v)
					}
				}
				ok(t, db.Write(&b))
			case r < 68:
				ok(t, db.Flush())
			case r < 71:
				ok(t, db.Compact())
				if len(snaps) == 0 {
					if s := db.Stats(); s.Entries != len(want) || s.Tables > 1 {
						t.Fatalf("%s: after Compact %+v with %d live keys", what, s, len(want))
					}
				}
			case r < 79:
				if len(snaps) < 4 {
					m := map[string]string{}
					for k, v := range want {
						m[k] = v
					}
					snaps = append(snaps, held{db.Snapshot(), m})
				}
			case r < 83:
				if len(snaps) > 0 {
					j := rng.Intn(len(snaps))
					snaps[j].s.Release()
					snaps = append(snaps[:j], snaps[j+1:]...)
				}
			case r < 90:
				ok(t, db.Close())
				if rng.Intn(3) == 0 {
					f, err := os.OpenFile(newestSegment(t, dir), os.O_APPEND|os.O_WRONLY, 0)
					if err == nil {
						f.Write([]byte{90, 0, 0, 0, 1, 2, 3, 4, 5, 6}[:1+rng.Intn(10)])
						f.Close()
					}
				}
				db = open(t, dir, o)
				snaps = nil
			}
			var lo, hi []byte
			if rng.Intn(3) == 0 {
				lo, hi = []byte(keys[rng.Intn(len(keys))]), []byte(keys[rng.Intn(len(keys))])
			}
			check(t, db, want, keys, lo, hi, what)
			for _, h := range snaps {
				check(t, h.s, h.want, keys, lo, hi, what+" snapshot")
			}
		}
		db.Close()
		os.RemoveAll(dir)
	}
}

// TestZZDone writes the marker the check script looks for.
func TestZZDone(t *testing.T) {
	if p := os.Getenv("KV_MARK"); p != "" && !t.Failed() {
		os.WriteFile(p, []byte("done"), 0o644)
	}
}
