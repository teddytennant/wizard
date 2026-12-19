"""Blind transaction repairs: ticket, starter files, private regression."""

TASKS = {}

TASKS["catalog_snapshots"] = (
    """Repair Catalog in catalog.py and changes.py. Run catalog.py. Single
thread, arbitrarily interleaved transactions. Catalog() starts empty at
revision 0. begin() returns a transaction pinned to that instant, not to
its first read. Keys, values, prefixes and savepoint names are strings.

* get(key) returns the snapshot value or None, overlaid with own writes.
  scan(prefix) returns a sorted tuple of (key,value) for all visible keys
  starting with prefix. put(key,value) overwrites; None deletes. Guard every
  key read OR written (even absent keys and no-op writes), and the whole
  prefix of each scan, even empty results.
* mark(name) pushes a savepoint. rewind(name) restores BOTH writes and guards
  to the most recent such mark, discarding younger marks but keeping that
  mark reusable. release(name) drops that mark and all younger marks without
  restoring anything. Names may shadow. Unknown name: KeyError, no change.
  put and all savepoint operations return None.
* commit() closes, ignoring outstanding marks but retaining their effects.
  If ANY guarded key (including any key matching a guarded prefix) changed
  in any commit since begin, publish nothing and return None, even for a
  read-only transaction or a change since reversed. Otherwise publish just
  this transaction's net changes together, advancing the catalog revision
  once iff at least one value or presence changed. Only keys with a net
  change count as changed. Return the resulting current catalog revision.
  Further commits return that same outcome forever; all other operations
  on a closed transaction raise RuntimeError.

Support long histories and deep nesting: O(1) begin and mark, point reads
and writes independent of catalog size and nesting depth (log factors OK).
Scans and commit may inspect the whole catalog and transaction history.""",
    {
        "changes.py": """class Changes:
    def __init__(self, data):
        self.data = data.copy()
        self.marks = {}

    def mark(self, name):
        self.marks[name] = self.data.copy()

    def rewind(self, name):
        self.data = self.marks[name]

    def release(self, name):
        del self.marks[name]
""",
        "catalog.py": """from changes import Changes


class Catalog:
    def __init__(self):
        self.data = {}
        self.revision = 0

    def begin(self):
        return Transaction(self)


class Transaction(Changes):
    def __init__(self, catalog):
        super().__init__(catalog.data)
        self.catalog = catalog

    def get(self, key):
        return self.data.get(key)

    def scan(self, prefix):
        return tuple((k, v) for k, v in self.data.items() if k.startswith(prefix))

    def put(self, key, value):
        if value is None:
            self.data.pop(key, None)
        else:
            self.data[key] = value

    def commit(self):
        self.catalog.data = self.data
        self.catalog.revision += 1
        return self.catalog.revision


if __name__ == '__main__':
    c = Catalog()
    a, b = c.begin(), c.begin()
    a.scan('lib/')
    b.put('lib/a', '1')
    assert b.commit() == 1 and a.commit() is None
""",
    },
    r"""from random import Random
from catalog import Catalog

# Keep full images per revision. Savepoints are offsets into a tape;
# replay retained instructions from scratch, including their read sets.
c = Catalog()
images = [{}]
finished = []

def raises(error, fn, *args):
    try: fn(*args)
    except error: return
    raise AssertionError((fn, args))

class Trial:
    def __init__(self):
        self.tx = c.begin()
        self.start = len(images)-1
        self.tape = []

    def run(self, op, key='', value=None):
        data = images[self.start].copy()
        keys, prefixes = set(), set()
        for kind, k, v in self.tape:
            if kind == 'mark': continue
            if kind == 'scan': prefixes.add(k)
            else: keys.add(k)
            if kind == 'put':
                if v is None: data.pop(k, None)
                else: data[k] = v
        call = getattr(self.tx, op)
        if op in ('release', 'rewind'):
            where = [i for i,row in enumerate(self.tape) if row == ('mark',key,None)]
            if not where: return raises(KeyError, call, key)
            assert call(key) is None
            pos = where[-1]
            if op == 'rewind': del self.tape[pos+1:]
            else: self.tape[pos:] = [row for row in self.tape[pos:] if row[0] != 'mark']
        elif op == 'commit':
            base = images[self.start]
            conflict = any(
                (k in keys or k.startswith(tuple(prefixes))) and base.get(k) != later.get(k)
                for later in images[self.start+1:] for k in base.keys() | later.keys()
            )
            result = None
            if not conflict:
                merged = images[-1].copy()
                for k in base.keys() | data.keys():
                    if base.get(k) != data.get(k):
                        if k in data: merged[k] = data[k]
                        else: del merged[k]
                if merged != images[-1]: images.append(merged)
                result = len(images)-1
            assert call() == result, (self.start, self.tape, result)
            finished.append((self.tx, result))
            probe = c.begin()
            assert probe.scan('') == tuple(sorted(images[-1].items()))
            assert probe.commit() == len(images)-1
        else:
            if op == 'scan':
                assert call(key) == tuple((k,data[k]) for k in sorted(data) if k.startswith(key))
            elif op == 'get': assert call(key) == data.get(key)
            elif op == 'put': assert call(key,value) is None
            else: assert call(key) is None
            self.tape.append((op,key,value))

def publish(*rows):
    t = Trial()
    for k, v in rows: t.run('put', k, v)
    t.run('commit')

publish(('a',''), ('x','kept'))
a, b, d, e, f = [Trial() for _ in range(5)]
a.run('mark','n'); a.run('scan','p'); a.run('mark','n'); a.run('put','p1','mine')
a.run('rewind','n'); a.run('get','x'); a.run('rewind','n'); a.run('release','n')
b.run('mark'); b.run('scan','p'); b.run('release')
d.run('put','p1',None)
e.run('get','a'); e.run('put','fresh','v')
f.run('put','z','lost')
publish(('p1',''), ('x',None), ('a','temp'), ('a',''))
f.run('get','x'); f.run('scan','p')
publish(('p1',None), ('x','kept'))
a.run('rewind','n'); a.run('put','a','new')
for t in (e, a, b, d, f): t.run('commit')

# Rewind twice to the same shadowed mark; a failed lookup must not pop it.
t = Trial()
t.run('put','x','pending'); t.run('mark','m'); t.run('put','x',None)
t.run('mark','m'); t.run('mark','inner'); t.run('scan','new')
t.run('rewind','m'); t.run('release','inner'); t.run('put','x','')
t.run('rewind','m'); t.run('get','x'); t.run('release','m'); t.run('rewind','m')
t.run('get','x'); publish(('new-key','concurrent')); t.run('commit')
u = Trial(); u.run('put','local','unpublished'); u.run('mark'); u.run('get','absent')
u.run('mark','child'); u.run('release'); u.run('rewind','child')
publish(('absent','')); u.run('commit')

r = Random(7124)
active = [Trial() for _ in range(7)]
for _ in range(4200):
    i = r.randrange(len(active))
    op = r.choice('get scan put put put mark mark rewind release commit'.split())
    k = r.choice(['','a','ab','a/','a/é','a/é2','ß','x','p','p1'])
    if op == 'commit':
        active[i].run(op)
        active[i] = Trial()
    elif op in ('mark','release','rewind'): active[i].run(op,r.choice(['','m']))
    elif op == 'put': active[i].run(op,k,r.choice([None,'','t',k]))
    else: active[i].run(op,k)
for t in active: t.run('commit')
for t, result in finished:
    assert t.commit() == result
    for op in ('mark','release','rewind','scan','get'):
        raises(RuntimeError,getattr(t,op),'')
    raises(RuntimeError,t.put,'x',None)
    assert t.commit() == result

c = Catalog()
t = c.begin()
for i in range(2400):
    t.put(str(i), str(i))
    t.mark('checkpoint')
    assert t.get('0') == '0'
t.rewind('checkpoint')
assert t.commit() == 1
readers = [c.begin() for _ in range(1000)]
t = c.begin(); t.put('0', 'different'); assert t.commit() == 2
for t in readers: assert t.get('0') == '0'
""",
)

TASKS["seat_exchange"] = (
    """Repair exchange(db, token, rows) in booking.py and manifest.py. Run
booking.py. db is an open sqlite3 connection with the schema in booking.py
and foreign keys enabled. Don't change schema or connection settings. All
IDs and tokens are arbitrary Unicode strings without surrogates. Read the
finite one-pass iterable of (party, expected_revision, tuple_of_seats)
completely before database work. Propagate producer errors unchanged, even
on replay. Revisions are nonnegative integers; all revisions fit SQLite.
Assume initially valid data, default row and text factories.

Each party appears at most once. Each seat appears at most once in the
whole request. Reject duplicates with ValueError. Row and seat order have
no significance. Persist one receipt per success in the same transaction:
body is JSON of the rows sorted by party with each seat tuple sorted;
answer is JSON of the returned dict. Use json.dumps with sort_keys=True
and separators=(',',':'), default escaping. Same token and body returns
the saved answer as a fresh dict BEFORE checking current state. Same token
and different body: ValueError. Only the database remembers successes.

For a new token, check all expected revisions (unknown party: 0, no seats).
Simultaneously replace the listed parties' entire seat sets. Swaps OK;
unknown seats, stale revisions or any final double booking: ValueError.
For each party whose set changed, increment its revision once; keep even
empty parties after cancellation. Don't create rows for unchanged unknown
parties. Return a dict of every requested party to its resulting revision.
Empty and no-op requests also earn receipts.

Atomic even on SQLite statement errors including trigger failures and
deferred constraint failure at commit. Roll back only this call and re-raise unchanged.
Preserve caller transactions, work and savepoints, leaving success subject
to caller rollback. If no transaction on entry, commit on success and leave
none open either way. No concurrency or automatic transaction rollback;
cleanup reliable. Support default isolation_level and None.""",
    {
        "manifest.py": """import json


def encode(rows):
    return json.dumps(list(rows))


def assign(db, party, expected, seats):
    db.execute('DELETE FROM claims WHERE party=?', (party,))
    db.execute('INSERT OR REPLACE INTO parties VALUES (?,?)', (party, expected+1))
    for seat in seats:
        db.execute('INSERT INTO claims VALUES (?,?)', (seat, party))
    return expected+1
""",
        "booking.py": '''import json
import sqlite3
from manifest import assign, encode

SCHEMA = """
CREATE TABLE seats(seat TEXT PRIMARY KEY);
CREATE TABLE parties(party TEXT PRIMARY KEY, rev INTEGER NOT NULL);
CREATE TABLE claims(seat TEXT PRIMARY KEY REFERENCES seats, party TEXT REFERENCES parties);
CREATE TABLE receipts(token TEXT PRIMARY KEY, body TEXT NOT NULL, answer TEXT NOT NULL);
"""


def exchange(db, token, rows):
    with db:
        body = encode(rows)
        answer = {p: assign(db,p,v,s) for p,v,s in rows}
        db.execute('INSERT INTO receipts VALUES (?,?,?)', (token, body, json.dumps(answer)))
        return answer


if __name__ == '__main__':
    db = sqlite3.connect(':memory:')
    db.executescript(SCHEMA)
    db.execute("INSERT INTO seats VALUES ('L')")
    assert exchange(db, 'first', iter([('vip',0,('L',))])) == {'vip':1}
''',
    },
    r'''import json, sqlite3
from random import Random
from booking import exchange

# A timeline of successful manifests is the entire model. Rebuild every
# revision from distinct consecutive holdings, never by querying SQL.
seats = ('A','B','C','D','',"O'Brien",'ö','a\0z')
parties = ('', 'g', 'G', 'x,1', '旅', 'q\0b')

def wire(x): return json.dumps(x, separators=(',',':'), sort_keys=True)

def state():
    series = {p:[set()] for p in parties}
    tickets = {}
    for token, rows in timeline:
        for p, _, s in rows:
            if series[p][-1] != set(s): series[p].append(set(s))
        tickets[token] = (wire(rows), wire({p:len(series[p])-1 for p,_,_ in rows}))
    return series, tickets

def check():
    series, tickets = state()
    assert db.in_transaction == outer
    assert set(db.execute('select * from seats')) == {(s,) for s in seats}
    assert set(db.execute('select * from parties')) == {(p,len(h)-1) for p,h in series.items() if len(h)>1}
    assert set(db.execute('select * from claims')) == {(s,p) for p,h in series.items() for s in h[-1]}
    assert set(db.execute('select * from receipts')) == {(k,*v) for k,v in tickets.items()}
    assert list(db.execute('select * from scratch')) == ([(1,)] if outer else [])
    assert not list(db.execute('select * from pending'))

def request(token, rows, fault=None):
    series, tickets = state()
    canonical = sorted((p,v,sorted(s)) for p,v,s in rows)
    expected = None
    if token in tickets:
        old, answer = tickets[token]
        if old == wire(canonical): expected = json.loads(answer)
    else:
        updates = {p:set(s) for p,_,s in rows}
        occupied = [s for p,h in series.items() for s in updates.get(p,h[-1])]
        if (len(updates) == len(rows) and len(set(occupied)) == len(occupied)
            and set(occupied) <= set(seats)
            and all(len(s)==len(set(s)) and len(series[p])==v+1 for p,v,s in rows)):
            expected = {p:v+(set(s)!=series[p][-1]) for p,v,s in rows}
    boom = LookupError(token)
    def produce():
        for row in rows:
            yield row
            check()
        if fault == 'producer': raise boom
    try: result = exchange(db, token, produce())
    except LookupError as e: assert fault == 'producer' and e is boom
    except sqlite3.IntegrityError as e:
        assert fault in ('stop','defer') and expected is not None
        assert ('blocked' if fault=='stop' else 'FOREIGN KEY') in str(e)
    except ValueError: assert expected is None and not fault, (token,rows,expected)
    else:
        assert isinstance(result, dict)
        assert not fault and expected is not None and result == expected, (token,rows,result,expected)
        result.clear()
        if token not in tickets: timeline.append((token,canonical))
    check()

r = Random(513)
for options in ({}, {'isolation_level':None}):
    db = sqlite3.connect(':memory:', **options)
    timeline, outer = [], False
    db.executescript("""
        pragma foreign_keys=on;
        create table seats(seat text primary key);
        create table parties(party text primary key, rev integer not null);
        create table claims(seat text primary key references seats, party text references parties);
        create table receipts(token text primary key, body text not null, answer text not null);
        create table scratch(n integer);
        create table pending(s text references seats deferrable initially deferred);
        create trigger stop after insert on receipts when new.token='stop' and exists(select 1 from scratch)
        begin select raise(abort,'blocked'); end;
        create trigger defer after insert on receipts when new.token='defer'
        begin insert into pending values ('missing'); end;
    """)
    db.executemany('insert into seats values (?)', [(s,) for s in seats]); db.commit()
    first = [('g',0,('A','B')), ('',0,('C',)), ('旅',0,())]
    swap = [('',1,('B','A')), ('g',1,('C',))]
    request('defer',first,'defer')
    request('α\0',first)
    request('α\0',first,'producer')
    request('α\0',first[:-1])
    request('bad',first+first,'producer')
    for rows in ([('旅',0,('A',))], [('g',1,('A','A'))], [('',1,('Z',))],
                 [('',1,()),('',1,())], [('g',1,('C',)),('',1,('C',))], swap[:1]+[('g',0,())]):
        request('retry',rows)
    db.execute('begin'); db.execute('insert into scratch values (1)'); outer = True
    db.execute('savepoint exchange'); cut = len(timeline)
    request('stop',swap,'stop')
    request('retry',swap,'producer')
    request('retry',[('g',1,()),('旅',0,('C',))])
    request('retry',swap)
    request('α\0', [('旅',0,()), ('',0,('C',)), ('g',0,('B','A'))])
    db.execute('rollback to exchange'); del timeline[cut:]; check()
    request('retry',[('g',1,())]); db.execute('release exchange')
    db.rollback(); outer = False; del timeline[cut:]; check()
    request('stop',swap)
    request('retry',[('g',2,()),('',2,('A','B'))])
    request('noop',[('g',3,()),('',2,('B','A')),('q\0b',0,())])
    request('new',[('q\0b',0,('a\0z',))])
    request('noop',[('q\0b',0,()),('',2,('A','B')),('g',3,())])
    request('',[]); request('',[])
    # Reopen the same saved database without any Python-side cache.
    clone = sqlite3.connect(':memory:', **options)
    db.backup(clone); db.close(); db = clone
    db.execute('pragma foreign_keys=on')
    request('α\0',first)
    request('retry',[('g',2,()),('',2,('A','B'))])
    for i in range(100):
        series,_ = state()
        chosen = r.sample(parties,r.randint(1,5))
        free = [s for s in seats if not any(s in series[p][-1] for p in parties if p not in chosen)]
        allocation = {p:[] for p in chosen}
        for s in free:
            if r.randrange(3): allocation[r.choice(chosen)].append(s)
        rows = [(p,len(series[p])-1,tuple(ss)) for p,ss in allocation.items()]
        if i%6 == 0: rows.append((chosen[-1],0,()))
        request(str(i//2) if i%5==0 else str(i),rows)
        k, batch = r.choice(timeline)
        request(k,[(p,v,tuple(reversed(ss))) for p,v,ss in reversed(batch)])
    db.close()
''',
)

TASKS["bundle_holds"] = (
    """Repair the parts reservation desk in kits.py and depot.py. Run depot.py.
Depot(stock) snapshots a dict of part name to nonnegative integer count. free()
returns a fresh dict of remaining counts including zeros. Parts and orders
are strings. current(order) returns its latest receipt, initially (0,0,(),()).

replace(order, base, kit) asks to replace just this order's hold, temporarily
freeing all its old parts. A kit is an immutable tree:
  ('part', name, units, cost) takes positive integer units of a known part for the
  stated total cost (any integer, not per unit).
  ('all', children) takes all children in tuple order, possibly none.
  ('one', children) selects one child from a nonempty tuple.
Find a globally feasible selection minimizing total cost, then lexicographically
minimizing the tuple of zero-based 'one' choices in preorder (selected subtree
only). Do not make greedy choices. Return and install the receipt
(base+1, total_cost, choices, sorted_tuple_of_(part,total_units)_used),
including only positive totals. Even identical replacements and cancellation
via ('all',()) advance the order version.

The pair (order, base) identifies the request. If already successful, an equal
kit returns the ORIGINAL receipt with no effect, even after later versions;
a different kit raises ValueError. Otherwise require base == current version
(nonnegative integers). Wrong version or infeasible: ValueError. Each call
atomic, no trace of failures. Within optional nested `with depot.draft():`
changes are immediately visible. Normal exit keeps them subject to enclosing
rollback. Any BaseException restores holds, versions AND replay history to
scope entry and propagates unchanged, even after successful inner scopes.

Assume valid trees of depth <= 35, <= 250 nodes, product of (count+1) over
stock <= 5000. Avoid enumerating complete selections: support long sequences
of choices with exponentially many combinations but few inventory states.""",
    {
        "kits.py": """def pick(kit, free):
    if kit[0] == 'part':
        _, part, count, cost = kit
        if free[part] < count:
            raise ValueError('short')
        free[part] -= count
        return cost, (), ((part, count),)
    if kit[0] == 'one':
        for i, child in enumerate(kit[1]):
            try:
                price, choices, parts = pick(child, free)
                return price, (i,) + choices, parts
            except ValueError:
                continue
        raise ValueError('no choice')
    total, path, used = 0, (), ()
    for child in kit[1]:
        price, choices, parts = pick(child, free)
        total += price
        path += choices
        used += parts
    return total, path, used
""",
        "depot.py": """from contextlib import contextmanager
from kits import pick


class Depot:
    def __init__(self, stock):
        self.counts = stock
        self.orders = {}

    def current(self, order):
        return self.orders.get(order, (0,0,(),()))

    def free(self):
        return self.counts.copy()

    def replace(self, order, base, kit):
        for part, count in self.current(order)[3]:
            self.counts[part] += count
        result = base+1, *pick(kit, self.counts)
        self.orders[order] = result
        return result

    @contextmanager
    def draft(self):
        old = self.orders.copy()
        try:
            yield
        except Exception:
            self.orders = old
            raise


if __name__ == '__main__':
    d = Depot({'plug':1})
    d.replace('kit', 0, ('one', (('part','plug',1,9), ('all',()))))
    assert d.free() == {'plug':1}
""",
    },
    r"""from collections import Counter
from itertools import product
from random import Random
from depot import Depot

def one(*xs): return 'one', xs
def all_of(*xs): return 'all', xs
def part(k, n=1, c=0): return 'part', k, n, c
empty = all_of()

# Expand small trees without considering stock. Keep raw leaves until
# testing a complete selection against all other current receipts.
def expand(tree):
    kind = tree[0]
    if kind == 'part': yield (), [tree[1:]]
    elif kind == 'one':
        for i, child in enumerate(tree[1]):
            for path, leaves in expand(child): yield (i,*path), leaves
    else:
        for combo in product(*(expand(t) for t in tree[1])):
            yield sum((p for p,_ in combo),()), sum((l for _,l in combo),[])

stock = {'a':4,'β':2,'':3,'bad':0}
orders = ('', 'bench', 'other', 'R')
source = stock.copy()
d = Depot(source)
source['a'] = 0
history = {o:[] for o in orders}

def latest(o): return history[o][-1][1] if history[o] else (0,0,(),())

def available(ignore=None):
    left = Counter(stock)
    for o in orders:
        if o != ignore: left.subtract(dict(latest(o)[3]))
    return dict(left)

def check():
    for o in orders: assert d.current(o) == latest(o), o
    f = d.free()
    assert isinstance(f,dict) and f == available()
    f.clear()
    assert d.free() == available()

def ask(o, version, tree):
    rows = history[o]
    want = None
    if version < len(rows):
        old, result = rows[version]
        if old == tree: want = result
    elif version == len(rows):
        plans = []
        for path, leaves in expand(tree):
            used = Counter()
            for k,n,c in leaves: used[k] += n
            if all(available(o)[k] >= n for k,n in used.items()):
                plans.append((sum(c for _,_,c in leaves),path,tuple(sorted(used.items()))))
        if plans:
            want = (version+1, *min(plans))
            rows.append((tree,want))
    try: got = d.replace(o,version,tree)
    except ValueError: assert want is None, (o,version,tree,want)
    else: assert want is not None and got == want, (o,version,tree,got,want)
    check()

class Cancel(BaseException): pass

def scope(body, error=None):
    lengths = {o:len(h) for o,h in history.items()}
    try:
        with d.draft():
            body()
            check()
            if error is not None: raise error
    except BaseException as exc:
        assert exc is error
        for o,h in history.items(): del h[lengths[o]:]
    else: assert error is None
    check()

check()
a, b, c = part('a',2),part('β'),part('',2)
first = all_of(one(a,one(b,c)), one(a,b), a, part('a'))
ask('',0,first)
ask('',1,all_of(a,a,b,b,c,part('bad')))
ask('',1,one(all_of(a,a,part('bad')),all_of(a,a,c)))
ask('',0,all_of(*first[1])); ask('',0,empty)
ask('bench',0,one(c,part('bad')))

def inner():
    ask('',2,empty)
    ask('bench',0,c)
    ask('',3,one(a,part('β',2,-11)))
    ask('',0,first)

def outer():
    scope(inner, ValueError('discard'))
    scope(inner)
    ask('',3,empty)
    ask('other',0,all_of(a,one(b,empty)))

scope(outer,Cancel())
ask('',2,one(part('a',3,-2),part('β',1,-3)))
ask('bench',0,all_of(c,part('')))
ask('bench',1,empty); ask('bench',2,empty)
ask('bench',0,c)

r = Random(973)
def tree(depth):
    if not depth or r.randrange(3)==0:
        return part(r.choice(list(stock)), r.randint(1,3), r.randint(-3,3))
    fn = r.choice([one, all_of])
    return fn(*(tree(depth-1) for _ in range(r.randint(int(fn==one),3))))

def exercise(depth):
    for _ in range(6):
        if depth and r.randrange(4)==0:
            scope(lambda: exercise(depth-1),r.choice([None,Cancel(),RuntimeError()]))
        else:
            o = r.choice(orders)
            v = len(history[o])
            if v and not r.randrange(4):
                i = r.randrange(v)
                ask(o,i,history[o][i][0] if r.randrange(2) else tree(2))
            else: ask(o,v+(r.randrange(12)==0),tree(3))
for _ in range(30): exercise(3)

# Closed-form optimum: defer all expensive substitutions until the end.
d = Depot({'p':35,'q':35})
slot = one(part('p',1,-4),part('q',1,3))
wide = all_of(*([slot]*70))
answer = 1,-35,(0,)*35+(1,)*35,(('p',35),('q',35))
assert d.replace('wide',0,wide) == answer
try: d.replace('wide',1,all_of(*([slot]*71)))
except ValueError: pass
else: raise AssertionError('overcommitted')
assert d.free() == {'p':0,'q':0} and d.current('wide') == answer
assert d.replace('wide',1,empty) == (2,0,(),())
assert d.replace('wide',0,wide) == answer and d.free() == {'p':35,'q':35}
""",
)

TASKS["tariff_publish"] = (
    """Repair the time-of-use rate publisher in bands.py and tariffs.py. Run
tariffs.py. Tariffs(end, stage) starts at version 0 with no prices. Time is
integer ticks [0,end), integer 1 <= end <= 10**15. head() returns the current version.
read(v) for any published version returns a tuple of (lo,hi,price) in time
order, maximal constant half-open runs, omitting gaps. Include zero and
negative prices. Old versions never change.

publish(token, base, edits) first consumes a finite one-pass iterable of
(lo,hi,price) tuples fully. For a previously successful string token, return
its original version with no effects if base and the exact ordered triples
match, else raise ValueError. Check even edits that had no effect. Versions
are integers; unknown version on read or publish raises ValueError. Edits must
satisfy 0 <= lo <= hi <= end, else ValueError even if overwritten. Endpoints
are ints; price is int or None (erase).

Build a proposal by applying edits to version base, last edit wins per tick.
Merge with the current head by VALUE at each tick (absence is a value). Where
proposal equals base, keep head. Else take proposal if head equals base or
proposal. Otherwise reject the ENTIRE publish with ValueError; no callbacks
on any validation error. No net change from head: record token and return
head without callbacks or new version.

Otherwise call stage(next_version, lo, hi, old_price, new_price) in time order
once per maximal changed run with constant (head,merged) price pair, using
None for gaps. next_version = head+1. Each success returns a zero-argument
undo function. On first stage exception (no effect), call ALL previous undos
for this attempt in reverse order, even if some raise. Undos always take
effect. Leave everything unchanged and propagate the original stage exception.
On full success publish the merged head, remember token and return its version.
Producers and callbacks including undos can query but not publish. They see
only committed state. Errors are Exceptions; propagate producer errors unchanged
before validation. Failed attempts never reserve a token or version.

Per publish support 50k overlapping edits in near-linear time in base and head
runs plus edits (log factors OK). Don't expand time or rescan all edits per run.""",
    {
        "bands.py": """def overlay(old, edits):
    rows = list(old)
    for lo, hi, price in edits:
        rows = [row for row in rows if row[1] <= lo or row[0] >= hi]
        if price is not None:
            rows.append((lo, hi, price))
    return tuple(sorted(rows))
""",
        "tariffs.py": """from bands import overlay


class Tariffs:
    def __init__(self, end, stage):
        self.end, self.stage = end, stage
        self.versions = [()]
        self.tokens = {}

    def head(self):
        return len(self.versions)-1

    def read(self, v):
        return self.versions[v]

    def publish(self, token, base, edits):
        if token in self.tokens:
            return self.tokens[token]
        result = overlay(self.read(base), edits)
        self.versions.append(result)
        for lo, hi, price in result:
            self.stage(self.head(), lo, hi, None, price)
        self.tokens[token] = self.head()
        return self.head()


if __name__ == '__main__':
    t = Tariffs(20, lambda *args: lambda: None)
    t.publish('a', 0, [(0,20,1), (3,17,None)])
    assert t.read(1) == ((0,3,1),(17,20,1))
""",
    },
    r"""from itertools import groupby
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
""",
)
