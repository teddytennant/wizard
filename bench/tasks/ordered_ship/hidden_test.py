import asyncio as a
from ship import ship

async def fails(job, error):
    try: await job
    except Exception as e: assert e is error
    else: raise AssertionError

async def normal():
    sent, dropped, pulled = [], [], []
    handles = [ValueError(), None, [], {}, object(), 0]
    def items():
        for i in range(6):
            assert i < len(dropped)+3
            pulled.append(i)
            yield i
    async def load(i): return handles[i]
    async def send(h):
        assert len(pulled) == min(6,len(sent)+3) and h is handles[len(sent)]
        assert len(dropped) == len(sent)
        sent.append(h)
    async def drop(h): dropped.append(h)
    assert await ship([], 1, load, send, drop) == 0
    assert await ship(items(), 3, load, send, drop) == 6
    assert sent == dropped == handles

async def ordering(where):
    # Last load completes before the head. Iterator fails on first refill.
    last, ready = a.Event(), a.Event()
    err, tail = LookupError(where), OSError()
    log = []
    def items():
        yield from range(3)
        log.append('pull')
        raise tail
    async def load(i):
        if i == 2:
            last.set()
            if where == 'load': raise OSError('later')
        if i == 1:
            await last.wait()
            ready.set()
            if where == 'load': raise err
        if i == 0: await ready.wait()
        return i
    async def send(i):
        log.append(('s',i))
        if i == 1 and where == 'send': raise err
    async def drop(i):
        log.append(('d',i))
        if i == 1 and where == 'drop': raise err
        if where == 'send' and i >= 1: raise OSError('cleanup')
    await fails(ship(items(), 3, load, send, drop), tail if where=='pull' else err)
    expected = [('s',0),('d',0),'pull']
    if where != 'load': expected += [('s',1),('d',1)]
    if where == 'pull': expected.append(('s',2))
    if where != 'load': expected.append(('d',2))
    assert log == expected, log

async def abort(where):
    entered, dropping, release, never = [a.Event() for _ in range(4)]
    started = [a.Event() for _ in range(4)]
    joining, resume = a.Event(), a.Event()
    cancelled, sent, dropped = [], [], []
    err = ValueError()
    async def load(i):
        started[i].set()
        if i == 0:
            for e in started: await e.wait()
            if where != 'head': return i
            entered.set()
        if i == 1: return i
        try: await never.wait()
        except a.CancelledError:
            cancelled.append(i)
            if i == 2: raise OSError('late')
            if i == 3 and where == 'send':
                joining.set()
                await resume.wait()
            return i
    async def send(i):
        sent.append(i)
        if where == 'send':
            entered.set()
            await never.wait()
        if where in ('cleanup','failure'): raise err
    async def drop(i):
        if i == 0:
            if where == 'drop': entered.set()
            dropping.set()
            await release.wait()
        dropped.append(i)
        if i < 2: raise OSError('dispose')
    job = a.create_task(ship(range(8),4,load,send,drop))
    if where not in ('cleanup','failure'):
        await entered.wait()
        job.cancel()
    if where == 'send':
        await joining.wait()
        job.cancel()
        resume.set()
    await dropping.wait()
    if where != 'failure': job.cancel()
    release.set()
    if where == 'failure': await fails(job, err)
    else:
        try: await job
        except a.CancelledError: pass
        else: raise AssertionError
    assert sorted(cancelled) == ([0,2,3] if where == 'head' else [2,3])
    assert sent == ([] if where == 'head' else [0])
    assert dropped == [0,1,3]

async def main():
    await normal()
    for where in ('pull','load','send','drop'): await ordering(where)
    for where in ('failure','cleanup','send','drop','head'): await abort(where)

a.run(main())
open("_passed", "w").close()
