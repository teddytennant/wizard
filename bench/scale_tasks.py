"""Blind scale repairs: prompt, working files, private grader for better.py."""

TASKS = {}

TASKS["crew_radius"] = (
    """Repair Dispatch in dispatch.py. A utility's service roads form a fixed
undirected tree. Dispatch(n, roads) takes sites 0..n-1 and a list of (u,v,t)
edges, travel times t in 1..10**9. Initially no crews are available.

* staff(site, count) REPLACES the number available there with count (0..10**9).
* survey(site, budget) returns (number of available crews within budget,
  sum of their one-way travel times to site). Include crews exactly at the
  limit and at site itself. Count each crew separately. No change to staffing.

All inputs are integers, budgets in 0..10**15. Answer online, exactly. Don't
mutate roads. Support 1..40,000 sites, even deep chains or high fan-out, and
80,000 mixed calls. Near-linear preprocessing and space, polylogarithmic time
per call. Run dispatch.py for a failing field report.""",
    {
        "dispatch.py": r"""class Dispatch:
    def __init__(self, n, roads):
        self.roads = [[] for _ in range(n)]
        for a, b, t in roads:
            self.roads[a].append((b, t))
            self.roads[b].append((a, t))
        self.free = [0] * n

    def staff(self, site, count):
        self.free[site] = count

    def survey(self, site, budget):
        # Walk the catchment, skipping roads outside the response SLA.
        crews = minutes = 0
        stack = [(site, -1, 0)]
        while stack:
            u, parent, elapsed = stack.pop()
            crews += self.free[u]
            if self.free[u]:
                minutes += elapsed
            for v, t in self.roads[u]:
                if v != parent and elapsed + t < budget:
                    stack.append((v, u, elapsed + t))
        return crews, minutes


if __name__ == '__main__':
    d = Dispatch(3, [(1, 0, 7), (2, 1, 3)])
    d.staff(0, 4)
    d.staff(1, 2)
    assert d.survey(2, 10) == (6, 46)
""",
    },
    r"""from bisect import bisect_left, bisect_right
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
""",
)

TASKS["kiln_runs"] = (
    """Fix schedule(jobs, wash, setup, low, high) in kiln.py. Partition the
ordered job list into consecutive nonempty kiln runs without reordering or
splitting. Each (mass, glaze, dwell) job has positive mass and dwell, and a
string glaze ID. A run must have total mass in [low,high] inclusive. Charge
setup PLUS the maximum dwell in the run PLUS wash[g] once per distinct glaze
g in that run (again if used in another run). wash is a dict covering all IDs.
All numeric inputs are integers up to 10**12, 1 <= low <= high, fees >= 0.

Return None if impossible. Otherwise return (minimum total charge, number of
minimum-charge partitions modulo 1_000_000_007, ends). ends is the lexicographically
LARGEST list of exclusive end indices among all minimum-charge partitions
(zero-based slicing, include len(jobs) for nonempty input). Count every distinct
cut list before tie-breaking. Empty input gives (0,1,[]). Don't modify inputs.
Handle 50,000 jobs in O(n log n) time and O(n) space even if most intervals fit.
Run kiln.py for a plant regression.""",
    {
        "kiln.py": r"""def charge(batch, wash, setup):
    glazes = {g for _,g,_ in batch}
    return setup + max(t for _,_,t in batch) + sum(wash[g] for g in glazes)


def schedule(jobs, wash, setup, low, high):
    # Fill the chamber before scheduling the next run.
    start = cost = 0
    ends = []
    while start < len(jobs):
        stop = start
        mass = 0
        while stop < len(jobs) and mass + jobs[stop][0] <= high:
            mass += jobs[stop][0]
            stop += 1
        if mass < low:
            return None
        cost += charge(jobs[start:stop], wash, setup)
        ends.append(stop)
        start = stop
    return cost, 1, ends


if __name__ == '__main__':
    jobs = [(1,'red',1), (1,'blue',7), (1,'blue',5)]
    assert schedule(jobs, {'red':1,'blue':3}, 2, 1, 2) == (16,1,[1,3])
""",
    },
    r"""from kiln import schedule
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
""",
)

TASKS["scope_search"] = (
    """Repair the oscilloscope's triggered waveform search in scope.py.
Scope(samples) indexes a fixed list of 2..100,000 signed 64-bit integer
samples (do not modify it). find(a, b, lo, hi, k) searches for the shape of
samples[a:b] inside samples[lo:hi]. Indices are integers; use half-open,
zero-based ranges in bounds. The search window can be empty. A trigger
always starts on a change:
b-a >= 2 and samples[a] != samples[a+1].

A hit is an integer start s with lo <= s and s+(b-a) <= hi for which there
are rational constants gain > 0 and offset (either sign or zero) such that
samples[s+j] == gain*samples[a+j]+offset for EVERY 0 <= j < b-a. Constants
may differ by hit. Overlaps and the trigger itself count. Return (number of
hits, absolute start of the kth hit in increasing start order or None if
fewer than k). k is a positive integer up to 10**9.

Use exact matching, no tolerance or probabilistic equality. Support 80,000
online queries with long clips and dense matches. Near-linear indexing time
and space (log factors OK), polylogarithmic time per query independent of
clip length and hit count. Run scope.py for a calibration regression.""",
    {
        "scope.py": r"""class Scope:
    def __init__(self, samples):
        self.samples = samples
        self.steps = [y-x for x,y in zip(samples, samples[1:])]

    def find(self, a, b, lo, hi, k):
        # Compare increments so the DC bias cancels out.
        clip = self.steps[a:b-1]
        count = 0
        result = None
        for i in range(lo, hi-len(clip)):
            if self.steps[i:i+len(clip)] == clip:
                count += 1
                if count == k:
                    result = i
        return count, result


if __name__ == '__main__':
    view = Scope([6,10,10,8, 0,2,2,1])
    assert view.find(0,4,0,8,2) == (2,4)
""",
    },
    r"""from itertools import accumulate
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
""",
)
