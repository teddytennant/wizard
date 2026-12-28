package kvstore

import (
	"fmt"
	"testing"
)

func mustOpen(t *testing.T, dir string, o Options) *DB {
	t.Helper()
	db, err := Open(dir, o)
	if err != nil {
		t.Fatal(err)
	}
	return db
}

func want(t *testing.T, db *DB, key, value string) {
	t.Helper()
	v, ok, err := db.Get([]byte(key))
	if err != nil || !ok || string(v) != value {
		t.Fatalf("Get(%q) = %q, %v, %v; want %q", key, v, ok, err, value)
	}
}

func TestPutGetFlush(t *testing.T) {
	db := mustOpen(t, t.TempDir(), Options{MemtableSize: 128})
	defer db.Close()
	for i := 0; i < 100; i++ {
		if err := db.Put([]byte(fmt.Sprintf("k%03d", i)), []byte("v")); err != nil {
			t.Fatal(err)
		}
	}
	want(t, db, "k000", "v")
	want(t, db, "k099", "v")
}

// An overwrite made after a restart must win over the value from before it.
func TestOverwriteAfterRestart(t *testing.T) {
	dir := t.TempDir()
	db := mustOpen(t, dir, Options{})
	for _, v := range []string{"one", "two", "three"} {
		db.Put([]byte("k"), []byte(v))
	}
	db.Flush()
	db.Close()
	db = mustOpen(t, dir, Options{})
	defer db.Close()
	db.Put([]byte("k"), []byte("four"))
	db.Compact()
	want(t, db, "k", "four")
}
