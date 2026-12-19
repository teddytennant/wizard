"""Blind repairs with observable recovery and retry state."""

TASKS = {}

TASKS["quota_log"] = (
    """Repair Log(file) in quota.py and wire.py. view() returns a fresh dict of
nonzero balances (initially empty). post(tx, moves) consumes a one-pass iterable
of (account, delta) in order, returns True on commit. tx is uint32, accounts
bytes length 1..255, deltas signed int64; all supplied in range. Balances must
stay in 0..2**63-1 after EACH move; ValueError otherwise. Empty batches allowed.
Reusing a committed tx with the identical move sequence returns False (don't
revalidate balances); different reuse raises ValueError. No I/O on these paths
or on input errors. Propagate producer exceptions unchanged. No partial effects.

Disk: consecutive frames, all integers little endian. uint32 body length, body,
uint32 zlib.crc32(body, previous stored CRC) (seed 0 initially). Body = uint32 tx
then moves to exhaustion. Move = one byte longest common prefix length with
previous account (start each frame with b''), one byte suffix length, suffix,
int64 delta. Posted bodies fit uint32. On construction replay from offset zero;
truncate at FIRST incomplete or invalid FRAME (including noncanonical encoding,
repeated tx even identical, illegal balance), discarding all later bytes too.

Exclusive seekable binary file like BytesIO, initially positioned anywhere.
Don't close it. Reads and writes may be short; read EOF b''. Leave at end, even
after errors. Append then flush before publishing. Zero write means OSError.
On write/flush exception (even after writing bytes), restore bytes, cursor and
all in-memory state and re-raise the same exception; retries must work. Other
file operations reliable. view() may be called during writes/flush. No rereading
after construction; work proportional to batch not history. Run quota.py.""",
    {
        "wire.py": r"""import struct, zlib

def frame(tx, moves):
    body = struct.pack('<I', tx)
    for name, delta in moves:
        body += bytes([0,len(name)]) + name + struct.pack('<q',delta)
    return struct.pack('<I',len(body)) + body + struct.pack('<I',zlib.crc32(body))

def replay(f):
    while size := f.read(4):
        data = f.read(int.from_bytes(size,'little'))
        f.read(4)
        yield int.from_bytes(data[:4],'little'), []
""",
        "quota.py": r"""from wire import frame, replay

class Log:
    def __init__(self, file):
        self.file, self.bal, self.ids = file, {}, set()
        for tx, moves in replay(file): self.ids.add(tx)
    def view(self): return self.bal
    def post(self, tx, moves):
        if tx in self.ids: return False
        self.ids.add(tx)
        for name, delta in moves: self.bal[name] = self.bal.get(name,0) + delta
        self.file.write(frame(tx,moves))
        return True

if __name__ == '__main__':
    from io import BytesIO
    disk = BytesIO()
    assert Log(disk).post(0, iter([(b'x',2)]))
    assert Log(disk).view() == {b'x':2}
""",
    },
    r"""from quota import Log
from io import BytesIO
from os.path import commonprefix
from zlib import crc32

def u(n): return n.to_bytes(4,'little')
def add(raw, tx, ops=(), tail=b''):
    body, prev = u(tx), b''
    for k,n in ops:
        p = len(commonprefix([k,prev]))
        body += bytes((p,len(k)-p))+k[p:]+n.to_bytes(8,'little',signed=True)
        prev = k
    body += tail
    return raw+u(len(body))+body+u(crc32(body,int.from_bytes(raw[-4:],'little')))

class Disk(BytesIO):
    fault = log = None
    calls = 0
    def read(self,n=-1):
        assert self.log is None
        return super().read(3 if n<0 else min(n,3))
    def write(self,b):
        self.check()
        if self.fault == 0: return 0
        n = super().write(b[:5])
        if self.fault == self.calls: raise boom
        return n
    def flush(self):
        self.check()
        if self.fault == 'flush': self.fault = None; raise boom
    def check(self):
        if self.log is None: return
        self.calls += 1
        assert self.log.view() == before

a,b,m = b'x'*255,b'x'*254+b'\0',2**63-1
one,two = [(a,m),(a,-3),(b,7)], [(b,-7),(a,3)]
x = add(add(b'',0,one),2**32-1)
y = add(x,1,two); z = add(y,2,[(a,-m)])
for bad in [y[:i] for i in range(len(x),len(y))] + [
    y[:-1]+bytes([y[-1]^1])+z, x+u(0xffffffff), add(x,0,one),add(x,2**32-1),
    add(x,1,[(a,4),(a,-4)]),add(x,1,[(b,-8),(b,8)]),add(x,1,[(b,-2)],b'!'),
    add(x,1,[(b,0)],bytes([0,255])+b+bytes(8)), add(x,1,[(b'',1)]),
    add(x,1,[],b'\1\1z'+bytes(8)), x+add(b'',1,two)]:
    boom,f = RuntimeError(),Disk(bad); f.seek(2)
    f.log = q = Log(f); before = {a:m-3,b:7}
    def state(data):
        q.view().clear()
        assert (q.view(),f.getvalue(),f.tell()) == (before,data,len(data))
    state(x)
    assert q.post(0,iter(one)) is False and q.post(2**32-1,[]) is False
    for tx,ops in [(0,one[::-1]),(1,[(a,4),(a,-4)]),(1,[(b,-8),(b,8)])]:
        try: q.post(tx,iter(ops))
        except ValueError: pass
        else: assert False
    def broken():
        yield b,2
        raise boom
    try: q.post(1,broken())
    except RuntimeError as e: assert e is boom
    else: assert False
    assert not f.calls
    for fault in [0,1,3,'flush',None]:
        f.fault,f.calls = fault,0
        try: assert q.post(1,iter(two if fault!=3 else [(b,1)])) is True
        except OSError: assert fault == 0
        except RuntimeError as e: assert e is boom and fault
        else: assert fault is None; break
        state(x)
    before = {a:m}; state(y)
    assert q.post(2,[(a,-m)]) is True
    before = {}; state(z)
    assert Log(Disk(z)).post(1,two) is False
f = BytesIO(); q = Log(f); raw = bytearray()
for i in range(40000):
    ops = [(u(i),i),(u(i)+b'x',0)] if i else []
    assert q.post(i,iter(ops)) is True
    raw.extend(add(bytes(raw[-4:]),i,ops)[4 if i else 0:])
assert f.getvalue()==raw
assert q.view()==Log(f).view()=={u(i):i for i in range(1,40000)}
""",
)

TASKS["session_wire"] = (
    """Fix telemetry corrections across sessions.py and live.py. An event is
(id, revision, time, amount); integers, except time=None deletes. Per id keep
highest revision, FIRST arrival wins ties. Retain deletion revisions. gap >= 0.
Sort survivors by (time,id), start a new session iff gap from previous time
strictly exceeds gap. Summary = (start time, last time, count, sum of amounts,
maximum prefix sum of amounts including empty). batch(gap, events) consumes a
one-pass iterable and returns the list of summaries in order.

Live(gap) starts empty. push(event) incorporates one arrival; at(id) returns
that id's current summary or None. Must agree with batch at EVERY prefix.
flush(emit) brings an initially empty remote table keyed by start up to date:
call emit(start,None) for vanished rows in DESCENDING order, then emit(start,
summary) for new or changed rows in ascending order. Only net differences from
the actual remote; no transient edits. Each callback acknowledges on return;
if it raises, stop and propagate unchanged. Earlier acknowledgments stick,
failed row NOT acknowledged. Pushes can intervene before next flush; recompute
the diff, don't replay stale work. Callbacks non-reentrant.

Support 100k mixed calls even splitting and joining long sessions. Amortized
polylog work per live edit/query; flush cost may also scale with changed rows
(including transient changes since last complete flush), not total sessions.
Run live.py for a smoke test.""",
    {
        "sessions.py": r"""def batch(gap, events):
    rows = {}
    for i,r,t,v in events: rows[i] = (t,v)
    out = []
    for t,v in sorted(p for p in rows.values() if p[0] is not None):
        if out and t-out[-1][1] < gap:
            a,_,n,s,h = out.pop()
            out.append((a,t,n+1,s+v,max(h,v)))
        else:
            out.append((t,t,1,v,v))
    return out
""",
        "live.py": r"""from sessions import batch

class Live:
    def __init__(self,gap):
        self.gap,self.events = gap,[]
    def push(self,event): self.events.append(event)
    def at(self,i):
        t = next(e[2] for e in self.events if e[0]==i)
        return next(x for x in batch(self.gap,self.events) if x[0]<=t<=x[1])
    def flush(self,emit):
        for row in batch(self.gap,self.events): emit(row[0],row)

if __name__ == '__main__':
    l = Live(2)
    l.push((1,1,2,-5)); l.push((2,1,4,8))
    assert l.at(1) == (2,4,2,3,3)
""",
    },
    r"""from sessions import batch
from live import Live
from random import Random
from itertools import accumulate

rng = Random(127)
for g in (0,1,4,100):
    live,history,best,remote = Live(g),[],{},{}
    for step in range(1600):
        for _ in range(rng.randrange(6)):
            i = rng.randrange(-15,30)
            e = i,rng.randrange(-4,step//25+1),rng.choice([None,rng.randrange(-36,37),0,2**80]),rng.randrange(-50,51)
            history.append(e); live.push(e)
            if i not in best or e[1]>best[i][1]: best[i]=e
        groups = []
        for t,i,v in sorted((t,i,v) for i,r,t,v in best.values() if t is not None):
            if not groups or t-groups[-1][-1][0]>g: groups.append([])
            groups[-1].append((t,i,v))
        rows,lookup = {},{}
        for group in groups:
            a,b = group[0][0],group[-1][0]
            sums = list(accumulate((v for _,_,v in group),initial=0))
            rows[a] = a,b,len(group),sums[-1],max(sums)
            lookup.update((i,rows[a]) for _,i,_ in group)
        if step%47==0: assert batch(g,iter(history)) == list(rows.values())
        for i in range(-16,31): assert live.at(i)==lookup.get(i)
        diff = [(a,None) for a in sorted(remote.keys()-rows.keys(),reverse=True)]
        diff += [(a,x) for a,x in rows.items() if remote.get(a)!=x]
        fail,seen,error = rng.randrange(len(diff)+1),[],RuntimeError()
        def emit(k,x):
            seen.append((k,x))
            if len(seen)>fail: raise error
            if x is None: del remote[k]
            else: remote[k]=x
        try: live.flush(emit)
        except RuntimeError as exc: assert exc is error and fail<len(diff)
        else: assert fail==len(diff)
        assert seen==diff[:fail+1]

n = 24000
l = Live(2)
for i in range(n):
    l.push((i,0,i*2,1)); l.push((~i,0,-10-i*4,1))
def row(i,j): return (2*i,2*j-2,j-i,j-i,j-i)
def flush():
    out = []
    l.flush(lambda k,x:out.append((k,x)))
    return out
assert flush()==[(-10-i*4,(-10-i*4,-10-i*4,1,1,1)) for i in reversed(range(n))]+[(0,row(0,n))]
for j in range(8000):
    i = rng.randrange(1,n-1)
    l.push((i,2*j+1,None,0))
    assert l.at(n-1)==row(i+1,n) and flush()==[(0,row(0,i)),(2*i+2,row(i+1,n))]
    l.push((i,2*j+2,i*2,1))
    assert flush()==[(2*i+2,None),(0,row(0,n))]
""",
)

TASKS["image_pump"] = (
    """Repair the sparse backup exporter across layout.py and pump.py. Construct
Pump(size, patches, block, slots, acquire) without I/O. Overlay a one-pass
stream of (lo,hi,key,offset) onto an initially zero image of size bytes.
0<=lo<=hi<=size, integer positions. Last covering patch wins; byte i in [lo,hi)
comes from source key (string) at offset+i-lo, or zero for key=None.

step(send) delivers ONE packet via send(image_position, bytes), returns True.
Walk from 0; packets are maximal runs of consecutive offsets in one source
(or all zero-fill), even across patches, split at multiples of block. After
last packet, next step closes the pump and returns False. Support 60k patches,
size up to 2**60: near-linear preprocessing (log factors OK), stream packets
on demand, never expand the image or scan all patches per packet.

Cache handles from acquire(key) in LRU order, promoting on use. On miss with
slots full, first remove and close() least recent. For non-fill packets call
handle.read(offset, remaining) for exactly the packet remainder; positive short
bytes normal. Empty means raise EOFError. Don't prefetch. block,slots positive.
On acquire, eviction close, read or send exception, stop and propagate unchanged.
Next step (possibly new send) resumes at failed operation, retaining acquired
handles and partial bytes; failed close still consumes handle, failed send
retries whole packet without reads. close() aborts even mid-retry, permanently
ends stream and closes all remaining handles most recent first; finish cleanup
even on errors, then propagate first. Same for automatic close. Once closed,
close does nothing, step returns False. No reentrancy. Run pump.py.""",
    {
        "layout.py": r"""def packets(size, patches, block):
    for lo,hi,key,offset in sorted(patches):
        for p in range(lo,hi,block):
            yield p,key,offset+p-lo,min(hi-p,block)
""",
        "pump.py": r"""from layout import packets

class Pump:
    def __init__(self,size,patches,block,slots,acquire):
        self.parts = packets(size,patches,block)
        self.acquire,self.cache,self.slots = acquire,{},slots
    def step(self,send):
        part = next(self.parts,None)
        if not part: self.close(); return False
        p,k,o,n = part
        if k not in self.cache:
            if len(self.cache)==self.slots: self.cache.popitem()[1].close()
            self.cache[k] = self.acquire(k)
        send(p,self.cache[k].read(o,n))
        return True
    def close(self):
        for h in self.cache.values(): h.close()

if __name__=='__main__':
    p,out = Pump(8,[],4,1,lambda k:None),[]
    assert p.step(lambda pos,data:out.append((pos,data))) and out==[(0,bytes(4))]
""",
    },
    r"""from pump import Pump
from random import Random
r = Random(637)

def exercise(cls,n,patches,b,s,stop):
    log,errors = [],{}
    class Handle:
        def __init__(self,k):
            self.id = len(log),k
            call('open',k)
        def read(self,o,m):
            if call('read',self.id,o,m): return b''
            return bytes((o+i+ord(self.id[1] or "!"))%256 for i in range(min(m,3)))
        def close(self): call('close',self.id)
    def call(*args):
        i = len(log); log.append(args)
        if i%13 in (6,7) or (turn>=stop and args[0]=='close'): raise errors.setdefault(i,RuntimeError(i))
        return i%11==5
    turn = -1
    p = cls(n,iter(patches),b,s,Handle)
    for turn in range(stop+2):
        def send(pos,data,t=turn):
            assert type(data) is bytes
            call('send',pos,data,t)
        try:
            if turn==stop: p.close(); log.append('abort')
            else: log.append(('step',p.step(send)))
        except RuntimeError as e:
            assert errors[e.args[0]] is e; log.append(('error',e.args))
        except EOFError: log.append('empty')
    return log

class Oracle:
    def __init__(self,n,patches,b,s,op):
        self.s,self.op,self.handles,self.buf = s,op,{},b''
        cells = [(None,0)]*n
        for a,z,k,o in patches:
            for i in range(a,z): cells[i] = (k,o+i-a)
        self.todo = []
        for i,(k,o) in enumerate(cells):
            if not i%b or cells[i-1][0]!=k or (k is not None and cells[i-1][1]+1!=o):
                self.todo.append([i,k,o,0])
            self.todo[-1][3]+=1
    def step(self,send):
        if not self.todo: self.close(); return False
        p,k,o,m = self.todo[0]; h = self.handles
        if k is None: self.buf = bytes(m)
        else:
            if k not in h:
                if len(h)==self.s: h.pop(next(iter(h))).close()
                h[k] = self.op(k)
            h[k] = h.pop(k)
            while len(self.buf)<m:
                x = h[k].read(o+len(self.buf),m-len(self.buf))
                if not x: raise EOFError
                self.buf += x
        send(p,self.buf); self.buf = b''; self.todo.pop(0)
        return True
    def close(self):
        self.todo.clear(); first = None
        while self.handles:
            try: self.handles.popitem()[1].close()
            except RuntimeError as e: first = first or e
        if first: raise first

for t in range(22):
    args = 66,[(0,36,'',0),(4,25,'',4),(10,14,'x',3),(35,48,'y',0),(48,58,'',7),(58,66,'z',0)],17,3,t
    assert exercise(Pump,*args)==exercise(Oracle,*args)
for j in range(240):
    n = r.randrange(100)
    patches = [(*sorted(r.choices(range(n+1),k=2)),r.choice([None,*'abcde']),r.randrange(15)) for _ in range(j%36)]
    args = n,patches,r.randrange(1,20),1+j%4,200 if j%3 else j%18
    assert exercise(Pump,*args)==exercise(Oracle,*args)
class Source:
    def read(self,o,n): return b'x'*n
    def close(self): pass
p = Pump(2**60,((i,2**60,None if i%2 else 'X',i) for i in range(60000)),97,1,lambda k: Source())
out = []
for i in range(60000):
    assert p.step(lambda a,b:out.append((a,b))) is True
    assert out[-1]==(i,b'x' if not i%2 else bytes(1 if i<59999 else 97-i%97))
p.close()
""",
)
