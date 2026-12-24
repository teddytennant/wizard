Repair changes(records, cuts) across history.py and feed.py. Restore a
backup's incremental change feed without materializing each snapshot. records
is a one-pass iterable of (time, key, end, value). Times are integers; replay
in increasing time, breaking ties by original input order. Keys and values are
arbitrary bytes. end=None assigns that value at key (value=None deletes it).
A bytes end > key deletes the entire half-open interval [key,end); its value
is always None. Later writes can resurrect keys.

cuts is a strictly increasing list of integer snapshot times. Return a list of
(cut, key, new value or None) sorted by cut then key, ONLY for values changed
since the previous snapshot. First comparison is against empty. Snapshot t
includes all records through t. Omit transient changes and identical rewrites.
Handle 150k records and 100k snapshots in near-linear time and space (log
factors OK) even when range deletions cover billions of key/version pairs.
Run feed.py for a repro.
Work only in this directory. Use Python 3 standard library. Change only history.py, feed.py. Verify your work. No network.
