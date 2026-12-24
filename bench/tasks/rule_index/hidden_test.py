from rules import Index
idx = Index(); rules = {}; state = {}
def check(ops):
    global state
    rules.update(ops)
    live = [(i,*s) for i,s in rules.items() if s]
    times = {}
    def cost(d,xs): return d+max((times[x] for x in xs),default=0)
    while True:
        old = times.copy()
        for _,k,d,xs in live:
            if all(x in times for x in xs):
                t = cost(d,xs); times[k] = min(times.get(k,t),t)
        if old == times: break
    want = {p:(t,tuple(sorted(i for i,k,d,xs in live if k==p and
            all(x in times for x in xs) and cost(d,xs)==t))) for p,t in times.items()}
    got = idx.edit(iter(ops))
    assert got == {p:want.get(p) for p in state.keys()|want.keys() if state.get(p)!=want.get(p)}
    got.clear(); state = want
    for k in range(-4,24): assert idx.get(k) == state.get(k)

check([(1,(1,1,(2,2))),(2,(2,2,(1,))),(3,(3,2,(2,1)))])
check([(4,(1,3,())),(-2,(2,5,())),(9,(3,7,()))]); check([(9,None)])
boom = RuntimeError()
def broken():
    yield 4,None
    yield 1,(0,3,())
    raise boom
try: idx.edit(broken())
except RuntimeError as e: assert e is boom
else: assert False
check([]); check([(4,None)]); check([(-2,None)])
check([(2,(3,2,())),(2,(2,1,())),(1,None),(1,(1,1,(2,)))])
check([(6,(0,2,())),(7,(0,2,())),(8,(4,1,(0,1)))])
check([(6,None),(7,(0,2,())),(6,(4,3,()))]); check([(6,None)])
from random import Random
r = Random(531); pick = r.randrange
for step in range(500):
    ops = []
    for _ in range(pick(1,8)):
        xs = tuple(pick(18) for _ in range(pick(4)))
        ops.append((pick(-3,48),(pick(18),pick(1,6),xs) if pick(5) else None))
    check(ops)

n = 24000; idx = Index()
for k in range(n):
    assert idx.edit([(k,(k,1,(k-1,) if k else ()))]) == {k:(k+1,(k,))}
assert idx.edit([(0,(0,1,(n-1,)))]) == dict.fromkeys(range(n))
assert idx.edit([(-1,(0,2,()))]) == {k:(k+2,(k if k else -1,)) for k in range(n)}
assert idx.edit((k+n,(n,2*n-k,(k,))) for k in range(n)) == {n:(2*n+2,tuple(range(n,n*2)))}
assert idx.edit([(-1,None)]) == dict.fromkeys(range(n+1))
open("_passed", "w").close()
