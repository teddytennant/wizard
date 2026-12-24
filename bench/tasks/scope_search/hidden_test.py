from itertools import accumulate
from random import Random
from scope import Scope

r = Random(82063)
edge = 2**63
for trial in range(140):
    n = r.randint(2,70)
    if trial == 0:
        x = [-edge,edge-1,0,-edge,edge-2,0,edge-1,-edge,0]
    elif trial % 3 == 0:
        clip = [r.randint(-4,4) for _ in range(n//3+1)]
        x = [scale*t+bias for scale,bias in [(9,5),(-3,7),(4,-8)] for t in clip]
    elif trial % 3 == 1:
        x = [r.choice([0,0,1,2,-1,-edge,edge-1]) for _ in range(n)]
    else:
        steps = r.choices([0,0,0,1,-1,2,-3], k=r.randrange(1,10)) + [2]
        x = list(accumulate(steps*(1+n//len(steps)),initial=0))[:n]
    n = len(x)
    starts = [i for i in range(n-1) if x[i] != x[i+1]]
    original = x.copy()
    index = Scope(x)
    assert x == original
    if not starts:
        continue
    for j in range(100):
        a = r.choice(starts)
        length = r.randint(2,n-a)
        lo,hi = sorted(r.choices(range(n+1),k=2)) if j%2 else (0,n)
        hits = []
        for s in range(lo,hi-length+1):
            p,q = x[s+1]-x[s], x[a+1]-x[a]
            if p*q > 0 and all(q*(x[s+t]-x[s]) == p*(x[a+t]-x[a]) for t in range(2,length)):
                hits.append(s)
        k = r.choice([1,2,len(hits) or 1,len(hits)+1,10**9])
        assert index.find(a,a+length,lo,hi,k) == (len(hits),hits[k-1] if k <= len(hits) else None)

# Periodic ramps in zones with different gains. Zero locations force a unique
# phase; a clip contained in one zone cannot match across a gain transition.
unit = [2,0,0,-3,0,4,0]
width = len(unit)*3571
scales = [10**13,10**13+1,-7,31]
x = list(accumulate((g*t for g in scales for t in unit*(width//7)), initial=0))
index = Scope(x)
for j in range(80000):
    zone = r.randrange(4)
    phase = r.choice([0,3,5])
    a = zone*width + 7*r.randrange(width//14) + phase
    size = r.randint(15,(zone+1)*width-a)
    lo,hi = r.randrange(width), len(x)-r.randrange(width)
    hits = []
    for i,g in enumerate(scales):
        if g*scales[zone] > 0:
            left = max(lo,i*width)
            right = min(hi-1,(i+1)*width)-size
            hits.append(range(left+(phase-left)%7,right+1,7))
    count = sum(map(len,hits))
    k = r.randint(1,count+1)
    rank = k
    expected = None
    for run in hits:
        if rank <= len(run):
            expected = run[rank-1]
            break
        rank -= len(run)
    assert index.find(a,a+size+1,lo,hi,k) == (count,expected)
open("_passed", "w").close()
