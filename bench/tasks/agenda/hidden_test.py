from datetime import date as D, time as T, datetime as DT, timezone, timedelta as TD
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
open("_passed", "w").close()
