from directory import Directory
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
open("_passed", "w").close()
