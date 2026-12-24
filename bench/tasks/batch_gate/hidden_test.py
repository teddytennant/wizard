import asyncio
import gc
from loader import Loader


def future(f):
    assert isinstance(f, asyncio.Future)
    return f


def hit(loader, key, value):
    a, b = loader.get(key), loader.get(key)
    assert a is not b
    for f in (a, b):
        assert future(f).done() and f.result() is value


class Backend:
    def __init__(self, size=4, slots=2):
        self.q = asyncio.Queue()
        self.active = self.peak = 0
        self.calls = []
        self.loader = Loader(self.fetch, size, slots)

    async def fetch(self, keys):
        self.calls.append(keys)
        self.active += 1
        self.peak = max(self.peak, self.active)
        gate = asyncio.get_running_loop().create_future()
        self.q.put_nowait((keys, gate))
        try:
            return await gate
        finally:
            self.active -= 1

    async def expect(self, *keys):
        actual, gate = await self.q.get()
        assert actual == keys and type(actual) is tuple, (actual, keys)
        return gate

    def check(self, count, peak):
        assert len(self.calls) == count and self.q.empty(), self.calls
        assert self.active == 0 and self.peak == peak


async def boundaries():
    b = Backend(size=3, slots=1)
    l = b.loader
    assert future(l.flush()).result() is None
    k = (None, 'abc')
    x, y = l.get(k), l.get(k)
    assert future(x) is not future(y) and not x.done()
    x.cancel()
    dead = l.get('dead')
    dead.cancel()
    l.get(None).cancel()
    z = l.get(0)
    for _ in range(4):
        await asyncio.sleep(0)
    assert not b.calls
    revived = l.get(None)  # still ahead of 0, despite a turn with no live waiter
    barrier = future(l.flush())
    # A new open queue must be independent even before dispatch starts.
    fresh = l.get('dead')
    late = l.get(k)
    assert late is not y and not late.done()
    gate = await b.expect(k, None, 0)
    joined = l.get(0)
    y.cancel()
    gate.set_result({k: None, None: False, 0: '', 'dead': 'extra', 'other': 3})
    assert await barrier is None
    assert x.cancelled() and y.cancelled() and dead.cancelled()
    assert late.result() is None and revived.result() is False
    assert z.result() == joined.result() == '' and z is not joined
    hit(l, None, False)
    hit(l, k, None)
    other = l.get('other')
    assert not fresh.done() and not other.done()
    barrier = l.flush()
    (await b.expect('dead', 'other')).set_result({'dead': 7})
    assert await barrier is None and fresh.result() == 7
    assert type(other.exception()) is KeyError and other.exception().args == ('other',)
    l.get('skip').cancel()
    assert l.flush().result() is None
    b.check(2, 1)


async def generations():
    b = Backend(size=4, slots=3)
    l = b.loader
    a, x1, c = map(l.get, 'axc')
    l.invalidate('x')
    x2 = l.get('x')
    d = l.get('d')
    l.invalidate('x')
    x3 = l.get('x')
    f = l.flush()
    first = await b.expect('a', 'x', 'c')
    second = await b.expect('x', 'd')
    third = await b.expect('x')
    l.invalidate('x')
    x4 = l.get('x')
    g = l.flush()
    second.set_result({'x': 2, 'd': 'D'})
    fourth = await b.expect('x')
    assert await x2 == 2 and await d == 'D'
    also = l.get('x')
    assert not also.done() and not g.done() and not f.done()
    val = object()
    fourth.set_result({'x': val})
    assert await x4 is val and await also is val
    assert not g.done()
    hit(l, 'x', val)
    err = RuntimeError('old')
    third.set_exception(err)
    assert (await asyncio.gather(x3, return_exceptions=True))[0] is err
    hit(l, 'x', val)
    first.set_result({'a':1, 'x':1, 'c':3})
    assert await g is None and await f is None
    assert [v.result() for v in (a, x1, c)] == [1,1,3]
    hit(l, 'x', val)
    l.invalidate('x')
    l.invalidate('missing')
    retry = l.get('x')
    assert not retry.done()
    h = l.flush()
    (await b.expect('x')).set_result({'x': 5})
    assert await h is None and retry.result() == 5
    b.check(5, 3)


async def fences():
    b = Backend(size=2)
    l = b.loader
    jobs = list(map(l.get, 'abcde'))
    first = l.flush()
    jobs[4].cancel()  # sealed but not started
    twin = l.flush()
    abandon = l.flush()
    assert len({first, twin, abandon}) == 3
    abandon.cancel()
    more = list(map(l.get, 'fgh'))
    last = l.flush()
    a = await b.expect('a','b')
    c = await b.expect('c','d')
    c.set_exception(asyncio.CancelledError())
    e = await b.expect('e')
    assert not first.done() and not twin.done()
    sentinel = object()
    e.set_result({'e': sentinel})
    f = await b.expect('f','g')
    assert not twin.done() and not last.done()
    a.set_result({'a': 11, 'b': 12})
    h = await b.expect('h')
    assert await first is None and await twin is None and abandon.cancelled()
    assert jobs[0].result() == 11 and jobs[1].result() == 12
    assert all(j.cancelled() for j in jobs[2:])
    hit(l, 'e', sentinel)
    assert not last.done()
    h.set_result({'h': 1})
    assert await more[-1] == 1 and not last.done()
    f.set_result({'f': 2, 'g': 3})
    assert await last is None and [j.result() for j in more] == [2,3,1]
    b.check(5, 2)


async def queued_invalidation():
    b = Backend(size=3, slots=1)
    l = b.loader
    live = l.get('busy')
    first = l.flush()
    busy = await b.expect('busy')
    x = l.get('x')
    middle = l.flush()
    y = l.get('x')
    l.invalidate('x')
    l.get('x').cancel()
    l.invalidate('x')
    fresh = l.get('x')
    final = l.flush()
    busy.set_result({'busy': 1})
    old = await b.expect('x')
    assert await first is None and live.result() == 1
    assert not middle.done()
    old.set_result({'x': 'stale'})
    new = await b.expect('x')
    assert await middle is None and x.result() == y.result() == 'stale'
    late = l.get('x')
    assert not any(f.done() for f in (late, fresh, final))
    new.set_result({'x': 'current'})
    assert await final is None and late.result() == fresh.result() == 'current'
    b.check(3, 1)


async def errors():
    b = Backend(size=2, slots=1)
    l = b.loader
    key = ('a', 3)
    a, x, y = l.get(key), l.get('x'), l.get('x')
    seen = []
    a.add_done_callback(lambda _: seen.extend([l.get(key), l.get('x')]))
    only = l.flush()
    gate = await b.expect(key, 'x')
    only.cancel()
    await asyncio.sleep(0)
    assert not gate.done()
    exc = LookupError('down')
    gate.set_exception(exc)
    results = await asyncio.gather(a, x, y, return_exceptions=True)
    assert all(r is exc for r in results) and only.cancelled()
    assert len(seen) == 2 and not any(v.done() for v in seen)
    join = l.get(key)
    again = l.flush()
    on_hit = []
    seen[1].add_done_callback(lambda _: on_hit.append(l.get('x').result()))
    val = object()
    (await b.expect(key, 'x')).set_result({'x':val})
    assert await again is None
    await asyncio.sleep(0)
    assert on_hit == [val]
    for j in (seen[0], join):
        assert type(j.exception()) is KeyError and j.exception().args == (key,)
    retry = l.get(key)
    fence = l.flush()
    (await b.expect(key)).cancel()
    assert await fence is None and retry.cancelled()
    retry = l.get(key)
    fence = l.flush()
    (await b.expect(key)).set_result({key: 0})
    assert await fence is None and retry.result() == 0
    b.check(4, 1)


async def main():
    loop = asyncio.get_running_loop()
    errors_seen = []
    loop.set_exception_handler(lambda loop, context: errors_seen.append(context))
    tasks = asyncio.all_tasks()
    for test in (boundaries, generations, fences, queued_invalidation, errors):
        await test()
    for _ in range(5):
        await asyncio.sleep(0)
    gc.collect()
    assert not errors_seen, errors_seen
    assert not (asyncio.all_tasks() - tasks)


asyncio.run(asyncio.wait_for(main(), 6))
open("_passed", "w").close()
