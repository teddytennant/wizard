import json, random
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
open("_passed", "w").close()
