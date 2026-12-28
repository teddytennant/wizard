Repair connected(events) in solution.py. Given a one-pass iterable of
(op, u, v), return a list of bool answers to '?' (connected by an undirected
path, including length zero). '+' adds one edge copy and '-' removes one copy
if present. Support self loops, parallel edges and arbitrary hashable vertex
labels including None and mixed types. Handle 100k operations in O(n log² n)
or better, including interleaved updates and long paths.
Work only in this directory. Use Python 3 standard library. Change only solution.py. Verify your work. No network.
