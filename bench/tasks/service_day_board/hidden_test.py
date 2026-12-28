from datetime import datetime, timedelta
from services import Trip
from board import Board
import random

r = random.Random(939)
base = datetime(2024,2,26)
dates = [(base+timedelta(days=i)).date() for i in range(-2,11)]
trips = {}
for code in 'QAMB':
    minute = r.choice([0,1420,1480])
    stops = []
    for name in 'ABACBCAB':
        gap = r.randrange(21)
        minute += gap
        stops.append((name,minute,r.randrange(gap+1) if stops else 0))
    trips[code] = Trip(code,dates[2],dates[9],tuple(r.sample(range(7),4)),tuple(stops))
all_runs = [(c,d) for c in trips for d in dates]
exceptions = [(*r.choice(all_runs),bool(r.randrange(2))) for _ in range(73)]
b = Board(iter(trips.values()),iter(exceptions))
updates = []

def oracle(c,d):
    trip = trips[c]
    active = trip.first <= d <= trip.last and d.weekday() in trip.days
    for code,day,value in exceptions:
        if (code,day) == (c,d): active = value
    if not active: return ()
    fields = {}
    for code,day,i,rev,p in sorted(updates,key=lambda row:row[3]):
        if (code,day) == (c,d): fields.setdefault(i,{}).update(p)
    if fields.get(None,{}).get('cancel'): return ()
    result, checkpoints, floors = [], [0], []
    for i,(_,minute,travel) in enumerate(trip.stops):
        p = fields.get(i,{})
        if p.get('delay') is not None: checkpoints.append(p['delay'])
        floors = [v+travel for v in floors] + [minute+checkpoints[-1]]
        dt = base.replace(year=d.year,month=d.month,day=d.day)+timedelta(minutes=max(floors))
        result.append(None if p.get('skip') else dt)
    return tuple(result)

for step in range(25):
    rows = []
    for _ in range(44):
        c,d = r.choice(all_runs)
        i = r.choice([None,None,0,1,2,3,4,5,6,7])
        p = {'cancel':r.choice([True,False,None])}
        if i is not None:
            p = {'skip':r.choice([True,False,None]),'delay':r.choice([-1500,-40,0,20,80,1722,None])}
            if r.randrange(3): del p[r.choice(list(p))]
        rows.append((c,d,i,r.randint(-1,3),p))
    old = {run:b.calls(*run) for run in all_runs}
    fault = OSError(step)
    def produce():
        scratch = {}
        for c,d,i,rev,p in rows:
            scratch.clear(); scratch.update(p)
            yield c,d,i,rev,scratch
            assert b.calls(c,d) == old[c,d]
        scratch.clear()
        if step % 5 == 1: raise fault
    try: b.update(produce())
    except OSError as exc: assert exc is fault and step % 5 == 1
    else:
        assert step % 5 != 1
        updates.extend(rows)
    paths = []
    for c,d in all_runs:
        times = oracle(c,d)
        assert b.calls(c,d) == times
        paths.append([(dt,c,d,j,trips[c].stops[j][0]) for j,dt in enumerate(times) if dt])
    pool = sorted(dt for path in paths for dt,*_ in path)
    for src in 'ABC':
        for dst in 'ABC':
            lo,hi = sorted(r.choices(pool,k=2)) if step%3 else (pool[0],pool[-1]+timedelta(days=1))
            expected = []
            for path in paths:
                exit = None
                for dt,c,d,i,name in reversed(path):
                    if exit and name == src and lo <= dt < hi:
                        expected.append((dt,exit[0],c,d,i,exit[1]))
                    if name == dst: exit = dt,i
            assert b.rides(src,dst,lo,hi) == sorted(expected)
open("_passed", "w").close()
