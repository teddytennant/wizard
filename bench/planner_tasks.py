"""Blind planning repairs: prompt, working files, private grader for better.py."""

TASKS = {}

TASKS["survey_van"] = (
    """Repair tour(jobs, east, west, rate) in van.py. One survey van serves
fixed appointments on a straight highway. jobs is an unsorted list of
(start, finish, mile, pay); IDs are zero-based input indices, even for
identical entries. Take any subset in chronological order. Start and end
anywhere for free. Between consecutive appointments drive the distance
in miles at east minutes/mile for increasing mileposts, west for decreasing.
Leave no earlier than finish, arrive by start (equality OK), waiting is free.
Net income is total pay minus rate per mile driven, NOT per minute.

Return (maximum net income, number of maximizing ID lists modulo 1_000_000_007,
lexicographically smallest maximizing ID list). Empty earns zero;
as in Python a proper prefix sorts first. Driving/waiting choices don't count.
All integers: 0 <= start < finish <= 10**15, abs(mile), abs(pay) <= 10**12,
east and west in 1..10**6, rate in 0..10**6. Don't modify jobs. Support 50,000
jobs in near-linear time and space (log factors OK), even on a busy corridor
with billions of feasible subsequences. Run van.py for a missed booking.""",
    {
        "van.py": r"""def tour(jobs, east, west, rate):
    # Earliest finish should leave the most room for future work.
    route = []
    total = ready = pos = 0
    for i in sorted(range(len(jobs)), key=lambda i: jobs[i][1]):
        start, end, x, pay = jobs[i]
        miles = abs(x-pos) if route else 0
        if ready + miles*(east if x > pos else west) <= start and pay >= miles*rate:
            total += pay - miles*rate
            route.append(i)
            ready, pos = end, x
    return total, 1, route


if __name__ == '__main__':
    assert tour([(0,2,1,5),(2,5,3,20)], 1,2,1) == (20,1,[1])
""",
    },
    r"""from random import Random
from van import tour
r = Random(37211)
mod = 10**9+7

def check(jobs, e, w, fee):
    order = sorted(range(len(jobs)), key=jobs.__getitem__)
    values = {}
    for mask in range(1 << len(order)):
        ids = tuple(i for i in order if mask >> i & 1)
        money = sum(jobs[i][3] for i in ids)
        for a,b in zip(ids,ids[1:]):
            d = jobs[b][2]-jobs[a][2]
            if jobs[a][1]+max(e*d,-w*d) > jobs[b][0]:
                break
            money -= fee*abs(d)
        else:
            values[ids] = money
    best = max(values.values())
    wins = [ids for ids,v in values.items() if v == best]
    copy = jobs[:]
    assert tour(copy,e,w,fee) == (best,len(wins),list(min(wins))) and copy == jobs

for n in range(12):
    for _ in range(32):
        jobs = [(s,s+r.randint(1,5),r.randrange(-3,4),r.randrange(-2,7))
                for s in r.choices(range(30),k=n)]
        check(jobs,r.randint(1,5),r.randint(1,5),r.randrange(3))
check([(0,1,-10**12,10**12),(2,3,10**12,10**12)]*3,10**6,1,10**6)

# Rich contracts: skipping even one round costs more than all bonuses and
# travel combined. Staying near the same post always works. Only price neighbors.
posts = [i*90123-10**12+900 for i in range(7)]
jobs = [(t,t+10**7-r.randint(1,9)*90123,x+r.randint(-900,900),10**12-r.randrange(10**6))
        for t in range(0,7000*10**7,10**7) for x in posts]
r.shuffle(jobs)
future, link = {}, {}
for layer in zip(*[iter(sorted(range(len(jobs)),key=jobs.__getitem__,reverse=True))]*7):
    current = {}
    for i in layer:
        _,end,x,pay = jobs[i]
        options = {j:v-4*abs(jobs[j][2]-x) for j,(v,c) in future.items()
                   if end+max(2*(jobs[j][2]-x),3*(x-jobs[j][2])) <= jobs[j][0]}
        high = max(options.values(),default=0)
        ties = [j for j,v in options.items() if v == high]
        link[i] = min(ties,default=None)
        current[i] = pay+high, sum(future[j][1] for j in ties)%mod if ties else 1
    future = current
best = max(v for v,c in future.values())
wins = [i for i,(v,c) in future.items() if v == best]
path = [min(wins)]
while link[path[-1]] is not None:
    path.append(link[path[-1]])
assert tour(jobs,2,3,4) == (best,sum(future[i][1] for i in wins)%mod,path)
# Optional zero-pay doubles at each stop; empty wins the prefix tie.
jobs = [(2*i,2*i+1,i,0) for i in range(25000)]*2
assert tour(jobs,1,1,0) == (0,pow(3,25000,mod),[])
""",
)

TASKS["battery_trails"] = (
    """Repair Trails in trails.py for a resort's changing network of undirected
e-bike trails. Trails(deltas) takes a list of signed battery changes at
stations 0..n-1, initially isolated. Keep a forest. All calls are online.

* join(a,b) adds an edge and returns True, or False without change if
  already connected. split(a,b) removes a direct edge and returns True,
  or False without change if absent. Endpoints may coincide.
* set(i,d) replaces the change at i with d.
* ride(a,b,charge,cap) simulates the unique path from a to b, including
  both endpoints (once if equal), without changing anything. At each station
  add its delta and immediately clamp to cap. If negative, stop and return
  (None, first failing station ID); on success return (final charge, None).
  Return None for disconnected endpoints.

Valid indices, all integers, abs(delta) <= 10**12, 0 <= charge <= cap <= 10**15.
Don't mutate deltas. Support n in 1..50,000 and 100,000 mixed calls in linear
space and amortized polylog time per call, including long paths and frequent
rewiring. Run trails.py for a field regression.""",
    {
        "trails.py": r"""class Trails:
    def __init__(self, deltas):
        self.power = deltas[:]
        self.edges = [set() for _ in deltas]

    def set(self, i, d):
        self.power[i] = d

    def join(self, a, b):
        if b in self.edges[a]:
            return False
        self.edges[a].add(b); self.edges[b].add(a)
        return True

    def split(self, a, b):
        if b not in self.edges[a]:
            return False
        self.edges[a].discard(b); self.edges[b].discard(a)
        return True

    def ride(self, a, b, charge, cap):
        todo = [(a,charge)]
        seen = {a}
        while todo:
            i,q = todo.pop()
            q += self.power[i]
            if i == b:
                return (min(cap,q),None) if q >= 0 else (None,i)
            for j in self.edges[i]-seen:
                todo.append((j,q))
                seen.add(j)


if __name__ == '__main__':
    t = Trails([8,-6,1])
    t.join(0,1); t.join(1,2)
    assert t.ride(0,2,0,5) == (None,1)
""",
    },
    r"""from trails import Trails
from random import Random
r = Random(98163)

def walk(a,b):
    todo = [[a]]
    for path in todo:
        if path[-1] == b:
            return path
        todo.extend(path+[i] for i in g[path[-1]] if i not in path)

for n in (1,2,7,18,47):
    g = [set() for _ in range(n)]
    p = r.choices(range(-4,6),k=n)
    original, initial = p[:], p[:]
    t = Trails(original)
    for _ in range(3500):
        a,b = r.choices(range(n),k=2)
        op = r.randrange(8)
        if op == 0:
            p[a] = r.choice([-10**12,10**12,r.randint(-5,5)])
            t.set(a,p[a])
        elif op <= 2:
            add = not walk(a,b)
            assert t.join(a,b) is add
            if add:
                g[a].add(b); g[b].add(a)
        elif op == 3:
            if g[a] and r.randrange(2):
                b = r.choice(sorted(g[a]))
            assert t.split(a,b) is (b in g[a])
            g[a].discard(b); g[b].discard(a)
        else:
            cap = r.choice([0,7,10**15,r.randrange(20)])
            q = r.randint(0,cap)
            got = t.ride(a,b,q,cap)
            expected = None
            for i in walk(a,b) or []:
                q = min(cap,q+p[i])
                expected = (q,None) if q >= 0 else (None,i)
                if q < 0:
                    break
            assert got == expected
    assert original == initial
# Chain of reversible sections. Each (+3,-3) train clamps to cap-3
# going forward, and is identity (requires 3 at entry) going backward.
m = 48
p = [0]+[3,-3]*500
t = Trails(p*m)
chain = [(i,i+1000) for i in range(0,m*1001,1001)]
gates = dict.fromkeys(range(0,m*1001,1001),0)
for i in range(m*1001-1):
    assert t.join(i,i+1)
for _ in range(8000):
    i,j = sorted(r.sample(range(1,m),2))
    a,b,c,d = chain[i-1][1],chain[i][0],chain[j-1][1],chain[j][0]
    assert t.split(a,b) and t.split(c,d) and t.join(a,c) and t.join(b,d)
    chain[i:j] = [(y,x) for x,y in reversed(chain[i:j])]
    gate = min(r.choice(chain))
    gates[gate] = r.randrange(-30,31)
    t.set(gate,gates[gate])
    cap = r.randrange(3,500)
    q = r.randint(0,cap)
    chain = [(y,x) for x,y in reversed(chain)]
    got = t.ride(chain[0][0],chain[-1][1],q,cap)
    for x,y in chain:
        if x > y and q < 3:
            assert got == (None,x)
            break
        q = min(cap,q+gates[min(x,y)])
        if q < 0:
            assert got == (None,min(x,y))
            break
        if x < y:
            q = min(q,cap-3)
    else:
        assert got == (q,None)
""",
)

TASKS["shift_flex"] = (
    """Repair audit(costs, fees, probes) in shifts.py. Choose day (0) or
night (1) for each production line 0..n-1. Pay costs[i][choice] per line.
Each (i,a,j,b,w) in fees adds w if i chooses a AND j chooses b. Pairs of
distinct lines may repeat; fees stack. The plant has a consistent wiring:
there exist bits f[i] such that (a XOR f[i]) != (b XOR f[j]) for EVERY
fee. These bits are unknown. Choices need not avoid fees.

Return (minimum total cost, lexicographically smallest minimum-cost bit
string in line order, answers). Each independent probe (i,a,j,b) asks about
ALL globally optimal strings with i set to a and j to b (possibly i==j).
Answer None if none exist (never re-optimize); otherwise the number of lines
whose choice is identical across that subset, including the pinned lines.
Return answers as a list in input order.

Inputs are lists of integer tuples; costs are pairs. All amounts in 0..10**12.
Handle 1..8000 lines, 24000 fees and 80000 probes. Need exact optimization
and batched sensitivity analysis, not enumeration or per-probe graph walks.
Run shifts.py for a pricing regression.""",
    {
        "shifts.py": r"""def audit(costs, fees, probes):
    # Book the cheaper shift on each line before charging cross-line fees.
    bits = [int(y < x) for x,y in costs]
    total = sum(row[b] for row,b in zip(costs,bits))
    total += sum(w for i,a,j,b,w in fees if bits[i]==a and bits[j]==b)
    answers = [len(bits) if bits[i]==a and bits[j]==b else None for i,a,j,b in probes]
    return total, ''.join(map(str,bits)), answers


if __name__ == '__main__':
    assert audit([(0,1)]*2, [(0,0,1,0,5)], [(1,1,1,1)]) == (1,'01',[2])
""",
    },
    r"""from shifts import audit
from itertools import product
from random import Random
r = Random(44022)
bit = lambda: r.randrange(2)
for _ in range(200):
    n = r.randint(1,9)
    costs = [(r.randrange(3),r.randrange(3)) for i in range(n)]
    f = [bit() for i in range(n)]
    fees = []
    for k in range(r.randrange(4*n) if n>1 else 0):
        i,j = r.sample(range(n),2)
        a = bit()
        fees.append((i,a,j,a^1^f[i]^f[j],r.randrange(5)))
    scores = {s:sum(row[x] for row,x in zip(costs,s)) +
              sum(w for i,a,j,b,w in fees if s[i]==a and s[j]==b)
              for s in product(range(2),repeat=n)}
    best = min(scores.values())
    wins = [s for s,v in scores.items() if v==best]
    probes = [(r.randrange(n),bit(),r.randrange(n),bit()) for _ in range(60)]
    ans = []
    for i,a,j,b in probes:
        keep = [s for s in wins if s[i]==a and s[j]==b]
        ans.append(sum(len(set(c))==1 for c in zip(*keep)) if keep else None)
    assert audit(costs,fees,probes) == (best,''.join(map(str,min(wins))),ans)

# After undoing flips each edge costs w plus w for a descent. Optima are
# monotone grids; a pin fixes a corner rectangle. Include a very deep strip.
for h,w in [(1,6000),(80,100)]:
    n = h*w
    f = [bit() if i%w+i//w >= w//2 else 0 for i in range(n)]
    costs, fees, base, canonical = [[0,0] for _ in f], [], 0, []
    for i in range(n):
        x,y = divmod(i,w)
        canonical.append(f[i] or (x and canonical[i-w]) or (y and canonical[i-1]))
        for j in ([i-w] if x else []) + ([i-1] if y else []):
            v = 10**8 if h==1 else r.randint(1,10**8)
            base += v
            costs[j][1^f[j]] += v
            costs[i][f[i]] += v
            fees.append((j,f[j],i,1^f[i],v))
    probes, ans = [], []
    for _ in range(80000):
        i,j = r.choices(range(n),k=2)
        a,b = bit(),bit()
        probes.append((i,a^f[i],j,b^f[j]))
        x,y = divmod(i,w); u,v = divmod(j,w)
        if a: x,y,u,v = h-1-x,w-1-y,h-1-u,w-1-v
        area = (x+1)*(y+1)
        if a==b:
            ans.append(area+(u+1)*(v+1)-(min(x,u)+1)*(min(y,v)+1))
        else:
            ans.append(None if u<=x and v<=y else area+(h-u)*(w-v))
    bits = ''.join(str(a^b) for a,b in zip(f,canonical))
    assert audit(list(map(tuple,costs)),fees,probes) == (base,bits,ans)
""",
)

TASKS["glossary_proof"] = (
    """Fix proof(text, rules) in glossary.py. An editor previews scoped
terminology rules. Tokenize each string into maximal runs of characters
that are alphanumeric (Python str.isalnum) or underscore. Apply str.casefold()
to each WHOLE token after splitting; no other normalization. Separators
never matter for comparison. All offsets index the original Python text.

rules is a list of (phrase, lo, hi, priority) tuples; IDs are zero-based
indices. A hit is an exact consecutive sequence of whole tokens matching
all tokens of phrase (always >=1), from first token start s to last token
exclusive end e. Require lo <= s and e <= hi. Never split tokens at scope
edges. At EVERY start with hits pick most tokens, then highest priority,
then lowest ID. Return a list in increasing start order of (s, winning e,
winning ID, total hits at s including losers and duplicates). Include
all overlapping starts. Don't modify rules.

Valid half-open scopes within text; integer priorities in [-10**9,10**9].
Up to 200k text tokens, 50k rules and 3 million characters total including
phrases. Near-linear time and space (log factors OK), independent of raw
hit count; even checking all prefixes per start is too slow. Run glossary.py
for a proofing regression.""",
    {
        "glossary.py": r"""import re


def proof(text, rules):
    words = list(re.finditer(r'\w+',text))
    keys = [m[0].lower() for m in words]
    hits = {}
    for j,(phrase,lo,hi,p) in enumerate(rules):
        pattern = re.findall(r'\w+',phrase.lower())
        for i,m in enumerate(words):
            if lo <= m.start() < hi and keys[i:i+len(pattern)] == pattern:
                end = words[i+len(pattern)-1].end()
                hits.setdefault(m.start(),[]).append((p,end,j))
    return [(s,*max(group)[1:],len(group)) for s,group in sorted(hits.items())]


if __name__ == '__main__':
    assert proof('Straße! X',[('STRASSE x',0,9,2)]) == [(0,9,0,1)]
""",
    },
    r"""from glossary import proof
from random import Random
from heapq import heappush, heappop
r = Random(42453)
for _ in range(300):
    # Construct token spans before rendering arbitrary punctuation.
    words = r.choices(['ß','SS','Σ','ς','İ','i','i_','ﬃ','FFI','五','a²','²'],k=r.randrange(40))
    text, spans, rules, expected = '', [], [], []
    for w in words:
        text += r.choice(['.','\n ','\u0301','-','🙂'])
        spans.append((len(text),len(text)+len(w)))
        text += w
    folded = list(map(str.casefold,words))
    groups = [[] for w in words]
    for j in range(50 if words else 0):
        i = r.randrange(len(words))
        chunk = words[i:i+r.randint(1,5)]
        phrase = '/'+' + '.join(chunk)+'!'
        if j%2: phrase = phrase.upper()
        a,b = spans[i][0], spans[i+len(chunk)-1][1]
        lo,hi = r.choice([(a,b),(a+1,b),(a,b-1),(0,len(text))])
        p = r.randrange(-2,3)
        rules.append((phrase,lo,hi,p))
        key = [x.casefold() for x in phrase.strip('/!').split(' + ')]
        for k,(s,_) in enumerate(spans):
            if s >= lo and folded[k:k+len(key)] == key:
                e = spans[k+len(key)-1][1]
                if e <= hi: groups[k].append((len(key),p,-j,e))
    for (s,_),g in zip(spans,groups):
        if g:
            _,_,neg,e = max(g)
            expected.append((s,e,-neg,len(g)))
    copy = rules[:]
    assert proof(text,copy)==expected and copy==rules

# Hundreds of millions of hits collapse to intervals of token indices.
n = 200000
text = 'ſ S '*100000
rules, events, heap, expected = [], [], [], []
for j in range(50000):
    size = j+1 if j<1350 else r.randint(1,12)
    a,b,p = r.randrange(n//3),n-r.randrange(n//3),r.randrange(-7,7)
    rules.append(('s '*size,2*a,2*b-1,p))
    events.append((a,-size,-p,j,b-size))
events.sort(reverse=True)
ends = sorted(item[-1] for item in events)
expired = 0
for i in range(n):
    while events and events[-1][0]<=i: heappush(heap,events.pop()[1:])
    while expired<len(ends) and ends[expired]<i: expired += 1
    while heap and heap[0][-1]<i: heappop(heap)
    if heap:
        length,_,j,_ = heap[0]
        expected.append((2*i,2*(i-length)-1,j,len(rules)-len(events)-expired))
assert proof(text,rules) == expected
assert proof(text,[('s '*80000+'z',0,len(text),0)]) == []
""",
)
