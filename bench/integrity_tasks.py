"""Blind recovery and consistency repairs: prompt, working tree, private checks."""

TASKS = {}

TASKS["socket_rotation"] = (
    """Repair Pool(limit, dial, retire) for one asyncio loop. Positive limit counts
ALL sockets, including borrowed, being dialed and being retired (until await
retire(socket) finishes; reliable). Start empty in generation 0. Run pool.py.

async take() queues in execution order. Serve oldest waiter with oldest idle
socket. For outstanding waiters not covered by current-generation dials, start
as many parallel async dial(generation) calls as capacity permits. Keep making
progress without further API calls. Dials are shared, not tied to requesters:
each current success (distinct object) goes to the oldest waiter or becomes
idle. Each current Exception fails just the oldest waiter (same exception;
discard if none). Never cancel dials. Callbacks non-reentrant.

Synchronous give(socket) returns a borrowed socket once, handing directly to
the oldest waiter if current and needed. A handoff counts as borrowed even
before resumption. Cancelling a take must propagate cancellation without
losing a socket: skip cancelled waiters and return any handoff lost in this
race as if given back. Synchronous rotate() increments generation; preserve
waiters but retire all idle sockets, old loans on return and obsolete dial
successes on arrival. Ignore obsolete failures. Retire exactly once, in
background; don't block unrelated slots. No polling.""",
    {
        "inventory.py": """class Inventory:
    def __init__(self):
        self.idle, self.generation, self.opened = [], 0, 0

    def rotate(self):
        self.generation += 1
        old, self.idle = self.idle, []
        self.opened -= len(old)
        return old
""",
        "pool.py": """import asyncio
from inventory import Inventory

class Pool:
    def __init__(self, limit, dial, retire):
        self.limit, self.dial, self.retire = limit, dial, retire
        self.stock, self.waiting = Inventory(), []

    async def take(self):
        if self.stock.idle:
            return self.stock.idle.pop()
        if self.stock.opened < self.limit:
            self.stock.opened += 1
            return await self.dial(self.stock.generation)
        waiter = asyncio.get_running_loop().create_future()
        self.waiting.append(waiter)
        return await waiter

    def give(self, socket):
        if self.waiting: self.waiting.pop(0).set_result(socket)
        else: self.stock.idle.append(socket)

    def rotate(self):
        for s in self.stock.rotate():
            asyncio.create_task(self.retire(s))

async def smoke():
    p = Pool(2, lambda g: asyncio.sleep(0, object()), lambda s: asyncio.sleep(0))
    a, b = await p.take(), await p.take()
    p.give(a); p.give(b)
    assert await p.take() is a

if __name__ == '__main__': asyncio.run(smoke())
""",
    },
    """import asyncio as aio
from pool import Pool

async def test():
    opens, closes = [], []
    async def gate(log, item):
        f = aio.get_running_loop().create_future()
        log.append((item, f))
        return await f
    p = Pool(2, lambda g: gate(opens,g), lambda s: gate(closes,s))
    def ask(): return aio.create_task(p.take())
    async def check(gens, retired=()):
        for _ in range(30): await aio.sleep(0)
        assert [g for g,f in opens] == gens and not any(f.cancelled() for g,f in opens)
        assert [s for s,f in closes] == list(retired) and not any(f.cancelled() for s,f in closes)
    a,b,c = ask(),ask(),ask(); await check([0,0])
    a.cancel(); await check([0,0])
    x,y,z = object(),object(),object()
    opens[1][1].set_result(x); await check([0,0])
    assert a.cancelled() and b.result() is x and not c.done()
    p.give(x); c.cancel(); p.rotate()
    d,e = ask(),ask(); await check([0,0],[x])
    assert c.cancelled() and not d.done()
    opens[0][1].set_exception(OSError()); await check([0,0,1],[x])
    assert not d.done()
    closes[0][1].set_result(None); await check([0,0,1,1],[x])
    err = OSError('busy')
    opens[3][1].set_exception(err); await check([0,0,1,1],[x])
    assert d.exception() is err and not e.done()
    f = ask(); await check([0,0,1,1,1],[x])
    opens[4][1].set_result(y); await check([0,0,1,1,1],[x])
    assert e.result() is y
    p.rotate(); p.rotate(); opens[2][1].set_result(z)
    await check([0,0,1,1,1],[x,z])
    p.give(y); await check([0,0,1,1,1],[x,z,y])
    closes[2][1].set_result(None); await check([0,0,1,1,1,3],[x,z,y])
    f.cancel(); await aio.sleep(0); w = object()
    opens[5][1].set_result(w); await check([0,0,1,1,1,3],[x,z,y])
    assert f.cancelled() and await aio.wait_for(p.take(),1) is w
    v = ask(); await check([0,0,1,1,1,3],[x,z,y])
    p.give(w); p.rotate(); await check([0,0,1,1,1,3],[x,z,y])
    assert v.result() is w; p.give(w); await check([0,0,1,1,1,3],[x,z,y,w])
    for _,fut in closes[1::2]: fut.set_result(None)
    await check([0,0,1,1,1,3],[x,z,y,w])
    p = Pool(2, lambda g: aio.sleep(0, object()), lambda s: gate(closes,s))
    a,b = await p.take(), await p.take(); p.give(a); p.give(b)
    assert await p.take() is a and await p.take() is b
    p.give(b); p.rotate(); await check([0,0,1,1,1,3],[x,z,y,w,b])
    closes[-1][1].set_result(None)
aio.run(test())
""",
)

TASKS["alias_edits"] = (
    """Repair Directory(notify) in directory.py and aliases.py. Initially empty;
names(uid) returns its tuple of aliases (default ()); owner(alias) the uid or
None. Strings throughout, case sensitive, tuple order matters. Run directory.py.

Within `with d.edit():` use d.replace(rows). Consume a finite one-pass iterable
of (uid, tuple) fully against the unchanged directory, then simultaneously
replace those users' tuples (empty deletes). Swaps allowed. Reject repeated
uids or any alias repeated in the resulting directory with ValueError. Producer
errors take precedence; propagate unchanged. Each replace atomic even if caught.

Changes visible immediately. Nest edits as savepoints: exceptional exit (any
BaseException) restores both indexes and pending notifications to entry state,
propagating unchanged. Successful inner edits merge into parent. Only on outer
success, commit then call notify(uid, before, after) once per net changed uid,
in first touch order (first row in successful replaces, including no-ops,
excluding rolled-back scopes). If callbacks raise Exceptions, still attempt
all then propagate the first unchanged WITHOUT undo. Producers and callbacks
can query but not write. Support 50k users and 50k small edits: constant-time
lookups, edit work proportional to touched data, not directory size.""",
    {
        "aliases.py": """class Index:
    def __init__(self):
        self.users, self.reverse = {}, {}

    def set(self, uid, names):
        for old in self.users.get(uid, ()):
            del self.reverse[old]
        for name in names:
            if name in self.reverse:
                raise ValueError(name)
            self.reverse[name] = uid
        self.users[uid] = names
""",
        "directory.py": """from contextlib import contextmanager
from aliases import Index

class Directory:
    def __init__(self, notify):
        self.notify, self.index, self.pending = notify, Index(), []

    def names(self, uid): return self.index.users.get(uid, ())
    def owner(self, alias): return self.index.reverse.get(alias)

    def replace(self, rows):
        for uid, names in rows:
            self.pending.append((uid, self.names(uid), names))
            self.index.set(uid, names)

    @contextmanager
    def edit(self):
        yield
        for event in self.pending:
            self.notify(*event)
        self.pending.clear()

if __name__ == '__main__':
    events = []
    d = Directory(lambda *e: events.append(e))
    with d.edit():
        d.replace([('u', ('x',))]); d.replace([('u', ())])
    assert not events
""",
    },
    """from directory import Directory
from contextlib import contextmanager
class Abort(BaseException): pass
@contextmanager
def raises(kind, obj=None):
    try: yield
    except kind as e: assert obj is None or e is obj
    else: raise AssertionError(kind)

seen, bad, interrupted = [], OSError(), LookupError()
def report(*event):
    seen.append((event, d.owner('x'), d.names('b')))
    if event[0] == 'c': raise bad
    if event[0] == 'b': raise RuntimeError

d = Directory(report)
x,y,z = ('x',''), ('y',), ('z',)
with d.edit(): d.replace([('a',x),('k',z)])
seen.clear()
with raises(OSError, bad), d.edit():
    d.replace([('c',())])
    with raises(Abort), d.edit():
        d.replace([('a',y)])
        with d.edit(): d.replace([('b',x)])
        assert d.owner('') == 'b'
        raise Abort
    for rows in [[('a',()),('b',z)], [('b',y),('b',())], [('a',y*2)], [('a',y),('b',y)]]:
        with raises(ValueError): d.replace(iter(rows))
    def broken():
        yield 'a',y
        assert d.owner('') == 'a' and d.names('a') == x
        yield 'a',z
        raise interrupted
    with raises(LookupError,interrupted): d.replace(broken())
    assert d.names('b') == () and d.owner('y') is None and d.owner('z') == 'k'
    with d.edit(): d.replace([('b',y),('c',z),('k',())])
    with raises(Abort), d.edit():
        d.replace([('b',z),('c',y)]); raise Abort
    assert not seen and d.names('b') == y and d.owner('z') == 'c'
    d.replace(iter([('a',y),('b',x)]))
    d.replace([('k',z),('c',('q',))])
assert seen == [(e,'b',x) for e in [('c',(),('q',)),('b',(),x),('a',x,y)]]
seen.clear()
with raises(Abort), d.edit():
    with d.edit(): d.replace([('a',x),('b',y)])
    raise Abort
assert d.owner('x') == 'b' and d.names('a') == y and not seen
with d.edit(): d.replace((str(i),(str(i),)) for i in range(49990))
seen.clear()
for i in range(49990):
    with d.edit(): d.replace([(str(i),('p'+str(i),))])
    assert d.owner(str(i)) is None and d.owner('p'+str(i)) == str(i)
assert len(seen) == 49990
""",
)

TASKS["csv_resume"] = (
    r"""Repair Scan(read).pump(send) across rows.py and scan.py for resumable
imports. Pull arbitrary nonempty bytes chunks via read(), b'' permanent EOF.
Drain through EOF returning None. Call send(end, fields) per record: absolute
byte offset (from 0) just past it including terminator, and tuple of strings.
Before pulling again deliver every complete record. On either callback error
propagate unchanged; no progress by that callback. Next pump (possibly new
send) resumes exactly, retrying any failed delivery first. Don't redeliver
successes or read again after EOF. Callbacks non-reentrant. Run scan.py.

Strict UTF-8, comma separated, LF or CRLF terminators; EOF also ends a started
record. Blank line = one empty field. A field starting with double quote ends
at a closing quote; inside, preserve even CR/LF verbatim and decode doubled
quotes as one. No quotes in unquoted fields, no junk after closing quotes,
no bare CR outside quotes. On malformed input raise ValueError with sole arg
the bad record's starting byte offset, also on every later pump without I/O.
No delivery from that record onward. Inputs finite. Linear total parsing time
and space bounded by largest record plus largest chunk, even bytewise.""",
    {
        "rows.py": """import csv

def parse(line): return tuple(next(csv.reader([line.decode()], strict=True)))
""",
        "scan.py": r"""from rows import parse

class Scan:
    def __init__(self, read):
        self.read, self.end, self.tail = read, 0, b''

    def pump(self, send):
        while data := self.read():
            *lines, self.tail = (self.tail + data).split(b'\n')
            for line in lines:
                self.end += len(line)+1
                send(self.end, parse(line.rstrip(b'\r')))
        if self.tail:
            send(self.end+len(self.tail), parse(self.tail))

if __name__ == '__main__':
    rows = []
    Scan(iter([b'"a\nb",', b'c\n', b'']).__next__).pump(lambda *r: rows.append(r))
    assert rows == [(8, ('a\nb','c'))]
""",
    },
    r'''from scan import Scan

pairs = [(b'\r\n',('',)), ('é,🙂,"x\r\n""",\n'.encode(), ('é','🙂','x\r\n"','')),
         (b',"",a\r\n', ('','','a')), (b'"\r"\n', ('\r',)), (b'\n',('',))]
for last,fields in [(b'',()),(b'x,',('x','')), (b'"a"""', ('a"',)), (b'""',('',))]:
    wire, expected = b'', []
    for raw,row in pairs*3 + ([(last,fields)] if last else []):
        wire += raw
        expected.append((len(wire),row))
    for step in (1,2,7,19,1024):
        pos, done, sent, reads, err = 0, 0, set(), set(), ValueError('pause')
        def read():
            global pos
            assert pos <= len(wire) and len(reads)+len(sent) == attempt
            if done < len(expected): assert expected[done][0] > pos or last and done == len(expected)-1
            if pos not in reads:
                reads.add(pos); raise err
            chunk = wire[pos:pos+step]
            pos += len(chunk) or 1
            return chunk
        def send(ticket,*args):
            global done
            assert ticket == attempt == len(reads)+len(sent) and args == expected[done] and args[0] <= pos
            if done not in sent:
                sent.add(done); raise err
            done += 1
        s = Scan(read)
        for attempt in range(1000):
            try: assert s.pump(lambda *a,t=attempt: send(t,*a)) is None
            except ValueError as e: assert e is err
            else: break
        assert pos == len(wire)+1 and done == len(expected) and s.pump(send) is None
for bad in (b'"a" ', b'x"', b'"a""', b'\r', b'\rx', b'x,\xff', b'"\xc3"', b'"x"y\nvalid\n'):
    chunks = iter(['λ\r\n'.encode()+bad[:1],bad[1:],b''])
    out, s = [], Scan(lambda: next(chunks))
    for _ in range(2):
        try: s.pump(lambda *a: out.append(a))
        except ValueError as e: assert e.args == (4,); chunks = iter(())
        else: raise AssertionError(bad)
    assert out == [(4,('λ',))]
from itertools import chain, repeat
out = []
Scan(chain(repeat(b'a',600000), [b'']).__next__).pump(lambda *a: out.append(a))
assert out == [(600000,('a'*600000,))]
''',
)

TASKS["service_swap"] = (
    """Repair hot reload in topology.py and rack.py. Rack(start, stop) starts
empty. live() returns a fresh name -> handle dict. apply(spec) replaces the
whole deployment; spec maps string names to (revision string, tuple of distinct
dependency names). Snapshot it; caller can edit between calls. Missing dependency
or cycle: ValueError before callbacks. Support 30k deep/wide graphs without
changing recursion limits; near-linear work plus sorting. Run rack.py.

Reuse exactly services with unchanged definition (including dependency order)
and all dependencies reused, transitively. For each spec use full topological
order taking lexicographically smallest ready name at each step. Filter that
order for new/rebuilt services; call start(name, revision, tuple of dependency
handles in declared order) returning a unique opaque object. Keep old deployment
visible throughout staging. On start exception call stop(handle) for successful
starts this attempt in reverse order; leave old intact, propagate original.

On success publish together then stop every displaced old handle (including
removed services) in reverse of OLD spec's full order, filtered. Always finish
cleanup despite failures. Raise first stop error if no start error; never undo
publication or retry stops. Propagate errors unchanged. Callbacks may call live()
but not apply(); failures are Exceptions.""",
    {
        "topology.py": """def order(spec):
    seen = set()
    def visit(name):
        if name not in seen:
            seen.add(name)
            for dep in spec[name][1]:
                yield from visit(dep)
            yield name
    for name in sorted(spec):
        yield from visit(name)
""",
        "rack.py": """from topology import order

class Rack:
    def __init__(self, start, stop):
        self.start, self.stop = start, stop
        self.spec, self.handles = {}, {}

    def live(self): return self.handles.copy()
    def apply(self, spec):
        for name in order(spec):
            if self.spec.get(name) != spec[name]:
                rev, deps = spec[name]
                old = self.handles.get(name)
                self.handles[name] = self.start(name, rev, tuple(self.handles[d] for d in deps))
                if old is not None:
                    self.stop(old)
        self.spec = spec

if __name__ == '__main__':
    r = Rack(lambda *a: object(), lambda h: None)
    r.apply({'web': ('v1', ())}); r.apply({})
    assert not r.live()
""",
    },
    """from rack import Rack
def check(spec, starts, stops, failure=None, errors=()):
    global cut, faults
    before = rack.live(); trace.clear()
    cut, faults = failure, {h: OSError() for h in errors}
    expected = boom if failure else next(iter(faults.values()), None)
    try: rack.apply(spec)
    except Exception as e: assert expected is e
    else: assert expected is None
    after = rack.live()
    assert [row[0] for row in trace] == list(starts)+list(stops)
    pool = before.copy()
    for name, visible, rev, deps, handle in trace[:len(starts)]:
        assert visible == before and rev == spec[name][0]
        assert deps == tuple(pool[d] for d in spec[name][1])
        pool[name] = handle
    assert after == (before if failure else {k:pool[k] for k in spec})
    for name, visible, handle in trace[len(starts):]:
        assert visible == after and handle is (pool if failure else before)[name]

def start(name, rev, deps):
    h = object()
    trace.append((name, rack.live(), rev, deps, h))
    if name == cut: raise boom
    names[h] = name
    return h
def stop(h):
    trace.append((names[h], rack.live(), h))
    if names[h] in faults: raise faults[names[h]]

names, trace, boom = {}, [], LookupError()
rack = Rack(start,stop)
spec = {n:('1',tuple(ds)) for n,ds in zip('abcdefz',['z','','b','ac','d','b',''])}
check(spec, 'bcfzade','')
before = rack.live(); rack.live().clear()
for deps in [('?',), ('e',), ('z',)]:
    trace.clear()
    try: rack.apply(dict(spec,z=('2',deps)))
    except ValueError: pass
    else: raise AssertionError(deps)
    assert not trace and rack.live() == before
spec.update(z=('2',()), g=('3',('b',)))
del spec['f']
check(spec,'gzade','dazg','e','dz')
check(spec,'gzade','edazf',errors='eaf')
check(spec,'','')
spec['d'] = ('1',('c','a'))
check(spec,'de','ed')
spec['b'] = ('2',('a',))
check(spec,'bcdeg','edgcb')
spec.update(f=('3',('g',)), t=('2',()))
check(spec,'tf','')
check({},'','fgedcbazt')
r = Rack(lambda n,v,d: object(), lambda h: None)
r.apply({str(i):('',(str(i+1),) if i<29999 else ()) for i in range(30000)})
assert len(r.live()) == 30000
""",
)
