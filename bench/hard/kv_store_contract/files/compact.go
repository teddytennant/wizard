package kvstore

import "os"

// window is how many neighbouring tables an automatic compaction merges.
const window = 3

// maybeCompact merges the cheapest run of neighbouring tables while there are
// too many of them.
func (db *DB) maybeCompact() error {
	for len(db.tables) > db.opts.MaxTables {
		n := min(window, len(db.tables))
		best, cost := 0, -1
		for i := 0; i+n <= len(db.tables); i++ {
			c := 0
			for _, t := range db.tables[i : i+n] {
				c += t.bytes
			}
			if cost < 0 || c < cost {
				best, cost = i, c
			}
		}
		if err := db.merge(best, best+n); err != nil {
			return err
		}
	}
	return nil
}

// merge replaces the tables in [lo, hi), which are neighbours in age, with one.
func (db *DB) merge(lo, hi int) error {
	var all []entry
	for _, t := range db.tables[lo:hi] {
		all = append(all, t.entries...)
	}
	sortEntries(all)
	// A deletion marker can only be forgotten when nothing older is left for it
	// to hide.
	out := prune(all, db.snapshotSeqs(), hi == len(db.tables))

	man := db.man.clone()
	var merged []*table
	var ids []int
	if len(out) > 0 {
		t, err := writeTable(db.dir, man.NextTable, out)
		if err != nil {
			return err
		}
		man.NextTable++
		merged, ids = []*table{t}, []int{t.id}
	}
	man.Tables = append(append(append([]int(nil), man.Tables[:lo]...), ids...), man.Tables[hi:]...)
	if err := writeManifest(db.dir, man); err != nil {
		return err
	}
	old := db.tables[lo:hi]
	for _, t := range old {
		os.Remove(tablePath(db.dir, t.id))
	}
	db.man = man
	db.tables = append(append(append([]*table(nil), db.tables[:lo]...), merged...), db.tables[hi:]...)
	return nil
}

// prune drops the versions that no reader can see. es is in table order and
// snaps is ascending. bottom says that nothing older than es exists.
func prune(es []entry, snaps []uint64, bottom bool) []entry {
	var out []entry
	for i := 0; i < len(es); {
		j := i + 1
		for j < len(es) && es[j].key == es[i].key {
			j++
		}
		start := len(out)
		out = append(out, es[i])
		for k := i + 1; k < j; k++ {
			// es[k] is visible to the snapshots from its own sequence number
			// up to, not including, that of the version above it.
			// The oldest snapshot is the one that needs the oldest data.
			if len(snaps) > 0 && snaps[0] >= es[k].seq && snaps[0] < es[k-1].seq {
				out = append(out, es[k])
			}
		}
		for bottom && len(out) > start && out[len(out)-1].del {
			out = out[:len(out)-1]
		}
		i = j
	}
	return out
}
