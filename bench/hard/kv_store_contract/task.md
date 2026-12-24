The Go package in this directory is a small embedded key-value store. People using it have reported:

- after a restart, a key that was overwritten sometimes shows an old value again, later on;
- deleted keys occasionally come back;
- a long export that holds a snapshot open now and then reads values that are wrong for that snapshot.

`doc.go` states the contract the store promises. Make the store keep all of it, not only in the cases reported above.
We will check it against that contract over many different histories of writes, flushes, compactions, snapshots,
restarts and crashes, with various `Options`. Keep the exported API and the file naming described in `doc.go`.
