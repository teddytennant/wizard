Repair the time-of-use rate publisher in bands.py and tariffs.py. Run
tariffs.py. Tariffs(end, stage) starts at version 0 with no prices. Time is
integer ticks [0,end), integer 1 <= end <= 10**15. head() returns the current version.
read(v) for any published version returns a tuple of (lo,hi,price) in time
order, maximal constant half-open runs, omitting gaps. Include zero and
negative prices. Old versions never change.

publish(token, base, edits) first consumes a finite one-pass iterable of
(lo,hi,price) tuples fully. For a previously successful string token, return
its original version with no effects if base and the exact ordered triples
match, else raise ValueError. Check even edits that had no effect. Versions
are integers; unknown version on read or publish raises ValueError. Edits must
satisfy 0 <= lo <= hi <= end, else ValueError even if overwritten. Endpoints
are ints; price is int or None (erase).

Build a proposal by applying edits to version base, last edit wins per tick.
Merge with the current head by VALUE at each tick (absence is a value). Where
proposal equals base, keep head. Else take proposal if head equals base or
proposal. Otherwise reject the ENTIRE publish with ValueError; no callbacks
on any validation error. No net change from head: record token and return
head without callbacks or new version.

Otherwise call stage(next_version, lo, hi, old_price, new_price) in time order
once per maximal changed run with constant (head,merged) price pair, using
None for gaps. next_version = head+1. Each success returns a zero-argument
undo function. On first stage exception (no effect), call ALL previous undos
for this attempt in reverse order, even if some raise. Undos always take
effect. Leave everything unchanged and propagate the original stage exception.
On full success publish the merged head, remember token and return its version.
Producers and callbacks including undos can query but not publish. They see
only committed state. Errors are Exceptions; propagate producer errors unchanged
before validation. Failed attempts never reserve a token or version.

Per publish support 50k overlapping edits in near-linear time in base and head
runs plus edits (log factors OK). Don't expand time or rescan all edits per run.
Work only in this directory. Use Python 3 standard library. Change only bands.py, tariffs.py. Verify your work. No network.
