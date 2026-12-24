from market import Book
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
open("_passed", "w").close()
