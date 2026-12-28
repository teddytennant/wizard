from mover import Mover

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
open("_passed", "w").close()
