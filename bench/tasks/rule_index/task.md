Repair Index in rules.py for an incremental availability planner. Starts
empty. A rule id maps to (product, delay, tuple of required products). IDs and
products are ints, delay a positive int. Each rule can supply its product once
ALL requirements are obtainable; completion time = delay + maximum of their
earliest times (max empty = 0). Duplicates allowed. Consider only finite
derivations: cycles alone supply nothing, but alternatives can seed them.
get(product) returns None if impossible, else (earliest time, sorted tuple of
ALL rule ids achieving that time for this product). No recursive witnesses.

edit(changes) consumes a one-pass iterable of (id, rule or None) and applies
as one batch, last per id wins. None removes if present. IDs can change outputs.
If producer raises, propagate unchanged with no edits. Return a fresh dict of
exactly products whose get changed, mapped to NEW results (including None).
No reentrant calls. get should be constant time. Edits must be incremental:
support 50k deep chains and large fan-in, no recursion limit changes. Near-linear
work (log factors OK) in batch plus affected region: old/new outputs of changed
rules and all downstream products via old/new edges, and rules producing these
products including their input lists. Don't rescan unrelated or upstream state
on each edit. Run rules.py.
Work only in this directory. Use Python 3 standard library. Change only rules.py. Verify your work. No network.
