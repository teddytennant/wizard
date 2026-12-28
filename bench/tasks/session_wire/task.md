Fix telemetry corrections across sessions.py and live.py. An event is
(id, revision, time, amount); integers, except time=None deletes. Per id keep
highest revision, FIRST arrival wins ties. Retain deletion revisions. gap >= 0.
Sort survivors by (time,id), start a new session iff gap from previous time
strictly exceeds gap. Summary = (start time, last time, count, sum of amounts,
maximum prefix sum of amounts including empty). batch(gap, events) consumes a
one-pass iterable and returns the list of summaries in order.

Live(gap) starts empty. push(event) incorporates one arrival; at(id) returns
that id's current summary or None. Must agree with batch at EVERY prefix.
flush(emit) brings an initially empty remote table keyed by start up to date:
call emit(start,None) for vanished rows in DESCENDING order, then emit(start,
summary) for new or changed rows in ascending order. Only net differences from
the actual remote; no transient edits. Each callback acknowledges on return;
if it raises, stop and propagate unchanged. Earlier acknowledgments stick,
failed row NOT acknowledged. Pushes can intervene before next flush; recompute
the diff, don't replay stale work. Callbacks non-reentrant.

Support 100k mixed calls even splitting and joining long sessions. Amortized
polylog work per live edit/query; flush cost may also scale with changed rows
(including transient changes since last complete flush), not total sessions.
Run live.py for a smoke test.
Work only in this directory. Use Python 3 standard library. Change only sessions.py, live.py. Verify your work. No network.
