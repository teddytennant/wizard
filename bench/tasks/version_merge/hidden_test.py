from merge import Diff
from itertools import groupby

def check(runs, a, b, faults=True):
    rows = sorted((k,i,j,r,e,v) for i,run in enumerate(runs)
                  for j,(k,r,e,v) in enumerate(run))
    def value(x,t):
        hits = [(r,-i,j,v) for k,i,j,r,e,v in rows if r<=t and
                (k==x if e is None else k<=x<e)]
        return max(hits)[-1] if hits else None
    ops = [(i,) for i in range(len(runs))]
    for k,g in groupby(rows,lambda row:row[0]):
        ops.extend((row[1],) for row in g)
        u,v = value(k,a),value(k,b)
        if u != v: ops.append((k,u,v))
    its = [iter(run+[None]) for run in runs]
    pos = tries = 0
    def call(*args):
        nonlocal pos,tries
        assert args == ops[pos]
        tries += 1
        if faults and tries <= 1+pos%2: raise fault
        pos += 1; tries = 0
        if len(args)==1: return next(its[args[0]])
    d = Diff([lambda i=i:call(i) for i in range(len(runs))],a,b)
    for turn in range(len(ops)*2+1):
        def send(k,x,y,stamp=turn):
            assert stamp == turn
            call(k,x,y)
        fault = OSError(turn); prev = pos,tries
        try: assert d.drain(send) is None
        except OSError as err: assert err is fault and prev < (pos,tries)
        else: break
    assert pos == len(ops) and d.drain(send) is None

keys = [b'',b'\0',b'a',b'a\0',b'ab',b'b',b'd',b'z',b'\xff']
check([],0,0); check([[],[]],1,2)
# Same-revision precedence, expiry exposing an older range, exclusive ends.
for faults in (False,True):
    check([[(b'a',5,b'z',None),(b'a',5,None,b''),(b'b',6,b'd',None),
            (b'd',5,None,b'survives'),(b'z',1,None,b'old')],
           [(b'a',1,None,b'old'),(b'b',5,None,b'x'),(b'd',5,None,b'y'),
            (b'e',1,None,b'old'),(b'e',5,None,b'z'),(b'z',5,None,b'new')]],1,6,faults)
for seed in range(12):
    runs = [[],[],[],[],[]]
    for i in range(103):
        j = (i*i+seed+i//7)%9; k = keys[j]; r = (i*3+seed*j)%11-4
        end = keys[j+1+i%(8-j)] if j<8 and i%4==0 else None
        v = None if end or i%7==0 else keys[(i+seed)%9]
        runs[i%4].append((k,r,end,v))
    for run in runs: run.sort(key=lambda x:x[0])
    check(runs,-2,seed-2)

def load():
    for i in range(24000):
        k = i.to_bytes(3,'big')
        yield k,1,None,k
        yield k,2,b'\xff',None
    yield None
out = []
d = Diff([load().__next__],1,2)
d.drain(lambda k,x,y:out.append((int.from_bytes(k,'big'),k==x,y)))
assert out == [(i,True,None) for i in range(24000)]
open("_passed", "w").close()
