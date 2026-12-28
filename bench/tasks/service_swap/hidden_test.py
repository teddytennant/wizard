from rack import Rack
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
open("_passed", "w").close()
