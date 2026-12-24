from routes import forecast
from random import Random


def slow(n, roads, idx, cost):
    d = [float('inf')]*n
    d[0] = 0
    for _ in range(n-1):
        for i,(u,v,w) in enumerate(roads):
            if i == idx:
                if cost is None:
                    continue
                w = cost
            d[u] = min(d[u],d[v]+w)
            d[v] = min(d[v],d[u]+w)
    return None if d[-1] == float('inf') else d[-1]


r = Random(931)
for i in range(260):
    n = r.randrange(2,12)
    roads = [(r.randrange(n),r.randrange(n),r.randint(1,5)) for _ in range(r.randrange(24))]
    if i%2:
        roads += [(u+1,u,r.choice([1,1,2,10**100+1])) for u in range(n-1)]
    queries = [(j,t) for j in range(len(roads)) for t in [None,0,1,5,10**130]]
    r.shuffle(queries)
    expected = [slow(n, roads, *q) for q in queries]
    orig = roads.copy()
    assert forecast(n,roads,iter(queries)) == expected and roads == orig

# Nested bypasses with separate entry/exit ramps and shuffled orientations.
k = 20000
end = 3*k+1
path = list(range(2*k+1))+[end]
roads = [(a,b,7) for a,b in zip(path,path[1:])]
for i in range(k):
    mid = 2*k+1+i
    roads.extend([(mid,i,7*(k-i)+1),(2*k-i,mid,7*(k-i)+k-i)])
base = 7*(2*k+1)
queries, answers = [], []
for i in range(2*k+1):
    extra = k-min(i,2*k-1-i)+1
    for t in (None,0,7+extra//2,7+extra+1):
        queries.append((i,t))
        if i == 2*k:
            answers.append(None if t is None else base-7+t)
        else:
            answers.append(base+(extra if t is None else min(extra,t-7)))
assert forecast(end+1,roads,iter(queries)) == answers
open("_passed", "w").close()
