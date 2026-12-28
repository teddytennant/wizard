import asyncio as aio
from pool import Pool

async def test():
    opens, closes = [], []
    async def gate(log, item):
        f = aio.get_running_loop().create_future()
        log.append((item, f))
        return await f
    p = Pool(2, lambda g: gate(opens,g), lambda s: gate(closes,s))
    def ask(): return aio.create_task(p.take())
    async def check(gens, retired=()):
        for _ in range(30): await aio.sleep(0)
        assert [g for g,f in opens] == gens and not any(f.cancelled() for g,f in opens)
        assert [s for s,f in closes] == list(retired) and not any(f.cancelled() for s,f in closes)
    a,b,c = ask(),ask(),ask(); await check([0,0])
    a.cancel(); await check([0,0])
    x,y,z = object(),object(),object()
    opens[1][1].set_result(x); await check([0,0])
    assert a.cancelled() and b.result() is x and not c.done()
    p.give(x); c.cancel(); p.rotate()
    d,e = ask(),ask(); await check([0,0],[x])
    assert c.cancelled() and not d.done()
    opens[0][1].set_exception(OSError()); await check([0,0,1],[x])
    assert not d.done()
    closes[0][1].set_result(None); await check([0,0,1,1],[x])
    err = OSError('busy')
    opens[3][1].set_exception(err); await check([0,0,1,1],[x])
    assert d.exception() is err and not e.done()
    f = ask(); await check([0,0,1,1,1],[x])
    opens[4][1].set_result(y); await check([0,0,1,1,1],[x])
    assert e.result() is y
    p.rotate(); p.rotate(); opens[2][1].set_result(z)
    await check([0,0,1,1,1],[x,z])
    p.give(y); await check([0,0,1,1,1],[x,z,y])
    closes[2][1].set_result(None); await check([0,0,1,1,1,3],[x,z,y])
    f.cancel(); await aio.sleep(0); w = object()
    opens[5][1].set_result(w); await check([0,0,1,1,1,3],[x,z,y])
    assert f.cancelled() and await aio.wait_for(p.take(),1) is w
    v = ask(); await check([0,0,1,1,1,3],[x,z,y])
    p.give(w); p.rotate(); await check([0,0,1,1,1,3],[x,z,y])
    assert v.result() is w; p.give(w); await check([0,0,1,1,1,3],[x,z,y,w])
    for _,fut in closes[1::2]: fut.set_result(None)
    await check([0,0,1,1,1,3],[x,z,y,w])
    p = Pool(2, lambda g: aio.sleep(0, object()), lambda s: gate(closes,s))
    a,b = await p.take(), await p.take(); p.give(a); p.give(b)
    assert await p.take() is a and await p.take() is b
    p.give(b); p.rotate(); await check([0,0,1,1,1,3],[x,z,y,w,b])
    closes[-1][1].set_result(None)
aio.run(test())
open("_passed", "w").close()
