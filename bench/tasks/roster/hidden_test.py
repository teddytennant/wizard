from solution import assign
from itertools import permutations
from random import Random
from copy import deepcopy
r = Random(131)
for m,n in [(0,0),(1,0),(2,1),(2,3),(4,4),(4,6),(6,6)]:
    for _ in range(40):
        a = [r.choices([None,None,0,1,2,-1,10**100,-10**100], k=n) for i in range(m)]
        orig = deepcopy(a)
        best = min(((sum(a[i][j] for i,j in enumerate(p)),p) for p in permutations(range(n),m)
                    if all(a[i][j] is not None for i,j in enumerate(p))),default=(0,None))[1]
        assert assign(a) == best and a == orig
p = list(range(150))
r.shuffle(p)
a = [[(v//5-i//5)**2 + i**2 for v in p] for i in range(100)]
assert assign(a) == tuple(j for i in range(20) for j,v in enumerate(p) if v//5 == i)
assert assign([[0]*150 for _ in range(100)]) == tuple(range(100))
open("_passed", "w").close()
