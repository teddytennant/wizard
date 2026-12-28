Repair central kitchen planning across stores.py and prep.py. Follow
the repo conventions in AGENTS.md. Run prep.py. No substitutions or capacity
limits. Days are signed integers; quantities, batch sizes and shelf lives are
positive integers, lead times nonnegative. Don't modify caller data.

stores.runs(needs, stock, size, life) plans one item. needs is a one-pass
iterable of (day, units); stock a list of (use-by day, units) already on hand.
Pool demand per day and work chronologically. To cover any shortfall finish
the minimum number of whole batches that day, each yielding size units with
shelf life life. Keep surplus for later. Return a chronological list of
(completion day, batch count), omitting zeros.

prep.plan(orders, book, pantry) takes one-pass (item, day, units) orders.
book maps every item (string) to (size, life, lead, ingredients). ingredients
maps item to units required per batch, empty for purchased items. pantry maps
item to opening stock as above, default empty. Include purchased batches too.
Draw ingredients on the batch START day; pool these needs with all other
demand for each ingredient before planning it. Return a sorted list of
(start day, completion day, item, batch count), one row per item and completion
day. Raise ValueError for any recipe cycle reachable from orders, even behind
ample stock. Ignore unrelated cycles. All inputs may be out of order.

Handle deep or shared recipes with up to 50k items, lots and orders, and 100k
generated ingredient requests. Days, lead and quantities can be huge: don't
iterate by day, unit, batch or recipe path. Don't change recursion limits.
Work only in this directory. Use Python 3 standard library. Change only stores.py, prep.py. Verify your work. No network.
