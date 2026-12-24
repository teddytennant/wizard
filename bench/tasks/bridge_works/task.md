Repair forecast(n, roads, proposals) in routes.py. Depots 0 and n-1
(n>=2) need travel times during roadworks. roads is a list of undirected
(u,v,time) triples on vertices 0..n-1 with positive integer times. Loops,
parallel roads, disconnected regions and tied shortest routes are normal.
Each proposal (zero-based road index, new time) independently REPLACES that
road's time with a nonnegative integer, or None to close it. Return a list
of exact shortest times from 0 to n-1, None if unreachable. No input mutation.

Handle a one-pass proposal stream. Up to 100k vertices, 200k roads and 200k
proposals, including changing every road on a long best route. Preprocess in
near-linear time (log factors OK), O(1) per proposal. Run routes.py for tests.
Work only in this directory. Use Python 3 standard library. Change only routes.py. Verify your work. No network.
