"""Blind ordering repairs: prompt, visible workspace and private checks."""

TASKS = {}

TASKS["mirror_reels"] = (
    """Repair pack(reels) and unpack(packet) in reels.py for a looping display.
reels is a list of nonempty bytes objects. Make one row per (reel index,
start offset), both zero-based. Its key is the INFINITE cyclic reading from
that start, wrapping within that reel. At the first unequal byte sort smaller
first, except sort larger first if an odd number of bytes in the common prefix
have their high bit set. Identical infinite keys tie by increasing (index,
offset), regardless of reel length. No end markers.

Return a tuple (lengths, anchors, runs). lengths and anchors are tuples in
input order: byte lengths and zero-based sorted row numbers for start 0.
Read off the byte immediately BEFORE each sorted row's start (wrap too).
runs is this column as a tuple of maximal (byte value, count) pairs.

unpack returns the original list. Packets supplied have the stated tuple
shapes, positive lengths and counts with equal totals, one in-range anchor
per reel and byte values 0..255 (integers throughout). Raise ValueError if
no list packs to exactly that packet. Support 0..80,000 total bytes, including
repeated and unequal periods. Near-linear time and space (log factors OK),
exact comparisons, no input mutation. Run reels.py for a regression.""",
    {
        "reels.py": r"""from itertools import groupby


def pack(reels):
    rows = sorted((s[j:]+s[:j], i, j) for i,s in enumerate(reels) for j in range(len(s)))
    starts = {i:k for k,(_,i,j) in enumerate(rows) if not j}
    column = (s[-1] for s,i,j in rows)
    return (tuple(map(len,reels)), tuple(starts[i] for i in range(len(reels))),
            tuple((v,len(list(g))) for v,g in groupby(column)))


def unpack(packet):
    sizes, anchors, runs = packet
    col = [v for v,n in runs for _ in range(n)]
    rows = [b''] * len(col)
    for _ in range(max(sizes, default=0)):
        rows = sorted(bytes([v])+s for v,s in zip(col,rows))
    return [rows[a][:n] for a,n in zip(anchors,sizes)]


if __name__ == '__main__':
    data = [b'\x80a', b'\x80b']
    frame = ((2,2), (3,2), ((128,2),(98,1),(97,1)))
    assert pack(data) == frame and unpack(frame) == data
"""
    },
    r"""from reels import pack, unpack
from itertools import groupby, cycle, islice
from random import Random
r = Random(1471)

def layout(data, rows):
    at = {i:k for k,(i,j) in enumerate(rows) if not j}
    col = (data[i][j-1] for i,j in rows)
    return (tuple(map(len,data)), tuple(at[i] for i in range(len(data))),
            tuple((v,len(list(g))) for v,g in groupby(col)))

def oracle(data):
    def key(row):
        i,j = row
        mask = 0
        for v in islice(cycle(data[i]), j, j+2*sum(map(len,data))):
            yield v ^ mask
            if v >= 128: mask ^= 255
    rows = [(i,j) for i,s in enumerate(data) for j in range(len(s))]
    return layout(data, sorted(rows, key=lambda row: bytes(key(row))))

def check(data, expected):
    orig = data.copy()
    assert pack(data) == expected and data == orig
    decoded = unpack(expected)
    assert decoded == orig and all(type(s) is bytes for s in decoded)

check([], ((),(),()))
for _ in range(350):
    pool = [bytes(r.choices([0,1,128,255,r.randrange(256)], k=r.randint(1,6))) for _ in range(4)]
    data = [r.choice(pool)*r.randint(1,3) for _ in range(r.randint(1,6))]
    sizes, anchors, runs = packet = oracle(data)
    check(data, packet)
    for _ in range(3):
        bad = sizes, tuple(r.randrange(sum(sizes)) for n in sizes), runs
        if bad != packet:
            try: got = unpack(bad)
            except ValueError: continue
            assert oracle(got) == bad
# Every input for these lengths and this column alphabet is enumerable.
from itertools import product
for cut in range(1,7):
    valid = {}
    for bits in product([0,255],repeat=7):
        pair = [bytes(bits[:cut]),bytes(bits[cut:])]
        valid[oracle(pair)] = pair
    for _ in range(200):
        _, anchors, runs = r.choice(list(valid))
        if r.randrange(2): anchors = tuple(r.choices(range(7),k=2))
        packet = ((cut,7-cut),anchors,tuple(reversed(runs)))
        if packet in valid:
            assert unpack(packet) == valid[packet]
        else:
            try: unpack(packet)
            except ValueError: continue
            assert False
for bad in [((2,), (0,), ((1,1),(1,1))), ((2,), (1,), ((7,2),))]:
    try: unpack(bad)
    except ValueError: continue
    assert False

n = 80000
data = [b'\x80'*(n-1)+b'\xff']
# A marker after odd k high bytes beats every later marker, after even k loses.
order = list(range(1,n,2)) + list(range(n-2,-1,-2))
check(data, layout(data, [(0,n-1-k) for k in order]))
data = [b'ab'*30000] + [b'ba',b'abab']*3000
rows = [(i,j) for i,s in enumerate(data) for j in range(len(s))]
check(data, layout(data, sorted(rows,key=lambda p:data[p[0]][p[1]])))
""",
)

TASKS["caption_rail"] = (
    """Repair retime(cues) in captions.py. Keep subtitles in input order with
fixed durations. Each tuple (target, early, late, lo, hi, duration, gap) gives
an ideal start, two penalty rates, an inclusive window of allowed START ticks,
a duration and the maximum blank time until the next subtitle. Choose integer
starts x. Each next start must be between x+duration and x+duration+gap
inclusive (ignore final duration and gap). Pay early per tick before target,
late per tick after it, even when target lies outside the window.

Return None if impossible. Otherwise return (minimum total penalty,
lexicographically smallest optimal start list, lexicographically largest
optimal start list). Empty gives (0,[],[]). No input mutation. All integers,
abs(target), abs(lo), abs(hi) <= 10**18, lo <= hi; rates, duration and gap
0..10**12. Handle lists of up to 60,000 cues in near-linear time and space
(log factors OK), independent of tick spans and rate magnitudes. Run captions.py.""",
    {
        "captions.py": """def retime(cues):
    times = []
    cost = 0
    for t,e,l,a,b,d,g in cues:
        if times:
            a, b = max(a, end), min(b, limit)
        if a > b:
            return None
        x = min(b, max(t,a))
        times.append(x)
        cost += max(e*(t-x), l*(x-t))
        end, limit = x+d, x+d+g
    return cost, times, times.copy()


if __name__ == '__main__':
    assert retime([(7,1,1,0,9,2,1), (5,1,1,0,9,1,0)]) == (4,[3,5],[7,9])
"""
    },
    """from captions import retime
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
""",
)

TASKS["bindery_order"] = (
    """Repair spool(jobs) in bindery.py. A single press must print every job,
without preemption or idle time, starting at time 0. Job IDs are zero-based
indices into jobs, a list of (parent, duration, rate). A job with parent -1
is ready immediately; otherwise it becomes ready on completion of the named
parent job. Dependencies form an arbitrary forest, not necessarily listed in
parent-first order. Multiple children can print in any order after the parent,
including interleaving their descendants with work from other branches.

Return (minimum charge, list of job IDs in print order). Charge is the sum
of rate * completion time over all jobs. Among all optimal lists take the
lexicographically smallest by ID. Empty costs zero. Integer durations 1..10**12
and rates 0..10**12. Use exact arithmetic. Don't modify jobs. Handle up to
60,000 jobs in near-linear time and space (log factors OK), even with deep
branching chains or large ties. Run bindery.py for a stalled rush job.""",
    {
        "bindery.py": """def spool(jobs):
    done = {}
    elapsed = total = 0
    while len(done) < len(jobs):
        ready = [i for i,(p,d,r) in enumerate(jobs) if i not in done and (p < 0 or p in done)]
        i = max(ready, key=lambda j: jobs[j][2]/jobs[j][1])
        p,d,r = jobs[i]
        done[i] = True
        elapsed += d
        total += elapsed*r
    return total, list(done)


if __name__ == '__main__':
    assert spool([(-1,1,2), (-1,1,0), (1,1,8)]) == (22,[1,2,0])
"""
    },
    """from bindery import spool
from random import Random
from functools import cache
from fractions import Fraction
import heapq
r = Random(98121)
M = 10**12

def check(jobs, order):
    copy = jobs.copy()
    cost = time = 0
    for i in order:
        _,d,w = jobs[i]
        time += d
        cost += w*time
    assert spool(jobs) == (cost, order) and jobs == copy

def exhaustive(jobs):
    @cache
    def best(left):
        if not left: return 0, []
        load = sum(jobs[i][2] for i in left)
        def first(i):
            cost, tail = best(left-{i})
            return cost+load*jobs[i][1], [i]+tail
        return min(first(i) for i in left if jobs[i][0] not in left)
    check(jobs, best(frozenset(range(len(jobs))))[1])

for n in range(13):
    for _ in range(45):
        jobs = [None]*n
        ids = r.sample(range(n),n)
        for j,i in enumerate(ids):
            jobs[i] = (r.choice([-1,-1]+ids[:j]), r.choice([1,2,M,M-1]), r.choice([0,1,2,3,M,M-1]))
        exhaustive(jobs)

m = 30000
ids = r.sample(range(2*m),2*m)
jobs = [None]*(2*m)
# Every remaining spine suffix through the rush job outweighs any side job per tick.
for i,(a,b) in enumerate(zip(ids,ids[m:])):
    jobs[a] = (ids[i-1] if i else -1, r.randint(1,20), M if i==m-1 else 0)
    jobs[b] = (a, r.randint(1,20), r.randrange(10001))
check(jobs, ids[:m]+sorted(ids[m:], key=lambda i:(Fraction(-jobs[i][2],jobs[i][1]),i)))

# Independent two-job lots: splitting any lot delays a strictly denser second job.
lots = []
for a,b in zip(ids,ids[m:]):
    d = M-r.randrange(2000)
    jobs[a], jobs[b] = (-1,d-1,0), (a,1,d-1)
    lots.append((-(d-1),a,b))  # density 1 - 1/d
check(jobs, [i for _,a,b in sorted(lots) for i in (a,b)])

# Equal rates per tick: only the evolving ready set matters.
kids = [[] for _ in jobs]
ready = []
for j,i in enumerate(ids):
    p = ids[r.randrange(j)] if j and r.randrange(3) else -1
    jobs[i] = (p,i+1,i+1)
    if p < 0: heapq.heappush(ready,i)
    else: kids[p].append(i)
order = []
while ready:
    order.append(heapq.heappop(ready))
    for i in kids[order[-1]]: heapq.heappush(ready,i)
check(jobs, order)
""",
)

TASKS["rate_strip"] = (
    """Repair strip(lo, hi, offers) in quotes.py. Compile an integer-time
price comparison chart over [lo,hi). Offer IDs are indices into the input
list. Each (vendor, start, stop, base, slope) quotes base + slope*(t-start)
at every integer start <= t < stop. Quotes outside the chart don't matter.
At each tick rank all active offers by increasing (price, ID). Keep the
winner and the first subsequent offer from a DIFFERENT vendor. Use None
for either missing ID. Compare vendor strings exactly.

Return a list of (start, stop, winner ID, alternate ID) tuples in increasing
time order, covering the whole chart including gaps. Use maximal nonempty
half-open runs where the ordered ID pair stays constant, even if prices or
losing offers change. All numbers integers: -10**18 <= lo <= hi <= 10**18,
same bounds and order for start, stop; abs(base) <= 10**36, abs(slope) <=
10**18. Don't modify offers. Handle up to 40,000 offers, even all overlapping,
in near-linear time and space in input plus output (log factors OK), not
per tick or per pair of offers. Run quotes.py for an example.""",
    {
        "quotes.py": """def strip(lo, hi, offers):
    edges = {lo,hi}
    for v,a,b,c,d in offers:
        edges.update(t for t in (a,b) if lo<t<hi)
    out = []
    cuts = sorted(edges)
    for x,y in zip(cuts,cuts[1:]):
        bids = sorted((c+d*(x-a), i) for i,(_,a,b,c,d) in enumerate(offers) if a<=x<b)
        picks = [i for _,i in bids[:2]] + [None,None]
        out.append((x,y,*picks[:2]))
    return out


if __name__ == '__main__':
    offers = [('x',0,5,0,1), ('x',0,4,1,1), ('y',0,5,4,-1)]
    assert strip(0,5,offers) == [(0,3,0,2),(3,5,2,0)]
"""
    },
    """from quotes import strip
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
""",
)
