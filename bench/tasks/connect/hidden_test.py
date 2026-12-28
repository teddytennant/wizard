from solution import connected
from collections import Counter
from random import Random
r = Random(81)
assert connected(iter([])) == []
verts = [None, 3, 'xyz', (1,), -1, 4, 5, 6, 7, 8]
for n in (1, 2, 13, 111, 3333):
    edges = Counter()
    events = []
    out = []
    for i in range(n):
        op = r.choice('++--???')
        x, y = r.choices(verts, k=2)
        events.append((op,x,y))
        edge = frozenset((x,y))
        if op == '+': edges[edge] += 1
        if op == '-' and edges[edge]: edges[edge] -= 1
        if op == '?':
            seen = {x}
            for _ in verts:
                for e in edges:
                    if edges[e] and e & seen: seen.update(e)
            out.append(y in seen)
    ans = connected(iter(events))
    assert ans == out and all(type(z) is bool for z in ans)
n = 20000
events = [('+', i, i+1) for i in range(n)]
for i in range(n): events.extend([('-',i+1,i), ('?',0,n), ('+',i,i+1), ('?',n,0)])
assert connected(iter(events)) == [False,True]*n
open("_passed", "w").close()
