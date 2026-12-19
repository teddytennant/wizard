"""Blind repository repairs: prompt, starting tree, private Python checks."""

TASKS = {}

TASKS["trace_pack"] = (
    """Repair the recorder codec across bits.py and trace.py. pack(samples)
takes a one-pass iterable of signed 64-bit integers and returns bytes; unpack(blob)
returns the list. The archive must be byte reproducible. Reject EVERY noncanonical
or malformed bytes input with ValueError (including padding, overflow, truncation,
extra bytes and nonoptimal widths). Don't allocate by an untrusted count.

Format: uint32 little-endian sample count then consecutive blocks of 32 samples
(last possibly short). Predict x from the previous two original samples as
2*last-older; missing history is zero, NEVER reset at block boundaries. Wrap
x-prediction to signed 64 bits, then zigzag (0,-1,1,-2,... -> 0,1,2,3,...).
Reconstructed samples wrap too.

For each block write one width byte w (0..64), then the low w bits of each
code packed contiguously least-significant bit first, zero-pad to a byte.
Then, for each low field equal to all ones (every field if w=0), append the
code's remaining high bits as shortest unsigned LEB128, even if zero. Widths
that would lose any other high bits are ineligible. Choose the shortest legal
block, ties smallest w. Handle 100k samples. Run trace.py for smoke tests.""",
    {
        "bits.py": r"""def leb(n):
    out = bytearray()
    while n >= 128:
        out.append(128 | (n & 127))
        n >>= 7
    out.append(n)
    return out


def block(codes):
    w = max(map(int.bit_length, codes))
    word = sum(x << (i*w) for i,x in enumerate(codes))
    return bytes([w]) + word.to_bytes((w*len(codes)+7)//8, 'little')


def read(data, pos, n):
    w = data[pos]
    end = pos+1+(n*w+7)//8
    word = int.from_bytes(data[pos+1:end], 'little')
    return [(word >> (i*w)) & ((1<<w)-1) for i in range(n)], end
""",
        "trace.py": r"""from bits import block, read


def pack(samples):
    xs = list(samples)
    out = bytearray(len(xs).to_bytes(4, 'little'))
    for start in range(0, len(xs), 32):
        last = 0
        codes = []
        for x in xs[start:start+32]:
            d = x-last
            codes.append((d<<1) ^ (d>>63))
            last = x
        out.extend(block(codes))
    return bytes(out)


def unpack(blob):
    pos = 4
    xs = []
    n = int.from_bytes(blob[:pos], 'little')
    while len(xs) < n:
        codes, pos = read(blob, pos, min(n-len(xs),32))
        last = 0
        for c in codes:
            last += (c>>1) ^ -(c&1)
            xs.append(last)
    return xs


if __name__ == '__main__':
    assert pack([0]) == bytes.fromhex('01000000 00 00')
    assert unpack(pack(range(60))) == list(range(60))
""",
    },
    r"""from trace import pack, unpack
from random import Random


def encode(xs, force=None):
    out = len(xs).to_bytes(4,'little')
    arr = [0,0] + xs
    codes = []
    for a,b,c in zip(arr,arr[1:],xs):
        x = (c-2*b+a+2**63)%2**64-2**63
        codes.append(2*abs(x)-(x<0))
    for i in range(0,len(xs),32):
        opts = []
        for w in range(65):
            m = 2**w-1
            low = 0
            rest = []
            for j,x in enumerate(codes[i:i+32]):
                low |= (x&m) << (j*w)
                if x&m == m:
                    x >>= w
                    while x > 127:
                        rest.append(128+x%128)
                        x //= 128
                    rest.append(x)
                elif x > m:
                    break
            else:
                opts.append(bytes([w])+low.to_bytes(((j+1)*w+7)//8,'little')+bytes(rest))
        out += min(opts,key=len) if force is None else opts[force]
    return out


def reject(buf):
    try:
        unpack(buf)
    except ValueError:
        return
    raise AssertionError(buf[:50])


r = Random(217)
edge = [0,1,-1,-64,64,2**63-1,-2**63]
for xs in [[],edge*18,list(range(99)),[0]*31+[-2**63],[-1]*33] + [
    [r.choice(edge) if i%4 else r.randrange(-2**63,2**63) for _ in range(i)]
    for i in range(1,131)]:
    buf = encode(xs)
    assert pack(iter(xs)) == buf and unpack(buf) == xs
    for other in (encode(xs,0),encode(xs,-1),buf+b'\0',buf[:-1]):
        if other != buf:
            reject(other)
    for _ in range(4):
        k = r.randrange(len(buf))
        bad = buf[:k]+bytes([buf[k] ^ (1<<r.randrange(8))])+buf[k+1:]
        try:
            got = unpack(bad)
        except ValueError:
            continue
        assert encode(got) == bad

for w in range(1,64):
    # Last residual hits a narrow escape, other fields stay below it.
    xs = [0]*30+[2**(w-1)-1,2**w-2-3*2**(w-1)]
    buf = encode(xs)
    assert pack(xs) == buf and unpack(buf) == xs
    if w == 5:
        for i in range(len(buf)):
            reject(buf[:i])
for tail in [b'',b'\0',b'\0\x80\0', b'\0'+b'\x80'*9+b'\x02',
             b'\x41'+bytes(9),b'\xff', b'\0'+b'\x81'*50000+b'\0']:
    reject(b'\1\0\0\0'+tail)
reject(b'\xff'*4)
buf = encode([0]*7)
assert buf[4] == 1
reject(buf[:-1]+b'\x80')
xs = [r.randrange(-2**63,2**63) if i%64 < 32 else i for i in range(100000)]
assert unpack(pack(iter(xs))) == xs
""",
)

TASKS["render_slots"] = (
    """Repair Pool in slots.py for a single asyncio loop. Limits and requests
are nonempty dicts from resource names (strings) to positive int units. Requests
use known names and fit the original limits in isolation. All public calls are synchronous.

submit(needs) snapshots the dict and returns a new asyncio Task. Queue at CALL
time. Reserve all requested units atomically as soon as they fit AND the request
is oldest still queued on EACH requested resource. Even a blocked request bars
followers on those resources; unrelated jobs proceed. Drain to a fixed point on
each state change. The task returns a distinct lease with idempotent release().
free() returns a fresh dict of currently unreserved units, including zeros.
resize(name, limit) sets a nonnegative limit without revocation (free may go
negative). Submissions may wait through any number of resizes.

Calling cancel() before task completion must work even before its first turn
or between reservation and delivery. Never leak units or block successors;
clean up by the time a caller awaiting the still-pending task receives
CancelledError. Allow loop callbacks for cleanup; simultaneous cancellations
may take effect in any order.
Cancelling a completed task has no effect. Keep no background workers or
unhandled errors. Handle 50k calls with long queues; don't rescan waiters on
release or resize. Run slots.py for a failing example.""",
    {
        "slots.py": r"""import asyncio


class Lease:
    def __init__(self, pool, needs):
        self.pool, self.needs = pool, needs

    def release(self):
        for key, qty in self.needs.items():
            self.pool.used[key] -= qty
        self.pool.changed.set()


class Pool:
    def __init__(self, limits):
        self.limits = limits.copy()
        self.used = dict.fromkeys(limits, 0)
        self.changed = asyncio.Event()

    def free(self):
        return {k: self.limits[k]-u for k,u in self.used.items()}

    def resize(self, name, limit):
        self.limits[name] = limit
        self.changed.set()

    def submit(self, needs):
        async def run():
            while any(self.free()[k] < n for k,n in needs.items()):
                self.changed.clear()
                await self.changed.wait()
            for key, qty in needs.items():
                self.used[key] += qty
            return Lease(self, needs)
        return asyncio.create_task(run())


if __name__ == '__main__':
    async def main():
        p = Pool({'gpu': 2})
        job = p.submit({'gpu': 1})
        assert p.free()['gpu'] == 1
        lease = await job
        lease.release()
        lease.release()
        assert p.free()['gpu'] == 2
    asyncio.run(main())
""",
    },
    r"""import asyncio, gc
from random import Random
from slots import Pool


async def turns():
    for _ in range(8):
        await asyncio.sleep(0)


async def main():
    loop = asyncio.get_running_loop()
    errors = []
    loop.set_exception_handler(lambda loop, ctx: errors.append(ctx))
    p = Pool({'a':2,'b':2})
    for started in (True,False):
        for grant in (False,True):
            p.resize('a',0)
            x = p.submit({'a':2,'b':1})
            y = p.submit({'b':1})
            assert isinstance(x,asyncio.Task) and p.free()['b'] == 2
            if started:
                await turns()
                assert not x.done() and not y.done()
            if grant:
                p.resize('a',2)
                assert p.free() == {'a':0,'b':0}
            assert x.cancel()
            try:
                await x
            except asyncio.CancelledError:
                pass
            else:
                assert False
            assert p.free() == {'a':2*grant,'b':1}
            await turns()
            assert y.done() and not y.cancel()
            y.result().release()
    x = p.submit({'b':2})
    assert p.free()['b'] == 0 and x.cancel()
    await turns()
    assert x.cancelled() and p.free()['b'] == 2

    r = Random(671)
    limits = dict.fromkeys(['a','b','c','d',''],4)
    avail = limits.copy()
    p = Pool(limits.copy())
    waiting, active = {}, {}

    def drain():
        blocked = set()
        for job,need in list(waiting.items()):
            if blocked.intersection(need) or any(avail[k]<v for k,v in need.items()):
                blocked.update(need)
            else:
                active[job] = waiting.pop(job)
                for k,v in need.items():
                    avail[k] -= v
        assert p.free() == avail
        p.free().clear()

    for i in range(1500):
        op = r.randrange(10)
        if op < 4:
            need = {k:r.randint(1,4) for k in r.sample(list(limits),r.randint(1,3))}
            job = p.submit(need)
            waiting[job] = need.copy()
            need.clear()
        elif op < 6 and waiting:
            job = r.choice(list(waiting))
            del waiting[job]
            assert job.cancel()
            await turns()
            assert job.cancelled()
        elif active and op < 9:
            job = r.choice(list(active))
            lease = job.result()
            for k,v in active.pop(job).items():
                avail[k] += v
            lease.release()
            lease.release()
        else:
            k = r.choice(list(limits))
            value = r.randrange(8)
            avail[k] += value-limits[k]
            limits[k] = value
            p.resize(k,value)
        drain()
        await turns()
        assert all(j.done() for j in active) and not any(j.done() for j in waiting)
    for j in waiting:
        j.cancel()
    await turns()
    for j in active:
        j.result().release()
    assert p.free() == limits

    p = Pool({'a':1,'b':1})
    first = await p.submit({'a':1})
    jobs = [p.submit({'a':1,'b':1}) for _ in range(16000)]
    await asyncio.sleep(0)
    for j in jobs[1::2]:
        j.cancel()
    await turns()
    first.release()
    for j in jobs[::2]:
        assert p.free()['b'] == 0
        (await j).release()
    assert p.free() == {'a':1,'b':1}
    await turns()
    gc.collect()
    assert not errors and asyncio.all_tasks() == {asyncio.current_task()}

asyncio.run(main())
""",
)

TASKS["bridge_works"] = (
    """Repair forecast(n, roads, proposals) in routes.py. Depots 0 and n-1
(n>=2) need travel times during roadworks. roads is a list of undirected
(u,v,time) triples on vertices 0..n-1 with positive integer times. Loops,
parallel roads, disconnected regions and tied shortest routes are normal.
Each proposal (zero-based road index, new time) independently REPLACES that
road's time with a nonnegative integer, or None to close it. Return a list
of exact shortest times from 0 to n-1, None if unreachable. No input mutation.

Handle a one-pass proposal stream. Up to 100k vertices, 200k roads and 200k
proposals, including changing every road on a long best route. Preprocess in
near-linear time (log factors OK), O(1) per proposal. Run routes.py for tests.""",
    {
        "routes.py": r"""import heapq


def times(graph, start):
    best = {start: 0}
    queue = [(0,start)]
    while queue:
        d,u = heapq.heappop(queue)
        if d != best[u]:
            continue
        for v,w in graph[u]:
            if v not in best or best[v] > d+w:
                best[v] = d+w
                heapq.heappush(queue, (d+w,v))
    return best


def forecast(n, roads, proposals):
    graph = [[] for _ in range(n)]
    for u,v,w in roads:
        graph[u].append((v,w))
        graph[v].append((u,w))
    a,b = times(graph,0), times(graph,n-1)
    results = []
    for idx,t in proposals:
        u,v,_ = roads[idx]
        d = a[n-1]
        if t is not None:
            d = min(d,a[u]+t+b[v])
        results.append(d)
    return results


if __name__ == '__main__':
    roads = [(1,0,3),(1,2,2),(0,2,7)]
    assert forecast(3, roads, [(0,None),(0,0),(1,3)]) == [7,2,6]
""",
    },
    r"""from routes import forecast
from random import Random


def slow(n, roads, idx, cost):
    d = [float('inf')]*n
    d[0] = 0
    for _ in range(n-1):
        for i,(u,v,w) in enumerate(roads):
            if i == idx:
                if cost is None:
                    continue
                w = cost
            d[u] = min(d[u],d[v]+w)
            d[v] = min(d[v],d[u]+w)
    return None if d[-1] == float('inf') else d[-1]


r = Random(931)
for i in range(260):
    n = r.randrange(2,12)
    roads = [(r.randrange(n),r.randrange(n),r.randint(1,5)) for _ in range(r.randrange(24))]
    if i%2:
        roads += [(u+1,u,r.choice([1,1,2,10**100+1])) for u in range(n-1)]
    queries = [(j,t) for j in range(len(roads)) for t in [None,0,1,5,10**130]]
    r.shuffle(queries)
    expected = [slow(n, roads, *q) for q in queries]
    orig = roads.copy()
    assert forecast(n,roads,iter(queries)) == expected and roads == orig

# Nested bypasses with separate entry/exit ramps and shuffled orientations.
k = 20000
end = 3*k+1
path = list(range(2*k+1))+[end]
roads = [(a,b,7) for a,b in zip(path,path[1:])]
for i in range(k):
    mid = 2*k+1+i
    roads.extend([(mid,i,7*(k-i)+1),(2*k-i,mid,7*(k-i)+k-i)])
base = 7*(2*k+1)
queries, answers = [], []
for i in range(2*k+1):
    extra = k-min(i,2*k-1-i)+1
    for t in (None,0,7+extra//2,7+extra+1):
        queries.append((i,t))
        if i == 2*k:
            answers.append(None if t is None else base-7+t)
        else:
            answers.append(base+(extra if t is None else min(extra,t-7)))
assert forecast(end+1,roads,iter(queries)) == answers
""",
)

TASKS["snapshot_feed"] = (
    """Repair changes(records, cuts) across history.py and feed.py. Restore a
backup's incremental change feed without materializing each snapshot. records
is a one-pass iterable of (time, key, end, value). Times are integers; replay
in increasing time, breaking ties by original input order. Keys and values are
arbitrary bytes. end=None assigns that value at key (value=None deletes it).
A bytes end > key deletes the entire half-open interval [key,end); its value
is always None. Later writes can resurrect keys.

cuts is a strictly increasing list of integer snapshot times. Return a list of
(cut, key, new value or None) sorted by cut then key, ONLY for values changed
since the previous snapshot. First comparison is against empty. Snapshot t
includes all records through t. Omit transient changes and identical rewrites.
Handle 150k records and 100k snapshots in near-linear time and space (log
factors OK) even when range deletions cover billions of key/version pairs.
Run feed.py for a repro.""",
    {
        "history.py": r"""def timeline(records):
    return sorted(records, key=lambda row: row[0])


def apply(state, record):
    _,key,end,value = record
    if end:
        for k in list(state):
            if key <= k <= end:
                del state[k]
    elif value:
        state[key] = value
    else:
        state.pop(key,None)
""",
        "feed.py": r"""from history import timeline, apply


def changes(records, cuts):
    events = timeline(records)
    i = 0
    out = []
    state = {}
    for t in cuts:
        before = state.copy()
        while i < len(events) and events[i][0] <= t:
            apply(state,events[i])
            i += 1
        for k in sorted(state):
            if before.get(k) != state[k]:
                out.append((t,k,state[k]))
    return out


if __name__ == '__main__':
    rs = [(1,b'x',None,b''),(3,b'',b'y',None),(1,b'y',None,b'a')]
    assert changes(rs,[2,3]) == [(2,b'x',b''),(2,b'y',b'a'),(3,b'x',None)]
""",
    },
    r"""from feed import changes
from random import Random


r = Random(142)
keys = [b'',b'\0',b'\0\0',b'a',b'a\0',b'aa',b'z',b'\xff',b'\xff\0']
for i in range(300):
    cuts = sorted(r.sample(range(-12,15),r.randrange(27)))
    events = []
    for _ in range(r.randrange(120)):
        t = r.randrange(-10,11)
        a,b = sorted(r.sample(keys,2))
        if r.randrange(3):
            events.append((t,r.choice(keys),None,r.choice([None,b'',b'',b'x',b'y'])))
        else:
            events.append((t,a,b,None))
    expected = []
    prev = dict.fromkeys(keys)
    newest = sorted(events,key=lambda e:e[0])[::-1]
    for t in cuts:
        for k in keys:
            v = next((v for s,a,b,v in newest if s<=t and
                      (k==a if b is None else a<=k<b)),None)
            if v != prev[k]:
                expected.append((t,k,v))
                prev[k] = v
    assert changes(iter(events),cuts) == expected

n = 30000
ks = [i.to_bytes(4,'big') for i in range(n+1)]
rows = [(0,k,None,b'x') for k in ks]
# Wide, nested intervals whose first effective deletion varies by key.
rows += [(n-i,ks[i],ks[n],None) for i in range(n)]
rows += [(n-i,ks[i],None,b'x') for i in range(0,n,2)]
rows += [(n+1+i,ks[n],None,b'x') for i in range(n)]
expected = [(0,k,b'x') for k in ks]
for i in reversed(range(n)):
    if i%2:
        expected.append((n-i,ks[i],None))
        if i+1<n:
            expected.append((n-i,ks[i+1],None))
assert changes(iter(rows),list(range(2*n+1))) == expected
""",
)

TASKS["merge_map"] = (
    """Fix the review tool's merge(base, left, right) across hunks.py and
review.py. Base and replacements are bytes. Each side is a sorted list of
(lo,hi,replacement) edits to half-open BASE offsets (0 <= lo <= hi <= len).
On one side each end <= next start. Multiple insertions at one offset on
one side count as ONE insertion (concatenate in input order).

Group edits transitively by overlap. Positive-length ranges overlap iff
sharing a byte. Insertions overlap each other at the same offset and overlap
a range only STRICTLY inside; at a boundary they come after ranges ending
there and before ranges starting there. Never discard no-op edits before
grouping. For each group take its smallest covering base span and render
that span independently with each side's edits, retaining untouched gaps.
If renderings agree, use that. If one equals the original span, use the
other. Otherwise use left but flag a conflict.

Return (merged_bytes, conflicts). In document order each conflict is a tuple
of four (start,end) pairs locating the group's span in base, full left file,
full right file and merged file respectively (half-open, exclude adjacent
edits outside the group). Preserve empty spans. Handle 150k edits and 10 MB
files without quadratic work. Run review.py for an example.""",
    {
        "hunks.py": r"""def groups(left, right):
    edits = sorted((a,b,s,data) for s,side in enumerate((left,right))
                   for a,b,data in side)
    while edits:
        a,b,s,data = edits.pop(0)
        group = [(a,b,s,data)]
        while edits and edits[0][0] <= b:
            group.append(edits.pop(0))
        yield a,b,group


def render(base, a, b, group, side):
    parts = []
    for lo,hi,s,data in group:
        if s == side:
            parts.extend([base[a:lo],data])
            a = hi
    return b''.join(parts)+base[a:b]
""",
        "review.py": r"""from hunks import groups, render


def merge(base, left, right):
    result = bytearray()
    conflicts = []
    pos = 0
    for a,b,g in groups(left,right):
        result.extend(base[pos:a])
        x,y = (render(base,a,b,g,s) for s in (0,1))
        if x != y and base[a:b] not in (x,y):
            conflicts.append(((a,b),(a,a+len(x)),(a,a+len(y)),(a,a+len(x))))
        result.extend(y if x == base[a:b] else x)
        pos = b
    result.extend(base[pos:])
    return bytes(result), conflicts


if __name__ == '__main__':
    assert merge(b'ab',[(0,1,b'')],[(1,2,b'x')]) == (b'x',[])
    assert merge(b'ab',[(0,1,b'')],[(0,1,b'c')]) == (
        b'b',[((0,1),(0,0),(0,1),(0,0))])
""",
    },
    r"""from review import merge
from random import Random


def oracle(base, left, right):
    # Represent bytes and inter-byte gaps on separate lattice sites.
    components = []
    for s,edits in enumerate([left,right]):
        for i,(a,b,d) in enumerate(edits):
            sites = set(range(2*a+1,2*b)) or {2*a}
            comp = [(s,i,a,b,d)]
            for old,items in components[:]:
                if old & sites:
                    components.remove((old,items))
                    sites.update(old)
                    comp.extend(items)
            components.append((sites,comp))
    out = [b'']*3
    conflicts = []
    pos = 0
    for sites,items in sorted(components,key=lambda c:min(c[0])):
        a = min(sites)//2
        b = (max(sites)+1)//2
        out = [x+base[pos:a] for x in out]
        chunks = [base[a:b],base[a:b]]
        for s,_,lo,hi,d in sorted(items,reverse=True):
            chunks[s] = chunks[s][:lo-a]+d+chunks[s][hi-a:]
        x,y = chunks
        chunks.append(y if x==base[a:b] else x)
        if len({x,y,base[a:b]}) == 3:
            conflicts.append(((a,b),)+tuple((len(p),len(p)+len(q)) for p,q in zip(out,chunks)))
        out = [p+q for p,q in zip(out,chunks)]
        pos = b
    return out[2]+base[pos:],conflicts


r = Random(127)
for _ in range(1400):
    base = r.randbytes(r.randrange(45))
    sides = []
    for s in range(2):
        side = []
        i = 0
        while i<=len(base):
            j = min(len(base),i+r.randrange(5))
            side.append((i,j,r.choice([b'',b'\x00',base[i:j],r.randbytes(5)])))
            i = j+r.randrange(3)
        sides.append(side)
    assert merge(base,*sides) == oracle(base,*sides)

n = 35000
left = [(2*i,2*i+2,b'X') for i in range(n)]
right = [(a+1,b+1,b'Y') for a,b,_ in left]
size = 2*n+1
assert merge(b'Z'*size,left,right) == (b'X'*n+b'Z',
    [((0,size),(0,n+1),(0,n+1),(0,n+1))])
right = [(a+2*n,b+2*n,v) for a,b,v in left]
assert merge(b'Z'*(4*n),left,right) == (b'X'*(2*n),[])
""",
)
