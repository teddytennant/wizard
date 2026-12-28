import asyncio as a
from hub import Hub
async def fails(f, exc=EOFError):
    try: await f
    except exc: return
    assert False
async def check(n):
    h = Hub(n); pub = h.publish; topics = {'x','y'}
    s = h.subscribe(topics); t = h.subscribe({'x'}); topics.clear()
    gate = h.subscribe({'x','hold'})
    for i in range(n):
        assert pub('hold',i).result() == pub('y',i).result() == 1
    v = []; p = pub('x',v); skip = pub('x',0); z = pub('z',0)
    assert not any(f.done() for f in (p,skip,z)) and skip.cancel()
    t.tune(set()); late = h.subscribe({'x'})
    r = [a.create_task(t.recv()) for _ in range(4)]
    await a.sleep(0)
    assert not any(f.done() for f in r)
    assert await s.recv() == ('y',0) and not p.done()
    gate.close()
    assert p.result() == 2 and z.result() == 0 and skip.cancelled()
    r[0].cancel(); r[2].cancel()
    t.tune({'x'}); s.tune({'y'})
    q = pub('x',None)
    assert q.done() == (n > 1)
    for i in (0,2): await fails(r[i],a.CancelledError)
    assert (await r[1])[1] is v and (await r[3]) == ('x',None)
    assert q.result() == 2 and await late.recv() == ('x',None)
    blocked = pub('y',3); next_ = pub('x',4)
    assert not next_.done() and blocked.cancel() and await next_ == 2
    assert await late.recv() == ('x',4)
    for i in range(1,n): assert await s.recv() == ('y',i)
    assert (await s.recv())[1] is v
    for i in range(n-1): assert pub('x',i).result() == 2
    last = pub('x',5); assert not last.done()
    t.close(); t.close(); assert last.result() == 1
    await fails(t.recv())
    w = a.create_task(s.recv()); await a.sleep(0)
    assert pub('y',9).result() == 1
    s.close(); await fails(w)
    tail = pub('x',8); empty = pub('z',9); h.close(); h.close()
    for f in (tail,empty,pub('x',0)): await fails(f)
    try: h.subscribe(set())
    except EOFError: pass
    else: assert False
    for i in [*range(n-1),5]: assert await late.recv() == ('x',i)
    await fails(late.recv()); await fails(late.recv())
    # A newly entering receiver cannot steal from an earlier woken call.
    h = Hub(2); u = h.subscribe(set()); topics = {'a'}
    u.tune(topics); topics.clear()
    first,second = [a.create_task(u.recv()) for _ in range(2)]
    await a.sleep(0)
    third = a.create_task(u.recv())
    for i in range(2): assert h.publish('a',i).result() == 1
    h.close()
    assert await first == ('a',0) and await second == ('a',1)
    await fails(third)
    h = Hub(1); s = h.subscribe({'x'})
    head,drop,tail = [h.publish('x',i) for i in range(3)]
    assert head.result() == 1 and drop.cancel()
    assert await s.recv() == ('x',0) and tail.result() == 1
    assert await s.recv() == ('x',2)
    ws = [a.create_task(s.recv()) for _ in range(n)]
    await a.sleep(0); h.close()
    for w in ws: await fails(w)
for n in (1,2,7): a.run(check(n))
open("_passed", "w").close()
