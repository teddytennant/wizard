import sys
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

from royalties import Royalties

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
open("_passed", "w").close()
