from random import Random
from hub import charge
from quotes import index


def check(legs, ready, hubs):
    result = [None]*len(legs)
    for i in sorted(range(len(legs)), key=lambda j: legs[j][3]):
        a, b, dep, arr, line, price = legs[i]
        options = []
        if a == 'A' and dep >= ready:
            options.append((price, 1, 0, None))
        for j, prev in enumerate(legs):
            delay, limit, fee = hubs[a]
            if prev[4] == line:
                delay = fee = 0
            valid = prev[1] == a and prev[3]+delay <= dep < prev[3]+limit
            assert charge(prev, legs[i], hubs) == (fee if valid else None), (prev, legs[i], hubs)
            if valid and result[j]:
                cost, count, _ = result[j]
                options.append((cost+price+fee, count+1, -prev[3], j))
        if options:
            total, n, _, via = min(options)
            result[i] = total, n, via
    copy = legs[:], hubs.copy()
    got = index(legs, 'A', ready, hubs)
    assert got == result and copy == (legs, hubs), (legs, hubs, got, result)


arrivals = [('A', 'B', 0, t, 'x', 1) for t in (2, 4, 4)]
check([], 0, {})
check(arrivals + [('B', 'C', t, t+1, c, 0) for c in 'xy' for t in range(2, 10)],
      0, dict.fromkeys('ABC', (2, 5, 6)))
r = Random(419)
for _ in range(300):
    hubs = {a: (r.randrange(5), r.randrange(10), r.randrange(4)) for a in 'ABC'}
    legs = []
    for i in range(r.randrange(45)):
        t = r.randrange(-4, 16)
        legs.append((*r.choices('ABC', k=2), t, t+r.randint(1, 5), r.choice('xyz'), r.randrange(4)))
    check(legs, r.randrange(-5, 3), hubs)

n = 32000
legs = [('A', 'B', i, i+1, str(i), i) for i in range(n)]
legs += [('B', 'C', n+i, n+i+1, 'air', 7) for i in range(n)]
answer = index(legs, 'A', 0, dict.fromkeys('ABC', (0, n, 3)))
assert answer[n:] == [(10+i, 2, i) for i in range(n)]
open("_passed", "w").close()
