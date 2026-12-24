Repair Book() in market.py and levels.py. send(id, owner, side, price,
qty, peak, fok=False) takes string ids (unique while live, reusable) and owners,
side 'B' or 'S', integer price 1..100 and positive integer qty and peak.

Match incoming quantity (not limited by peak) against opposite resting orders
at or better than the limit, best price then FIFO. At each turn cancel a same-
owner maker instead of trading it. Otherwise trade min(incoming remaining,
maker display) at maker price. On display exhaustion refresh from remaining
quantity at the BACK of that price. Each new or refreshed display is min(peak,
remaining). Remove empty orders. Stop immediately when filled. Rest any residue.
Return a list of (maker id, price, size) per trade; don't coalesce slices.
With fok=True, if full execution isn't possible return None with NO effects,
not even self-cancels. Otherwise execute normally.

resize(id, qty) sets remaining quantity, zero cancels; ignore absent ids.
Reductions consume hidden first and keep priority; increases refresh at back;
equality is a no-op. depth() returns a list of (side, price, displayed sum,
remaining sum) for occupied levels, bids then asks, best first within each.
Handle 100k calls. No scans of orders on resize, depth or rejected FOK, even
with one huge queue. Run market.py for a repro.
Work only in this directory. Use Python 3 standard library. Change only levels.py, market.py. Verify your work. No network.
