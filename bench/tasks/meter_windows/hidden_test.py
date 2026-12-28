from fractions import Fraction
from random import Random
from dial import spans
from billing import bill


def check(log, m, rates, lo, hi):
    points = {}
    for t, rev, x in sorted(log, key=lambda row: row[1]):
        points[t] = x
    live = sorted(t for t in points if points[t] is not None)
    expected = []
    totals = {}
    for a, b in zip(live, live[1:]):
        x, y = points[a], points[b]
        if y < x and (4*x < 3*m or 4*y >= m):
            continue
        u = (y-x) % m
        expected.append((a, b, u))
        for tick in range(max(a, lo), min(b, hi)):
            row = max(((t, i, k) for i, (t, k) in enumerate(rates) if t <= tick), default=None)
            if row:
                k = row[2]
                count, used = totals.get(k, (0, 0))
                step = Fraction(u, b-a)
                delta = round(step*(tick+1-a)) - round(step*(tick-a))
                totals[k] = count+1, used+delta
    assert spans(iter(log), m) == expected, log
    got = bill(iter(log), m, iter(rates), lo, hi)
    assert got == totals, (log, rates, lo, hi, got, totals)


check([(0, 0, 5), (1, 0, 4)], 8, [], 0, 1)
check([(t, 0, x) for t, x in enumerate([6, 1, 6, 2, 5, 0, 0])], 8, [(0, '')], 0, 9)
for i in range(8):
    check([(8, 1, 7), (0, 0, 3), (4, 3, 5), (4, 3, None), (4, 1, 6)], 8,
          [(0, 'x'), (3, 'y'), (6, 'x')], i, i+1)
r = Random(635)
for _ in range(450):
    m = r.choice([4, 100, 10**18])
    log = [(r.randrange(-9, 11), r.randrange(3), r.choice([None, r.randrange(m), 0]))
           for i in range(r.randrange(45))]
    rates = [(r.randrange(-9, 11), r.choice('abc')) for i in range(r.randrange(20))]
    check(log, m, rates, *sorted(r.choices(range(-12, 13), k=2)))

n, d = 50000, 10**12
log = ((i*d, 1, 3*i) for i in range(n+1))
rates = ((i*d+d//2, str(i%2)) for i in reversed(range(n)))
assert bill(log, 10**18, rates, 0, n*d) == {
    '0': (n//2*d, 3*n//2), '1': (n//2*d-d//2, 3*n//2-2)}
open("_passed", "w").close()
