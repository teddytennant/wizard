python3 -B - <<'PY'
import random
from clock import parse, format_minutes
from ranges import merge
from slots import free
for n in range(-5000,5000):
    s = '%02d:%02d' % (n//60%24,n%60)
    assert format_minutes(n) == s and parse(s) == n % 1440
for s in ('01:60','24:00','9:00','09:1','-1:50','０１:00','00:00\n',' 1:10','+1:00','01.00'):
    try: parse(s)
    except ValueError: continue
    raise AssertionError(s)

def runs(values):
    a = [x for x in sorted(values) if x-1 not in values]
    b = [x+1 for x in sorted(values) if x+1 not in values]
    return list(zip(a,b))

def fmt(pairs):
    return [(format_minutes(a),format_minutes(b)) for a,b in pairs]

rng = random.Random(107)
for _ in range(300):
    pairs = [tuple(sorted(rng.choices(range(100),k=2))) for _ in range(rng.randrange(9))]
    lo,hi = sorted(rng.choices(range(100),k=2))
    points = {p for a,b in pairs for p in range(a,b)}
    assert merge(iter(pairs)) == runs(points)
    assert free(iter(fmt(pairs)),format_minutes(lo),format_minutes(hi)) == fmt(runs(set(range(lo,hi))-points))
PY
