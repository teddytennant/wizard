"""Incremental query repairs: ticket, starter files, private regression."""

TASKS = {}

# Meter selected online operations, not the oracle or bulk setup.
# Include helpers, comprehensions and generators, not just the public method.
_METER = r"""import sys
from random import Random

if hasattr(sys, 'monitoring'):
    monitor = sys.monitoring
    monitor.use_tool_id(3, 'work budget')
    def measure(tick, fn, args):
        monitor.register_callback(3, monitor.events.INSTRUCTION, tick)
        monitor.set_events(3, monitor.events.INSTRUCTION)
        try:
            return fn(*args)
        finally:
            monitor.set_events(3, 0)
else:
    def measure(tick, fn, args):
        def trace(frame, event, arg):
            if event == 'call':
                frame.f_trace_lines = False
                frame.f_trace_opcodes = True
            elif event == 'opcode':
                tick(None, None)
            return trace
        sys.settrace(trace)
        try:
            return fn(*args)
        finally:
            sys.settrace(None)

def bounded(limit, fn, *args):
    left = limit
    def tick(code, offset):
        if code is measure.__code__:
            return
        nonlocal left
        left -= 1
        if left == -1:
            raise AssertionError((fn.__name__, 'exceeded Python instruction budget', limit))
    result = measure(tick, fn, args)
    assert left >= 0
    return result

"""

TASKS["royalty_join"] = (
    """Repair Royalties in royalties.py and buckets.py. Run royalties.py. Maintain
an initially empty inner join of rights R and plays P on track. Each table
has its own integer row IDs. R rows are (track,label,rate), P rows are
(track,market,units); all fields signed integers. Duplicate rows count.

* get(label,market) returns None for no matching pairs, else a tuple:
  (pair count, distinct matched track count, sum of rate*units over pairs).
  Zero totals still count. Include every combination on a shared track.
* edit(changes) applies a one-pass iterable of ('R' or 'P', id, row or None)
  as one batch. Replace by ID; None deletes if present. Last per table/ID
  wins. If iteration raises, propagate unchanged with no effects. No reentry.
  Return a fresh dict {(label,market): (old get, new get)} for exactly the
  groups whose result changed, comparing before and after the entire batch.

Maintain the view incrementally. Work in changed rows and matching buckets
(distinct label or market per track), not all tracks, rows or joined pairs.
Support 50k rows. Grader counts Python instructions including callees: at
most 18,000 per get or small edit (1-4 rows, at most 3 labels and 3 markets
per touched track) on skewed data with thousands of duplicates.""",
    {
        "buckets.py": """class Buckets:
    def __init__(self):
        self.rows = {}
        self.by_track = {}

    def replace(self, key, row):
        if row is None:
            self.rows.pop(key, None)
            return
        self.rows[key] = row
        track, group, value = row
        self.by_track.setdefault(track, {})[group] = value
""",
        "royalties.py": """from buckets import Buckets


class Royalties:
    def __init__(self):
        self.tables = {'R': Buckets(), 'P': Buckets()}
        self.view = {}

    def get(self, label, market):
        return self.view.get((label, market))

    def edit(self, changes):
        old = self.view.copy()
        for side, key, row in changes:
            self.tables[side].replace(key, row)
        rights = self.tables['R'].by_track
        plays = self.tables['P'].by_track
        self.view.clear()
        for track, rates in rights.items():
            for label, rate in rates.items():
                for market, units in plays.get(track, {}).items():
                    n, k, total = self.get(label, market) or (0, 0, 0)
                    self.view[label, market] = n+1, k+1, total+rate*units
        return {g: (old.get(g), v) for g, v in self.view.items() if old.get(g) != v}


if __name__ == '__main__':
    r = Royalties()
    r.edit([('R', 1, (0, 4, 5)), ('P', 1, (0, 3, 2)), ('P', 2, (0, 3, 2))])
    assert r.get(4, 3) == (2, 1, 20)
""",
    },
    _METER
    + r"""from royalties import Royalties

r = Random(21837)
book = Royalties()
tables = {'R': {}, 'P': {}}

def report():
    pairs = {}
    for t, label, rate in tables['R'].values():
        for u, market, units in tables['P'].values():
            if t == u:
                pairs.setdefault((label, market), []).append((t, rate*units))
    return {g: (len(p), len({t for t, _ in p}), sum(v for _, v in p))
            for g, p in pairs.items()}

boom = LookupError('feed')
def attempt(batch, fail=False):
    def source():
        yield from batch
        if fail: raise boom
    old = report()
    try:
        got = book.edit(source())
    except LookupError as exc:
        assert fail and exc is boom
    else:
        assert not fail
        for side, i, row in batch:
            if row is None: tables[side].pop(i, None)
            else: tables[side][i] = row
        new = report()
        want = {g: (old.get(g), new.get(g)) for g in old.keys() | new.keys()
                if old.get(g) != new.get(g)}
        assert got == want, (batch, got, want)
        got.clear()
    view = report()
    for a in range(-1, 4):
        for b in range(-1, 4):
            assert book.get(a, b) == view.get((a, b))

attempt([])
attempt([('P', 1, (3, 0, 2)), ('P', 2, (3, 0, 2)), ('R', 1, (3, 0, -5)),
         ('R', 0, (3, 0, 5)), ('R', 2, (1, 0, 0)), ('P', 3, (1, 0, 1))])
attempt([('P', 1, None), ('R', 0, (6, -1, 1)), ('R', 2, None)], True)
attempt([('R', 1, None), ('R', 0, (3, 0, -5)), ('R', 1, (3, 0, 5))])
attempt([('P', 1, (1, 0, 0)), ('P', 2, None), ('R', 1, (1, 0, 0))])
attempt([('P', i, None) for i in range(4)])
for step in range(650):
    batch = []
    for _ in range(r.randrange(1, 10)):
        row = (r.randrange(6), r.randrange(-1, 4), r.choice([0, 1, -2, 3, 10**19]))
        batch.append((r.choice('RP'), r.randrange(-3, 19), row if r.randrange(4) else None))
    attempt(batch, step % 19 == 0)

# Many tracks per group, many unrelated groups, and one hot track per side.
# Start the latter unmatched so even an expanding join hits the meter early.
n = 8000
book = Royalties()
seed = [('R', i, (i, 1, 1)) for i in range(n)] + [('P', i, (i, 2, 1)) for i in range(n)]
seed += [('R', ~i, (-1, 1, 1)) for i in range(n)] + [('P', ~i, (-2, 2, 3)) for i in range(n)]
seed += [(s, i, (i, i, 1)) for i in range(n, 2*n) for s in 'RP']
old = (n, n, n)
assert book.edit(iter(seed)) == {(1, 2): (None, old), **{(i,i): (None,(1,1,1)) for i in range(n,2*n)}}

def hot(batch, new, extra=None):
    global old
    want = {(1, 2): (old, new)} if new != old else {}
    if extra: want.update(extra)
    assert bounded(18000, book.edit, iter(batch)) == want
    assert bounded(18000, book.get, 1, 2) == new
    old = new

hot([('P', ~n, (-1, 2, 2)), ('R', ~n, (-2, 1, -1))], (3*n, n+2, 0))
hot([('R', -1, None), ('P', -1, None)], (3*n-2, n+2, 1))
hot([('P', ~n, (-1, 2, 3)), ('R', ~n, (-2, 1, -1))], (3*n-2, n+2, n))
hot([('R', 7, (-1, 1, 1)), ('P', 7, (-2, 2, 2))], (3*n-1, n+1, n))
hot([('R', ~n, None), ('P', ~n, (-1, 3, 0))], (n-1, n-1, n-1),
    {(1, 3): (None, (n, 1, 0))})
hot([('R', n, None), ('P', ~n, None)], old,
    {(n, n): ((1, 1, 1), None), (1, 3): ((n, 1, 0), None)})
""",
)

TASKS["snippet_index"] = (
    """Repair Search in snippets.py and postings.py. Run snippets.py. Search()
starts empty. put(doc, words) replaces an integer document ID with a snapshot
of a one-pass iterable of string tokens. If iteration fails, propagate the
same exception and leave the index intact. drop(doc) deletes if present.
Both return None. No reentry.

find(pattern, slack) returns a list of (doc, start, stop), one best snippet
per matching document. Pattern is a tuple of strings (exact match) and None
(match any ONE token), with at least one string. Match as a subsequence at
strictly increasing token positions; skipped tokens anywhere BETWEEN the
first and last selected positions must total <= slack (nonnegative int).
Use 0-based half-open bounds from first selected through last selected.
Choose the shortest snippet, breaking ties by earliest start. Sort results
by (length, doc). Repetitions, empty strings and edge wildcards are legal.

Index positions incrementally for up to 100k documents and 1M tokens. Update
work local to the old/new document. Use the rarest literal by total live
occurrences to bound search work, even inside a single long document. Grader
allows 16,000 Python instructions including callees per short update (both
versions <= 12 tokens) or selective query (pattern <= 8 slots and some
literal occurs <= 6 times across the corpus), regardless of slack.""",
    {
        "postings.py": """class Postings:
    def __init__(self):
        self.docs = {}
        self.hits = {}

    def put(self, doc, words):
        self.docs[doc] = list(words)
        for pos, word in enumerate(self.docs[doc]):
            self.hits.setdefault(word, {})[doc] = pos

    def drop(self, doc):
        self.docs.pop(doc, None)
""",
        "snippets.py": """from postings import Postings


class Search(Postings):
    def find(self, pattern, slack):
        out = []
        for doc in self.hits.get(pattern[0], {}):
            if doc not in self.docs:
                continue
            start = self.hits[pattern[0]][doc]
            stop = start + len(pattern)
            if tuple(self.docs[doc][start:stop]) == pattern:
                out.append((doc, start, stop))
        return sorted(out)


if __name__ == '__main__':
    s = Search()
    s.put(5, iter(['a', 'x', 'b', 'a']))
    assert s.find(('a', 'b'), 1) == [(5, 0, 3)]
""",
    },
    _METER
    + r"""from itertools import combinations
from snippets import Search

r = Random(52371)
s = Search()
docs = {}

def check(pattern, slack):
    out = []
    for doc, words in docs.items():
        spans = []
        for seq in combinations(range(len(words)), len(pattern)):
            size = seq[-1] + 1 - seq[0]
            if size <= len(pattern)+slack and all(
                    x is None or x == words[i] for x, i in zip(pattern, seq)):
                spans.append((size, seq[0]))
        if spans:
            size, a = min(spans)
            out.append((doc, a, a+size))
    out.sort(key=lambda row: (row[2]-row[1], row[0]))
    result = s.find(pattern, slack)
    assert result == out, (pattern, slack, result, out)

def change(doc, words):
    if words is None:
        assert s.drop(doc) is None
        docs.pop(doc, None)
    else:
        docs[doc] = tuple(words)
        assert s.put(doc, iter(words) if doc % 2 else words) is None
        words.clear()

for i, text in enumerate(['ababa', 'abbacba', 'aaabaaaa', 'xaba', '']):
    change(i-2, list(text))
for bad in (0, 77):
    boom = OSError()
    def broken():
        yield from 'bbbab'
        raise boom
    try: s.put(bad, broken())
    except OSError as e: assert e is boom
    else: assert False
    for pat in [('b',), ('a', 'b', 'a'), (None, 'b', None), ('a', None, None, 'a')]:
        for gap in (0, 1, 50): check(pat, gap)

alphabet = ['', 'A', 'a', 'b', 'a', 'b', 'ß']
for step in range(450):
    i = r.randrange(-4, 7)
    change(i, r.choices(alphabet, k=r.randrange(10)) if r.randrange(5) else None)
    for _ in range(4):
        pat = r.choices(alphabet + [None]*3, k=r.randint(1, 6))
        pat[r.randrange(len(pat))] = r.choice(alphabet)
        check(tuple(pat), r.choice([0, 1, 2, 10**10]))

s = Search()
n = 12000
for i in range(n):
    words = ('a', 'b', 'b', 'a', str(i))
    if i in (2048, 8192): assert bounded(16000, s.put, i, words) is None
    else: s.put(i, words)
# x,y,z have the same document frequency. Only y has few occurrences.
s.put(-1, iter('x'*n + 'y' + 'z'*n + 'xxxyzz'))

def probe(text, want, slack=10**10):
    pat = tuple(None if t == '?' else t for t in text)
    assert bounded(16000, s.find, pat, slack) == want, text

probe('xxyzz', [(-1, n-2, n+3)])
probe('y?y', [(-1, n, 2*n+5)])
probe('xy?z?', [(-1, n-1, n+4)], 0)
probe('abqa', [])
probe('ab?q', [])
for i in [n-1, 0, n//2]:
    assert bounded(16000, s.put, i, iter('abqba')) is None
probe('abqba', [(i, 0, 5) for i in (0, n//2, n-1)])
assert bounded(16000, s.drop, 0) is None
assert bounded(16000, s.put, n//2, iter('aabbb')) is None
probe('a?q?a', [(n-1, 0, 5)])
probe('abqa', [], 0)
probe('abqa', [(n-1, 0, 5)], 1)

# Common terms on either side of a large hole, with no tight local match.
s.put(-3, iter('ab'*n + 'c'*n + 'q' + 'c'*n + 'ab'*n))
probe('abqba', [(n-1, 0, 5), (-3, 2*n-2, 4*n+4)])
probe('abqba', [(n-1, 0, 5)], 2*n)
assert bounded(16000, s.drop, n-1) is None
probe('bqa', [(-3, 2*n-1, 4*n+2)])
""",
)

TASKS["tape_valuation"] = (
    """Repair Tape in tape.py and marks.py for retroactive trade valuation.
Run tape.py. Tape(n) initially has no fills or marks. Ticks are integers
0..n-1. Operations arrive online, in arbitrary tick order.

* mark(tick, price) sets the single reference price at tick. None removes
  that mark. Every fill uses the latest mark AT OR BEFORE its tick in the
  current data, even if inserted later; no such mark means unpriced.
* fill(id, row) replaces an integer fill ID with (tick, units), or None to
  delete it. Many fills can share a tick. Units and prices are signed ints;
  zero is valid. Both methods return None; deleting absent data is a no-op.
* value(lo, hi) for 0 <= lo <= hi <= n returns (count of priced fills,
  sum of their units, sum of units * applicable price) in [lo,hi). Include
  prices carried in from before lo. Exclude unpriced fills entirely.

Support n up to 100k and 200k calls. Use linear space in n plus fill IDs,
polylogarithmic work per call, including changes repricing most of the tape.
Grader meters mixed calls with a budget of 32,000 Python instructions per
call including callees, even for wide ranges and dense fills and marks.""",
    {
        "marks.py": """class Marks:
    def __init__(self, n):
        self.prices = [None] * n

    def set(self, tick, price):
        self.prices[tick] = price

    def lookup(self, tick):
        for i in range(tick - 1, -1, -1):
            if self.prices[i] is not None:
                return self.prices[i]
""",
        "tape.py": """from marks import Marks


class Tape:
    def __init__(self, n):
        self.marks = Marks(n)
        self.rows = {}

    def mark(self, tick, price):
        self.marks.set(tick, price)

    def fill(self, id, row):
        if row is None:
            self.rows.pop(id, None)
        else:
            t, u = row
            self.rows[id] = t, u, self.marks.lookup(t)

    def value(self, lo, hi):
        count = qty = total = 0
        for t, u, price in self.rows.values():
            if lo <= t < hi and price:
                count += 1
                qty += u
                total += price*u
        return count, qty, total


if __name__ == '__main__':
    t = Tape(10)
    t.fill(1, (8, 5))
    t.mark(8, -3)
    assert t.value(7, 9) == (1, 5, -15)
""",
    },
    _METER
    + r"""from tape import Tape

r = Random(8556)
for n in [1, 2, 7, 16, 29]:
    t = Tape(n)
    marks, fills = {}, {}
    def check(lo, hi):
        pairs = []
        for tick, units in fills.values():
            if lo <= tick < hi:
                k = max((i for i in marks if i <= tick), default=None)
                if k is not None:
                    pairs.append((units, marks[k]))
        want = len(pairs), sum(u for u, _ in pairs), sum(u*p for u,p in pairs)
        got = t.value(lo, hi)
        assert got == want, (n, lo, hi, got, want)

    def change(op, i, row):
        store = marks if op == 'mark' else fills
        if row is None: store.pop(i, None)
        else: store[i] = row
        assert getattr(t, op)(i, row) is None
        check(0, n)
        check(*sorted(r.choices(range(n+1), k=2)))

    check(0, n)
    for i in range(n):
        change('fill', i, (i, 10**20-i))
    change('fill', -1, (n-1, 0))
    for k, price in [(0, 7), (n-1, 7), (0, 0), (n//2, -1), (0, None), (n//2, None)]:
        change('mark', k, price)
    for step in range(500):
        tick = r.randrange(n)
        val = r.choice([0, -3, 2, 1, -10**18])
        if r.randrange(2):
            change('fill', r.randrange(-5, n+6), (tick, val) if r.randrange(4) else None)
        else:
            change('mark', tick, val if r.randrange(3) else None)
    for lo in range(n+1):
        for hi in range(lo, n+1): check(lo, hi)

# Independently replay the marks forward on the dense tape at each checkpoint.
n = 32771
t = Tape(n)
prices = {}
units = [i%31-10 for i in range(n)]
for i, u in enumerate(units):
    if i in (512, 4096, 16001, n-1): assert bounded(32000, t.fill, i, (i,u)) is None
    else: t.fill(i, (i,u))

def revise(i, price):
    assert bounded(32000, t.mark, i, price) is None
    if price is None: prices.pop(i, None)
    else: prices[i] = price

def audit(lo, hi):
    c = q = cost = 0
    last = None
    for k in range(hi):
        last = prices.get(k, last)
        if k >= lo and last is not None and units[k] is not None:
            c += 1
            q += units[k]
            cost += units[k]*last
    assert bounded(32000, t.value, lo, hi) == (c, q, cost)

for k, v in [(5, 9), (n-9, -2), (101, 0), (5, None), (101, None), (0, -1)]:
    revise(k, v)
    audit(17, n-3)
    audit(0, n)

for i in range(1, n, 2):
    prices[i] = (i%57)-5
    t.mark(i, prices[i])
for step in range(14):
    k = r.randrange(2000, n-2000)
    revise(k, None if step%2 else 10**20)
    units[k] = None if step%3 else 7
    assert bounded(32000, t.fill, k, None if step%3 else (k, 7)) is None
    audit(k-1, k+5)
    audit(r.randrange(1500), n-r.randrange(1500))

# Updating one of many fills at a single tick must not walk the other IDs.
t = Tape(5)
t.mark(1, 4)
for i in range(10000): t.fill(i, (2, 3))
assert bounded(32000, t.fill, 0, (0, 8)) is None
assert bounded(32000, t.mark, 2, -1) is None
assert bounded(32000, t.value, 0, 5) == (9999, 29997, -29997)
""",
)

TASKS["outage_windows"] = (
    """Repair Calendar in outages.py and windows.py. Run outages.py. Calendar(n)
tracks maintenance outages on integer slots 0..n-1, initially all clear.
All intervals are half-open with integer endpoints 0 <= lo <= hi <= n.

* set(id, span) replaces the entire outage for integer id with (lo,hi),
  or None to cancel it. Returns None. Empty spans and cancelling missing IDs
  are legal. Different IDs can overlap or have identical spans. A slot is
  clear only if covered by NO active outage.
* inspect(lo, hi) returns (number of clear slots, number of maximal clear
  runs, longest) within [lo,hi). Clip to this range BEFORE counting runs
  or comparing lengths. longest is the (start, stop) of the earliest among
  the longest clear runs, or None if none. Runs are contiguous, nonempty.

Support 1 <= n <= 100k and 100k mixed online calls. Use linear space in n
plus IDs, logarithmic work per call. The grader counts Python instructions
including callees: budget 60,000 per replacement, cancellation or inspection
even across tens of thousands of clear runs and overlapping outages.""",
    {
        "windows.py": """class Windows:
    def __init__(self, n):
        self.blocked = [False] * n

    def paint(self, lo, hi, blocked):
        self.blocked[lo:hi] = [blocked] * (hi-lo)

    def inspect(self, lo, hi):
        total = runs = 0
        best = None
        i = lo
        while i < hi:
            if self.blocked[i]:
                i += 1
                continue
            start = i
            while i < hi and not self.blocked[i]:
                i += 1
            runs += 1
            total += i-start
            if best is None or i-start >= best[1]-best[0]:
                best = start, i
        return total, runs, best
""",
        "outages.py": """from windows import Windows


class Calendar(Windows):
    def __init__(self, n):
        super().__init__(n)
        self.jobs = {}

    def set(self, id, span):
        if span is None:
            old = self.jobs.pop(id, None)
            if old is not None:
                self.paint(*old, False)
        else:
            self.jobs[id] = span
            self.paint(*span, True)


if __name__ == '__main__':
    c = Calendar(12)
    c.set(1, (3, 10))
    c.set(2, (2, 7))
    c.set(2, None)
    assert c.inspect(0, 12) == (5, 2, (0, 3))
""",
    },
    _METER
    + r"""from itertools import groupby
from outages import Calendar

r = Random(37501)
for n in (1, 3, 8, 19, 32):
    c = Calendar(n)
    jobs = {}
    def check(a, b):
        clear = [i for i in range(a, b) if not any(x <= i < y for x,y in jobs.values())]
        runs = []
        for _, group in groupby(enumerate(clear), lambda p: p[1]-p[0]):
            seq = list(group)
            runs.append((seq[0][1], seq[-1][1]+1))
        best = max(runs, key=lambda p: p[1]-p[0], default=None)
        got = c.inspect(a, b)
        assert got == (len(clear), len(runs), best), (n, jobs, a, b, got, runs)

    def set_job(i, span):
        assert c.set(i, span) is None
        if span is None: jobs.pop(i, None)
        else: jobs[i] = span
        check(0, n)
        check(*sorted(r.choices(range(n+1), k=2)))

    check(n, n)
    check(0, n)
    for i in range(1, n, 2): set_job(i, (i, i+1))
    set_job(0, (0, n))
    set_job(-1, (0, n))
    set_job(0, None)
    set_job(-1, (n, n))
    for a in range(n+1):
        for b in range(a, n+1): check(a, b)
    for i in list(jobs): set_job(i, None)
    for _ in range(500):
        i = r.randrange(-2, 6)
        a = r.randrange(n+1)
        b = r.choice([n, a, min(n, a+1), r.randint(a, n)])
        set_job(i, (a, b) if r.randrange(4) else None)
        if r.randrange(10) == 0:
            for j in list(jobs): set_job(j, None)

# A comb with movable wide overlays. Compute the expected result by
# complementing their union along with the surviving teeth.
n = 99991
c = Calendar(n)
teeth = set(range(2, n, 3))
for i in range(2, n, 3):
    if i in (2, 6146, 12290, 65537): assert bounded(60000, c.set, i, (i, i+1)) is None
    else: c.set(i, (i, i+1))
wide = {}

def audit(a, b):
    spans = [(i, i+1) for i in teeth] + list(wide.values())
    start = a
    gaps = []
    for x, y in sorted(spans):
        if x >= b: break
        if x > start: gaps.append((start, x))
        start = max(start, y)
    if start < b: gaps.append((start, b))
    best = max(gaps, key=lambda s: s[1]-s[0], default=None)
    want = sum(y-x for x, y in gaps), len(gaps), best
    assert bounded(60000, c.inspect, a, b) == want

audit(110, n-321)
for i, span in [(-1, (1, n-1)), (-2, (300, 75123)), (-1, (21345, n-218)),
                (50000, None), (-2, None), (-1, (0, n)), (-3, (0, n)),
                (-1, None), (-3, None), (50003, None), (-2, (55, 94567)),
                (-2, (51001, 51457)), (-2, None)]:
    assert bounded(60000, c.set, i, span) is None
    if i >= 0: teeth.remove(i)
    elif span is None: wide.pop(i)
    else: wide[i] = span
    audit(0, n)
    audit(r.randrange(5000), n-r.randrange(5000))
""",
)
