Repair Catalog in catalog.py and changes.py. Run catalog.py. Single
thread, arbitrarily interleaved transactions. Catalog() starts empty at
revision 0. begin() returns a transaction pinned to that instant, not to
its first read. Keys, values, prefixes and savepoint names are strings.

* get(key) returns the snapshot value or None, overlaid with own writes.
  scan(prefix) returns a sorted tuple of (key,value) for all visible keys
  starting with prefix. put(key,value) overwrites; None deletes. Guard every
  key read OR written (even absent keys and no-op writes), and the whole
  prefix of each scan, even empty results.
* mark(name) pushes a savepoint. rewind(name) restores BOTH writes and guards
  to the most recent such mark, discarding younger marks but keeping that
  mark reusable. release(name) drops that mark and all younger marks without
  restoring anything. Names may shadow. Unknown name: KeyError, no change.
  put and all savepoint operations return None.
* commit() closes, ignoring outstanding marks but retaining their effects.
  If ANY guarded key (including any key matching a guarded prefix) changed
  in any commit since begin, publish nothing and return None, even for a
  read-only transaction or a change since reversed. Otherwise publish just
  this transaction's net changes together, advancing the catalog revision
  once iff at least one value or presence changed. Only keys with a net
  change count as changed. Return the resulting current catalog revision.
  Further commits return that same outcome forever; all other operations
  on a closed transaction raise RuntimeError.

Support long histories and deep nesting: O(1) begin and mark, point reads
and writes independent of catalog size and nesting depth (log factors OK).
Scans and commit may inspect the whole catalog and transaction history.
Work only in this directory. Use Python 3 standard library. Change only changes.py, catalog.py. Verify your work. No network.
