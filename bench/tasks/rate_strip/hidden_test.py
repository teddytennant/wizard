from quotes import strip
from random import Random
from itertools import groupby
r = Random(274213)

def check(lo,hi,offers,want):
    copy = offers.copy()
    assert strip(lo,hi,offers) == want and offers == copy

def tick(t):
    best = {}
    for i,(v,a,b,c,d) in enumerate(offers):
        if a <= t < b:
            pair = c+d*(t-a),i
            best[v] = min(pair,best.get(v,pair))
    return tuple(([i for p,i in sorted(best.values())]+[None,None])[:2])

M = 10**18
for _ in range(750):
    origin = r.choice([-M+100,M-100,0])
    lo,hi = origin-20,origin+r.randint(-20,20)
    offers = []
    for i in range(r.randrange(35)):
        a,b = sorted(origin+r.randint(-30,30) for _ in range(2))
        d = r.choice([-M,-3,-1,0,1,3,M])
        c = r.choice([M*M,-M*M,r.randrange(-8,9),0,0])-d*(origin-a)
        offers.append((r.choice(['','a','A','é','é']),a,b,max(-M*M,min(M*M,c)),d))
    runs = []
    for pair,g in groupby(range(lo,hi),tick):
        times = list(g)
        runs.append((times[0],times[-1]+1,*pair))
    check(lo,hi,offers,runs)

# Subtract t**2 from squared distance to equally spaced sites. All changes
# are on the half-step grid. Nearest outsider lies just beyond a vendor block.
n = 40000
step = 10**11+3
lo = M//4
hi = lo+2*n*step
ids = r.sample(range(n),n)
offers = [None]*n
blocks = []
while len(blocks)<n:
    a = len(blocks)
    b = min(n,a+r.choice([1,2,3,13,201,1200]))
    blocks.extend([(a,b)]*(b-a))
for j,i in enumerate(ids):
    x = lo+2*j*step
    offers[i] = (str(blocks[j][0]),lo,hi,x*x-2*x*lo,-2*x)
runs = []
for k in range(2*n):
    j = k//2
    for t,end in [(lo+k*step,lo+k*step+1),(lo+k*step+1,lo+(k+1)*step)]:
        def key(i): return abs(t-lo-2*i*step), ids[i]
        first = min(range(j,min(n,j+2)),key=key)
        a,b = blocks[first]
        other = min((i for i in (a-1,b) if 0<=i<n),key=key)
        pair = ids[first],ids[other]
        if runs and runs[-1][2:] == pair: t = runs.pop()[0]
        runs.append((t,end,*pair))
check(lo,hi,offers,runs)
open("_passed", "w").close()
