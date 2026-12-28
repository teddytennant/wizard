package kvstore

import (
	"encoding/json"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
)

// manifest records which files make up the store. It is replaced as a whole.
type manifest struct {
	Tables       []int  `json:"tables"` // table ids, oldest data first
	NextTable    int    `json:"next_table"`
	FirstSegment int    `json:"first_segment"` // older log segments are obsolete
	LastSeq      uint64 `json:"last_seq"`      // highest sequence number in the tables
}

func (m manifest) clone() manifest {
	m.Tables = append([]int(nil), m.Tables...)
	return m
}

func readManifest(dir string) (manifest, error) {
	m := manifest{NextTable: 1, FirstSegment: 1}
	p, err := os.ReadFile(filepath.Join(dir, "MANIFEST"))
	if errors.Is(err, fs.ErrNotExist) {
		return m, nil
	}
	if err != nil {
		return m, err
	}
	err = json.Unmarshal(p, &m)
	return m, err
}

func writeManifest(dir string, m manifest) error {
	p, err := json.Marshal(m)
	if err != nil {
		return err
	}
	return writeFile(filepath.Join(dir, "MANIFEST"), p)
}
