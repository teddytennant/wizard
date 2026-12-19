"""Project repairs for better.py. Supply the matching RULES in AGENTS.md only."""

TASKS = {}
RULES = {}

RULES["meter_windows"] = """\
- At one timestamp use the highest revision, last arrival on ties. Drop winning voids before pairing adjacent readings.
- A drop from [3M/4, M) into [0, M/4) is one wrap (M = modulus). Any other drop is a reset; discard just that span.
- Interpolate cumulative usage since the left reading, rounding to nearest whole unit, ties to even. Charge differences of these rounded totals, never round slices independently.
"""

TASKS["meter_windows"] = (
    """Repair utility settlement in dial.py and billing.py. Follow the repo
conventions in AGENTS.md. Run billing.py. Inputs are valid, unsorted, one-pass
iterables. Times are signed integer ticks, possibly billions of ticks apart.

spans(readings, modulus) takes (time, revision, value) rows. Revisions are
integers; value is a dial position in range(modulus) or None for a void.
modulus is a positive multiple of four up to 10**18. Return a chronological
list of (start, end, units) for consecutive usable readings, including zero
usage. Don't extrapolate or bridge a reset.

bill(readings, modulus, changes, lo, hi) reports just [lo,hi), lo <= hi.
Each (time, band) change takes effect at that tick until replaced, last input
wins simultaneous changes. No coverage before the first change. Where both
meter and band have coverage, apportion usage uniformly over time. Return a
dict mapping each covered band (string) to (total ticks, total units), even
if units are zero. Adjacent reports must add up exactly. Handle 100k rows of
each kind in near-linear time after sorting, without expanding ticks.""",
    {
        "dial.py": """def spans(readings, modulus):
    points = sorted((t, x) for t, _, x in readings if x is not None)
    return [(a, b, (y-x) % modulus) for (a, x), (b, y) in zip(points, points[1:])]
""",
        "billing.py": """from dial import spans


def bill(readings, modulus, changes, lo, hi):
    bands = dict(changes)
    totals = {}
    for a, b, units in spans(readings, modulus):
        if lo <= a < hi:
            start = max((t for t in bands if t <= a), default=None)
            if start is not None:
                totals[bands[start]] = b-a, units
    return totals


if __name__ == '__main__':
    log = [(0, 1, 4), (12, 1, 28)]
    assert bill(log, 100, [(0, 'A'), (4, 'B')], 2, 7) == {'A': (2, 4), 'B': (3, 6)}
""",
    },
    r"""from fractions import Fraction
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
""",
)

RULES["freight_quotes"] = """\
- Through freight (same carrier) needs neither handling time nor a handling fee. Storage limits still apply.
- Departures must be at or after handling finishes but strictly before arrival plus the storage limit.
- For tied quotes prefer the most recent inbound arrival, then the lower inbound leg ID.
"""

TASKS["freight_quotes"] = (
    """Repair connection pricing and the freight desk's itinerary index in
hub.py and quotes.py. Follow the repo conventions in AGENTS.md. Run quotes.py.
Legs are (origin, destination, departure, arrival, carrier, fare) tuples.
Station and carrier codes are strings. Integer minutes on one timeline,
departure < arrival. handling maps each station to (handling minutes, storage
limit in minutes, handling fee). All durations and costs are nonnegative ints.

hub.charge(inbound, outbound, handling) returns the transfer fee, or None
if stations don't match or the connection isn't legal. Handling and storage
both start on arrival at the connecting station.

quotes.index(legs, origin, ready, handling) returns a list in input order.
For EACH leg find the best itinerary ending with that exact leg, starting
at origin no earlier than ready. First boarding has no fee or time limit;
later boardings require legal connections. Revisits allowed. Minimize total
fare plus fees, then number of legs, then apply the repo's quote tie-break.
Return (total cost, leg count, preceding leg ID or None) per leg, or None if
unreachable. IDs index the unsorted input list from zero. Don't mutate inputs.
Handle up to 100k legs in near-linear time and space (log factors OK), even
at a busy hub with billions of possible connections.""",
    {
        "hub.py": """def charge(inbound, outbound, handling):
    if inbound[1] != outbound[0]:
        return None
    delay, limit, fee = handling[outbound[0]]
    if delay <= outbound[2] - inbound[3] <= limit:
        return fee
""",
        "quotes.py": """from hub import charge


def index(legs, origin, ready, handling):
    quotes = []
    for leg in legs:
        choices = []
        if leg[0] == origin and leg[2] >= ready:
            choices.append((leg[5], 1, None))
        for i, quote in enumerate(quotes):
            fee = charge(legs[i], leg, handling)
            if quote and fee is not None:
                choices.append((quote[0]+fee+leg[5], quote[1]+1, i))
        quotes.append(min(choices, default=None))
    return quotes


if __name__ == '__main__':
    legs = [('B', 'C', 8, 12, 'X', 1), ('A', 'B', 0, 4, 'Y', 3)]
    assert index(legs, 'A', 0, dict.fromkeys('ABC', (2, 10, 5)))[0] == (9, 2, 1)
""",
    },
    r"""from random import Random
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
""",
)

RULES["stencil_press"] = """\
- Film travels bottom row first. Within each byte bit 0 is leftmost; unused bits at the right edge must be zero.
- The writer minimizes bytes per row. On ties prefer the longer uncompressed span at the first differing packet.
- Placement coordinates locate the registration pin at the original top-left pixel. Rotate around that pin, not the center of the stencil.
"""

TASKS["stencil_press"] = (
    r"""Repair the stencil editor in film.py and press.py. Follow the repo
conventions in AGENTS.md. Run press.py. Coordinates start at top left; x grows
right and y down. In memory, images are nonempty lists of equal-length,
nonempty bytes rows, top down, one byte (0 or 1) per pixel.

film.write(rows) returns compressed bytes. Pack each row to whole bytes, then
packetize separately. A control byte c < 128 introduces c+1 literal bytes;
c > 128 repeats the next byte 257-c times. Control 128 ends each row (even
the last). film.read(width, height, data) reverses this. Accept nonoptimal
packets too. Raise ValueError on malformed bytes: short or long rows, bad
padding, missing payloads or terminators, extra data, etc.

press.expose(width, height, layers) starts with a zero sheet. Consume a
one-pass iterable of (w, h, data, x, y, turns, mode) layers in order. Decode
each film even if clipped away. Place it with turns clockwise quarter turns
(0..3). Clip to the sheet. A source 1 sets, clears or toggles the target for
mode 'ink', 'erase' or 'xor'; a 0 never changes it. Return compressed sheet
bytes. All inputs except film data are valid. Dimensions 1..32768, signed
integer positions. Support a million pixels total, including wide solid rows.""",
    {
        "film.py": r"""def write(rows):
    out = bytearray()
    for row in rows:
        packed = bytes(sum(bit << (7-i) for i, bit in enumerate(row[j:j+8]))
                       for j in range(0, len(row), 8))
        out.append(len(packed)-1)
        out.extend(packed)
        out.append(128)
    return bytes(out)


def read(width, height, data):
    rows = []
    p = 0
    for _ in range(height):
        raw = bytearray()
        while data[p] != 128:
            n = data[p]+1
            raw.extend(data[p+1:p+1+n])
            p += n+1
        p += 1
        rows.append(bytes(x >> i & 1 for x in raw for i in reversed(range(8)))[:width])
    return rows
""",
        "press.py": r"""from film import read, write


def expose(width, height, layers):
    sheet = [bytearray(width) for _ in range(height)]
    for w, h, data, x, y, turns, mode in layers:
        for j, row in enumerate(read(w, h, data)):
            sheet[y+j][x:x+w] = row
    return write(sheet)


if __name__ == '__main__':
    dot = write([b'\1'])
    stamp = (1, 1, dot, 0, 0, 0, 'xor')
    assert expose(1, 1, [stamp, stamp]) == write([b'\0'])
""",
    },
    r"""from itertools import product
from random import Random
from film import read, write
from press import expose


def packet(raw):
    # Enumerate packetizations on small rows; compare whole plans.
    if not raw:
        yield (), b'\x80'
    for n in range(1, len(raw)+1):
        for tail, data in packet(raw[n:]):
            yield (-n,)+tail, bytes([n-1])+raw[:n]+data
            if n >= 2 and len(set(raw[:n])) == 1:
                yield (-n,)+tail, bytes([257-n])+raw[:1]+data


def best(raw):
    return min(packet(raw), key=lambda p: (len(p[1]), p[0]))[1]


for size in range(1, 8):
    for values in product((128, 255), repeat=size):
        raw = bytes(values)
        row = bytes((v >> i) & 1 for v in values for i in range(8))
        assert write([row]) == best(raw), raw
        assert read(8*size, 1, bytes([size-1])+raw+b'\x80') == [row]
        assert read(8*size, 1, best(raw)) == [row]

assert read(9, 1, bytes([0, 1, 0, 0, 128])) == [b'\1'+bytes(8)]
for bad in ([], [128], [0], [0, 1], [0, 1, 128], [0, 2, 128, 128], [255],
            [0, 1, 0, 2, 128], [1, 0, 128, 128], [0, 0, 128, 0], [255, 0, 128, 0]):
    for fn, args in [(read, (9, 1, bytes(bad))),
                     (expose, (1, 1, [(9, 1, bytes(bad), -10, 20, 1, 'ink')]))]:
        try:
            fn(*args)
        except ValueError:
            continue
        raise AssertionError((fn, bad))

r = Random(818)
for _ in range(140):
    width, height = r.randint(4, 26), r.randint(3, 16)
    screen = [0]*height
    layers = []
    for i in range(10):
        w, h = r.randint(1, 22), r.randint(1, 11)
        rows = [r.getrandbits(w) for _ in range(h)]
        data = b''.join(best(row.to_bytes((w+7)//8, 'little')) for row in reversed(rows))
        x, y = r.randint(-2, width+1), r.randint(-2, height+1)
        k, mode = r.randrange(4), r.choice(['ink', 'erase', 'xor'])
        layers.append((w, h, data, x, y, k, mode))
        for a in range(width):
            for b in range(height):
                dx, dy = a-x, b-y
                u, v = [(dx,dy), (dy,-dx), (-dx,-dy), (-dy,dx)][k]
                if 0 <= u < w and 0 <= v < h and rows[v] >> u & 1:
                    mask = 1 << a
                    screen[b] = {'ink': screen[b] | mask, 'erase': screen[b] & ~mask,
                                 'xor': screen[b] ^ mask}[mode]
    expected = b''.join(best(row.to_bytes((width+7)//8, 'little')) for row in reversed(screen))
    assert expose(width, height, iter(layers)) == expected, layers

# A full-length literal followed by one more byte, and a run split at the cap.
row = bytes((x >> i) & 1 for x in range(129) for i in range(8))
assert write([row]) == bytes([127, *range(128), 0, 128, 128])
assert write([bytes(129*8)]) == bytes([129, 0, 0, 0, 128])
solid = (bytes([129, 255])*32+b'\x80')*16
rows = [b'\1'*32768]*16
assert write(rows) == solid and read(32768, 16, solid) == rows
""",
)

RULES["kitchen_runs"] = """\
- Issue stock by earliest use-by date first, regardless of source. Never open a new batch while usable stock remains.
- Use-by dates are inclusive. Shelf life counts calendar days with completion as day one.
- Count lead backwards from completion, skipping Sundays (day 0 is Monday). Zero lead always means same day, even on Sunday.
"""

TASKS["kitchen_runs"] = (
    """Repair central kitchen planning across stores.py and prep.py. Follow
the repo conventions in AGENTS.md. Run prep.py. No substitutions or capacity
limits. Days are signed integers; quantities, batch sizes and shelf lives are
positive integers, lead times nonnegative. Don't modify caller data.

stores.runs(needs, stock, size, life) plans one item. needs is a one-pass
iterable of (day, units); stock a list of (use-by day, units) already on hand.
Pool demand per day and work chronologically. To cover any shortfall finish
the minimum number of whole batches that day, each yielding size units with
shelf life life. Keep surplus for later. Return a chronological list of
(completion day, batch count), omitting zeros.

prep.plan(orders, book, pantry) takes one-pass (item, day, units) orders.
book maps every item (string) to (size, life, lead, ingredients). ingredients
maps item to units required per batch, empty for purchased items. pantry maps
item to opening stock as above, default empty. Include purchased batches too.
Draw ingredients on the batch START day; pool these needs with all other
demand for each ingredient before planning it. Return a sorted list of
(start day, completion day, item, batch count), one row per item and completion
day. Raise ValueError for any recipe cycle reachable from orders, even behind
ample stock. Ignore unrelated cycles. All inputs may be out of order.

Handle deep or shared recipes with up to 50k items, lots and orders, and 100k
generated ingredient requests. Days, lead and quantities can be huge: don't
iterate by day, unit, batch or recipe path. Don't change recursion limits.""",
    {
        "stores.py": """def runs(needs, stock, size, life):
    available = sum(n for end, n in stock)
    result = []
    for day, n in needs:
        available -= n
        if available < 0:
            count = (-available+size-1)//size
            result.append((day, count))
            available += count*size
    return result
""",
        "prep.py": """from stores import runs


def plan(orders, book, pantry):
    schedule = []
    for item, day, n in orders:
        size, life, lead, ingredients = book[item]
        for end, count in runs([(day, n)], pantry.get(item, []), size, life):
            start = end-lead
            schedule.append((start, end, item, count))
            for key, units in ingredients.items():
                schedule.append((start, start, key, units*count))
    return sorted(schedule)


if __name__ == '__main__':
    book = {'bun': (8, 1, 0, {'flour': 3}), 'flour': (5, 7, 0, {})}
    assert plan([('bun', 1, 4)]*2, book, {}) == [(1, 1, 'bun', 1), (1, 1, 'flour', 1)]
""",
    },
    r"""from copy import deepcopy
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
""",
)
