from bisect import bisect_left, bisect_right
from itertools import accumulate
from random import Random
from dispatch import Dispatch

r = Random(71923)
for n in [1, 2, 41] + [r.randint(3, 24) for _ in range(90)]:
    roads = []
    dist = [[10**20]*n for _ in range(n)]
    for i in range(n):
        dist[i][i] = 0
        if i:
            j = 0 if n == 41 else r.randrange(i)
            t = r.choice([1, 2, 2, 7, 10**9])
            roads.append((i, j, t))
            dist[i][j] = dist[j][i] = t
    for via, row in enumerate(dist):
        for a in dist:
            for i, b in enumerate(row):
                a[i] = min(a[i], a[via] + b)
    original = roads.copy()
    d = Dispatch(n, roads)
    free = [0]*n
    for _ in range(180):
        u = r.randrange(n)
        if r.randrange(3) == 0:
            free[u] = r.choice([0, 1, 9, 10**9])
            d.staff(u, free[u])
        else:
            limit = r.choice([0, 10**15, r.choice(dist[u]), r.randrange(15)])
            near = [(t,k) for t,k in zip(dist[u],free) if t <= limit]
            assert d.survey(u, limit) == (sum(k for t,k in near), sum(t*k for t,k in near))
    assert roads == original

# Comb: two rows of sites on the same mileage axis. Maintain independent
# prefix moments on each row; only a trip from a tooth to itself skips the spine.
m = 20000
x = list(accumulate(r.randint(1, 10**7) for _ in range(m)))
ids = r.sample(range(2*m), 2*m)
roads = [(ids[i], ids[i-1], x[i]-x[i-1]) for i in range(1,m)]
h = 730001
roads += [(ids[i], ids[i+m], h) for i in range(m)]
r.shuffle(roads)
d = Dispatch(2*m, roads)
free = [0]*(2*m)
rows = [[(0,0)]*(m+1) for _ in range(2)]

def prefix(row, j, center, sign):
    count = moment = 0
    while j:
        c, s = row[j]
        count += c
        moment += s
        j &= j-1
    return count, sign*(moment-center*count)

for step in range(80000):
    u = r.randrange(2*m)
    level, i = divmod(u, m)
    if step < m or step % 3 == 0:
        k = r.randrange(10**9+1) if step % 7 else 0
        d.staff(ids[u], k)
        delta, free[u] = k-free[u], k
        row = rows[level]
        j = i+1
        while j <= m:
            c,s = row[j]
            row[j] = c+delta, s+x[i]*delta
            j += j & -j
    else:
        budget = abs(x[i]-r.choice(x)) + h*(level+r.randrange(2))
        count = total = 0
        for layer, row in enumerate(rows):
            extra = h*(level+layer)
            reach = budget-extra
            if reach < 0:
                continue
            lo, hi = bisect_left(x,x[i]-reach), bisect_right(x,x[i]+reach)
            for a,b,sign in [(lo,i,-1),(i,hi,1)]:
                c,s = prefix(row,b,x[i],sign)
                p,q = prefix(row,a,x[i],sign)
                count += c-p
                total += s-q + extra*(c-p)
        if level:
            if budget < 2*h:
                count += free[u]
            else:
                total -= 2*h*free[u]
        assert d.survey(ids[u], budget) == (count, total)
open("_passed", "w").close()
