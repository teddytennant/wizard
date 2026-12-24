import asyncio, random
from checkpoints import Checkpoints

async def test():
    r = random.Random(127)
    loop = asyncio.get_running_loop()
    errors, calls, history, cuts = [], [], [], []
    loop.set_exception_handler(lambda _,ctx:errors.append(ctx))
    topics = 'zaxb'
    offsets = {t:[] for t in topics}
    holes = set()
    saved = dict.fromkeys(topics, -1)

    async def store(batch):
        f = loop.create_future()
        calls.append((batch,f))
        return await f

    c = Checkpoints(store)
    def add(t):
        ns = offsets[t]
        n = ns[-1]+r.randint(1,9) if ns else 0
        ns.append(n)
        holes.add((t,n))
        c.track(t,n)

    def finish(t,n):
        holes.remove((t,n))
        c.finish(t,n)

    def flush():
        targets = {}
        for t,ns in offsets.items():
            for n in ns:
                if (t,n) in holes: break
                if n > saved[t]: targets[t] = n
        f = c.flush()
        assert isinstance(f,asyncio.Future) and f.done() == (not targets)
        cancel = r.randrange(4) == 0 and bool(targets)
        cuts.append((len(history),targets,f,cancel))
        if cancel: assert f.cancel()

    # Replay acknowledgments since each barrier independently.
    def inspect():
        outstanding = {}
        for start,targets,f,cancel in cuts:
            pending, failures = [], []
            for t,n in targets.items():
                for reply in history[start:]:
                    v = reply.get(t,-1)
                    if isinstance(v,Exception):
                        failures.append(v)
                        break
                    if v >= n: break
                else:
                    pending.append(t)
                    outstanding[t] = max(n,outstanding.get(t,-1))
            assert f.cancelled() == cancel
            if cancel: continue
            assert f.done() == (not pending)
            if pending: continue
            if failures: assert f.exception() is failures[0]
            else: assert f.result() is None
        for t,v in saved.items(): assert c.durable(t) == (None if v < 0 else v)
        return tuple((t,outstanding[t]) for t in topics if t in outstanding)

    async def check(batch):
        for _ in range(15): await asyncio.sleep(0)
        assert [b for b,f in calls] == ([batch] if batch else [])
        assert not errors and all(not f.done() for b,f in calls)

    for t in topics:
        add(t); add(t); finish(t,0)
    flush()
    sealed = inspect()
    for step in range(115):
        if step == 85:
            for pair in sorted(holes): finish(*pair)
            flush()
            if not sealed: sealed = inspect()
        if step < 85:
            for _ in range(r.randint(1,6)):
                add(r.choice(topics))
                for _ in range(r.randrange(4)):
                    if holes: finish(*r.choice(sorted(holes)))
                if r.randrange(3):
                    flush()
                    if not sealed: sealed = inspect()
        await check(sealed)
        if not sealed: continue
        _,gate = calls.pop()
        reply = {}
        if step % 13 == 7 and step < 85:
            err = OSError(step)
            gate.set_exception(err)
            reply = dict.fromkeys(dict(sealed),err)
        else:
            for t,n in reversed(sealed):
                options = [x for x in offsets[t] if saved[t] < x <= n]
                if step < 85 and not r.randrange(4): reply[t] = LookupError(t,step)
                else: reply[t] = n if step >= 85 else r.choice(options)
            gate.set_result(reply.copy())
        history.append(reply)
        for t,v in reply.items():
            if type(v) == int: saved[t] = v
        for _ in range(15): await asyncio.sleep(0)
        sealed = inspect()
    assert not sealed and not errors and not calls
    assert all(saved[t] == offsets[t][-1] for t in topics)
asyncio.run(test())
open("_passed", "w").close()
