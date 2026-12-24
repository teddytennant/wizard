from copy import deepcopy
from random import Random
from stores import runs
from prep import plan


# Small acyclic books use ascending labels from finished dishes to supplies.
# Track individual units, including each distinct unit in a batch overrun.
def check(orders, book, pantry):
    original = deepcopy((orders, book, pantry))
    requests = orders[:]
    expected = []
    for item in sorted(book):
        size, life, lead, parts = book[item]
        stock = pantry.get(item, [])
        dates = [end for end, qty in stock for _ in range(qty)]
        needs = [(d, n) for key, d, n in requests if key == item]
        batches = {}
        for day, qty in sorted(needs):
            dates = sorted((e for e in dates if e >= day), reverse=True)
            for _ in range(qty):
                if not dates:
                    dates = [day+life-1]*size
                    batches[day] = batches.get(day, 0)+1
                dates.pop()
        assert runs(iter(needs), stock, size, life) == list(batches.items()), (needs, stock)
        for day, count in batches.items():
            start = day
            for _ in range(lead):
                start -= 1
                if start%7 == 6:
                    start -= 1
            expected.append((start, day, item, count))
            requests.extend((part, start, count*n) for part, n in parts.items())
    got = plan(iter(orders), book, pantry)
    assert got == sorted(expected), (original, got, expected)
    assert original == (orders, book, pantry)


check([], {}, {})
check([('a', 7, 1), ('b', 5, 2), ('c', 5, 2)],
      {'c': (5, 2, 8, {}), 'a': (1, 1, 1, {'c': 2}), 'b': (3, 1, 0, {'c': 1})}, {})
check([('a', d, 1) for d in (9, 6, 8, 7, 5)], {'a': (2, 2, 0, {})},
      {'a': [(6, 1), (5, 1), (4, 8)]})
r = Random(701)
for _ in range(260):
    items = 'abcdef'
    book = {k: (r.randint(1, 6), r.randint(1, 7), r.randrange(10),
                {p: r.randint(1, 3) for p in items if p > k and r.random() < .45})
            for k in reversed(items)}
    pantry = {k: [(r.randint(-15, 12), r.randint(1, 8)) for i in range(r.randrange(5))]
              for k in items}
    orders = [(r.choice(items), r.randint(-9, 16), r.randint(1, 15)) for i in range(22)]
    check(orders, book, pantry)

book = {x: (1, 1, 0, {y: 1}) for x, y in zip('abcd', 'bcbd')}
book['e'] = (1, 1, 0, {})
assert plan([('e', 6, 2)], book, {}) == [(6, 6, 'e', 2)]
for x in 'ad':
    try:
        plan([('e', 0, 2), (x, 0, 1)], book, {x: [(1, 10)]})
    except ValueError:
        continue
    raise AssertionError(x)

n = 20000
huge = 10**18
assert runs(((i, 1) for i in range(n)), [(n+i, 1) for i in reversed(range(n))], 2, 1) == []
book = {str(i): (1, 1, 6*huge, {str(i+1): 1} if i+1 < n else {}) for i in range(n)}
assert plan([('0', 0, huge)], book, {}) == [
    (-7*i*huge, -7*(i-1)*huge, str(i-1), huge) for i in range(n, 0, -1)]
open("_passed", "w").close()
