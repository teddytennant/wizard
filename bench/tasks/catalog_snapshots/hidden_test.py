from random import Random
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
open("_passed", "w").close()
