from itertools import groupby
from random import Random
from tariffs import Tariffs

# Uneven spacing exercises enormous gaps. Each elementary span is one cell
# of a dense array model. Pin all expectations before invoking callbacks.
r = Random(1541)
edges = [0,1,3,4,5,10,90,91,92,100,10**13,10**13+1,10**15]
n = len(edges)-1
images = [[None]*n]
remote = images[0].copy()
receipts = {}

def runs(values):
    start = 0
    for value, group in groupby(values):
        stop = start + len(list(group))
        yield edges[start], edges[stop], value
        start = stop

def snapshot(v): return tuple(row for row in runs(images[v]) if row[2] is not None)

def visible():
    seen.append((t.head(), t.read(len(images)-1)))
    try: t.read(len(images))
    except ValueError: pass
    else: raise AssertionError('uncommitted version visible')

def stage(v, lo, hi, old, new):
    visible()
    calls.append(('stage',v,lo,hi,old,new))
    if len(calls) == fail: raise problem
    a,b = edges.index(lo),edges.index(hi)
    assert remote[a:b] == [old]*(b-a)
    remote[a:b] = [new]*(b-a)
    def undo():
        visible()
        calls.append(('undo',lo))
        assert remote[a:b] == [new]*(b-a)
        remote[a:b] = [old]*(b-a)
        if lo%2 == 0: raise ArithmeticError('lost undo acknowledgement')
    return undo

t = Tariffs(edges[-1], stage)

def attempt(key, base, rows, stop=None):
    global calls, fail, problem, seen
    calls, seen, fail = [], [], stop
    problem = OSError('interrupted')
    old = len(images)-1
    before = images[-1]
    predicted, expected, error = [], None, None
    if stop == 'source': error = problem
    elif key in receipts:
        original, body, expected = receipts[key]
        if (original,body) != (base,rows): error = ValueError
    elif not 0 <= base <= old or not all(0 <= a <= b <= edges[-1] for a,b,p in rows):
        error = ValueError
    else:
        merged = before.copy()
        for i, (initial, live) in enumerate(zip(images[base],before)):
            prices = [p for a,b,p in rows if a <= edges[i] < b]
            if prices and prices[-1] != initial:
                if live not in (initial,prices[-1]): error = ValueError
                merged[i] = prices[-1]
        if not error:
            changes = [('stage',old+1,a,b,x,y) for a,b,(x,y) in runs(zip(before,merged)) if x!=y]
            if stop is not None and stop <= len(changes):
                predicted = changes[:stop]+[('undo',row[2]) for row in reversed(changes[:stop-1])]
                error = problem
            else:
                predicted = changes
                expected = old + bool(changes)
    reads = []
    def stream():
        for row in rows:
            visible()
            reads.append(row)
            yield row
        if stop == 'source': raise problem
    try: got = t.publish(key,base,stream())
    except ValueError: assert error is ValueError, (key,base,rows,error)
    except OSError as exc: assert exc is error
    else: assert error is None and got == expected, (key,got,expected,error)
    assert reads == rows and calls == predicted, (key,calls,predicted)
    assert all(item == (old,snapshot(old)) for item in seen)
    if error is None and key not in receipts:
        receipts[key] = base,rows,expected
        if predicted: images.append(merged)
    assert remote == images[-1] and t.head() == len(images)-1
    for v in {0,old,len(images)-1,r.randrange(len(images))}: assert t.read(v) == snapshot(v)
    for invalid in (-1,len(images)):
        try: t.read(invalid)
        except ValueError: pass
        else: raise AssertionError(invalid)

seed = [(0,100,0),(1,3,1),(5,90,None),(91,92,2)]
for i in range(1,6): attempt('seed',0,seed,i)
attempt('seed',0,seed)
attempt('seed',0,seed,'source')
attempt('same',0,seed)
attempt('same',0,seed+[(0,0,0)])
attempt('later',1,[(4,100,-4)])
attempt('clash',1,[(0,3,2),(91,92,None)])
attempt('clash',1,[(0,3,2),(4,100,7),(4,100,-4)])
attempt('same',0,seed)
attempt('seed',1,seed)
attempt('bad',-1,[(-2,4,0)],'source')
for rows in ([(-1,0,None)],[(5,3,None)],[(0,10**15+1,1)]): attempt('bad',0,rows+seed)
attempt('bad',-1,[]); attempt('bad',400,[]); attempt('bad',0,[])
for i in range(400):
    h = len(images)-1
    base = r.choice([h,h,max(0,h-1),r.randint(0,h)])
    rows = [(*sorted(r.choices(edges,k=2)),r.choice([None,0,1,2,-1])) for _ in range(r.randrange(9))]
    key = str(i)
    attempt(key,base,rows,r.choice([1,2,3,None,None]))
    if key not in receipts: attempt(key,base,rows)
    k = r.choice(list(receipts))
    b, batch, _ = receipts[k]
    attempt(k,b,batch)
    attempt(k,b,batch+[(1,1,0)])
for i in range(len(images)): assert t.read(i) == snapshot(i)

# Every edit buries the middle of the previous band.
m = 20000
log = []
def record(*row):
    log.append(row)
    return lambda: log.pop()
t = Tariffs(2*m,record)
assert t.publish('',0,((i,2*m-i,i) for i in range(m))) == 1
want = tuple((i,i+1,i) for i in range(m-1)) + ((m-1,m+1,m-1),) + tuple(
    (i,i+1,2*m-i-1) for i in range(m+1,2*m))
assert t.read(1) == want and log == [(1,a,b,None,p) for a,b,p in want]
log.clear()
assert t.publish('again',0,((a,b,p) for a,b,p in reversed(want))) == 1 and not log
open("_passed", "w").close()
