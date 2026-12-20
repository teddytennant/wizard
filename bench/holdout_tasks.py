"""Independent repair holdout, in better.py's (prompt, files, grader) format."""

TASKS = {}

TASKS["rom_patch"] = (
    """Fix plan(base, target) in delta.py for the firmware updater. Both inputs
are bytes. Return a list of instructions emitting target in order from scratch:
('add', data) emits literal bytes for 2+len(data) wire bytes; ('copy', p, n)
emits n bytes starting at zero-based offset p entirely inside the immutable
base for 5 wire bytes. Each instruction must emit 1..65535 bytes. Base ranges
can be reused freely.

Minimize total wire bytes, then instruction count. Break remaining ties at the
first differing instruction: prefer copy to add, then longer output, then
smaller offset. Need the exact canonical plan even for repetitive images up
to 120,000 bytes each. Avoid quadratic time and space (including scanning the
base for each position or enumerating every possible length). Run delta.py
for a repro.""",
    {
        "delta.py": r"""LIMIT = 65535


def plan(base, target):
    out = []
    start = i = 0
    while i < len(target):
        n = 4
        p = base.find(target[i:i+n])
        if p < 0 or i+n > len(target):
            i += 1
            continue
        while n < LIMIT and i+n < len(target) and base[p+n:p+n+1] == target[i+n:i+n+1]:
            n += 1
        if start < i:
            out.append(('add', target[start:i]))
        out.append(('copy', p, n))
        start = i = i+n
    if start < i:
        out.append(('add', target[start:i]))
    return out


if __name__ == '__main__':
    assert plan(b'boot', b'boo') == [('copy', 0, 3)]
""",
    },
    r"""from delta import plan
from random import Random


def check(base, target):
    # Shortest paths through the DAG of prefixes, retaining full tie keys.
    best = [(0, 0, (), [])]
    for j in range(1, len(target)+1):
        paths = []
        for i, (cost, count, key, ops) in enumerate(best):
            data = target[i:j]
            paths.append((cost+2+j-i, count+1, key+((1, i-j),), ops+[('add', data)]))
            p = base.find(data)
            if p >= 0:
                paths.append((cost+5, count+1, key+((0, i-j, p),), ops+[('copy', p, j-i)]))
        best.append(min(paths))
    assert plan(base, target) == best[-1][-1], (base, target)


r = Random(3312)
for b, t in [(b'', b''), (b'__abc', b'abc'), (b'qqqq', b'xqqqqy'),
             (b'abc!abcdef!defghijkl', b'abcdefghijkl'), (bytes(range(256)), bytes(range(30)))]:
    check(b, t)
for _ in range(450):
    alphabet = r.choice([2, 3, 9, 256])
    b = bytes(r.randrange(alphabet) for _ in range(r.randrange(60)))
    t = bytearray()
    for _ in range(r.randrange(9)):
        p = r.randrange(len(b)+1)
        t.extend(b[p:p+r.randrange(13)] if r.randrange(3) else r.randbytes(r.randrange(7)))
    check(b, bytes(t))

m = 65535
s = b'AB'*59000
assert plan(b'A'*100000, s) == [('add', s[:m]), ('add', s[m:])]
assert plan(s, s) == [('copy', 0, m), ('copy', 1, len(s)-m)]
assert plan(s, s[:m+2]) == [('copy', 0, m), ('add', b'BA')]
# Disjoint shuffled blocks with a compulsory literal between each pair.
base = bytes(r.randrange(1,256) for _ in range(110000))
starts = list(range(0, len(base), 55))
r.shuffle(starts)
blocks = [base[i:i+55] for i in starts]
ops = [('copy', base.index(blocks[0]), 55)]
for block in blocks[1:]:
    ops.extend([('add', b'\0'), ('copy', base.index(block), 55)])
assert plan(base, b'\0'.join(blocks)) == ops
# Huge candidate sets with long common prefixes, interrupted by novel bytes.
base = b'a'*58000 + b'b' + b'a'*60000 + b'c'
parts = [b'a'*r.randrange(2500, 5400)+c for c in (b'b', b'c')*10]
ops = []
for block in parts:
    if ops:
        ops.append(('add', b'!'))
    ops.append(('copy', base.index(block), len(block)))
assert plan(base, b'!'.join(parts)) == ops
""",
)

TASKS["pulse_sheet"] = (
    """Repair lazy incremental recalculation in sheet.py and formulas.py. Keep
Sheet(done), put(name, expr), get(name) -> int. Names are strings. Unset cells
are constant 0. Expressions are integers, ('add', a, b) reading names left to
right, or ('if', test, yes, no) reading test then ONLY yes if nonzero else no.

Cache each successful evaluation with its ordered direct reads and their values.
put only changes the definition and erases that cell's entry (even for identical
writes). On demand validate a cached entry by getting its recorded dependencies
in order. STOP at the first changed value, erase the entry and evaluate afresh.
Otherwise reuse silently. Call the passive done(name, value) exactly once after
each fresh success, even for missing cells or unchanged results. Never on put.

Reentering an active get (including validation) raises ValueError with sole arg
the tuple of names from the first occurrence through the repeat. Abort the get;
retain all erasures and completed entries, no other cache changes. Allow repairs.

Support 40k-deep chains and shared graphs without changing recursion limits.
Skip validation of known-clean subgraphs: repeated reads must stay fast even
with writes outside the current dependency graph. Run sheet.py for a repro.""",
    {
        "formulas.py": r"""def evaluate(expr, read):
    if isinstance(expr, int):
        return expr
    op, *args = expr
    values = [read(a) for a in args]
    if op == 'add':
        return sum(values)
    return values[1] if values[0] else values[2]
""",
        "sheet.py": r"""from formulas import evaluate


class Sheet:
    def __init__(self, done):
        self.done = done
        self.defs = {}
        self.cache = {}

    def put(self, name, expr):
        self.defs[name] = expr
        self.cache.pop(name, None)

    def get(self, name):
        if name in self.cache:
            value, deps = self.cache[name]
            if all(self.cache[d][0] == v for d, v in deps.items() if d in self.cache):
                return value
        deps = {}

        def read(d):
            deps[d] = self.get(d)
            return deps[d]

        result = evaluate(self.defs.get(name, 0), read)
        self.cache[name] = result, deps
        self.done(name, result)
        return result


if __name__ == '__main__':
    s = Sheet(print)
    s.put('bill', ('add', 'rent', 'fees'))
    assert s.get('bill') == 0
    s.put('fees', 12)
    assert s.get('bill') == 12
""",
    },
    r"""from sheet import Sheet
from random import Random


# Tiny demand interpreter: no invalidation index, recheck from the root.
def read(k, stack=()):
    if k in stack:
        raise ValueError(stack[stack.index(k):] + (k,))
    trail = []
    def dep(d):
        v = read(d, stack + (k,))
        trail.append((d, v))
        return v
    if k in cache:
        old, trace = cache[k]
        if all(dep(d) == v for d,v in trace):
            return old
        del cache[k]
        trail.clear()
    x = defs.get(k, 0)
    if isinstance(x, tuple):
        if x[0] == 'if':
            x = dep(x[2] if dep(x[1]) else x[3])
        else:
            x = dep(x[1]) + dep(x[2])
    cache[k] = x, trail
    expected.append((k, x))
    return x


def outcome(fn, k):
    try:
        return (True, fn(k))
    except ValueError as e:
        return (False, e.args)


def step(k, x=None):
    actual.clear()
    expected.clear()
    if x is None:
        assert outcome(read, k) == outcome(s.get, k), k
    else:
        defs[k] = x
        cache.pop(k, None)
        s.put(k, x)
    assert actual == expected, (k, actual, expected)


actual, expected, cache, defs = [], [], {}, {}
s = Sheet(lambda *a: actual.append(a))
for args in [('r', ('add','a','p')), ('p', ('if','a','b','c')), ('r',),
             ('c', ('add','r','p')), ('a',1), ('r',), ('b',0), ('r',), ('a',0),
             ('r',), ('p',), ('a',1), ('p',), ('r',), ('c',), ('c', 9), ('r',)]:
    step(*args)
r = Random(319)
name = lambda: r.choice(['','a','b','c','p','r','0','q','d','z'])
for _ in range(3000):
    k = name()
    step(k, r.choice([None, None, None, 0, -2, 1, ('add',name(),name()),
                      ('if',name(),name(),name()), ('if',name(),name(),name())]))

actual.clear()
s = Sheet(lambda *a: actual.append(a))
n = 39998
for i in range(n):
    s.put(str(i), ('add',str(i+1),str(i+1)))
s.put(str(n), ('if','gate','unused','zero'))
s.put('gate', 1)
assert s.get('0') == 0 and len(actual) == n+3
s.put('gate', 0)
assert s.get('0') == 0 and actual[n+3:] == [('gate',0), ('zero',0), (str(n),0)]
actual.clear()
for i in range(30000):
    s.put('unused', i)
    assert s.get('0') == 0
assert not actual
s.put('zero', 0)
assert s.get('0') == 0 and actual == [('zero',0)]
s.put('zero', ('add', 'gate', str(n-2)))
cycle = (str(n-2),str(n-1),str(n),'zero',str(n-2))
assert outcome(s.get, '0') == (False, (cycle,))
s.put('gate', -1)
s.put('unused', 0)
assert s.get('0') == 0 and actual[1:] == [('gate',-1),('unused',0),(str(n),0)]
""",
)

TASKS["iceberg"] = (
    """Repair Book() in market.py and levels.py. send(id, owner, side, price,
qty, peak, fok=False) takes string ids (unique while live, reusable) and owners,
side 'B' or 'S', integer price 1..100 and positive integer qty and peak.

Match incoming quantity (not limited by peak) against opposite resting orders
at or better than the limit, best price then FIFO. At each turn cancel a same-
owner maker instead of trading it. Otherwise trade min(incoming remaining,
maker display) at maker price. On display exhaustion refresh from remaining
quantity at the BACK of that price. Each new or refreshed display is min(peak,
remaining). Remove empty orders. Stop immediately when filled. Rest any residue.
Return a list of (maker id, price, size) per trade; don't coalesce slices.
With fok=True, if full execution isn't possible return None with NO effects,
not even self-cancels. Otherwise execute normally.

resize(id, qty) sets remaining quantity, zero cancels; ignore absent ids.
Reductions consume hidden first and keep priority; increases refresh at back;
equality is a no-op. depth() returns a list of (side, price, displayed sum,
remaining sum) for occupied levels, bids then asks, best first within each.
Handle 100k calls. No scans of orders on resize, depth or rejected FOK, even
with one huge queue. Run market.py for a repro.""",
    {
        "levels.py": r"""from dataclasses import dataclass


@dataclass
class Order:
    id: str
    owner: str
    side: str
    price: int
    qty: int
    peak: int

    @property
    def shown(self):
        return min(self.peak, self.qty)


def prices(side):
    return range(100, 0, -1) if side == 'B' else range(1, 101)
""",
        "market.py": r"""from collections import defaultdict
from levels import Order, prices


class Book:
    def __init__(self):
        self.levels = defaultdict(dict)
        self.live = {}

    def resize(self, id, qty):
        o = self.live.get(id)
        if o:
            o.qty = qty
            if not qty:
                del self.levels[o.side, o.price][id]
                del self.live[id]

    def send(self, id, owner, side, price, qty, peak, fok=False):
        other = 'S' if side == 'B' else 'B'
        fills = []
        for p in prices(other):
            if (p > price if side == 'B' else p < price):
                break
            level = self.levels[other, p]
            while level and qty:
                o = next(iter(level.values()))
                if o.owner == owner:
                    self.resize(o.id, 0)
                    continue
                size = min(qty, o.shown)
                fills.append((o.id, p, size))
                self.resize(o.id, o.qty-size)
                qty -= size
        if qty:
            if fok:
                return None
            o = Order(id, owner, side, price, qty, peak)
            self.levels[side, price][id] = self.live[id] = o
        return fills

    def depth(self):
        rows = []
        for side in 'BS':
            for p in prices(side):
                orders = self.levels[side, p].values()
                if orders:
                    rows.append((side, p, sum(o.shown for o in orders), sum(o.qty for o in orders)))
        return rows


if __name__ == '__main__':
    b = Book()
    b.send('a', 'x', 'S', 5, 10, 3)
    b.send('b', 'y', 'B', 5, 1, 1)
    assert b.depth() == [('S', 5, 2, 9)]
""",
    },
    r"""from market import Book
from random import Random


# Copy and simulate; list position alone encodes time. Sign bids for sorting.
def send(key, owner, side, price, qty, peak, fok=False):
    work = [o.copy() for o in resting]
    signed = price if side == 'S' else -price
    fills = []
    while qty:
        i = min((i for i,o in enumerate(work) if o[2]*signed < 0),
                key=lambda i: work[i][2], default=None)
        if i is None or work[i][2]+signed > 0:
            if fok:
                return None
            work.append([key, owner, signed, qty, peak, min(qty,peak)])
            break
        o = work.pop(i)
        if o[1] == owner:
            continue
        take = min(qty, o[5])
        fills.append((o[0], abs(o[2]), take))
        qty -= take
        o[3] -= take
        o[5] -= take
        if o[5]:
            work.insert(i, o)
        elif o[3]:
            o[5] = min(o[3], o[4])
            work.append(o)
    resting[:] = work
    return fills


def depth():
    rows = []
    for p in sorted({o[2] for o in resting}):
        orders = [o for o in resting if o[2] == p]
        rows.append(('S' if p > 0 else 'B', abs(p),
                     sum(o[5] for o in orders), sum(o[3] for o in orders)))
    return rows


r = Random(872)
b = Book()
resting = []
for _ in range(8000):
    if resting and r.randrange(3) == 0:
        o = r.choice(resting)
        n = r.choice([0, o[3], r.randrange(1,21), o[5]])
        b.resize(o[0], n)
        if n > o[3]:
            resting.remove(o)
            resting.append(o)
            o[5] = min(n, o[4])
        if not n:
            resting.remove(o)
        o[3], o[5] = n, min(n,o[5])
    else:
        live = {o[0] for o in resting}
        k = next(str(i) for i in range(len(live)+1) if str(i) not in live)
        b.resize(k, 0)
        args = (k, r.choice(['','a','b']), r.choice('BS'), r.choice([1,49,50,51,100]),
                r.randrange(1,20), r.randrange(1,7), not r.randrange(4))
        assert b.send(*args) == send(*args), args
    assert b.depth() == depth()

b = Book()
n = 22000
for i in range(n):
    assert b.send(str(i), str(i%2), 'B', 28, 9, 3) == []
for i in range(n):
    b.resize(str(i), 10)
    assert b.send('', '1', 'S', 27, 9*n//2 + i//2 + 2, 1, True) is None
    assert b.depth() == [('B',28,3*n,9*n+i+1)]
expected = [(str(i),28,q) for q in (3,3,3,1) for i in range(0,n,2)]
assert b.send('', '1','S',28,5*n,1,True) == expected
assert b.depth() == []
""",
)

TASKS["take_history"] = (
    """Fix non-destructive editing and metering in studio.py and meter.py.
Track(n) starts with version 0: n silent (zero) samples. All arguments are
integers, all sample ranges [lo, hi) nonempty, zero-based and in bounds.

* gain(v, lo, hi, a, b) creates a version based on v with each selected x
  replaced by a*x+b. Include negative and zero gains. No rounding or clipping.
* punch(v, lo, hi, source) instead replaces those samples with the same range
  from version source. Both edits return consecutive version numbers starting
  at 1 in creation order (even no-ops). Any existing version can be used in
  either role. Never change old versions.
* read(v, lo, hi) returns (sum, sum of squares, peak absolute magnitude, first
  absolute sample index attaining that magnitude). Include silent samples.

Support n up to 10**12 and 30k mixed operations; don't allocate by duration.
Use O(log n) time and at most O(log n) new space per call, ignoring integer
bit costs. Run studio.py for a small failing case.""",
    {
        "meter.py": r"""def combine(x, y):
    peak = x if x[2] >= y[2] else y
    return x[0]+y[0], x[1]+y[1], *peak[2:]


def adjust(stats, size, a, b):
    total, energy, peak, where = stats
    return a*total + size*b, energy*a*a + size*b*b, abs(a*peak+b), where
""",
        "studio.py": r"""from meter import combine, adjust


class Track:
    def __init__(self, n):
        self.versions = [[(0, n, (0, 0, 0, 0))]]

    def _slice(self, v, lo, hi):
        for start, end, stats in self.versions[v]:
            i, j = max(lo, start), min(hi, end)
            if i < j:
                yield i, j, (*stats[:3], i)

    def _edit(self, v, lo, hi, replacement):
        n = self.versions[v][-1][1]
        spans = list(self._slice(v, 0, lo))
        spans.extend(replacement)
        spans.extend(self._slice(v, hi, n))
        self.versions.append(spans)
        return len(self.versions)-1

    def gain(self, v, lo, hi, a, b):
        return self._edit(v, lo, hi, ((i,j,adjust(s,j-i,a,b))
                          for i,j,s in self._slice(v, lo, hi)))

    def punch(self, v, lo, hi, source):
        return self._edit(v, lo, hi, self._slice(source, lo, hi))

    def read(self, v, lo, hi):
        result = None
        for i, j, stats in self._slice(v, lo, hi):
            result = stats if result is None else combine(result, stats)
        return result


if __name__ == '__main__':
    track = Track(8)
    v = track.gain(0, 0, 8, 1, -2)
    assert track.read(v, 3, 6) == (-6, 12, 2, 3)
""",
    },
    r"""from studio import Track
from random import Random


r = Random(61245)
for n in [1, 2, 9, 64, 107]:
    t = Track(n)
    history = [[0]*n]
    for j in range(1, 801):
        v = r.choice([j-1, j-1, r.randrange(j)])
        lo = r.randrange(n)
        hi = r.randrange(lo+1,n+1)
        if j%5 == 0:
            lo, hi = 0, n
        new = history[v].copy()
        if r.randrange(3):
            a, b = r.randrange(-2,3), r.choice([1,-1,0,7,-7,2**80+1])
            assert t.gain(v,lo,hi,a,b) == j
            new[lo:hi] = [a*x+b for x in new[lo:hi]]
        else:
            w = r.randrange(j)
            assert t.punch(v,lo,hi,w) == j
            new[lo:hi] = history[w][lo:hi]
        history.append(new)
        for u in (j, v, r.randrange(j+1)):
            xs = history[u][lo:hi]
            peak = max(map(abs,xs))
            assert t.read(u,lo,hi) == (sum(xs), sum(x*x for x in xs), peak,
                                       lo+list(map(abs,xs)).index(peak))
            lo = r.randrange(n)
            hi = r.randrange(lo+1,n+1)

# Alternating spikes, then punch from many old branches under pending gains.
n, stride, k = 10**12, 94000123, 10000
t = Track(n)
for i in range(k):
    p = i*stride
    assert t.gain(i,p,p+1,1,(-1)**i) == i+1
for i in range(1,5001):
    w = k+3*i-2
    assert t.gain(k,0,n,-2,i) == w
    assert t.punch(w, stride, n-1, 2*i) == w+1
    assert t.gain(w+1,0,n,-1,i) == w+2
    # First stride and last sample restored to twice the original; the
    # middle has i-1 positive spikes and i negative ones before inversion.
    m = n-1-stride
    assert t.read(w+2,0,n) == (3+m*i, 4+m*i*i+4*i-1, i+1, 0 if i==1 else stride)
""",
)
