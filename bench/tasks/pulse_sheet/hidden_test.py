from sheet import Sheet
from random import Random


# Tiny demand interpreter: no invalidation index, recheck from the root.
def read(k, stack=()):
    if k in stack:
        raise ValueError(stack[stack.index(k):] + (k,))
    trail = []
    def dep(d):
        v = read(d, stack + (k,))
        trail.append((d, v))
        return v
    if k in cache:
        old, trace = cache[k]
        if all(dep(d) == v for d,v in trace):
            return old
        del cache[k]
        trail.clear()
    x = defs.get(k, 0)
    if isinstance(x, tuple):
        if x[0] == 'if':
            x = dep(x[2] if dep(x[1]) else x[3])
        else:
            x = dep(x[1]) + dep(x[2])
    cache[k] = x, trail
    expected.append((k, x))
    return x


def outcome(fn, k):
    try:
        return (True, fn(k))
    except ValueError as e:
        return (False, e.args)


def step(k, x=None):
    actual.clear()
    expected.clear()
    if x is None:
        assert outcome(read, k) == outcome(s.get, k), k
    else:
        defs[k] = x
        cache.pop(k, None)
        s.put(k, x)
    assert actual == expected, (k, actual, expected)


actual, expected, cache, defs = [], [], {}, {}
s = Sheet(lambda *a: actual.append(a))
for args in [('r', ('add','a','p')), ('p', ('if','a','b','c')), ('r',),
             ('c', ('add','r','p')), ('a',1), ('r',), ('b',0), ('r',), ('a',0),
             ('r',), ('p',), ('a',1), ('p',), ('r',), ('c',), ('c', 9), ('r',)]:
    step(*args)
r = Random(319)
name = lambda: r.choice(['','a','b','c','p','r','0','q','d','z'])
for _ in range(3000):
    k = name()
    step(k, r.choice([None, None, None, 0, -2, 1, ('add',name(),name()),
                      ('if',name(),name(),name()), ('if',name(),name(),name())]))

actual.clear()
s = Sheet(lambda *a: actual.append(a))
n = 39998
for i in range(n):
    s.put(str(i), ('add',str(i+1),str(i+1)))
s.put(str(n), ('if','gate','unused','zero'))
s.put('gate', 1)
assert s.get('0') == 0 and len(actual) == n+3
s.put('gate', 0)
assert s.get('0') == 0 and actual[n+3:] == [('gate',0), ('zero',0), (str(n),0)]
actual.clear()
for i in range(30000):
    s.put('unused', i)
    assert s.get('0') == 0
assert not actual
s.put('zero', 0)
assert s.get('0') == 0 and actual == [('zero',0)]
s.put('zero', ('add', 'gate', str(n-2)))
cycle = (str(n-2),str(n-1),str(n),'zero',str(n-2))
assert outcome(s.get, '0') == (False, (cycle,))
s.put('gate', -1)
s.put('unused', 0)
assert s.get('0') == 0 and actual[1:] == [('gate',-1),('unused',0),(str(n),0)]
open("_passed", "w").close()
