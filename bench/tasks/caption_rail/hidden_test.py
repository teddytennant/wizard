from captions import retime
from random import Random
r = Random(6731)

def check(cues, expected):
    copy = cues.copy()
    assert retime(cues) == expected and cues == copy

# Tabulate remaining cost per allowed tick; reconstruct both paths forward.
def grid(cues):
    costs = []
    for t,e,l,a,b,d,g in reversed(cues):
        row = {}
        for x in range(a,b+1):
            tails = [v for y,v in costs[-1].items() if x+d <= y <= x+d+g] if costs else [0]
            if tails: row[x] = min(tails) + (e if x<t else l)*abs(x-t)
        if not row: return None
        costs.append(row)
    def path(sign):
        out = []
        for row, (*_,d,g) in zip(reversed(costs), cues):
            _,_,x = min((v,sign*x,x) for x,v in row.items() if not out or low <= x <= high)
            out.append(x)
            low, high = x+d, x+d+g
        return out
    return min(costs[-1].values()), path(1), path(-1)

check([], (0,[],[]))
M = 10**12
for n in [r.randint(1,20) for _ in range(700)] + [45000]:
    cues = []
    base = r.choice([0, -10**17, 10**17])
    for i in range(n):
        d,g = r.choices([0,1,3,M], k=2)
        a,b = base-r.randrange(6), base+r.randrange(6)
        if n < 30 and r.randrange(18)==0: a = b = base+6
        t = r.choice([base+r.randint(-7,7), -10**18, 10**18])
        cues.append((t,*r.choices([0,1,2,M,M-1],k=2),a,b,d,g))
        base += d+r.randint(0,g)
    check(cues, grid(cues))

# In coordinates less mandatory durations, opposing equal-rate pairs
# attain their lower bound exactly when both sit at the same point in [0,M].
m = 20000
cues = [(2*i,1,1,-M,2*M,1,1) for i in range(m)]
cues += [(i+(0 if i%2 else M),M,M,-M,2*M,1,1) for i in range(m,3*m)]
lo = [i+min(i,m-1) for i in range(3*m)]
hi = [2*i for i in range(m)] + [i+m+(i-m)//2 for i in range(m,3*m)]
check(cues, (m*M*M,lo,hi))

# Zero slack, but the optimum of each successive prefix swings across
# the entire earlier target distribution. Final low endpoint dominates.
cues = [(i,1,1,-M,M,0,0) for i in range(m)]
for i in range(2*m):
    w = 8*m if i else 4*m
    cues.append((-M if i%2 else M,w,w,-M,M,0,0))
times = [-M]*len(cues)
check(cues, (sum((t+M)*e for t,e,*_ in cues),times,times))
open("_passed", "w").close()
