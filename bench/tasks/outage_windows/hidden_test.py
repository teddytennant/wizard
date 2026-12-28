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

from itertools import groupby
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
open("_passed", "w").close()
