"""Standalone challenge projects for better.py's (prompt, files, grader) interface."""

TASKS = {}

TASKS["edit_batch"] = (
    """Repair the editor's position codec (coords.py) and simultaneous refactor/undo
engine (refactor.py). All text is Unicode without surrogates. Preserve it verbatim.

Index(text, encoding) supports offset((line, column)) -> Python str boundary
index and position(index) -> (line, column). Zero-based, exact, no clamping.
Columns count encoded units (bytes for 'utf-8', 16-bit units for 'utf-16', code
points for 'utf-32'; no BOM). CRLF is a single break; lone CR and LF also break;
nothing else does. Each line ends just before its break. Even empty text has line
0; a final break starts an empty line. Raise ValueError for unknown encoding or
invalid integer coordinates, including inside a character or CRLF.

apply(text, edits, marks, encoding='utf-16') -> (new_text, new_marks, undo).
edits and marks are one-pass iterables of (start, end, replacement) and
(position, gravity) tuples respectively. All input positions, including start
and end, are original (line, column) pairs. Reject invalid positions, reversed
ranges, overlapping nonempty half-open ranges, inserts strictly inside such ranges
and gravity other than 'left'/'right' with ValueError. At a shared start, emit all
empty-range inserts in input order BEFORE any nonempty edit, regardless of input
order. Touching ranges are fine. Do not mutate inputs.

Return marks as a list in input order, retaining gravity. First collapse a mark
inside [start,end) to start. At that original boundary map left before ALL edits
starting there and right after ALL of them (including replacement text). Both
come after edits ending there from earlier starts. If the result splits a new
CRLF, snap outward in the gravity direction.

Return canonical undo as a list of edits in new coordinates, sorted by start,
restoring the exact original with apply. Form groups of touching input edits
(including inserts and no-ops). Each group's undo replaces its entire emitted
span by its original slice. If an emitted span endpoint splits CRLF, extend that
end outward by one character in BOTH texts. Merge expanded spans that touch or
overlap into one undo per connected group (use the corresponding whole original
slice, no duplicated characters). No edits -> no undo. For example deleting X
in 'a\\rX\\nb' needs undo [((0,1),(1,0),'\\rX\\n')].

Support 150k characters, 30k edits and 30k marks, even on one long line. Build
indexes once per text, use sublinear position queries and avoid quadratic passes.""",
    {
        "coords.py": r"""class Index:
    def __init__(self, text, encoding):
        self.lines = text.splitlines(keepends=True)
        self.encoding = encoding

    def offset(self, pos):
        line, col = pos
        return sum(map(len, self.lines[:line])) + col

    def position(self, offset):
        for line, s in enumerate(self.lines):
            if offset <= len(s):
                return line, offset
            offset -= len(s)
        return len(self.lines), 0
""",
        "refactor.py": r"""from coords import Index


def apply(text, edits, marks, encoding='utf-16'):
    old = Index(text, encoding)
    undo = []
    for a, b, value in sorted(edits, reverse=True):
        lo, hi = old.offset(a), old.offset(b)
        undo.append((a, b, text[lo:hi]))
        text = text[:lo] + value + text[hi:]
    return text, list(marks), undo
""",
    },
    r"""from coords import Index
from refactor import apply
from random import Random
import re


def invalid(fn, *args):
    try:
        fn(*args)
    except ValueError:
        return
    raise AssertionError(args)


def table(s, enc):
    # Small-case oracle: tokenize whole breaks and measure encoded prefixes.
    fmt, unit = {'utf-8': ('utf8', 1), 'utf-16': ('utf-16-le', 2),
                 'utf-32': ('utf-32-be', 4)}[enc]
    pos = {0: (0, 0)}
    line = base = 0
    for match in re.finditer(r'\r\n|.', s, re.S):
        i = match.end()
        if match[0] in ('\r', '\n', '\r\n'):
            line += 1
            base = i
        pos[i] = line, len(s[base:i].encode(fmt)) // unit
    return pos


encodings = ['utf-16', 'utf-8', 'utf-32']
for enc in encodings:
    for text in ['', '\n', '\r\n\r', 'a\u2028\x85\v\f\n\0\r猫é🪶a\u0301\r\n\r\n']:
        t = table(text, enc)
        idx = Index(text, enc)
        for i in range(-1, len(text) + 2):
            if i in t:
                assert idx.position(i) == t[i] and idx.offset(t[i]) == i
            else:
                invalid(idx.position, i)
        for line in range(-1, t[len(text)][0] + 2):
            for col in range(-1, 24):
                if (line, col) not in t.values():
                    invalid(idx.offset, (line, col))
invalid(Index, '', 'latin1')
invalid(apply, '', [], [], 'utf8')
p = [(0, i) for i in range(7)]
for edits in [[(2,1)], [(1,3),(0,2)], [(2,2),(1,4)], [(1,4),(1,2)],
              [(0,1),(1,1),(0,1)], [(2,6)], [(1,2),(3,3),(0,5)]]:
    invalid(apply, 'abcde', iter((p[a], p[b], '') for a,b in edits), [])
invalid(apply, '🪶', [(p[1], p[2], 'a')], [])
invalid(apply, 'a\r\nb', [], [(p[2], 'right')])
invalid(apply, '', [], [(p[0], 'center')])


def check(s, ops, enc):
    # Model each original boundary, keeping a correspondence through unchanged
    # gaps. Adjacent groups need a separator character untouched even by repair.
    src = table(s, enc)
    dst = ''
    before, after, spans = {}, {}, []
    skip = 0
    for i in sorted(src):
        if i < skip:
            before[i], after[i] = before[owner], after[owner]
            continue
        before[i] = len(dst)
        batch = sorted((x for x in ops if x[0] == i), key=lambda x:x[1])
        if batch:
            owner, skip = i, batch[-1][1]
            dst += ''.join(v for _, _, v in batch)
            spans.append((i, skip, before[i], len(dst)))
        after[i] = len(dst)
        if i >= skip and i < len(s):
            dst += s[i:min(j for j in src if j > i)]
    out = table(dst, enc)
    marks, expected = [], []
    for i in reversed(src):
        for g, j, delta in [('left', before[i], -1), ('right', after[i], 1)]:
            marks.append((src[i], g))
            expected.append((out[j if j in out else j + delta], g))
    # Delimit undo groups by the gaps remaining after removing bisected CRLF ends.
    undo = []
    if spans:
        a, _, u, _ = spans[0]
        for n, (_, b, _, v) in enumerate(spans):
            if n + 1 < len(spans):
                c, _, w, _ = spans[n+1]
                if w-v <= (v not in out) + (w not in out):
                    continue
            l, r = int(u not in out), int(v not in out)
            undo.append((out[u-l], out[v+r], s[a-l:b+r]))
            if n + 1 < len(spans):
                a, u = c, w
    edits = [(src[a], src[b], v) for a,b,v in ops]
    got = apply(s, iter(edits), iter(marks), enc)
    assert got == (dst, expected, undo), (s, ops, enc, got, dst, expected, undo)
    assert apply(dst, iter(undo), [], enc)[0] == s


r = Random(870)
chars = 'a\r\n🪶\r\n\0猫\u0301\u2029'
for enc in encodings:
    check('a\rX\nb', [(2,3,'')], enc)
    check('ABC', [(1,2,'\n'), (0,1,'\r'), (1,1,''), (2,2,'')], enc)
    check('a\rXb', [(0,1,''), (2,3,'\n')], enc)
    check('abc', [(0,1,'a'), (1,3,'D'), (1,1,'z'), (1,1,'A'), (3,3,'!')], enc)
    for _ in range(260):
        s = ''.join(r.choices(chars, k=r.randrange(26)))
        points = list(table(s, enc))
        ops = []
        for _ in range(r.randrange(17)):
            a = r.choice(points)
            b = a if r.randrange(2) else r.choice([p for p in points if p >= a])
            if any(a < y and b > x for x,y,_ in ops):
                continue
            ops.append((a, b, ''.join(r.choices(chars, k=r.randrange(5)))))
        check(s, ops, enc)

n = 30000
q = lambda i: (0, i)
edits = [(q(5*i+2), q(5*i+3), 'b🪶') for i in reversed(range(n))]
marks = [(q(5*i+2), 'right') for i in range(n)]
new, moved, undo = apply('🪶aaa'*n, edits, marks)
assert new == '🪶b🪶aa'*n and moved == [(q(7*i+5), 'right') for i in range(n)]
assert undo == [(q(7*i+2), q(7*i+5), 'a') for i in range(n)]
assert edits[0][0] == q(5*n-3) and marks[0] == (q(2),'right')
""",
)

TASKS["batch_gate"] = (
    """Fix the asyncio read-through loader in loader.py. One running event loop;
Loader(fetch, size, concurrency), with positive integer limits. Its methods are
synchronous (no await needed to submit work). Keys are arbitrary hashables.

* get(key) returns a NEW asyncio.Future each time. On a cache hit it's already
  successful. Otherwise join that key's current pending job (even if sealed or
  running), or append a new job to the open queue. No automatic flushes.
* invalidate(key) immediately forgets the cached value and detaches any current
  job. Do not drop or cancel its work/waiters; it must never populate the cache
  or disturb a newer job, even if it finishes first. The next miss starts fresh.
* flush() seals the entire open queue NOW. Skip jobs whose waiters are all
  cancelled at that instant (not earlier); forget such jobs. Pack the rest in
  first-request order, greedily starting another batch before exceeding size
  OR repeating a key in a batch. Never combine batches across flushes. After
  sealing, even cancelling ALL waiters must not stop execution or caching.
* Call async fetch(keys) once per batch with a tuple of keys. Start in FIFO
  order across flushes, filling up to concurrency calls at a time and refilling
  as each finishes (no lockstep waves). Fetch returns a dict. Deliver and cache
  successes including None and falsey values; ignore extras. For each missing
  key fail its waiters with KeyError(key). A raised Exception fails the whole
  batch with that same exception object; asyncio.CancelledError from fetch
  instead cancels those waiters. Never cache failures/cancellations. Publish
  results, cache and job cleanup before waiter callbacks can reenter.
* flush returns a fresh asyncio.Future resolving to None once ALL work sealed
  up through that call has settled (even earlier flushes, detached jobs, failures
  and jobs without remaining waiters), NOT waiting for later batches. Already
  done if nothing outstanding. A cancelled waiter or flush future stays cancelled
  and must not affect anything else. No leaked tasks or unhandled loop errors.

Example: get('x'), invalidate('x'), get('x'), flush() fetches two batches,
even for size 10; only the second result may be reused. Keep the API in loader.py.""",
    {
        "loader.py": """import asyncio


class Loader:
    def __init__(self, fetch, size, concurrency):
        self.fetch = fetch
        self.size = size
        self.concurrency = concurrency
        self.pending = {}
        self.cache = {}

    def get(self, key):
        if key not in self.pending:
            self.pending[key] = asyncio.get_running_loop().create_future()
        return self.pending[key]

    def invalidate(self, key):
        self.cache.pop(key, None)

    def flush(self):
        return asyncio.create_task(self._send())

    async def _send(self):
        keys = tuple(self.pending)
        for i in range(0, len(keys), self.size):
            values = await self.fetch(keys[i:i+self.size])
            self.cache.update(values)
            for key in values:
                self.pending.pop(key).set_result(values[key])
""",
    },
    r"""import asyncio
import gc
from loader import Loader


def future(f):
    assert isinstance(f, asyncio.Future)
    return f


def hit(loader, key, value):
    a, b = loader.get(key), loader.get(key)
    assert a is not b
    for f in (a, b):
        assert future(f).done() and f.result() is value


class Backend:
    def __init__(self, size=4, slots=2):
        self.q = asyncio.Queue()
        self.active = self.peak = 0
        self.calls = []
        self.loader = Loader(self.fetch, size, slots)

    async def fetch(self, keys):
        self.calls.append(keys)
        self.active += 1
        self.peak = max(self.peak, self.active)
        gate = asyncio.get_running_loop().create_future()
        self.q.put_nowait((keys, gate))
        try:
            return await gate
        finally:
            self.active -= 1

    async def expect(self, *keys):
        actual, gate = await self.q.get()
        assert actual == keys and type(actual) is tuple, (actual, keys)
        return gate

    def check(self, count, peak):
        assert len(self.calls) == count and self.q.empty(), self.calls
        assert self.active == 0 and self.peak == peak


async def boundaries():
    b = Backend(size=3, slots=1)
    l = b.loader
    assert future(l.flush()).result() is None
    k = (None, 'abc')
    x, y = l.get(k), l.get(k)
    assert future(x) is not future(y) and not x.done()
    x.cancel()
    dead = l.get('dead')
    dead.cancel()
    l.get(None).cancel()
    z = l.get(0)
    for _ in range(4):
        await asyncio.sleep(0)
    assert not b.calls
    revived = l.get(None)  # still ahead of 0, despite a turn with no live waiter
    barrier = future(l.flush())
    # A new open queue must be independent even before dispatch starts.
    fresh = l.get('dead')
    late = l.get(k)
    assert late is not y and not late.done()
    gate = await b.expect(k, None, 0)
    joined = l.get(0)
    y.cancel()
    gate.set_result({k: None, None: False, 0: '', 'dead': 'extra', 'other': 3})
    assert await barrier is None
    assert x.cancelled() and y.cancelled() and dead.cancelled()
    assert late.result() is None and revived.result() is False
    assert z.result() == joined.result() == '' and z is not joined
    hit(l, None, False)
    hit(l, k, None)
    other = l.get('other')
    assert not fresh.done() and not other.done()
    barrier = l.flush()
    (await b.expect('dead', 'other')).set_result({'dead': 7})
    assert await barrier is None and fresh.result() == 7
    assert type(other.exception()) is KeyError and other.exception().args == ('other',)
    l.get('skip').cancel()
    assert l.flush().result() is None
    b.check(2, 1)


async def generations():
    b = Backend(size=4, slots=3)
    l = b.loader
    a, x1, c = map(l.get, 'axc')
    l.invalidate('x')
    x2 = l.get('x')
    d = l.get('d')
    l.invalidate('x')
    x3 = l.get('x')
    f = l.flush()
    first = await b.expect('a', 'x', 'c')
    second = await b.expect('x', 'd')
    third = await b.expect('x')
    l.invalidate('x')
    x4 = l.get('x')
    g = l.flush()
    second.set_result({'x': 2, 'd': 'D'})
    fourth = await b.expect('x')
    assert await x2 == 2 and await d == 'D'
    also = l.get('x')
    assert not also.done() and not g.done() and not f.done()
    val = object()
    fourth.set_result({'x': val})
    assert await x4 is val and await also is val
    assert not g.done()
    hit(l, 'x', val)
    err = RuntimeError('old')
    third.set_exception(err)
    assert (await asyncio.gather(x3, return_exceptions=True))[0] is err
    hit(l, 'x', val)
    first.set_result({'a':1, 'x':1, 'c':3})
    assert await g is None and await f is None
    assert [v.result() for v in (a, x1, c)] == [1,1,3]
    hit(l, 'x', val)
    l.invalidate('x')
    l.invalidate('missing')
    retry = l.get('x')
    assert not retry.done()
    h = l.flush()
    (await b.expect('x')).set_result({'x': 5})
    assert await h is None and retry.result() == 5
    b.check(5, 3)


async def fences():
    b = Backend(size=2)
    l = b.loader
    jobs = list(map(l.get, 'abcde'))
    first = l.flush()
    jobs[4].cancel()  # sealed but not started
    twin = l.flush()
    abandon = l.flush()
    assert len({first, twin, abandon}) == 3
    abandon.cancel()
    more = list(map(l.get, 'fgh'))
    last = l.flush()
    a = await b.expect('a','b')
    c = await b.expect('c','d')
    c.set_exception(asyncio.CancelledError())
    e = await b.expect('e')
    assert not first.done() and not twin.done()
    sentinel = object()
    e.set_result({'e': sentinel})
    f = await b.expect('f','g')
    assert not twin.done() and not last.done()
    a.set_result({'a': 11, 'b': 12})
    h = await b.expect('h')
    assert await first is None and await twin is None and abandon.cancelled()
    assert jobs[0].result() == 11 and jobs[1].result() == 12
    assert all(j.cancelled() for j in jobs[2:])
    hit(l, 'e', sentinel)
    assert not last.done()
    h.set_result({'h': 1})
    assert await more[-1] == 1 and not last.done()
    f.set_result({'f': 2, 'g': 3})
    assert await last is None and [j.result() for j in more] == [2,3,1]
    b.check(5, 2)


async def queued_invalidation():
    b = Backend(size=3, slots=1)
    l = b.loader
    live = l.get('busy')
    first = l.flush()
    busy = await b.expect('busy')
    x = l.get('x')
    middle = l.flush()
    y = l.get('x')
    l.invalidate('x')
    l.get('x').cancel()
    l.invalidate('x')
    fresh = l.get('x')
    final = l.flush()
    busy.set_result({'busy': 1})
    old = await b.expect('x')
    assert await first is None and live.result() == 1
    assert not middle.done()
    old.set_result({'x': 'stale'})
    new = await b.expect('x')
    assert await middle is None and x.result() == y.result() == 'stale'
    late = l.get('x')
    assert not any(f.done() for f in (late, fresh, final))
    new.set_result({'x': 'current'})
    assert await final is None and late.result() == fresh.result() == 'current'
    b.check(3, 1)


async def errors():
    b = Backend(size=2, slots=1)
    l = b.loader
    key = ('a', 3)
    a, x, y = l.get(key), l.get('x'), l.get('x')
    seen = []
    a.add_done_callback(lambda _: seen.extend([l.get(key), l.get('x')]))
    only = l.flush()
    gate = await b.expect(key, 'x')
    only.cancel()
    await asyncio.sleep(0)
    assert not gate.done()
    exc = LookupError('down')
    gate.set_exception(exc)
    results = await asyncio.gather(a, x, y, return_exceptions=True)
    assert all(r is exc for r in results) and only.cancelled()
    assert len(seen) == 2 and not any(v.done() for v in seen)
    join = l.get(key)
    again = l.flush()
    on_hit = []
    seen[1].add_done_callback(lambda _: on_hit.append(l.get('x').result()))
    val = object()
    (await b.expect(key, 'x')).set_result({'x':val})
    assert await again is None
    await asyncio.sleep(0)
    assert on_hit == [val]
    for j in (seen[0], join):
        assert type(j.exception()) is KeyError and j.exception().args == (key,)
    retry = l.get(key)
    fence = l.flush()
    (await b.expect(key)).cancel()
    assert await fence is None and retry.cancelled()
    retry = l.get(key)
    fence = l.flush()
    (await b.expect(key)).set_result({key: 0})
    assert await fence is None and retry.result() == 0
    b.check(4, 1)


async def main():
    loop = asyncio.get_running_loop()
    errors_seen = []
    loop.set_exception_handler(lambda loop, context: errors_seen.append(context))
    tasks = asyncio.all_tasks()
    for test in (boundaries, generations, fences, queued_invalidation, errors):
        await test()
    for _ in range(5):
        await asyncio.sleep(0)
    gc.collect()
    assert not errors_seen, errors_seen
    assert not (asyncio.all_tasks() - tasks)


asyncio.run(asyncio.wait_for(main(), 6))
""",
)

TASKS["overprint"] = (
    """Repair layers(rectangles) in solution.py for the print estimator. Each
(x0,y0,x1,y1) is a pass of ink on [x0,x1) x [y0,y1). Coordinates are Python
integers (can be negative or hundreds of bits). Ignore zero width or height;
raise ValueError on either reversed axis even if the other is degenerate.
The input is a one-pass iterable; duplicate passes count separately.

Return ((area, perimeter), (area, perimeter)) for two regions: depth EXACTLY
one and depth AT LEAST two, in that order. Use exact integers. Perimeter is
total edge length separating membership from non-membership in that region,
including holes. Count a shared boundary between regions once for EACH; point
contacts contribute nothing. At a shared coordinate compare the actual two
sides, not intermediate states as individual passes start/end. A jump from
zero to two contributes only to the second perimeter. Empty regions give (0,0).
For [(0,0,3,2),(1,0,4,2)] return ((4,12),(4,8)).

Use O(n log n) time and O(n) space for up to 30,000 passes. There may be
quadratically many intersections and distinct compressed grid cells. Do not
rasterize the sheet or enumerate all overlapping pairs.""",
    """def layers(rectangles):
    area = perimeter = 0
    for left, bottom, right, top in set(rectangles):
        w, h = right - left, top - bottom
        area += w * h
        perimeter += 2 * (w + h)
    return (area, perimeter), (0, 0)
""",
    """from solution import layers
from random import Random
from itertools import pairwise


def brute(rs):
    xs = sorted({x for a,b,c,d in rs for x in (a,c)})
    ys = sorted({y for a,b,c,d in rs for y in (b,d)})
    area, edge = [0,0,0], [0,0,0]
    cells = {}
    for i,(x,X) in enumerate(pairwise(xs)):
        for j,(y,Y) in enumerate(pairwise(ys)):
            k = min(2, sum(a<=x<c and b<=y<d for a,b,c,d in rs))
            cells[i,j] = k
            area[k] += (X-x)*(Y-y)
    for (i,j), k in cells.items():
        for sign in (-1,1):
            if k != cells.get((i+sign,j)):
                edge[k] += ys[j+1]-ys[j]
            if k != cells.get((i,j+sign)):
                edge[k] += xs[i+1]-xs[i]
    return ((area[1],edge[1]), (area[2],edge[2]))


def check(rs, want=None):
    if want is None:
        want = brute(rs)
    got = layers(iter(rs))
    assert got == want and all(type(x) is int for p in got for x in p), (rs[:12],want,got)


check([])
box = (-3,-2,5,9)
check([box]*2)
check([box]*5 + [(0,1,2,3)])
for bad in [(0,1,-1,2), (1,2,2,1), (3,0,3,-1), (3,1,0,1)]:
    try:
        layers(iter([box,box,bad]))
    except ValueError:
        continue
    raise AssertionError(bad)
check([(0,0,0,3),(0,3,4,3)])
check([box, (0,1,2,3),(-1,0,4,7)])
check([(0,0,2,1)]*2 + [(2,0,4,1)]*3 + [(4,1,6,2)])
check([(0,0,1,4),(1,1,3,5), (0,2,1,5),(1,0,2,2),(1,2,2,3)])
check([(1,1,7,2),(2,2,3,5),(5,2,6,5),(1,5,7,6)]*2)
check([(-9,-9,9,9)] + [(-9,i,9,i+1) for i in range(-9,9)])

r = Random(706)
for _ in range(420):
    scale = r.choice([1,1,1,10**71])
    coords = [-3*scale,-2*scale,0,1,3,4,4+scale,9*scale]
    rs = []
    for j in range(r.randrange(1,24)):
        a,c = sorted(r.choices(coords,k=2))
        b,d = sorted(r.choices(coords,k=2))
        rs.extend([(a,b,c,d)] * r.choice([1,1,1,2,3]))
    r.shuffle(rs)
    check(rs)

# Cross-hatch: every vertical/horizontal pair intersects. The outside edge of
# the sheet also contributes where a singly-covered strip reaches it.
n,m = 13001,11713
W,H = 10**19,10**18
xs = [(i*23,i*23+1+i%21) for i in range(1,n+1)]
ys = [(i*31,i*31+3+i%26) for i in range(1,m+1)]
x = sum(b-a for a,b in xs)
y = sum(b-a for a,b in ys)
rs = [(a,0,b,H) for a,b in xs] + [(0,a,W,b) for a,b in ys]
r.shuffle(rs)
check(rs, ((x*(H-y)+y*(W-x), 2*(n*H+m*W+x+y)), (x*y, 2*(n*y+m*x))))

# Strictly increasing lower and upper corners: double coverage is the union
# of adjacent intersections. Both unions are orthogonally convex, with no
# shared boundary of positive length. Each new rectangle overlaps the prior
# union in exactly its overlap with its immediate predecessor.
def staircase(rs):
    area = 0
    prev = None
    for a,b,c,d in rs:
        area += (c-a)*(d-b)
        if prev:
            area -= (prev[2]-a)*(prev[3]-b)
        prev = a,b,c,d
    return area, 2*(c-rs[0][0]+d-rs[0][1])


rs = [(7*i,11*i, 130003+9*i, 113771+15*i) for i in range(25000)]
a,p = staircase(rs)
b,q = staircase([(v[0],v[1],u[2],u[3]) for u,v in pairwise(rs)])
r.shuffle(rs)
check(rs, ((a-b,p+q),(b,q)))
""",
)

TASKS["agenda"] = (
    """Repair the on-call calendar across wall.py, shifts.py and staffing.py.
Keep the Rule constructor/fields and the three public functions. Use stdlib
zoneinfo with installed IANA data. All inputs valid; no mutation. All intervals
half-open. UTC datetimes in and out have tzinfo=datetime.timezone.utc.

1. instants(zone, local) takes an IANA key string and a naive wall datetime.
Return a sorted tuple of distinct UTC datetimes. A repeated wall time yields
BOTH instants (ignore input fold). For a nonexistent time move it FORWARD by
the size of the offset jump, preserving its position within the gap; don't
clamp to the transition. Jumps needn't be an hour or even less than a day.

2. shifts(rule, lo, hi) returns a sorted list of (start, end, nominal_date) for
all occurrences overlapping UTC window [lo,hi). Return full, not clipped,
intervals. Nominal dates start on or after rule.first (a date). Take selected
weekdays (distinct tuple entries, Monday=0) in chronological order in the week
containing first and every rule.every weeks thereafter (weeks start Monday).
Count only selected dates >= first. rule.count limits the number of nominal
dates (None = unbounded), BEFORE overrides and time zone resolution.

Use the naive rule.at time on each nominal date. rule.moves maps nominal dates
to None (cancel) or replacement naive local datetimes in the same zone. Ignore
keys that aren't nominal dates. Apply once, not recursively, even for moves
across years or into/out of the query. Resolve the resulting start via instants;
add rule.minutes of elapsed time in UTC to each start. Keep collisions, even
identical intervals. The returned date always identifies the original slot.

3. coverage(rules, blackouts, lo, hi, minimum) takes one-pass iterables of Rule
and (owner, UTC_start, UTC_end) respectively. Within the window an owner (a str)
is available when at least one of their shifts is active and NONE of their
blackouts is active. Return a chronological list of (UTC_start, UTC_end, tuple
of sorted distinct available owners), clipped to the window. Emit maximal
positive-length intervals of CONSTANT available set with at least minimum
owners; merge adjacent identical sets even across simultaneous handoffs.

Dates are in 1800..2400; every and minimum positive integers, minutes an
integer in 1..10080, count a nonnegative integer or None. Weekdays are nonempty;
lo <= hi; blackout start < end. Handle seconds/microseconds,
empty windows and overlapping blackouts. Seek by calendar arithmetic: a narrow
query over 2,000 old rules must not scan intervening dates or occurrences.
Sweep changes rather than sampling time or rescanning shifts for each boundary.""",
    {
        "wall.py": """from datetime import timezone
from zoneinfo import ZoneInfo


def instants(zone, local):
    aware = local.replace(tzinfo=ZoneInfo(zone))
    return (aware.astimezone(timezone.utc),)
""",
        "shifts.py": """from dataclasses import dataclass, field
from datetime import date, datetime, time, timedelta
from wall import instants


@dataclass
class Rule:
    owner: str
    zone: str
    first: date
    weekdays: tuple[int, ...]
    every: int
    at: time
    minutes: int
    count: int | None = None
    moves: dict[date, datetime | None] = field(default_factory=dict)


def shifts(rule, lo, hi):
    result = []
    day = lo.date()
    while day <= hi.date():
        if day >= rule.first and day.weekday() in rule.weekdays:
            wall = datetime.combine(day, rule.at)
            for start in instants(rule.zone, wall):
                if lo <= start < hi:
                    result.append((start, start + timedelta(minutes=rule.minutes), day))
        day += timedelta(days=1)
    return result
""",
        "staffing.py": """from shifts import shifts


def coverage(rules, blackouts, lo, hi, minimum):
    spans = []
    for rule in rules:
        for start, end, _ in shifts(rule, lo, hi):
            spans.append((start, end, (rule.owner,)))
    return sorted(spans)
""",
    },
    """from datetime import date as D, time as T, datetime as DT, timezone, timedelta as TD
from zoneinfo import ZoneInfo
from copy import deepcopy
from random import Random
from wall import instants
from shifts import Rule, shifts
from staffing import coverage

UTC = timezone.utc
DAY = TD(days=1)
US = TD(microseconds=1)
NY = 'America/New_York'
LH = 'Australia/Lord_Howe'
AP = 'Pacific/Apia'


def u(*args):
    return DT(*args, tzinfo=UTC)


for zone, local, want in [
    (NY, DT(2023,11,5,1,7,5,6), (u(2023,11,5,5,7,5,6),u(2023,11,5,6,7,5,6))),
    (NY, DT(2024,3,10,2,46,0,7), (u(2024,3,10,7,46,0,7),)),
    (NY, DT(2024,3,10,3), (u(2024,3,10,7),)),
    (LH, DT(2024,4,7,1,30), (u(2024,4,6,14,30),u(2024,4,6,15))),
    (LH, DT(2023,10,1,2,20), (u(2023,9,30,15,50),)),
    (AP, DT(2011,12,30,11,5), (u(2011,12,30,21,5),)),
    ('Asia/Kathmandu', DT(1986,1,1,0,10), (u(1985,12,31,18,40),)),
]:
    for fold in [0,1]:
        got = instants(zone, local.replace(fold=fold))
        assert got == want and all(x.tzinfo is UTC for x in got), (local,got,want)


def nominal(rule, last):
    # Slow date-by-date oracle for small calendars.
    day = rule.first
    left = rule.count
    while day <= last and left != 0:
        weeks = (day.toordinal()-1)//7 - (rule.first.toordinal()-1)//7
        if weeks % rule.every == 0 and day.weekday() in rule.weekdays:
            yield day
            if left is not None:
                left -= 1
        day += DAY


def expand(rule, lo, hi):
    if lo >= hi:
        return []
    out = []
    zone = ZoneInfo(rule.zone)
    last = max([hi.date()+2*DAY, *rule.moves])
    for d in nominal(rule, last):
        t = rule.moves.get(d, DT.combine(d,rule.at))
        if t is None:
            continue
        # Candidate UTC offsets on either side, verified in the UTC -> local direction.
        offsets = {(t + k*DAY).replace(tzinfo=zone).utcoffset() for k in [-2,0,2]}
        candidates = [(t-o).replace(tzinfo=UTC) for o in offsets]
        valid = [x for x in candidates if x.astimezone(zone).replace(tzinfo=None) == t]
        for a in valid or [max(candidates)]:
            b = a + TD(minutes=rule.minutes)
            if a < hi and b > lo:
                out.append((a,b,d))
    return sorted(out)


def compare(rules, off, lo, hi, minimum):
    backup = deepcopy((rules, off))
    busy = []
    for rule in rules:
        want = expand(rule, lo, hi)
        got = shifts(rule, lo, hi)
        assert got == want, (rule,lo,hi,got,want)
        assert all(a.tzinfo is b.tzinfo is UTC for a,b,_ in got)
        busy.extend((rule.owner,a,b) for a,b,_ in want)
    points = sorted({lo,hi} | {t for _,a,b in busy+off for t in (a,b) if lo<t<hi})
    out = []
    for a,b in zip(points,points[1:]):
        def active(rows):
            return {k for k,x,y in rows if x <= a < y}
        names = tuple(sorted(active(busy)-active(off)))
        if len(names) >= minimum:
            if out and out[-1][1:] == (a,names):
                a = out.pop()[0]
            out.append((a,b,names))
    got = coverage(iter(rules), iter(off), lo, hi, minimum)
    assert got == out and all(a.tzinfo is b.tzinfo is UTC for a,b,_ in got), (got,out)
    assert (rules,off) == backup


# Friday was skipped in Apia. Both slots survive, with the same UTC interval.
r = Rule('A', AP, D(2011,12,30), (5,4), 1, T(11,5), 1440, 2)
compare([r], [], u(2011,12,31), u(2012,1,1), 1)
# Moves from outside the query, collisions, a non-slot, and a cancelled slot
# still consuming the finite count. First week is partial.
r = Rule('b', NY, D(2023,10,4), (6,0,3), 2, T(1,30), 90, 8, {
    D(2023,10,2): DT(2023,11,5,0), D(2023,10,5): DT(2023,11,5,1,30),
    D(2023,10,8): None, D(2023,10,12): DT(2023,11,5,8),
    D(2023,11,2): DT(2023,11,5,1,30), D(2023,11,5): DT(2023,10,8,7),
    D(2023,11,13): DT(2023,11,5,2)})
lo, hi = u(2023,11,5,5,30), u(2023,11,5,8)
s = Rule('a', 'UTC', lo.date(), (6,), 1, T(4), 300)
t = Rule('b', NY, lo.date(), (6,), 1, T(1,30), 60)
off = [('a',lo+US,hi-US), ('a',lo,lo+2*US), ('z',lo,hi),
       ('b',lo+TD(hours=1),lo+TD(hours=1,minutes=3))]
for bounds in [(lo,hi), (lo,lo), (hi,hi+US), (lo-US,lo), (lo-DAY*40,hi+DAY*30)]:
    for m in (1,2,3):
        compare([r,t,s],off,*bounds,m)
compare([t], [], lo, hi, 1)
compare([], off, lo, hi, 1)

rng = Random(7301)
for i in range(65):
    lo = rng.choice([u(2023,11,5),u(2024,3,10),u(2024,4,6),u(2024,2,29)])
    hi = lo + TD(days=rng.randint(1,11), microseconds=i)
    rules = []
    off = []
    for j in range(8):
        name = rng.choice(['', 'A', '二', 'AA'])
        zone = rng.choice([NY,LH,'Asia/Kolkata','UTC','Pacific/Kiritimati'])
        first = lo.date()-DAY*rng.randrange(-3,55)
        rule = Rule(name,zone,first,tuple(rng.sample(range(7), rng.randint(1,7))),
                    rng.randint(1,4), T(rng.randrange(4),45,1,i),
                    rng.choice([1,90,1440,10080]), rng.choice([None,0,5,19,60]))
        for d in nominal(rule,hi.date()+25*DAY):
            if rng.randrange(5)==0:
                rule.moves[d] = rng.choice([None, DT.combine(lo.date(), T(1,32)),
                                            DT.combine(hi.date(), T(5))])
        rules.append(rule)
        start = lo+TD(hours=rng.randint(-6,22),microseconds=j)
        off.append((name,start,start+TD(hours=rng.randint(1,48))))
    compare(rules,off,lo,hi,rng.randint(1,4))

# Distant window: daily finite counts, overrides from both directions, and
# out-of-count moves. Thousands of overlapping shifts but few distinct owners.
lo = u(2333,4,7)
hi = lo + DAY
first = D(1811,7,4)
rank = (lo.date()-first).days
days = tuple(range(7))
rules = []
for i in range(2000):
    dt = DT.combine(lo.date(), T(4,0,0,i))
    rules.append(Rule('past', 'UTC', first, days, 1, T(12), 60, rank, {
        first: dt, lo.date(): dt.replace(hour=20)}))
rules.append(Rule('future','UTC',first,days,1,T(14),30,None,{
    D(2390,4,7): DT(2333,4,7,1), lo.date():None}))
rules.append(Rule('today','UTC',first,days,1,T(6),120,rank+1))
assert shifts(rules[0],lo,hi) == [(lo+TD(hours=4),lo+TD(hours=5),first)]
assert shifts(rules[-2],lo,hi) == [(lo+TD(hours=1),lo+TD(minutes=90),D(2390,4,7))]
assert coverage(iter(rules),iter([]),lo,hi,1) == [
    (lo+TD(hours=1),lo+TD(minutes=90),('future',)),
    (lo+TD(hours=4),lo+TD(hours=5,microseconds=1999),('past',)),
    (lo+TD(hours=6),lo+TD(hours=8),('today',))]
""",
)
