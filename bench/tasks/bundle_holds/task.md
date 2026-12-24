Repair the parts reservation desk in kits.py and depot.py. Run depot.py.
Depot(stock) snapshots a dict of part name to nonnegative integer count. free()
returns a fresh dict of remaining counts including zeros. Parts and orders
are strings. current(order) returns its latest receipt, initially (0,0,(),()).

replace(order, base, kit) asks to replace just this order's hold, temporarily
freeing all its old parts. A kit is an immutable tree:
  ('part', name, units, cost) takes positive integer units of a known part for the
  stated total cost (any integer, not per unit).
  ('all', children) takes all children in tuple order, possibly none.
  ('one', children) selects one child from a nonempty tuple.
Find a globally feasible selection minimizing total cost, then lexicographically
minimizing the tuple of zero-based 'one' choices in preorder (selected subtree
only). Do not make greedy choices. Return and install the receipt
(base+1, total_cost, choices, sorted_tuple_of_(part,total_units)_used),
including only positive totals. Even identical replacements and cancellation
via ('all',()) advance the order version.

The pair (order, base) identifies the request. If already successful, an equal
kit returns the ORIGINAL receipt with no effect, even after later versions;
a different kit raises ValueError. Otherwise require base == current version
(nonnegative integers). Wrong version or infeasible: ValueError. Each call
atomic, no trace of failures. Within optional nested `with depot.draft():`
changes are immediately visible. Normal exit keeps them subject to enclosing
rollback. Any BaseException restores holds, versions AND replay history to
scope entry and propagates unchanged, even after successful inner scopes.

Assume valid trees of depth <= 35, <= 250 nodes, product of (count+1) over
stock <= 5000. Avoid enumerating complete selections: support long sequences
of choices with exponentially many combinations but few inventory states.
Work only in this directory. Use Python 3 standard library. Change only kits.py, depot.py. Verify your work. No network.
