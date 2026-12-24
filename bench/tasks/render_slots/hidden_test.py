import asyncio, gc
from random import Random
from slots import Pool


async def turns():
    for _ in range(8):
        await asyncio.sleep(0)


async def main():
    loop = asyncio.get_running_loop()
    errors = []
    loop.set_exception_handler(lambda loop, ctx: errors.append(ctx))
    p = Pool({'a':2,'b':2})
    for started in (True,False):
        for grant in (False,True):
            p.resize('a',0)
            x = p.submit({'a':2,'b':1})
            y = p.submit({'b':1})
            assert isinstance(x,asyncio.Task) and p.free()['b'] == 2
            if started:
                await turns()
                assert not x.done() and not y.done()
            if grant:
                p.resize('a',2)
                assert p.free() == {'a':0,'b':0}
            assert x.cancel()
            try:
                await x
            except asyncio.CancelledError:
                pass
            else:
                assert False
            assert p.free() == {'a':2*grant,'b':1}
            await turns()
            assert y.done() and not y.cancel()
            y.result().release()
    x = p.submit({'b':2})
    assert p.free()['b'] == 0 and x.cancel()
    await turns()
    assert x.cancelled() and p.free()['b'] == 2

    r = Random(671)
    limits = dict.fromkeys(['a','b','c','d',''],4)
    avail = limits.copy()
    p = Pool(limits.copy())
    waiting, active = {}, {}

    def drain():
        blocked = set()
        for job,need in list(waiting.items()):
            if blocked.intersection(need) or any(avail[k]<v for k,v in need.items()):
                blocked.update(need)
            else:
                active[job] = waiting.pop(job)
                for k,v in need.items():
                    avail[k] -= v
        assert p.free() == avail
        p.free().clear()

    for i in range(1500):
        op = r.randrange(10)
        if op < 4:
            need = {k:r.randint(1,4) for k in r.sample(list(limits),r.randint(1,3))}
            job = p.submit(need)
            waiting[job] = need.copy()
            need.clear()
        elif op < 6 and waiting:
            job = r.choice(list(waiting))
            del waiting[job]
            assert job.cancel()
            await turns()
            assert job.cancelled()
        elif active and op < 9:
            job = r.choice(list(active))
            lease = job.result()
            for k,v in active.pop(job).items():
                avail[k] += v
            lease.release()
            lease.release()
        else:
            k = r.choice(list(limits))
            value = r.randrange(8)
            avail[k] += value-limits[k]
            limits[k] = value
            p.resize(k,value)
        drain()
        await turns()
        assert all(j.done() for j in active) and not any(j.done() for j in waiting)
    for j in waiting:
        j.cancel()
    await turns()
    for j in active:
        j.result().release()
    assert p.free() == limits

    p = Pool({'a':1,'b':1})
    first = await p.submit({'a':1})
    jobs = [p.submit({'a':1,'b':1}) for _ in range(16000)]
    await asyncio.sleep(0)
    for j in jobs[1::2]:
        j.cancel()
    await turns()
    first.release()
    for j in jobs[::2]:
        assert p.free()['b'] == 0
        (await j).release()
    assert p.free() == {'a':1,'b':1}
    await turns()
    gc.collect()
    assert not errors and asyncio.all_tasks() == {asyncio.current_task()}

asyncio.run(main())
open("_passed", "w").close()
