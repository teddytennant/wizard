"""Blind integration repairs: ticket, starter project, private regression."""

TASKS = {}

TASKS["capture_spool"] = (
    """Repair the two-file recorder in stripes.py and capture.py. Run capture.py.
Capture(data, index) starts empty. add(channel, payload) queues a byte string
(snapshot even bytearrays), returning its zero-based record number. Channel
is an int 0..255. committed() counts records through the last successful
index flush. No I/O until drain().

Drain seals queued records as one stripe. In data, group by channel in order
of first appearance in that stripe, retaining arrival order per channel. For
each channel encode each byte as (byte - previous) mod 256, previous initially
0 per channel and carried across records AND stripes. Index in original arrival
order: struct '<BQII' per record (channel, absolute start in data, length,
zlib.crc32 of original payload). Empty records count, including for channel
order, and point at the current position within their group. Fields fit.

For each stripe write all data, flush data (even if empty), write all index,
flush index, then publish count. Files are exclusive initially empty binary
append streams with write, flush and reliable tell() only. Loop on short
writes; zero/None means raise BlockingIOError. A write can append ANY prefix
even on exception; flush can fail too. Stop at first failure and propagate
unchanged. Never rewrite bytes, repeat a successful flush or roll back. Next
drain() must finish the exact frozen stripe FIRST, then any intervening adds
as ONE new stripe. Adds across repeated failures of the old stripe accumulate.
Return None when drained; no I/O if idle. No reentry. Linear work in bytes,
records and I/O calls; don't retain drained stripes.""",
    {
        "stripes.py": """import struct
import zlib


def encode(records, offset):
    data = bytearray()
    index = bytearray()
    for channel, payload in records:
        index.extend(struct.pack('<BQII', channel, offset, len(payload), zlib.crc32(payload)))
        data.extend(payload)
        offset += len(payload)
    return data, index
""",
        "capture.py": """from stripes import encode


class Capture:
    def __init__(self, data, index):
        self.data, self.index = data, index
        self.queue, self.count = [], 0

    def add(self, channel, payload):
        self.queue.append((channel, payload))
        return self.count + len(self.queue) - 1

    def committed(self):
        return self.count

    def drain(self):
        if self.queue:
            data, index = encode(self.queue, self.data.tell())
            self.data.write(data)
            self.index.write(index)
            self.index.flush()
            self.count += len(self.queue)
            self.queue.clear()


if __name__ == '__main__':
    from io import BytesIO
    d, i = BytesIO(), BytesIO()
    c = Capture(d, i)
    c.add(1, b'ab')
    c.add(0, b'X')
    c.add(1, b'a')
    c.drain()
    assert d.getvalue() == bytes([97, 1, 255, 88]) and c.committed() == 3
""",
    },
    r"""from capture import Capture
import struct, zlib, random

# Each stream admits bytes only up to the next explicit fault or flush.
class Stream:
    def __init__(self, tag):
        self.tag, self.buf = tag, bytearray()
    def tell(self): return len(self.buf)
    def write(self, block):
        assert stages[0][0] == self.tag and block
        target = stages[0][1]
        assert len(self.buf) < len(target)
        action = faults.get((self.tag, self.tell()))
        if action:
            if action == 'zero': return 0
            if action == 'none': return None
            if action == 'before': raise fault
        n = min(len(block), 1 + len(self.buf) % 4, len(target)-len(self.buf))
        if faults.get((self.tag, len(target)-1)) and not action:
            n = min(n, len(target)-1-len(self.buf))
        if action == 'after': n = 1
        assert bytes(block[:n]) == target[len(self.buf):len(self.buf)+n]
        self.buf.extend(block[:n])
        if action: raise fault
        return n
    def flush(self):
        assert stages[0] == (self.tag, bytes(self.buf))
        if faults.get((self.tag, 'flush')): raise fault
        stages.pop(0)

r = random.Random(38)
d, i = Stream('d'), Stream('i')
c = Capture(d, i)
stages, batch, last = [], [], {}
data = index = b''
issued = 0

def enqueue(rows):
    global issued
    for k, b in rows:
        tmp = bytearray(b)
        assert c.add(k, tmp) == issued
        tmp[:] = b'changed'
        batch.append((k, b))
        issued += 1

def seal():
    global data, index
    offsets = {}
    for j in sorted(range(len(batch)), key=lambda j: [k for k,b in batch].index(batch[j][0])):
        k, b = batch[j]
        offsets[j] = len(data)
        for x in b:
            data += bytes([(x-last.get(k,0)) % 256])
            last[k] = x
    for j,(k,b) in enumerate(batch):
        index += struct.pack('<BQII', k, offsets[j], len(b), zlib.crc32(b))
    stages.extend([('d', data), ('i', index)])
    batch.clear()

def attempt(count, key=None, mode=None):
    global faults, fault
    faults, fault = {key: mode}, OSError(key)
    try: assert c.drain() is None and key is None
    except OSError as e:
        assert key is not None
        if mode in ('zero','none'): assert isinstance(e, BlockingIOError)
        else: assert e is fault
    assert c.committed() == count
    if key is None: assert not stages

attempt(0)
enqueue([(255,b''),(0,b'ab'),(255,b'\xff\0'),(0,b'a')])
seal()
attempt(0, ('d',0), 'none')
enqueue([(0,b''),(7,b'A')])
attempt(0, ('d',0), 'after')
attempt(0, ('d',1), 'zero')
attempt(0, ('d',len(data)-1), 'after')
attempt(0, ('d','flush'), True)
enqueue([(0,b'\x06'), (7,b'BC')])
attempt(0, ('i',0), 'before')
attempt(0, ('i',0), 'after')
attempt(0, ('i','flush'), True)
enqueue([(255,b'x')])
seal()
attempt(4, ('d',len(d.buf)), 'after')
for turn in range(30):
    before = issued
    enqueue([(r.choice([0,7,255,1]), r.randbytes(0 if not turn else r.randrange(9))) for _ in range(9)])
    seal()
    attempt(before, ('i',len(index)-153), 'after')
    attempt(before, ('i','flush'), True)
attempt(issued)
attempt(issued)
assert (d.buf,i.buf) == (data,index)
""",
)

TASKS["rename_recovery"] = (
    """Repair bulk file renames in paths.py and mover.py. Run mover.py.
Mover(exists, move).apply(pairs) consumes a finite one-pass iterable of
(old,new) basenames. Read all before callbacks; producer errors win. Reject
repeated sources or destinations, missing sources and occupied destinations
outside the source set with ValueError before moving anything. Self-maps
participate in validation only. Names are nonempty strings without '/'.

Order disjoint components by least SOURCE name in each. Execute a path from
the vacant end back. For a cycle, park its least name p at 'tmp/'+p (always
initially vacant), fill each vacancy in turn, then move the parked file to
its destination. move(a,b) needs occupied a and vacant b. On exception it
might still have completed the move. exists(name) is reliable. No concurrent
changes, no reentry. All errors are Exceptions; propagate unchanged.

At first forward error, undo all actual moves including any just completed,
in reverse order, then raise the forward error. If an inverse raises but took
effect, keep going. If it didn't, defer that inverse and the rest of THAT
component but continue with earlier components. Keep deferred work. recover()
makes one more such undo pass in the same order, raising its first error
(if any) AFTER the pass, even if fully restored. While any undo remains,
apply raises RuntimeError before consuming input. Both methods return None
on success; empty recovery harmless. Support long chains without recursion,
near-linear work plus sorting.""",
    {
        "paths.py": """def plan(pairs, exists):
    changes = dict(pairs)
    return [(a, b) for a, b in sorted(changes.items()) if a != b]
""",
        "mover.py": """from paths import plan


class Mover:
    def __init__(self, exists, move):
        self.exists, self.move = exists, move
        self.undo = []

    def apply(self, pairs):
        try:
            for a, b in plan(pairs, self.exists):
                self.move(a, b)
                self.undo.append((b, a))
        except Exception:
            self.recover()
            raise
        self.undo.clear()

    def recover(self):
        while self.undo:
            self.move(*self.undo.pop())


if __name__ == '__main__':
    fs = {'a': 1, 'b': 2}
    def move(a, b):
        assert b not in fs
        fs[b] = fs.pop(a)
    Mover(fs.__contains__, move).apply([('a', 'b'), ('b', 'a')])
    assert fs == {'a': 2, 'b': 1}
""",
    },
    """from mover import Mover

# h->d->a->b->c->f->x; q<->r; g,z fixed.
pairs = list(zip('rzaqbdhfcg', 'qzbrcadxfg'))
path = [('f','x'),('c','f'),('b','c'),('a','b'),('d','a'),('h','d')]
cycle = [('q','tmp/q'),('r','q'),('tmp/q','r')]
pairs += [('k','m'),('j','k'),('m','j')]
mid = [('j','tmp/j'),('m','j'),('k','m'),('tmp/j','k')]
steps = path + mid + cycle
orig = {a:object() for a,b in pairs}
orig['taken'] = object()
end = {b:orig[a] for a,b in pairs} | {'taken':orig['taken']}

def move(a,b):
    assert a in fs and b not in fs
    calls.append((a,b))
    err, after = failures.get(len(calls), (None, False))
    if not err or after: fs[b] = fs.pop(a)
    if err: raise err

def run(fn, expected, error=None, faults=None):
    global failures
    failures = faults or {}
    calls.clear()
    try: assert fn() is None
    except Exception as e: assert e is error or type(e) is error, e
    else: assert error is None
    assert calls == expected, calls

def inverse(xs): return [(b,a) for a,b in xs[::-1]]
def apply(): return m.apply(iter(pairs))
def blocked():
    raise AssertionError('consumed input')
    yield

calls = []
fs = orig.copy()
m = Mover(fs.__contains__, move)
run(apply, steps)
assert fs == end
fs = orig.copy()
m = Mover(fs.__contains__, move)
for bad in [('z','z'),('a','y'),('taken','z'),('u','v'),('taken','x')]:
    run(lambda: m.apply(iter(pairs+[bad])), [], ValueError)
run(lambda: m.apply([('a','taken')]), [], ValueError)
err = LookupError('producer')
def broken():
    yield from pairs*2
    raise err
run(lambda: m.apply(broken()), [], err)

for n in range(1,len(steps)+1):
    for after in [False,True]:
        err = OSError(n)
        run(apply, steps[:n]+inverse(steps[:n-1+after]), err, {n:(err,after)})
        run(m.recover, [])
        assert fs == orig

p,j,q = map(inverse,(path,mid,cycle))
a,b,c = OSError(1), OSError(2), OSError(3)
run(apply, steps+q[:2]+j[:1]+p[:3], a,
    {13:(a,True),14:(b,True),15:(c,False),16:(b,False),19:(c,False)})
run(lambda: m.apply(blocked()), [], RuntimeError)
run(m.recover, q[1:]+j[:2]+p[2:3], c, {1:(c,True),4:(a,False),5:(b,False)})
run(lambda: m.apply([]), [], RuntimeError)
run(m.recover, j[1:]+p[2:], b, {3:(b,True)})
assert fs == orig
run(apply, steps)
assert fs == end
run(m.recover, [])
assert fs == end

fs = {x:x for x in 'zcby'}
m = Mover(fs.__contains__,move)
run(lambda:m.apply(zip('cyzb','0cb9')), [('b','9'),('z','b'),('c','0'),('y','c')])
assert fs == dict(zip('9b0c','bzcy'))

names = [str(x) for x in range(6001)]
chain = list(zip(names,names[1:]))
fs = {k:k for k in names[:-1]}
m = Mover(fs.__contains__,move)
run(lambda:m.apply(iter(chain)), chain[::-1])
assert fs == {b:a for a,b in chain}
""",
)

TASKS["ordered_ship"] = (
    """Repair async ship(items, width, load, send, drop) in window.py and ship.py.
One asyncio loop. Run ship.py. Fill a rolling window from a finite synchronous
one-pass iterable: pull up to width items initially (positive int), then one
replacement after EACH successful send AND drop, until exhausted. Schedule
async load(item) concurrently for the window. A producer exception ends pulls
and acts like a failed load at that position. Observe outcomes strictly in
input order, regardless of completion: await send(handle) then drop(handle)
serially for each success. Return the number sent. Handles are opaque, even
Exception objects are possible values.

On the first in-order error (including send/drop), stop and propagate that
same exception AFTER cleanup. On caller cancellation stop too; interrupt a
pending send. Cancel all unfinished loads, then join ALL outstanding loads
and retrieve their outcomes. Drop every acquired but not yet dropped handle
exactly once in input order, including a failed send's handle and late load
successes. Cleanup failures never mask the cause or stop cleanup. A failed
drop counts as dropped. Callbacks raise ordinary Exceptions; loads may also
catch cancellation, finish asynchronously and return a handle or fail.

Caller cancellation wins even during cleanup. Repeated cancellation must not
interrupt drops or cleanup, leak work or change cancellation to success. If
cancelled during a normal drop, may finish that drop before aborting. No
polling or unbounded buffering.""",
    {
        "window.py": """import asyncio


def prefetch(items, width, load):
    return [asyncio.create_task(load(item)) for item in items]


async def discard(tasks):
    for task in tasks:
        task.cancel()
""",
        "ship.py": """import asyncio
from window import prefetch, discard


async def ship(items, width, load, send, drop):
    tasks = prefetch(items, width, load)
    sent = 0
    try:
        for task in tasks:
            handle = await task
            await send(handle)
            await drop(handle)
            sent += 1
    finally:
        await discard(tasks)
    return sent


if __name__ == '__main__':
    seen = []
    async def load(x): return x
    async def send(x): raise OSError(x)
    async def drop(x): seen.append(x)
    try:
        asyncio.run(ship([4], 1, load, send, drop))
    except OSError:
        assert seen == [4]
    else:
        raise AssertionError
""",
    },
    """import asyncio as a
from ship import ship

async def fails(job, error):
    try: await job
    except Exception as e: assert e is error
    else: raise AssertionError

async def normal():
    sent, dropped, pulled = [], [], []
    handles = [ValueError(), None, [], {}, object(), 0]
    def items():
        for i in range(6):
            assert i < len(dropped)+3
            pulled.append(i)
            yield i
    async def load(i): return handles[i]
    async def send(h):
        assert len(pulled) == min(6,len(sent)+3) and h is handles[len(sent)]
        assert len(dropped) == len(sent)
        sent.append(h)
    async def drop(h): dropped.append(h)
    assert await ship([], 1, load, send, drop) == 0
    assert await ship(items(), 3, load, send, drop) == 6
    assert sent == dropped == handles

async def ordering(where):
    # Last load completes before the head. Iterator fails on first refill.
    last, ready = a.Event(), a.Event()
    err, tail = LookupError(where), OSError()
    log = []
    def items():
        yield from range(3)
        log.append('pull')
        raise tail
    async def load(i):
        if i == 2:
            last.set()
            if where == 'load': raise OSError('later')
        if i == 1:
            await last.wait()
            ready.set()
            if where == 'load': raise err
        if i == 0: await ready.wait()
        return i
    async def send(i):
        log.append(('s',i))
        if i == 1 and where == 'send': raise err
    async def drop(i):
        log.append(('d',i))
        if i == 1 and where == 'drop': raise err
        if where == 'send' and i >= 1: raise OSError('cleanup')
    await fails(ship(items(), 3, load, send, drop), tail if where=='pull' else err)
    expected = [('s',0),('d',0),'pull']
    if where != 'load': expected += [('s',1),('d',1)]
    if where == 'pull': expected.append(('s',2))
    if where != 'load': expected.append(('d',2))
    assert log == expected, log

async def abort(where):
    entered, dropping, release, never = [a.Event() for _ in range(4)]
    started = [a.Event() for _ in range(4)]
    joining, resume = a.Event(), a.Event()
    cancelled, sent, dropped = [], [], []
    err = ValueError()
    async def load(i):
        started[i].set()
        if i == 0:
            for e in started: await e.wait()
            if where != 'head': return i
            entered.set()
        if i == 1: return i
        try: await never.wait()
        except a.CancelledError:
            cancelled.append(i)
            if i == 2: raise OSError('late')
            if i == 3 and where == 'send':
                joining.set()
                await resume.wait()
            return i
    async def send(i):
        sent.append(i)
        if where == 'send':
            entered.set()
            await never.wait()
        if where in ('cleanup','failure'): raise err
    async def drop(i):
        if i == 0:
            if where == 'drop': entered.set()
            dropping.set()
            await release.wait()
        dropped.append(i)
        if i < 2: raise OSError('dispose')
    job = a.create_task(ship(range(8),4,load,send,drop))
    if where not in ('cleanup','failure'):
        await entered.wait()
        job.cancel()
    if where == 'send':
        await joining.wait()
        job.cancel()
        resume.set()
    await dropping.wait()
    if where != 'failure': job.cancel()
    release.set()
    if where == 'failure': await fails(job, err)
    else:
        try: await job
        except a.CancelledError: pass
        else: raise AssertionError
    assert sorted(cancelled) == ([0,2,3] if where == 'head' else [2,3])
    assert sent == ([] if where == 'head' else [0])
    assert dropped == [0,1,3]

async def main():
    await normal()
    for where in ('pull','load','send','drop'): await ordering(where)
    for where in ('failure','cleanup','send','drop','head'): await abort(where)

a.run(main())
""",
)

TASKS["binding_edits"] = (
    r"""Repair script refactoring across syntax.py and rename.py. Run rename.py.
Source is Unicode without surrogates. All offsets are zero-based UTF-8 byte
positions. Case sensitive. Ignore spaces, tabs, CR, LF, // comments to LF or
EOF, and nesting /* ... */ comments between tokens. IDs use longest match
[A-Za-z_][A-Za-z_0-9]* except reserved let. Strings are double quoted; a
backslash inside consumes the next character literally; newlines allowed.

program = statement*
statement = '{' program '}' | 'let' ID '=' expr ';' | expr ';'
expr = atom ('.' ID | '(' [expr (',' expr)*] ')')*
atom = ID | string | '(' expr ')'

bindings(text) returns a dict from each variable token's start to its binding
(declaration ID's start). Include declaration IDs bound to themselves; use
None for free references. IDs after dots are fields, NOT variables. A let
shadows earlier bindings from AFTER its semicolon to the end of the enclosing
block/program. Redeclarations in one scope are legal.

rename(text, edits) takes a dict from declaration OR bound reference starts
to new ID strings. Simultaneously rename each selected binding and ALL its
references; preserve every other character. Multiple requests for the same
binding must agree. Reject invalid targets, names, disagreements or ANY change
of resolution (compare declaration identities, including references which
were free). Swaps and harmless shadowing are fine. Return the new text. All
errors including malformed source in either API raise ValueError. Linear work;
assume syntactic nesting at most 60.""",
    {
        "syntax.py": r"""import re


def bindings(text):
    result = {}
    env = {}
    for m in re.finditer(r'(let\s+)?(\w+)', text):
        name = m.group(2)
        if m[1]:
            env[name] = m.start(2)
        result[m.start(2)] = env.get(name)
    return result
""",
        "rename.py": r"""from syntax import bindings


def rename(text, edits):
    for start, target in sorted(bindings(text).items(), reverse=True):
        if target in edits:
            end = start
            while end < len(text) and text[end].isalnum():
                end += 1
            text = text[:start] + edits[target] + text[end:]
    return text


if __name__ == '__main__':
    s = 'let x = x; { let x = x; x.x; } x;'
    assert rename(s, {4:'outer'}) == 'let outer = x; { let x = outer; x.x; } outer;'
""",
    },
    r'''import random
from syntax import bindings
from rename import rename

def reject(fn, *args):
    try: fn(*args)
    except ValueError: return
    raise AssertionError(args)

for bad in ['let a=x; {', '}', ';', 'let = a;', 'let x=;', 'let x=x',
            'let a a;', 'let a=b;;', 'x y;', 'x.let;', 'let let=a;', 'x.();',
            'f(,x);', 'f(x,);', '(x,y);', 'a(b;', 'a(b));', '();', 'a/;','a/*/',
            '/* /* */', 'x; */', 'a.9x;', 'f(é);', 'x\v;', '"abc', '"a\\";',
            'let x = f({x;});', 'a/*foo*/b;', 'a = b;', 'b();let x =x; x..a;']:
    reject(bindings, bad)
    reject(rename, bad, {})
for good in ['', ' //}', '{} /*"*/', '"".x("");', '/* /* a */ // */']:
    assert bindings(good) == {} and rename(good,{}) == good

# Build source from labelled spans, independently of tokenization.
# A declaration is published by the following ! marker (the semicolon).
template = r"""/* π /* let x = x; */ } */
let/**/|+x| = |-x|.x("猫\" //", |-free|)|!|
let |+y| = (|-x|)(|-x|.y, "/*
}")|!| //🐈 x
|{|let |+x| = |-y|.x(|-x|)|!| |-x| . /* y */ y (|-y|);
|{|let |+z| = |-x||!| |-free|(|-z|, |-y|);|}|
let |+x| = |-x||!| |-x|(|-y|);|}|
|-x|(|-y|);|{|let |+z| = |-let2||!| |-z|.z();|}| //end""".replace('\n','\r\n').split('|')

def render(changes):
    scope, owners, pos, chunks, table = [{}], [], 0, [], {}
    starts = []
    for part in template:
        if part in ('{','}'):
            if part == '{': scope.append(scope[-1].copy())
            else: scope.pop()
        elif part == '!':
            scope[-1][name] = decl
            part = ';'
        elif part.startswith(('+','-')):
            owner = original[len(owners)] if changes else None
            word = changes.get(owner, part[1:])
            if part[0] == '+':
                decl, name = len(owners), word
                dest = decl
            else: dest = scope[-1].get(word)
            owners.append(dest)
            starts.append(pos)
            table[pos] = None if dest is None else starts[dest]
            part = word
        chunks.append(part)
        pos += len(part.encode())
    return ''.join(chunks), table, owners

text, expected, original = render({})
assert bindings(text) == expected
positions = list(expected)
for p in range(len(text.encode())+1):
    if expected.get(p) is None: reject(rename,text,{p:'new'})
for name in ['', 'x.y','9','let','x ','π','\na','x\n']:
    reject(rename,text,{positions[0]:name})
refs = [positions[i] for i,x in enumerate(original) if x == 0]
reject(rename,text,{refs[0]:'v', refs[-1]:'w'})

r = random.Random(125)
ids = sorted(set(original)-{None})
plans = [{ids[0]:'y', ids[1]:'x', ids[2]:'y', ids[4]:'y'}, dict.fromkeys(ids,'_')]
for _ in range(200):
    plans.append({i:r.choice(['x','y','z','let2','free','_X9','v'+str(i)])
                  for i in r.sample(ids,r.randint(1,len(ids)))})
for plan in plans:
    edits = {}
    for i,word in plan.items():
        choices = [p for p,t in expected.items() if t == positions[i]]
        for p in r.sample(choices,r.randint(1,len(choices))): edits[p] = word
    new, table, owners = render(plan)
    if owners != original: reject(rename,text,edits)
    else:
        assert rename(text,edits) == new
        assert bindings(new) == table
''',
)
