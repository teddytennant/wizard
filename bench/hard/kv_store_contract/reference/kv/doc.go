// Package kvstore is a small embedded key-value store: a write-ahead log, an
// in-memory table and a set of immutable sorted table files that are merged in
// the background of ordinary writes.
//
// The contract, which holds for any sequence of calls:
//
// Reads. Get and Scan see the latest write to each key. Scan returns keys in
// ascending byte order, from start (inclusive) to end (exclusive); a nil start or
// end leaves that side open. A value of length zero is an ordinary value, not a
// deletion.
//
// Ownership. The store never keeps a reference to a slice passed in by the
// caller, and never hands out a slice that it goes on using. Callers may reuse
// and overwrite their buffers as soon as a call returns, and may modify anything
// a call returned.
//
// Batches. The writes of one Batch are applied in order and atomically: after a
// crash either all of them are present or none.
//
// Snapshots. A Snapshot reads the store exactly as it was when the snapshot was
// taken, until it is released, whatever is written, flushed or compacted in the
// meantime. Snapshots do not survive Close.
//
// Durability. A write that returned nil survives a crash of the process, any
// number of crashes later. A crash can leave a partly written record at the end
// of the newest log segment; that record was never acknowledged and is ignored,
// and the store keeps working normally afterwards. Close does not flush.
//
// Compaction. Flush writes the in-memory table out as a table file. Compact
// merges everything into at most one table file, with or without open snapshots.
// Versions and deletion markers that no reader can observe any more are dropped
// by Compact: after Compact with no snapshot open, Stats reports exactly one
// entry per live key.
//
// Files. Log segments are named wal-N.log, with N a decimal number that
// increases with each new segment. The highest N is the newest segment.
package kvstore
