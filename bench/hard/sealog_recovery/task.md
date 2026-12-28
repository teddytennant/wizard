Our append-only log library `sealog` needs a reader for format version 2, which
recovers from damaged, missing and repeated records. The format and the recovery
rules are in `FORMAT.md`. Implement `Reader` and `recover` in `sealog/v2.py`
(returning `sealog.store.Result`). The version 1 reader must keep working.

`python3 -m unittest discover -s tests` runs the few tests that are here. The
reader will be run on many intact and damaged logs and the full `Result` compared
with what the format document requires, with the input cut into chunks of all
sizes. Python standard library only.
