Repair bulk file renames in paths.py and mover.py. Run mover.py.
Mover(exists, move).apply(pairs) consumes a finite one-pass iterable of
(old,new) basenames. Read all before callbacks; producer errors win. Reject
repeated sources or destinations, missing sources and occupied destinations
outside the source set with ValueError before moving anything. Self-maps
participate in validation only. Names are nonempty strings without '/'.

Order disjoint components by least SOURCE name in each. Execute a path from
the vacant end back. For a cycle, park its least name p at 'tmp/'+p (always
initially vacant), fill each vacancy in turn, then move the parked file to
its destination. move(a,b) needs occupied a and vacant b. On exception it
might still have completed the move. exists(name) is reliable. No concurrent
changes, no reentry. All errors are Exceptions; propagate unchanged.

At first forward error, undo all actual moves including any just completed,
in reverse order, then raise the forward error. If an inverse raises but took
effect, keep going. If it didn't, defer that inverse and the rest of THAT
component but continue with earlier components. Keep deferred work. recover()
makes one more such undo pass in the same order, raising its first error
(if any) AFTER the pass, even if fully restored. While any undo remains,
apply raises RuntimeError before consuming input. Both methods return None
on success; empty recovery harmless. Support long chains without recursion,
near-linear work plus sorting.
Work only in this directory. Use Python 3 standard library. Change only paths.py, mover.py. Verify your work. No network.
