from kiln import schedule
from random import Random
from math import comb

r = Random(38092)

def check(jobs, wash, setup, low, high):
    n = len(jobs)
    best = None
    for mask in range(1 << max(0,n-1)):
        ends = [i for i in range(1,n) if mask >> (i-1) & 1] + ([n] if n else [])
        a = cost = 0
        for b in ends:
            weights, colors, times = zip(*jobs[a:b])
            if not low <= sum(weights) <= high:
                break
            cost += setup + max(times) + sum(wash[g] for g in set(colors))
            a = b
        else:
            if best is None or cost < best[0]:
                best = cost, 1, ends
            elif cost == best[0]:
                best = cost, best[1]+1, max(ends,best[2])
    batch, fees = jobs.copy(), wash.copy()
    assert schedule(batch, fees, setup, low, high) == best
    assert batch == jobs and fees == wash

for _ in range(360):
    wash = {g:r.choice([0,1,2,10**12]) for g in ['', 'R', 'G', 'B']}
    jobs = [(r.randint(1,5),r.choice(list(wash)),r.choice([1,1,3,10**12]))
            for _ in range(r.randrange(12))]
    check(jobs,wash,r.randrange(3),r.randint(1,6),r.randint(6,24))

# The minimum feasible number of runs can split expensive glazes.
check([(1,g,1) for g in 'ABBCCCDD'], dict.fromkeys('ABCD',50), 0, 1, 4)
check([(10**12, 'x', 1)]*5, {'x':0}, 0, 10**12, 10**12)

# Setup dominates even two full inventories. Exactly two runs win; independently
# price every possible split with two linear scans, including repeated glazes.
n = 50000
wash = {str(i):r.randrange(50000) for i in range(n//3)}
jobs = [(r.randint(1,6),str(r.randrange(n//3)), min(i,n-i)*500+r.randrange(1,2000))
        for i in range(n)]
setup = 10**12
high = sum(j[0] for j in jobs)*4//5

def prices(seq):
    seen = set()
    mass = peak = fees = 0
    for w,g,t in seq:
        mass += w
        peak = max(peak,t)
        if g not in seen:
            fees += wash[g]
            seen.add(g)
        yield setup+fees+peak if mass <= high else None

suffix = list(prices(reversed(jobs)))[::-1]
options = [(a+b,i) for i,(a,b) in enumerate(zip(prices(jobs),suffix[1:]),1) if a and b]
value = min(options)[0]
winners = [i for v,i in options if v == value]
assert schedule(jobs,wash,setup,1,high) == (value,len(winners),[max(winners),n])

# All legal runs cost the same. Count bounded compositions by inclusion-exclusion.
n, lo, hi = 30000, 3000, 9600
jobs = [(1,str(i%31),i%79+1) for i in range(n)]
wash = {str(i):i for i in range(31)}
ways = comb(4*hi-n+3,3) - 4*comb(4*hi-n-(hi-lo+1)+3,3)
assert schedule(jobs,wash,4,lo,hi) == (
    4*(79+sum(wash.values())+4), ways%1000000007, [9600,19200,27000,n])
open("_passed", "w").close()
