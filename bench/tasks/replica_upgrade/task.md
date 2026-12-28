Repair offline notes sync in archive.py and replica.py. Run replica.py.
Replica(actor) starts empty. ingest(blob) merges one UTF-8 JSON snapshot;
dump() returns v2 bytes, even after legacy import. Support both wire forms:

* Legacy [actor,n,{key:text,...}] is a COMPLETE export by one device: it has
  seen that actor through n, and each listed key has a live write (actor,n).
* V2 {"seen":{actor:n,...},"live":[[key,actor,n,text],...]} (exact fields).
  seen covers ALL writes by each actor through its counter, even those no
  longer live. Live rows must have n <= seen[actor], at most one per key/actor.
  Dump sorted by (key,actor), using json.dumps with sort_keys=True, default
  escaping and separators=(',',':'). Accept any row or JSON member order.

Actors nonempty strings; keys and texts arbitrary strings; counters positive
ints (not bool). Reject malformed encoding, JSON, schema or live constraints
with ValueError and no change. Assume ordinary sizes, shallow JSON, no BOM,
duplicate object members or lone surrogates. One writer per actor; histories
consistent (same key/actor/n never has conflicting text).

Merge by pointwise max seen (missing=0). Keep a live row iff live on both
sides OR live on one side and not yet seen on the other. Test liveness per
key even when several keys share a counter. Never discard concurrent versions.
edit(changes) takes a valid key -> text or None dict; increment own counter
once (even empty), replacing ALL versions at each supplied key with one local
write at that counter (None just removes). versions(key) returns a fresh dict
actor -> (counter,text), {} if absent. Old backups must not resurrect deletes.
Work only in this directory. Use Python 3 standard library. Change only archive.py, replica.py. Verify your work. No network.
