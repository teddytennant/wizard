"""Blind project repairs: ticket, checkout, independent acceptance script."""

TASKS = {}

TASKS["replica_upgrade"] = (
    """Repair offline notes sync in archive.py and replica.py. Run replica.py.
Replica(actor) starts empty. ingest(blob) merges one UTF-8 JSON snapshot;
dump() returns v2 bytes, even after legacy import. Support both wire forms:

* Legacy [actor,n,{key:text,...}] is a COMPLETE export by one device: it has
  seen that actor through n, and each listed key has a live write (actor,n).
* V2 {"seen":{actor:n,...},"live":[[key,actor,n,text],...]} (exact fields).
  seen covers ALL writes by each actor through its counter, even those no
  longer live. Live rows must have n <= seen[actor], at most one per key/actor.
  Dump sorted by (key,actor), using json.dumps with sort_keys=True, default
  escaping and separators=(',',':'). Accept any row or JSON member order.

Actors nonempty strings; keys and texts arbitrary strings; counters positive
ints (not bool). Reject malformed encoding, JSON, schema or live constraints
with ValueError and no change. Assume ordinary sizes, shallow JSON, no BOM,
duplicate object members or lone surrogates. One writer per actor; histories
consistent (same key/actor/n never has conflicting text).

Merge by pointwise max seen (missing=0). Keep a live row iff live on both
sides OR live on one side and not yet seen on the other. Test liveness per
key even when several keys share a counter. Never discard concurrent versions.
edit(changes) takes a valid key -> text or None dict; increment own counter
once (even empty), replacing ALL versions at each supplied key with one local
write at that counter (None just removes). versions(key) returns a fresh dict
actor -> (counter,text), {} if absent. Old backups must not resurrect deletes.""",
    {
        "archive.py": """import json


def read(blob):
    actor, rev, notes = json.loads(blob)
    return actor, rev, notes


def write(actor, rev, notes):
    return json.dumps([actor, rev, notes]).encode()
""",
        "replica.py": """import archive


class Replica:
    def __init__(self, actor):
        self.actor, self.rev, self.notes = actor, 0, {}

    def ingest(self, blob):
        actor, rev, notes = archive.read(blob)
        if rev >= self.rev:
            self.notes.update(notes)
            self.rev = rev

    def edit(self, changes):
        self.rev += 1
        for key, text in changes.items():
            if text is None:
                self.notes.pop(key, None)
            else:
                self.notes[key] = text

    def versions(self, key):
        return {self.actor: (self.rev, self.notes[key])} if key in self.notes else {}

    def dump(self):
        return archive.write(self.actor, self.rev, self.notes)


if __name__ == '__main__':
    a, b = Replica('a'), Replica('b')
    old = b'["a",7,{"x":"old","y":"keep"}]'
    a.ingest(old)
    b.ingest(old)
    a.edit({'x': None})
    b.edit({'x': 'new'})
    b.ingest(a.dump())
    b.ingest(old)
    assert b.versions('x') == {'b': (1, 'new')}
    assert b.versions('y') == {'a': (7, 'keep')}
    assert b.dump() == b'{"live":[["x","b",1,"new"],["y","a",7,"keep"]],"seen":{"a":8,"b":1}}'
""",
    },
    r"""import json, random
from replica import Replica

r = random.Random(383)
keys = ['', 'a', 'é', 'a\n', '📝']
actors = ['p', 'p2', 'a', '南']
peers = [Replica(a) for a in actors]
# Keep the entire history of writes and explicit retractions, including on disk backups.
clocks = [{} for p in peers]
writes = [set() for p in peers]
dead = [set() for p in peers]
backups, legacy = [], []

def pack(x): return json.dumps(x, ensure_ascii=False).encode()

def check(i):
    p = peers[i]
    live = sorted(writes[i] - dead[i])
    for k in keys:
        got = p.versions(k)
        assert got == {a:(n,t) for key,a,n,t in live if key == k}
        got.clear()
    expected = json.dumps(dict(seen=clocks[i], live=live), separators=(',',':'), sort_keys=True).encode()
    assert p.dump() == expected
    backups.append((expected, clocks[i].copy(), writes[i].copy(), dead[i].copy()))

for i,a in enumerate(actors):
    check(i)
    for n in (2, 6):
        notes = {k:r.choice(keys) for k in keys if r.randrange(3)}
        blob = pack([a,n,notes])
        peers[i].ingest(blob)
        clocks[i][a] = n
        dead[i].update(writes[i])
        writes[i].update((k,a,n,t) for k,t in notes.items())
        check(i)
        legacy.append((blob, *backups[-1][1:]))
for _ in range(420):
    i = r.randrange(4)
    a,p,c = actors[i],peers[i],clocks[i]
    if r.randrange(5) < 2:
        changes = {k:r.choice(keys+[None]*3) for k in r.sample(keys,r.randrange(5))}
        dead[i].update(w for w in writes[i] if w[0] in changes)
        c[a] += 1
        writes[i].update((k,a,c[a],t) for k,t in changes.items() if t is not None)
        p.edit(changes.copy())
    else:
        if r.randrange(5):
            blob, seen, history, removed = r.choice(backups if r.randrange(2) else backups[-10:])
            doc = json.loads(blob)
            r.shuffle(doc['live'])
            blob = pack(doc)
        else:
            blob, seen, history, removed = r.choice(legacy)
        p.ingest(blob)
        for src,n in seen.items(): c[src] = max(c.get(src,0),n)
        writes[i].update(history)
        dead[i].update(removed)
    check(i)
    if r.randrange(6) == 0:
        peers[i] = Replica(a)
        peers[i].ingest(p.dump())
        check(i)

for bad in [b'\xff', b'{', b'{}{}', pack([1,2,{}]), pack(['',1,{}]), pack(['a',True,{}]),
            pack(['a',2,{'x':None}]), pack(['a',2,[]]), b'null', b'{"live":[]}',
            pack(dict(live=[],seen={},extra=0)), pack(dict(live=[],seen={'x':0})),
            pack(dict(live=[],seen={'x':1.0})), pack(dict(live=[],seen={'x':True})), pack(dict(live={},seen={}))] + [
            pack(dict(seen={'x':2}, live=[['z','x',2,'ok'],row])) for row in (
                ['z','x',1,''], ['z','x',2,'ok'], ['x','?',1,''], ['x','x',3,''],
                ['x','x',True,''], [0,'x',1,''], ['x','x',1,None], ['x','x',1])]:
    before = p.dump()
    try: p.ingest(bad)
    except ValueError: pass
    else: raise AssertionError(bad)
    assert p.dump() == before
""",
)

TASKS["outbox_receipts"] = (
    """Repair the offline uploader in changes.py and outbox.py. Run outbox.py.
Outbox() is empty. push(key, patch, reset=False) snapshots a dict field->string
(None deletes), assigning and returning a global sequence number starting at 1.
Keys and fields are strings. A reset clears the record before applying patch.

send(limit, prepare, finish) selects at entry the first limit distinct keys by
oldest uncommitted push (positive limit). For each without a ticket, freeze all
its pushes into (first_seq,key,reset,patch). Compose in sequence order: last
change per field wins, discard everything before the last reset, and if any
reset, set reset=True and omit final deletes. Include even empty results.

Call prepare(tuple_of_rows) in selection order, skipping ticketed keys. Consume
its one-pass replies (first_seq,ticket) in any order, possibly a subset. Each
reply pins that exact frozen group to a unique string ticket. Then call
finish(tuple_of_tickets) for ALL selected keys now ticketed in original key
order, including earlier retries. Replies (ticket,accepted) in any order:
True commits just that frozen group; False releases it for fresh preparation;
omission keeps it pinned. Skip calls with empty input. Return None.

Either callback (including during iteration) may push more, even on selected
keys, but these pushes never join this send. On the NEXT send, unpinned work
(including omitted prepares and released groups) coalesces with newer pushes;
pinned work blocks newer pushes on that key only, retaining its queue place.
Apply each reply immediately. Unknown or repeated reply id for that call:
raise ValueError immediately without consuming more. On any error stop, keep
all valid replies so far and all pushes, propagate unchanged; in particular
no finish after prepare error. No nested sends; all other inputs valid.""",
    {
        "changes.py": """def combine(rows):
    seq, key, reset, patch = rows[0]
    result = patch.copy()
    for _, _, clear, updates in rows[1:]:
        result.update(updates)
    return seq, key, reset, result
""",
        "outbox.py": """from changes import combine


class Outbox:
    def __init__(self):
        self.pending = {}
        self.seq = 0

    def push(self, key, patch, reset=False):
        self.seq += 1
        self.pending.setdefault(key, []).append((self.seq, key, reset, patch))
        return self.seq

    def send(self, limit, prepare, finish):
        rows = [combine(group) for group in list(self.pending.values())[:limit]]
        by_id = {seq: key for seq, key, *_ in rows}
        tickets = {t: by_id[i] for i, t in prepare(tuple(rows))}
        for t, ok in finish(tuple(tickets)):
            if ok:
                del self.pending[tickets[t]]


if __name__ == '__main__':
    q = Outbox()
    q.push('a', {'x': 'old'})
    q.push('b', {})

    def stage(rows):
        q.push('a', {'x': None})
        yield 2, 'B'
        yield 1, 'A'

    def commit(tickets):
        assert tickets == ('A', 'B')
        yield 'B', False

    q.send(2, stage, commit)
    q.push('b', {'y': None}, True)
    q.send(1, None, lambda ts: [(ts[0], True)])

    def retry(rows):
        assert rows == ((2, 'b', True, {}), (3, 'a', False, {'x': None}))
        return []

    q.send(2, retry, None)
""",
    },
    """import random
from outbox import Outbox

r = random.Random(913)
q = Outbox()
# Event ledger: only commits erase pushes. Tickets refer to immutable sequence ranges.
log, held = {}, {}
serial = 0

def push():
    global serial
    serial += 1
    k = r.choice('abcdea')
    patch = {f:r.choice([None, '', str(serial)]) for f in 'xyz' if r.randrange(2)}
    reset = not r.randrange(4)
    log[serial] = k,reset,patch
    tmp = patch.copy()
    assert q.push(k,tmp,reset) == serial
    tmp['late'] = 'mutation'

def batch(k): return [i for i in log if log[i][0] == k]

def row(k):
    ids = batch(k)
    start = max((i for i in ids if log[i][1]), default=0)
    patch = {}
    for i in reversed(ids):
        if i < start: break
        for f,v in log[i][2].items(): patch.setdefault(f,v)
    if start: patch = {f:v for f,v in patch.items() if v is not None}
    return ids[0],k,bool(start),patch

for turn in range(260):
    noisy = turn < 245
    if noisy:
        for _ in range(r.randrange(5)): push()
    limit = r.randint(1,6)
    keys = list(dict.fromkeys(k for k,_,_ in log.values()))[:limit]
    groups = {k:batch(k) for k in keys if k not in held}
    expected = tuple(row(k) for k in groups)
    calls, ended = [], []
    error = RuntimeError(turn)

    def replies(pairs, unknown):
        r.shuffle(pairs)
        if noisy: push()
        for ident, apply in pairs:
            if noisy and r.randrange(4) == 0: continue
            yield ident, apply()
            if noisy and r.randrange(3) == 0: push()
            if noisy and r.randrange(8) == 0:
                ended.append(ValueError)
                yield ident, 'duplicate' if type(ident) == int else True
                raise AssertionError('overread')
        if noisy and r.randrange(7) == 0:
            ended.append(error)
            raise error
        if noisy and r.randrange(6) == 0:
            ended.append(ValueError)
            yield unknown, 'bad' if type(unknown) == int else False
            raise AssertionError('overread')
        ended.append(None)

    def prepare(rows):
        assert rows == expected and rows and not calls
        calls.append('p')
        def pin(k):
            ticket = f'{turn}:{k}'
            held[k] = ticket,groups[k]
            return ticket
        return replies([(ids[0], lambda k=k:pin(k)) for k,ids in groups.items()], -1)

    def tickets(): return tuple(held[k][0] for k in keys if k in held)

    def finish(ts):
        assert ts == tickets() and ts and calls == (['p'] if expected else [])
        assert not expected or ended == [None]
        calls.append('f')
        def settle(k):
            _,ids = held.pop(k)
            if noisy and r.randrange(3) == 0: return False
            for i in ids: del log[i]
            return True
        return replies([(held[k][0], lambda k=k:settle(k)) for k in keys if k in held], '?')

    try: assert q.send(limit,prepare,finish) is None
    except (ValueError, RuntimeError) as exc:
        assert ended and (ended[-1] is exc or ended[-1] is type(exc))
    else:
        assert len(ended) == len(calls) and not any(ended)
        assert ('p' in calls) == bool(expected) and ('f' in calls or not tickets())
assert not log and not held
""",
)

TASKS["offset_barriers"] = (
    """Repair Checkpoints(store) in offsets.py and checkpoints.py. One running
asyncio loop. Run checkpoints.py. All public methods synchronous. track(topic,n)
registers an offset, strictly increasing per string topic but NOT necessarily
consecutive. finish(topic,n) marks a tracked offset complete, once, in any
order. durable(topic) returns last stored offset or None. No automatic writes
from track/finish. Offsets are nonnegative integers.

flush() returns a fresh asyncio.Future. Freeze a barrier: for each topic take
the last offset in its longest all-finished prefix of registrations, excluding
already durable targets. Include pending writes. Empty barrier succeeds with
None immediately. Cancellation cancels observation only, never work.

When idle, seal a batch synchronously on nonempty flush. Run async store(batch)
in background, one call at a time. Batch is tuple of (topic,highest outstanding
barrier target) in first track order across topics. While busy accumulate other
barriers. After each result, settle covered targets across ALL barriers (even
new ones), then if anything remains immediately seal the next combined batch.
Never include progress not captured by flush.

Store returns a dict for exactly the batch topics. Per topic, an offset means
success through that offset (registered, strictly advances durability, may be
short but never beyond request). Automatically continue toward uncovered targets. An Exception
value fails every still-outstanding target for that topic, even higher ones,
without advancing it. A raised Exception means that error on every batch topic.
Failed offsets stay finished; future flushes retry. Each barrier waits for ALL
its targets to succeed or fail; resolve with None or fail with its first error
in topic order (same object, not first in time). Don't poll or leak loop errors.""",
    {
        "offsets.py": """class Cursor:
    def __init__(self):
        self.pending = []
        self.ready = self.saved = None

    def track(self, n):
        self.pending.append(n)

    def finish(self, n):
        self.pending.remove(n)
        self.ready = n
""",
        "checkpoints.py": """import asyncio
from offsets import Cursor


class Checkpoints:
    def __init__(self, store):
        self.store = store
        self.topics = {}

    def track(self, topic, n):
        self.topics.setdefault(topic, Cursor()).track(n)

    def finish(self, topic, n):
        self.topics[topic].finish(n)

    def durable(self, topic):
        return self.topics[topic].saved if topic in self.topics else None

    def flush(self):
        batch = tuple((t, c.ready) for t, c in self.topics.items() if c.ready != c.saved)
        return asyncio.create_task(self._write(batch))

    async def _write(self, batch):
        result = await self.store(batch)
        for topic, n in result.items():
            self.topics[topic].saved = n


async def smoke():
    calls = []

    async def save(batch):
        calls.append(batch)
        return {'a': 0 if len(calls) == 1 else 9}

    c = Checkpoints(save)
    c.track('a', 0)
    c.track('a', 9)
    c.finish('a', 9)
    assert c.flush().done() and not calls
    c.finish('a', 0)
    f = c.flush()
    f.cancel()
    await c.flush()
    assert calls == [(('a', 9),)] * 2 and c.durable('a') == 9


if __name__ == '__main__':
    asyncio.run(smoke())
""",
    },
    """import asyncio, random
from checkpoints import Checkpoints

async def test():
    r = random.Random(127)
    loop = asyncio.get_running_loop()
    errors, calls, history, cuts = [], [], [], []
    loop.set_exception_handler(lambda _,ctx:errors.append(ctx))
    topics = 'zaxb'
    offsets = {t:[] for t in topics}
    holes = set()
    saved = dict.fromkeys(topics, -1)

    async def store(batch):
        f = loop.create_future()
        calls.append((batch,f))
        return await f

    c = Checkpoints(store)
    def add(t):
        ns = offsets[t]
        n = ns[-1]+r.randint(1,9) if ns else 0
        ns.append(n)
        holes.add((t,n))
        c.track(t,n)

    def finish(t,n):
        holes.remove((t,n))
        c.finish(t,n)

    def flush():
        targets = {}
        for t,ns in offsets.items():
            for n in ns:
                if (t,n) in holes: break
                if n > saved[t]: targets[t] = n
        f = c.flush()
        assert isinstance(f,asyncio.Future) and f.done() == (not targets)
        cancel = r.randrange(4) == 0 and bool(targets)
        cuts.append((len(history),targets,f,cancel))
        if cancel: assert f.cancel()

    # Replay acknowledgments since each barrier independently.
    def inspect():
        outstanding = {}
        for start,targets,f,cancel in cuts:
            pending, failures = [], []
            for t,n in targets.items():
                for reply in history[start:]:
                    v = reply.get(t,-1)
                    if isinstance(v,Exception):
                        failures.append(v)
                        break
                    if v >= n: break
                else:
                    pending.append(t)
                    outstanding[t] = max(n,outstanding.get(t,-1))
            assert f.cancelled() == cancel
            if cancel: continue
            assert f.done() == (not pending)
            if pending: continue
            if failures: assert f.exception() is failures[0]
            else: assert f.result() is None
        for t,v in saved.items(): assert c.durable(t) == (None if v < 0 else v)
        return tuple((t,outstanding[t]) for t in topics if t in outstanding)

    async def check(batch):
        for _ in range(15): await asyncio.sleep(0)
        assert [b for b,f in calls] == ([batch] if batch else [])
        assert not errors and all(not f.done() for b,f in calls)

    for t in topics:
        add(t); add(t); finish(t,0)
    flush()
    sealed = inspect()
    for step in range(115):
        if step == 85:
            for pair in sorted(holes): finish(*pair)
            flush()
            if not sealed: sealed = inspect()
        if step < 85:
            for _ in range(r.randint(1,6)):
                add(r.choice(topics))
                for _ in range(r.randrange(4)):
                    if holes: finish(*r.choice(sorted(holes)))
                if r.randrange(3):
                    flush()
                    if not sealed: sealed = inspect()
        await check(sealed)
        if not sealed: continue
        _,gate = calls.pop()
        reply = {}
        if step % 13 == 7 and step < 85:
            err = OSError(step)
            gate.set_exception(err)
            reply = dict.fromkeys(dict(sealed),err)
        else:
            for t,n in reversed(sealed):
                options = [x for x in offsets[t] if saved[t] < x <= n]
                if step < 85 and not r.randrange(4): reply[t] = LookupError(t,step)
                else: reply[t] = n if step >= 85 else r.choice(options)
            gate.set_result(reply.copy())
        history.append(reply)
        for t,v in reply.items():
            if type(v) == int: saved[t] = v
        for _ in range(15): await asyncio.sleep(0)
        sealed = inspect()
    assert not sealed and not errors and not calls
    assert all(saved[t] == offsets[t][-1] for t in topics)
asyncio.run(test())
""",
)

TASKS["service_day_board"] = (
    """Repair the transit board across services.py, feed.py and board.py. Run
board.py. Preserve Trip and Board(trips, exceptions). Inputs valid, modest
calendars, naive local datetimes. Snapshot both one-pass iterables. Each Trip
has a unique string code and runs on weekdays in days (Monday=0) between
first and last dates inclusive. Exceptions (code,date,active_bool) override
that schedule, even outside the range; last for a service date wins.

Stops in route order are (name,minute,min_travel) tuples. Names can repeat.
Scheduled minutes from service midnight are nondecreasing, possibly >=1440.
min_travel is nonnegative minutes from preceding stop (0 at first), at most
the scheduled gap. Delays may shift calls even to previous calendar dates.

update(messages) consumes a one-pass stream of (code,date,index,revision,patch)
for the original service date. At index None patch may contain cancel (bool);
at zero-based stop indices skip (bool) and/or delay (signed integer minutes).
For EACH FIELD independently, highest integer revision wins across updates,
last in stream order breaks ties. Omitted fields unchanged. Explicit None
restores default (False or, for delay, no checkpoint) but retains revision.
Snapshot each patch before advancing. Publish whole update only on exhaustion;
propagate producer exceptions unchanged. Producer may query, not update.

calls(code,date) returns () if inactive or cancelled; otherwise a tuple with
one datetime per stop, None at skipped stops. Start with delay 0. At each stop
a checkpoint REPLACES the running delay. Actual time is scheduled plus running
delay, raised if needed to previous actual + min_travel. This floor doesn't
change the running delay. Compute through skipped stops too, including their
checkpoints and floors. Skipping only hides a call.

rides(src,dst,lo,hi) returns sorted list of (departure,arrival,code,service_date,
boarding_index,exit_index) for every served src call departing in [lo,hi) with
a later served dst on that run. Use FIRST such later index, even for src==dst;
arrival need not lie in window. No transfers. Sort by full tuple.""",
    {
        "services.py": """from typing import NamedTuple
from datetime import date, timedelta


class Trip(NamedTuple):
    code: str
    first: date
    last: date
    days: tuple
    stops: tuple


def dates(trip, exceptions):
    day = trip.first
    while day <= trip.last:
        if day.weekday() in trip.days:
            yield day
        day += timedelta(days=1)
""",
        "feed.py": """from datetime import datetime, time, timedelta


class Feed:
    def __init__(self):
        self.records = {}

    def update(self, messages):
        for code, day, index, rev, patch in messages:
            self.records[code, day, index] = patch

    def times(self, trip, day):
        midnight = datetime.combine(day, time())
        result = []
        for i, (_, minute, travel) in enumerate(trip.stops):
            patch = self.records.get((trip.code, day, i), {})
            result.append(midnight + timedelta(minutes=minute + patch.get('delay', 0)))
        return tuple(result)
""",
        "board.py": """from datetime import date, datetime
from services import Trip, dates
from feed import Feed


class Board:
    def __init__(self, trips, exceptions):
        self.trips = {t.code: t for t in trips}
        self.exceptions = exceptions
        self.feed = Feed()

    def update(self, messages):
        self.feed.update(messages)

    def calls(self, code, day):
        return self.feed.times(self.trips[code], day)

    def rides(self, src, dst, lo, hi):
        result = []
        for trip in self.trips.values():
            names = [s[0] for s in trip.stops]
            if src not in names or dst not in names:
                continue
            i, j = names.index(src), names.index(dst)
            for day in dates(trip, self.exceptions):
                times = self.calls(trip.code, day)
                if lo <= times[i] <= hi:
                    result.append((times[i], times[j], trip.code, day, i, j))
        return sorted(result)


if __name__ == '__main__':
    d = date(2026, 5, 1)
    stops = (('A', 1430, 0), ('B', 1440, 8), ('A', 1450, 4), ('B', 1460, 7))
    b = Board([Trip('N', d, d, (), stops)], [('N', d, True)])
    b.update([('N', d, 0, 5, {'delay': 12}), ('N', d, 1, 2, {'skip': True, 'delay': 0})])
    start = datetime(2026, 5, 2, 0, 2)
    end = datetime(2026, 5, 2, 0, 14)
    assert b.calls('N', d)[1:3] == (None, end)
    assert b.rides('A', 'B', start, end) == [(start, end.replace(minute=21), 'N', d, 0, 3)]
""",
    },
    """from datetime import datetime, timedelta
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
""",
)
