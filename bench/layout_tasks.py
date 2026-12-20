"""Layout repairs: prompt, working files, private grader for better.py."""

TASKS = {}

TASKS["margin_wrap"] = (
    """Repair wrap(words) in margins.py. An editor gives each word its own
line settings in case it starts a line. Split the list into nonempty lines,
in order, without splitting or dropping words. Each entry is a tuple
(width, low, target, high, fee). A line uses the low, target and high of its
FIRST word. Its length is the sum of the widths plus one space between
adjacent words. Require low <= length <= high. Charge (length-target)**2
plus the fee of the LAST word. Negative fees reward good breaks. All rules
apply to the final line too.

Return None if impossible, else (minimum total charge, ends). Among cheapest
layouts use the fewest lines, then the lexicographically smallest list of
exclusive line ends (as in Python slicing, include len(words) for nonempty
input). Empty gives (0, []). Don't change words. All integers: widths in
1..10**9, 0 <= low <= target <= high <= 10**12, abs(fee) <= 10**18.
Support up to 50,000 words in near-linear time and space (log factors OK),
even when most lines fit. Run margins.py for a missed break.""",
    {
        "margins.py": r"""def wrap(words):
    ends = []
    i = cost = 0
    while i < len(words):
        _, low, target, high, _ = words[i]
        used = -1
        j = i
        while j < len(words) and used + 1 + words[j][0] <= high:
            used += 1 + words[j][0]
            j += 1
        if used < low:
            return None
        cost += (used-target)**2 + words[j-1][4]
        ends.append(j)
        i = j
    return cost, ends


if __name__ == '__main__':
    words = [(2,1,2,5,0), (2,1,5,5,0), (2,3,4,4,0)]
    assert wrap(words) == (0, [1,3])
""",
    },
    r"""from margins import wrap
from random import Random
r = Random(792261)

def check(words, expected):
    copy = words[:]
    assert wrap(copy) == expected and copy == words

def brute(words):
    n = len(words)
    good = []
    for bits in range(1 << max(n-1,0)):
        cuts = [i for i in range(1,n) if bits >> (i-1) & 1] + ([n] if n else [])
        cost = start = 0
        for end in cuts:
            line = words[start:end]
            length = sum(w[0] for w in line) + len(line)-1
            _,low,goal,high,_ = line[0]
            if not low <= length <= high:
                break
            cost += (length-goal)**2 + line[-1][-1]
            start = end
        else:
            good.append((cost,len(cuts),cuts))
    if good:
        cost,_,ends = min(good)
        return cost,ends

for n in range(12):
    for _ in range(34):
        words = []
        for i in range(n):
            lo = r.choice([0,1,r.randrange(12)])
            hi = r.randint(lo,20)
            words.append((r.randint(1,5),lo,r.randint(lo,hi),hi,r.randint(-9,6)))
        check(words,brute(words))
for n in range(1,13):
    for fee in (0,-1,-4):
        words = [(1,0,2,9,fee)]*n
        check(words,brute(words))
for delta in (-1,0,1):
    # Equal line counts; a one-unit fee can decide between huge totals.
    words = [(1,0,2,3,delta),(1,0,2,3,0),(1,0,2,3,0),(10,0,10**12,10**12,0)]
    check(words,brute(words))

# Price all incoming lines at each end, keeping whole paths for ties.
for scale in (1,10**8):
    words = []
    best = [(0,0,[])]
    for end in range(1,901):
        w = r.randint(1,8)*scale
        hi = r.randint(10,2000)*scale
        fee = r.randint(-30,30)*scale**2 + r.choice([-1,0,1])
        words.append((w,r.randrange(w+1),r.randint(w,hi),hi,fee))
        options = []
        used = -1
        for i in reversed(range(end)):
            width,lo,goal,cap,_ = words[i]
            used += width+1
            if lo <= used <= cap:
                cost,k,path = best[i]
                options.append((cost+(used-goal)**2+fee,k+1,path+[end]))
        best.append(min(options))
    check(words,(best[-1][0],best[-1][2]))

# Cancel the cheapest remaining charge at every break with its fee. Only
# the two ends around each target can then win, despite the wide margins.
n = 50000
x = [0]
for i in range(n):
    x.append(x[-1] + 2*r.randint(2,9000000))
loss = [0]*(n+1)
lines = [0]*(n+1)
step = [0]*n
words = []
for i in reversed(range(n)):
    j = min(n,i+r.randint(1,4)) if i < 38000 else r.randint(i+1,n)
    k = min(n,j+1)
    point = (x[j]+x[k])//2 + (r.choice([0,0,0,-1,1]) if j != k else 0)
    low = max(0,x[r.randint(i,j)]-x[i]-1)
    high = x[r.randint(k,n)]-x[i]-1
    goal = point-x[i]-1
    words.append((x[i+1]-x[i]-1,low,goal,high,-loss[i+1]))
    loss[i],tail,step[i] = min(((x[t]-point)**2,lines[t],t) for t in (j,k))
    lines[i] = tail+1
ends = []
i = 0
while i < n:
    i = step[i]
    ends.append(i)
check(words[::-1], (loss[0],ends))
""",
)

TASKS["keep_together"] = (
    """Repair paginate(rows, notes, limit, requests) in folios.py. A report
is a list of (height, note_id, fee) rows. Divide all rows in order into
nonempty pages. Page height is the sum of its row heights PLUS notes[id]
once for each distinct note_id on the page. Repeat a note on every page
that cites it. Height may not exceed limit. Pay only the fee of the last
row on each page, including the final page.

Each independent request (a,b) requires rows[a:b] to lie on one page. Other
rows may share it. Find the cheapest pagination of the WHOLE report under
that request alone. Return a list in request order. Each answer is None if
impossible, else (minimum total fee, number of cheapest cut lists modulo
1_000_000_007, i, j). Of all pages rows[i:j] holding the requested slice in
cheapest layouts, report the smallest i, then the largest j for that i.
Count all cheapest layouts before choosing i and j.

Inputs are lists and an integer limit. All numbers are integers. Row heights
1..10**12, note heights and fees 0..10**12, limit 1..10**15. Valid zero-based
note indices; 0 <= a < b <= len(rows). Don't modify inputs. Support 1..50,000
rows, 1..50,000 notes and up to 80,000 requests in near-linear total time and
space (log factors OK), even when most slices fit. Run folios.py for a tie.""",
    {
        "folios.py": r"""def paginate(rows, notes, limit, requests):
    # Fill each page, but move a group to a fresh page if we split it.
    answers = []
    for a,b in requests:
        i = cost = 0
        while i < len(rows):
            seen = set()
            height = 0
            j = i
            while j < len(rows):
                h,n,_ = rows[j]
                height += h + (0 if n in seen else notes[n])
                if height > limit:
                    break
                seen.add(n)
                j += 1
            if a < j < b:
                j = a
            if i == j:
                answers.append(None)
                break
            if i <= a < j:
                page = i,j
            cost += rows[j-1][2]
            i = j
        else:
            answers.append((cost,1,*page))
    return answers


if __name__ == '__main__':
    assert paginate([(1,0,1)]*3, [2], 4, [(1,2)]) == [(2,2,0,2)]
""",
    },
    r"""from folios import paginate
from random import Random
r = Random(901215)
mod = 10**9+7

def check(rows, notes, limit, requests, expected):
    data = rows[:],notes[:],requests[:]
    assert paginate(data[0],data[1],limit,data[2]) == expected
    assert data == (rows,notes,requests)

def brute(rows, notes, limit):
    n = len(rows)
    queries = [(a,b) for a in range(n) for b in range(a+1,n+1)]
    queries += r.choices(queries,k=4)
    r.shuffle(queries)
    layouts = []
    for mask in range(1 << (n-1)):
        cuts = [0]+[i for i in range(1,n) if mask >> (i-1) & 1]+[n]
        pages = list(zip(cuts,cuts[1:]))
        for i,j in pages:
            part = rows[i:j]
            used = sum(h for h,k,f in part)+sum(notes[k] for k in {row[1] for row in part})
            if used > limit:
                break
        else:
            layouts.append((sum(rows[j-1][2] for i,j in pages),pages))
    answers = []
    for a,b in queries:
        options = [(fee,i,-j) for fee,pages in layouts for i,j in pages if i <= a and b <= j]
        if options:
            cost,i,end = min(options)
            answers.append((cost,sum(x == cost for x,_,_ in options),i,-end))
        else:
            answers.append(None)
    check(rows,notes,limit,queries,answers)

check([(1,0,0)], [0], 1, [], [])
for n in range(1,11):
    for _ in range(18):
        notes = [r.randrange(6) for i in range(4)]
        rows = [(r.randint(1,4),r.randrange(4),r.randrange(3)) for i in range(n)]
        brute(rows,notes,r.randint(4,24))
brute([(1,0,0)]*10,[10**12],10**12+10)
brute([(1,0,2),(10**12,1,1),(1,0,1)], [1,1], 10**12)

# Irregular short pages: list every legal page and count paths to either side.
n = 6000
notes = [r.randrange(9) for i in range(11)]
rows = [(r.randint(1,5),r.randrange(11),r.choice([0,0,0,1,2])*10**11) for i in range(n)]
ends = [[] for _ in rows]
for i in range(n):
    for j in range(i+1,n+1):
        span = rows[i:j]
        if sum(h for h,k,f in span)+sum(notes[k] for k in {v[1] for v in span}) > 72:
            break
        ends[i].append(j)

def offer(table, i, cost, ways):
    old,count = table[i]
    if cost < old:
        table[i] = cost,ways
    elif cost == old:
        table[i] = cost,(count+ways)%mod

left = [(0,1)]+[(10**30,0)]*n
right = left[::-1]
for i in range(n):
    for j in ends[i]:
        offer(left,j,left[i][0]+rows[j-1][2],left[i][1])
for i in reversed(range(n)):
    for j in ends[i]:
        offer(right,i,right[j][0]+rows[j-1][2],right[j][1])
queries = []
answers = []
for a in range(n):
    b = min(n,a+r.randint(1,16))
    queries.append((a,b))
    choices = []
    i = a
    while i >= 0 and ends[i][-1] >= b:
        for j in ends[i]:
            if j >= b:
                choices.append((left[i][0]+rows[j-1][2]+right[j][0],i,-j,left[i][1]*right[j][1]))
        i -= 1
    if choices:
        fee,start,stop,_ = min(choices)
        answers.append((fee,sum(c for f,i,j,c in choices if f == fee)%mod,start,-stop))
    else:
        answers.append(None)
check(rows,notes,72,queries,answers)

# Every stretch of m rows cites all notes and exactly fills a page. Two
# pages need one cut in [n-m,m] outside (a,b). If none works, both outer
# pages are short; the middle page bounds form a triangle of possible pairs.
n,m = 50000,33000
notes = [r.randint(1,10**8) for _ in range(317)]
rows = [(1,i%317,1) for i in range(n)]
queries = []
answers = []
for _ in range(80000):
    a,b = sorted(r.sample(range(n+1),2))
    queries.append((a,b))
    before = max(0,min(a,m)-(n-m)+1)
    after = max(0,m-max(b,n-m)+1)
    if before+after:
        answers.append((2,before+after,0,m) if after else (2,before,n-m,n))
    elif b-a > m:
        answers.append(None)
    else:
        t = m-(b-a)+1
        answers.append((3,t*(t+1)//2,b-m,b))
check(rows,notes,m+sum(notes),queries,answers)
""",
)

TASKS["banner_tiles"] = (
    """Repair Banner in banner.py. A two-row display has columns numbered
from zero. Banner(columns) takes a list of (blocked, top, bottom, upright)
tuples. In blocked, bit 1 marks the top cell and bit 2 the bottom (mask
0..3). Place any number of two-cell ads. Each must cover two adjacent free
cells in one row or one column. No overlap, no wrapping. Cells may stay
empty. A horizontal ad earns top or bottom from its LEFT column; a vertical
ad earns upright from its column. Earnings add.

Encode a layout as a list of column codes. At each column add 1 if a top
horizontal ad STARTS there, 2 if a bottom one starts there and 4 for a
vertical ad. Nothing starts there gives 0. Compare code lists in normal
Python order, left to right.

* edit(i, column) replaces one tuple. Recompute choices freely after edits.
* read(i) returns (maximum total earnings, number of maximizing layouts
  modulo 1_000_000_007, code at i in the lexicographically smallest such
  list, code at i in the largest). Optimize the whole display. Count zero
  value ads as distinct placements, not the order of placing ads.

Don't modify the input. Valid indices, integer earnings in [-10**12,10**12].
Support 1..16,000 columns and 32,000 mixed calls online. Use linear space,
near-linear setup and O(log n) time per call. Run banner.py for a bad bid.""",
    {
        "banner.py": r"""class Banner:
    def __init__(self, columns):
        self.columns = columns[:]

    def edit(self, i, column):
        self.columns[i] = column

    def read(self, i):
        # Sell the most valuable slot first.
        offers = []
        used = []
        for j, (mask,a,b,c) in enumerate(self.columns):
            used.append(mask)
            offers.append((c,j,4))
            if j+1 < len(self.columns):
                offers.extend([(a,j,1),(b,j,2)])
        score = code = 0
        for bid,j,k in sorted(offers, reverse=True):
            if bid <= 0:
                break
            if k == 4:
                if used[j]:
                    continue
                used[j] = 3
            else:
                if (used[j] | used[j+1]) & k:
                    continue
                used[j] |= k
                used[j+1] |= k
            score += bid
            if i == j:
                code += k
        return score,1,code,code


if __name__ == '__main__':
    b = Banner([(0,4,4,5), (0,0,0,1)])
    assert b.read(0) == (8,1,3,3)
""",
    },
    r"""from banner import Banner
from random import Random
r = Random(130902)
mod = 10**9+7

def brute(cols):
    # Generate sets of disjoint ads by deciding the first unused cell.
    n = len(cols)
    free = {2*i+k for i,(mask,*_) in enumerate(cols) for k in (0,1) if not mask >> k & 1}
    codes = [0]*n
    scores = {}
    def visit(cells, total):
        if not cells:
            scores[tuple(codes)] = total
            return
        x = min(cells)
        rest = cells-{x}
        visit(rest,total)
        j,k = divmod(x,2)
        for y in (x^1,x+2):
            if y in rest:
                code = 4 if y == x^1 else 1 << k
                codes[j] += code
                visit(rest-{y},total+cols[j][3 if code == 4 else 1+k])
                codes[j] -= code
    visit(free,0)
    best = max(scores.values())
    wins = [p for p,v in scores.items() if v == best]
    return best,len(wins),min(wins),max(wins)

def column():
    return (r.choice([0,0,0,0,1,2,3]),r.randint(-1,3),r.randint(-1,3),r.randint(-1,3))

def compare(sign, expected):
    value,count,first,last = expected
    for i in range(len(first)):
        assert sign.read(i) == (value,count,first[i],last[i])

for n in range(1,8):
    cols = [(0,0,0,0)]*n
    original = cols[:]
    sign = Banner(original)
    for _ in range(80):
        compare(sign,brute(cols))
        i = r.randrange(n)
        cols[i] = column()
        sign.edit(i,cols[i])
    assert original == [(0,0,0,0)]*n

# Rebuild from the right after edits, keeping full strings even across long ties.
def solve(cols):
    tails = {0:(0,1,'','')}
    for blocked,a,b,c in reversed(cols):
        prev = {}
        for taken in range(4):
            if taken & blocked:
                continue
            opts = []
            for code,gain in enumerate((0,a,b,a+b,c)):
                if (3 if code == 4 else code) & (taken | blocked) or code%4 not in tails:
                    continue
                score,count,lo,hi = tails[code%4]
                opts.append((score+gain,count,str(code)+lo,str(code)+hi))
            best = max(v[0] for v in opts)
            wins = [v for v in opts if v[0] == best]
            prev[taken] = (best,sum(v[1] for v in wins)%mod,
                           min(v[2] for v in wins),max(v[3] for v in wins))
        tails = prev
    score,count,lo,hi = tails[0]
    return score,count,list(map(int,lo)),list(map(int,hi))

cols = [(0,0,0,0)]*211
sign = Banner(cols[:])
for _ in range(65):
    compare(sign,solve(cols))
    for j in range(7):
        i = r.randrange(len(cols))
        m,a,b,c = column()
        cols[i] = (m,a*10**11,b*10**11,c*10**11)
        sign.edit(i,cols[i])

# Move a blocked column. Even runs use pairs of horizontal ads. Odd runs
# must align the two leftover cells to sell one upright, at any even offset.
n = 16000
open_col = (0,3,3,1)
sign = Banner([open_col]*n)
def run(size, offset):
    k,odd = divmod(size,2)
    low = 4 if odd and offset == size-1 else 3*(1-offset%2)
    high = (4 if offset == 0 else 3*(offset%2)) if odd else low
    return 6*k+odd,k+1 if odd else 1,low,high

for _ in range(8000):
    wall = r.randrange(n)
    sign.edit(wall,(3,10**12,10**12,10**12))
    for i in (r.randrange(n),r.choice([wall,0,n-1])):
        a,b,c,d = run(wall,i)
        e,f,g,h = run(n-1-wall,i-wall-1)
        pair = (c,d) if i < wall else (g,h) if i > wall else (0,0)
        assert sign.read(i) == (a+e,b*f%mod,*pair)
    sign.edit(wall,open_col)
""",
)

TASKS["panel_widths"] = (
    """Repair fit(nodes, total) in panels.py. A dashboard is a tree of panels.
Node IDs are indices into the list nodes. Each entry is a tuple
(parent, low, high, ideal, shrink, grow). The one root has parent -1. The
other parents are valid IDs, not necessarily smaller than their children.
Each leaf gets an integer width. A group (any node with children) lays its
children side by side without gaps, so its width is the sum of theirs.

The root must be exactly total wide. EVERY node, even the root and groups
with just one child, needs low <= width <= high and costs
    shrink * max(0, ideal-width) + grow * max(0, width-ideal).
Return None if impossible, otherwise (minimum sum of costs, widths). widths
is the list of LEAF widths in increasing leaf ID order. Among all cheapest
layouts choose the lexicographically smallest such list, regardless of the
order in which leaves occur in the tree. Don't change nodes.

All numbers are integers. Width bounds, ideal and total are in 0..10**15,
low <= high but ideal can lie outside. Rates are in 0..10**9. Handle
1..50,000 nodes in near-linear time and space (log factors OK), even with
deep nesting. Don't loop over width units. Run panels.py for a regression.""",
    {
        "panels.py": r"""def fit(nodes, total):
    children = [[] for _ in nodes]
    for i,(p,*_) in enumerate(nodes):
        if p == -1:
            root = i
        else:
            children[p].append(i)
    widths = {}

    def layout(i, space):
        _,lo,hi,t,s,g = nodes[i]
        if not lo <= space <= hi:
            return None
        cost = max((t-space)*s,(space-t)*g)
        if not children[i]:
            widths[i] = space
            return cost
        left = sum(nodes[j][1] for j in children[i])
        for j in children[i]:
            left -= nodes[j][1]
            w = min(nodes[j][2],space-left)
            part = layout(j,w)
            if part is None:
                return None
            cost += part
            space -= w
        return cost if not space else None

    cost = layout(root,total)
    if cost is not None:
        return cost, [widths[i] for i in sorted(widths)]


if __name__ == '__main__':
    assert fit([(-1,0,5,5,0,0),(0,0,5,1,1,1),(0,0,5,4,1,1)],5) == (0,[1,4])
""",
    },
    r"""from itertools import product
from random import Random
from panels import fit
r = Random(49177)

def check(nodes,total,expected):
    copy = nodes[:]
    assert fit(copy,total) == expected and copy == nodes

def shuffle(nodes):
    ids = list(range(len(nodes)))
    r.shuffle(ids)
    data = [None]*len(ids)
    for i,(parent,*spec) in enumerate(nodes):
        data[ids[i]] = (-1 if parent < 0 else ids[parent],*spec)
    return data,ids

def brute(nodes,total):
    parents = {v[0] for v in nodes}
    leaves = [i for i in range(len(nodes)) if i not in parents]
    best = None
    for values in product(*(range(nodes[i][1],nodes[i][2]+1) for i in leaves)):
        if sum(values) != total:
            continue
        size = [0]*len(nodes)
        for i,w in zip(leaves,values):
            while i >= 0:
                size[i] += w
                i = nodes[i][0]
        cost = 0
        for w,(_,lo,hi,t,a,b) in zip(size,nodes):
            if not lo <= w <= hi:
                break
            cost += (t-w)*a if w<t else (w-t)*b
        else:
            candidate = cost,list(values)
            if best is None or candidate < best:
                best = candidate
    check(nodes,total,best)

for n in range(1,12):
    for _ in range(45):
        parents = [-1]+[r.randrange(i) for i in range(1,n)]
        nodes = []
        for i,p in enumerate(parents):
            hi = r.randint(2,10) if i in parents else r.randint(0,3)
            lo = r.choice([0,0,r.randint(0,hi)])
            nodes.append((p,lo,hi,r.randrange(7),r.randrange(4),r.randrange(4)))
        brute(shuffle(nodes)[0],r.randrange(9))
brute([(3,0,4,0,0,0),(2,0,4,0,0,0),(3,1,4,2,1,1),(-1,0,6,7,2,0),(2,0,4,0,0,0)],5)
check([(-1,0,10**15,0,1,10**9)],10**15,(10**24,[10**15]))

# For small budgets, keep the cheapest whole vector at every width.
for _ in range(14):
    n = 127
    nodes,ids = shuffle([((i-1)//2,0,r.randint(9,55) if i<63 else r.randint(1,8),
                          r.randrange(18),r.randrange(6),r.randrange(6)) for i in range(n)])
    tables = {}
    for i in reversed(range(n)):
        k = ids[i]
        _,lo,hi,t,a,b = nodes[k]
        values = {}
        if i >= 63:
            for w in range(hi+1):
                values[w] = (0,[(k,w)])
        else:
            for x,(p,u) in tables[2*i+1].items():
                for y,(q,v) in tables[2*i+2].items():
                    if x+y <= hi:
                        candidate = p+q,sorted(u+v)
                        if x+y not in values or candidate < values[x+y]:
                            values[x+y] = candidate
        tables[i] = {w:(c+max((t-w)*a,(w-t)*b),path) for w,(c,path) in values.items()}
    for total,(cost,path) in tables[0].items():
        check(nodes,total,(cost,[w for k,w in path]))

# Each pair extends the previous group in two steps. Write S for the new
# group width and P for the previous one. Apart from constants the two
# leaves and first step cost a*P-c*(S-P). Each full group's miss costs
# more per unit than its combined linear terms, so all S hit their targets.
u = 10**10
nodes = []
size = 0
pairs = []
for i in range(12500):
    a,c = r.randrange(10**8),r.randrange(10**8)
    width = r.randint(1,2*u-1)
    size += width
    j = len(nodes)
    nodes.extend([(j+2,0,u,u,a+c,0), (j+3,0,u,u,c,0),
                  (j+3,0,10**15,0,0,a), (j+6 if i<12499 else -1,0,10**15,size,10**9,10**9)])
    pairs.append((j,width))
data,ids = shuffle(nodes)
leaves = []
size = cost = 0
for j,width in pairs:
    x = max(0,width-u) if ids[j] < ids[j+1] else min(width,u)
    y = width-x
    leaves.extend([(ids[j],x),(ids[j+1],y)])
    cost += nodes[j][4]*(u-x)+nodes[j+1][4]*(u-y)+nodes[j+2][5]*(size+x)
    size += width
check(data,size,(cost,[v for k,v in sorted(leaves)]))
check(data,10**15,None)
""",
)
