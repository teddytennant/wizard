The page renderer's cache (`cache.py`) serves stale pages after invalidations, hangs or errors under cancellation,
and leaks loads on shutdown. `SPEC.md` is its contract. Make `cache.py` satisfy all of it; keep the public names
(`Cache`, `Result`, `Closed`, `CycleError`). Standard library only.

`python3 test_cache.py` runs the existing tests.
