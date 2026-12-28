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

from tape import Tape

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
open("_passed", "w").close()
