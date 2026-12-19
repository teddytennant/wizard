"""Blind repairs for streaming systems. Each check runs in a fresh interpreter."""

TASKS = {}

TASKS["topic_fanout"] = (
    """Repair Hub(capacity) in hub.py on one running asyncio loop. subscribe(topics)
returns a new sub with an empty FIFO of size capacity. sub.tune(topics)
replaces its filter; snapshot each supplied set of string topics.
publish(topic, value) returns a new asyncio Future. Queue publications in ONE
global FIFO, targeting exactly subscriptions matching at submission. Commit
the head only when ALL its still-open targets have space: enqueue (topic,value)
everywhere atomically and resolve with recipient count. Preserve payload
identity. Even zero recipients wait their turn.
Cancelling an uncommitted Future removes just that publication.

Only sub.recv() is async: return oldest pair, waiting if needed. Serve concurrent
calls in coroutine entry order. A wakeup doesn't consume or free space: cancelling
a call before it resumes must propagate CancelledError and leave the item for
the next receiver. sub.close() drops backlog, removes sub even from pending
targets and ends receives (including woken ones) with EOFError. hub.close()
fails pending and future publications with EOFError via Future, rejects new
subscriptions with EOFError, but lets existing subs drain then receive EOFError.
Closes idempotent. Capacity positive. Pump as far as possible synchronously on
publish, subscription close and consumption, skipping already cancelled entries;
also make progress on cancellation alone via loop callbacks. Run hub.py.""",
    {
        "hub.py": """import asyncio

class Sub:
    def __init__(self, topics, n):
        self.q = asyncio.Queue(n)
        self.tune(topics)
    def tune(self, topics): self.topics = topics
    async def recv(self): return await self.q.get()
    def close(self): self.topics = set()

class Hub:
    def __init__(self, capacity): self.n, self.subs = capacity, []
    def subscribe(self, topics):
        self.subs.append(Sub(topics, self.n))
        return self.subs[-1]
    def publish(self, topic, value):
        targets = [s for s in self.subs if topic in s.topics]
        async def send():
            for s in targets: await s.q.put((topic,value))
            return len(targets)
        return asyncio.create_task(send())
    def close(self):
        for s in self.subs: s.close()

if __name__ == '__main__':
    async def smoke(): assert Hub(1).publish('',0).result() == 0
    asyncio.run(smoke())
"""
    },
    """import asyncio as a
from hub import Hub
async def fails(f, exc=EOFError):
    try: await f
    except exc: return
    assert False
async def check(n):
    h = Hub(n); pub = h.publish; topics = {'x','y'}
    s = h.subscribe(topics); t = h.subscribe({'x'}); topics.clear()
    gate = h.subscribe({'x','hold'})
    for i in range(n):
        assert pub('hold',i).result() == pub('y',i).result() == 1
    v = []; p = pub('x',v); skip = pub('x',0); z = pub('z',0)
    assert not any(f.done() for f in (p,skip,z)) and skip.cancel()
    t.tune(set()); late = h.subscribe({'x'})
    r = [a.create_task(t.recv()) for _ in range(4)]
    await a.sleep(0)
    assert not any(f.done() for f in r)
    assert await s.recv() == ('y',0) and not p.done()
    gate.close()
    assert p.result() == 2 and z.result() == 0 and skip.cancelled()
    r[0].cancel(); r[2].cancel()
    t.tune({'x'}); s.tune({'y'})
    q = pub('x',None)
    assert q.done() == (n > 1)
    for i in (0,2): await fails(r[i],a.CancelledError)
    assert (await r[1])[1] is v and (await r[3]) == ('x',None)
    assert q.result() == 2 and await late.recv() == ('x',None)
    blocked = pub('y',3); next_ = pub('x',4)
    assert not next_.done() and blocked.cancel() and await next_ == 2
    assert await late.recv() == ('x',4)
    for i in range(1,n): assert await s.recv() == ('y',i)
    assert (await s.recv())[1] is v
    for i in range(n-1): assert pub('x',i).result() == 2
    last = pub('x',5); assert not last.done()
    t.close(); t.close(); assert last.result() == 1
    await fails(t.recv())
    w = a.create_task(s.recv()); await a.sleep(0)
    assert pub('y',9).result() == 1
    s.close(); await fails(w)
    tail = pub('x',8); empty = pub('z',9); h.close(); h.close()
    for f in (tail,empty,pub('x',0)): await fails(f)
    try: h.subscribe(set())
    except EOFError: pass
    else: assert False
    for i in [*range(n-1),5]: assert await late.recv() == ('x',i)
    await fails(late.recv()); await fails(late.recv())
    # A newly entering receiver cannot steal from an earlier woken call.
    h = Hub(2); u = h.subscribe(set()); topics = {'a'}
    u.tune(topics); topics.clear()
    first,second = [a.create_task(u.recv()) for _ in range(2)]
    await a.sleep(0)
    third = a.create_task(u.recv())
    for i in range(2): assert h.publish('a',i).result() == 1
    h.close()
    assert await first == ('a',0) and await second == ('a',1)
    await fails(third)
    h = Hub(1); s = h.subscribe({'x'})
    head,drop,tail = [h.publish('x',i) for i in range(3)]
    assert head.result() == 1 and drop.cancel()
    assert await s.recv() == ('x',0) and tail.result() == 1
    assert await s.recv() == ('x',2)
    ws = [a.create_task(s.recv()) for _ in range(n)]
    await a.sleep(0); h.close()
    for w in ws: await fails(w)
for n in (1,2,7): a.run(check(n))
""",
)

TASKS["log_tags"] = (
    r"""Fix Reader in tags.py. feed(bytes) takes arbitrary chunks, returns a list
of all newly complete records in order. finish() emits a started final record
(even after a splice), then returns [] on repeats. No feed after finish. A raw
LF (strip one immediately preceding CR too) ends a record unless preceded,
before that terminator, by an odd run of backslashes: then splice away the
last backslash and terminator before ANY decoding. Other CR is data. Never
lose the next record on error. All positions absolute byte offsets from zero.

start is the raw record start, before splices. Emit (start, dict) on success
or (start, error_position) on failure. Preserve whitespace and values. Process
each record in stages; report first error within the first failing stage:
1. Strict UTF-8 (UnicodeDecodeError.start mapped back to raw bytes).
2. Interpret escapes left to right: \\, \;, \=, \n (newline), \u followed by
exactly four ASCII hex digits for one UTF-16 unit. Surrogates valid ONLY as
adjacent escaped high+low, combine them. Bad escape points at backslash (high
if missing valid low). Escaped characters are never syntax; don't unescape twice.
3. Split on unescaped ; then check fields left to right (blank record invalid).
Each needs exactly one unescaped =, nonempty key and no duplicate key. On any
field error point at field start (just after preceding ; or record start, even
before splices). Store keys as NFC(key.casefold()), compare in this form. Values
may be empty. Linear scanning even bytewise; retain only current record between
calls. Run tags.py.""",
    {
        "tags.py": r"""class Reader:
    def __init__(self): self.buf, self.pos = b'', 0
    def feed(self, data):
        rows = (self.buf+data).split(b'\n')
        self.buf = rows.pop()
        out = []
        for row in rows:
            fields = row.decode().strip().split(';')
            out.append((self.pos,dict(f.split('=') for f in fields)))
            self.pos += len(row)+1
        return out
    def finish(self): return self.feed(b'\n') if self.buf else []

if __name__ == '__main__':
    assert Reader().feed(b'K=v\\;\n') == [(0,{'k':'v;'})]
"""
    },
    r"""from tags import Reader

def exercise(cases):
    raw = bytearray(); events = []
    for body, end, result in cases:
        start = len(raw)
        if isinstance(result,bytes):  # raw prefix preceding the error
            assert body.startswith(result)
            result = start + len(result)
        raw.extend(body+end)
        events.append((len(raw)+int(not end),(start,result)))
    data = bytes(raw)
    for width in (1,2,7,35,len(data)+1):
        r = Reader(); j = 0
        for i in range(0,len(data),width):
            part = data[i:i+width]; want = []
            while j<len(events) and events[j][0]<=i+len(part):
                want.append(events[j][1]); j += 1
            assert r.feed(part) == want and r.feed(b'') == []
        assert r.finish() == [x for _,x in events[j:]] and r.finish() == []
lf,cr,join = b'\n',b'\r\n',b'\\\n'
a = 'Straße='.encode(); b = b'e\xcc\x81='
rows = [(a+b';STRASSE=x',lf,a+b';'),(b+b';'+join+b'\\u00c9=z',cr,b+b';'),
        (b' A = ;z=',lf,{' a ':' ','z':''}),(b'x=1;=2',cr,b'x=1;'),
        (b'x=\r'+join,lf,{'x':'\r'}),(b'x=\\u003b\\u003d',cr,{'x':';='}),
        (b'=',lf,b''),(b'',cr,b''),(b'k=v;bad;z=z',lf,b'k=v;'),
        (a+b';',lf,a+b';'),(a+b';x=y=z',cr,a+b';'),
        (b'k=\r\r',cr,{'k':'\r\r'}),(b'k=\\\\',lf,{'k':'\\'}),
        (b'x=\\\\'+join+b'x',lf,{'x':'\\x'}),
        (b'k=\\u005cn;\\;=\\=\\;\\n',lf,{'k':r'\n',';':'=;\n'})]
for bad in [b'\\u',b'\\z',b'\\u+000',b'\\ud800\\u0000',b'\\udfff',b'\\uD800\\x']:
    rows.append((b'bad;'+a+bad,lf,b'bad;'+a))
for bad in [b'\\t',b'\\U00000041',b'\\u00\\n',b'\\uD800\\uDBFF',b'\\ud800x\\udc01']:
    rows.append((a+join+bad,lf,a+join))
for bad in [b'\xe2\x80',b'\xed\xa0\x80',b'\x80',b'\xf0'+join+b'\x90x']:
    rows.append((b'\\z;'+a+join+bad,cr,b'\\z;'+a+join))
text = b+b'\\uD83d\\uDE80;'+a+'雪🍵'.encode()
for i in range(len(text)+1):
    if not text[:i].endswith(b'\\'):
        rows.append((text[:i]+b'\\\r\n'+text[i:],cr,{'é':'🚀','strasse':'雪🍵'}))
exercise(rows+[(join,b'',b'')])
exercise([(b'k=\\u0000'+join+b'\\uD800\\uDC00\r',b'',{'k':'\x00\U00010000\r'})])
exercise([(b'x=y'+join,b'',{'x':'y'})]); exercise([(a+b'\\',b'',a)])
exercise([(b'x='+b'a'*75000,lf,{'x':'a'*75000})])
""",
)

TASKS["version_merge"] = (
    """Repair Diff(readers, before, after) in merge.py. Merge sorted runs into a
snapshot diff without materializing them. readers is a list of zero-arg pulls,
each yielding rows (key, rev, end, value) by nondecreasing bytes key, then
None for EOF. end=None writes bytes value (None deletes) at key. Otherwise
end is bytes > key and deletes [key,end), value None. Revisions and snapshot
bounds are integers, before <= after. At each snapshot the highest revision
<= bound covering a key wins, breaking ties by LOWER reader index, then LATER
row within that reader (even across different start keys). Absent = None.

No pulls at construction. drain(send) runs to exhaustion, returns None.
Prime one head per reader in list order. Repeatedly take smallest (key,index),
refilling that head immediately (never pull after EOF). After consuming and
refilling ALL rows at a key and before taking another, call send(key, old, new)
iff values differ. On pull or send Exception stop immediately and propagate
unchanged. That operation had no effect: retry it first on next drain (use the
new send), never redo successes or lose partial groups. No reentrancy. Further
drains after exhaustion do nothing. Support 100k rows including overlapping
ranges in near-linear time (log factors OK), space O(readers + ranges), not
all points. Run merge.py.""",
    {
        "merge.py": """class Diff:
    def __init__(self, readers, before, after):
        self.readers, self.times = readers, (before,after)
    def drain(self, send):
        old,new = {},{}
        for read in self.readers:
            while row := read():
                key,rev,end,val = row
                for t,d in zip(self.times,(old,new)):
                    if rev <= t: d[key] = val
        for k in sorted(old.keys()|new.keys()):
            if old.get(k) != new.get(k): send(k,old.get(k),new.get(k))

if __name__ == '__main__':
    out = []
    run = iter([(b'',2,None,b'x'),(b'',1,None,b'y'),None])
    Diff([run.__next__],1,2).drain(lambda *x: out.append(x))
    assert out == [(b'',b'y',b'x')]
"""
    },
    """from merge import Diff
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

keys = [b'',b'\\0',b'a',b'a\\0',b'ab',b'b',b'd',b'z',b'\\xff']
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
        yield k,2,b'\\xff',None
    yield None
out = []
d = Diff([load().__next__],1,2)
d.drain(lambda k,x,y:out.append((int.from_bytes(k,'big'),k==x,y)))
assert out == [(i,True,None) for i in range(24000)]
""",
)

TASKS["rule_index"] = (
    """Repair Index in rules.py for an incremental availability planner. Starts
empty. A rule id maps to (product, delay, tuple of required products). IDs and
products are ints, delay a positive int. Each rule can supply its product once
ALL requirements are obtainable; completion time = delay + maximum of their
earliest times (max empty = 0). Duplicates allowed. Consider only finite
derivations: cycles alone supply nothing, but alternatives can seed them.
get(product) returns None if impossible, else (earliest time, sorted tuple of
ALL rule ids achieving that time for this product). No recursive witnesses.

edit(changes) consumes a one-pass iterable of (id, rule or None) and applies
as one batch, last per id wins. None removes if present. IDs can change outputs.
If producer raises, propagate unchanged with no edits. Return a fresh dict of
exactly products whose get changed, mapped to NEW results (including None).
No reentrant calls. get should be constant time. Edits must be incremental:
support 50k deep chains and large fan-in, no recursion limit changes. Near-linear
work (log factors OK) in batch plus affected region: old/new outputs of changed
rules and all downstream products via old/new edges, and rules producing these
products including their input lists. Don't rescan unrelated or upstream state
on each edit. Run rules.py.""",
    {
        "rules.py": """class Index:
    def __init__(self): self.rules, self.ready = {}, {}
    def get(self, product): return self.ready.get(product)
    def edit(self, changes):
        out = {}
        for i,spec in changes:
            self.rules[i] = spec
            if spec:
                k,d,req = spec
                t = d+max((self.ready[x][0] for x in req),default=0)
                out[k] = self.ready[k] = t,(i,)
        return out

if __name__ == '__main__':
    a = Index(); a.edit([(1,(0,1,())),(2,(0,1,()))])
    assert a.get(0) == (1,(1,2))
"""
    },
    """from rules import Index
idx = Index(); rules = {}; state = {}
def check(ops):
    global state
    rules.update(ops)
    live = [(i,*s) for i,s in rules.items() if s]
    times = {}
    def cost(d,xs): return d+max((times[x] for x in xs),default=0)
    while True:
        old = times.copy()
        for _,k,d,xs in live:
            if all(x in times for x in xs):
                t = cost(d,xs); times[k] = min(times.get(k,t),t)
        if old == times: break
    want = {p:(t,tuple(sorted(i for i,k,d,xs in live if k==p and
            all(x in times for x in xs) and cost(d,xs)==t))) for p,t in times.items()}
    got = idx.edit(iter(ops))
    assert got == {p:want.get(p) for p in state.keys()|want.keys() if state.get(p)!=want.get(p)}
    got.clear(); state = want
    for k in range(-4,24): assert idx.get(k) == state.get(k)

check([(1,(1,1,(2,2))),(2,(2,2,(1,))),(3,(3,2,(2,1)))])
check([(4,(1,3,())),(-2,(2,5,())),(9,(3,7,()))]); check([(9,None)])
boom = RuntimeError()
def broken():
    yield 4,None
    yield 1,(0,3,())
    raise boom
try: idx.edit(broken())
except RuntimeError as e: assert e is boom
else: assert False
check([]); check([(4,None)]); check([(-2,None)])
check([(2,(3,2,())),(2,(2,1,())),(1,None),(1,(1,1,(2,)))])
check([(6,(0,2,())),(7,(0,2,())),(8,(4,1,(0,1)))])
check([(6,None),(7,(0,2,())),(6,(4,3,()))]); check([(6,None)])
from random import Random
r = Random(531); pick = r.randrange
for step in range(500):
    ops = []
    for _ in range(pick(1,8)):
        xs = tuple(pick(18) for _ in range(pick(4)))
        ops.append((pick(-3,48),(pick(18),pick(1,6),xs) if pick(5) else None))
    check(ops)

n = 24000; idx = Index()
for k in range(n):
    assert idx.edit([(k,(k,1,(k-1,) if k else ()))]) == {k:(k+1,(k,))}
assert idx.edit([(0,(0,1,(n-1,)))]) == dict.fromkeys(range(n))
assert idx.edit([(-1,(0,2,()))]) == {k:(k+2,(k if k else -1,)) for k in range(n)}
assert idx.edit((k+n,(n,2*n-k,(k,))) for k in range(n)) == {n:(2*n+2,tuple(range(n,n*2)))}
assert idx.edit([(-1,None)]) == dict.fromkeys(range(n+1))
""",
)
