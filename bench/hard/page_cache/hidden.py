import asyncio
import sys
import traceback

from cache import Cache, Closed, CycleError, Result


async def settle():
    for _ in range(100):
        await asyncio.sleep(0)


class Clock:
    def __init__(self):
        self.now = 1000.0

    def __call__(self):
        return self.now


class Call:
    def __init__(self, key):
        self.key = key
        self.future = asyncio.get_running_loop().create_future()
        self.cancelled = False
        self.finished = False

    def ok(self, value, *tags):
        self.future.set_result(Result(value, tags))

    def fail(self, error=None):
        self.future.set_exception(error or ValueError(self.key))


class Loader:
    """Every load blocks until the test resolves it. `scripts[key]` runs first, inside the load."""

    def __init__(self):
        self.calls = []
        self.scripts = {}
        self.unwind = None

    async def __call__(self, key):
        call = Call(key)
        self.calls.append(call)
        try:
            if key in self.scripts:
                return await self.scripts[key](call)
            return await asyncio.shield(call.future)
        except asyncio.CancelledError:
            call.cancelled = True
            if self.unwind:
                await self.unwind.wait()
            raise
        finally:
            call.finished = True

    def of(self, key):
        return [c for c in self.calls if c.key == key]


class Batch(Loader):
    def __init__(self):
        super().__init__()
        self.batches = []

    async def many(self, keys):
        call = Call(tuple(sorted(keys)))
        self.batches.append(call)
        try:
            if "many" in self.scripts:
                await self.scripts["many"](call)
            return await asyncio.shield(call.future)
        except asyncio.CancelledError:
            call.cancelled = True
            raise


def make(batch=False, **kw):
    clock = Clock()
    loader = Batch() if batch else Loader()
    kw.setdefault("ttl", 10)
    kw.setdefault("stale", 5)
    cache = Cache(loader, loader.many if batch else None, clock=clock, **kw)
    return cache, loader, clock


def spawn(coro):
    return asyncio.ensure_future(coro)


async def fill(cache, loader, key, value, *tags):
    task = spawn(cache.get(key))
    await settle()
    loader.of(key)[-1].ok(value, *tags)
    assert await task == value


async def raises(kind, awaitable):
    try:
        got = await awaitable
    except kind:
        return
    raise AssertionError(f"expected {kind.__name__}, got {got!r}")


def reads(cache, *keys, gate=None, value=None, tags=()):
    async def script(call):
        parts = [await cache.get(k) for k in keys]
        if gate:
            await gate.wait()
        return Result(value if value is not None else "+".join(map(str, parts)), tags)

    return script


TESTS = []


def test(fn):
    TESTS.append(fn)
    return fn


@test
async def freshness():
    cache, loader, clock = make()
    await fill(cache, loader, "a", 1)
    clock.now += 9.5
    assert await cache.get("a") == 1 and len(loader.calls) == 1
    clock.now += 0.5
    assert await asyncio.wait_for(cache.get("a"), 1) == 1
    assert await cache.get("a") == 1
    await settle()
    assert len(loader.calls) == 2
    clock.now += 2
    loader.calls[-1].ok(2)
    await settle()
    assert cache.peek("a") == 2
    clock.now += 9.5
    assert await cache.get("a") == 2 and len(loader.calls) == 2
    clock.now += 5.5
    assert cache.peek("a", "none") == "none"
    t = spawn(cache.get("a"))
    await settle()
    assert not t.done()
    loader.calls[-1].ok(3)
    assert await t == 3


@test
async def refresh_failure():
    cache, loader, clock = make()
    await fill(cache, loader, "a", 1)
    clock.now += 11
    assert await cache.get("a") == 1
    await settle()
    loader.calls[-1].fail()
    await settle()
    assert cache.peek("a") == 1
    assert await cache.get("a") == 1
    await settle()
    assert len(loader.calls) == 3
    clock.now += 10
    a, b = spawn(cache.get("a")), spawn(cache.get("a"))
    await settle()
    assert len(loader.calls) == 3, "an expired get joins the running refresh"
    loader.calls[-1].fail()
    await raises(ValueError, a)
    await raises(ValueError, b)


@test
async def sharing_and_errors():
    cache, loader, clock = make()
    tasks = [spawn(cache.get(k)) for k in "aab"]
    await settle()
    assert sorted(c.key for c in loader.calls) == ["a", "b"]
    loader.of("a")[0].fail()
    await raises(ValueError, tasks[0])
    await raises(ValueError, tasks[1])
    assert cache.peek("a") is None
    loader.of("b")[0].ok("B")
    assert await tasks[2] == "B"
    await fill(cache, loader, "a", "A")


@test
async def cancel_one():
    cache, loader, clock = make()
    a, b = spawn(cache.get("a")), spawn(cache.get("a"))
    await settle()
    a.cancel()
    await settle()
    assert a.cancelled() and not loader.calls[0].cancelled
    loader.calls[0].ok(1)
    assert await b == 1 and cache.peek("a") == 1


@test
async def cancel_all():
    cache, loader, clock = make()
    loader.unwind = asyncio.Event()
    a, b = spawn(cache.get("a")), spawn(cache.get("a"))
    await settle()
    a.cancel()
    b.cancel()
    await settle()
    assert loader.calls[0].cancelled and not loader.calls[0].finished
    c = spawn(cache.get("a"))
    await settle()
    assert len(loader.calls) == 2
    loader.unwind.set()
    await settle()
    d = spawn(cache.get("a"))
    await settle()
    assert len(loader.calls) == 2, "the old load must not remove the new one"
    loader.calls[1].ok(2)
    assert await c == 2 and await d == 2


@test
async def refresh_outlives_waiters():
    cache, loader, clock = make()
    await fill(cache, loader, "a", 1)
    clock.now += 11
    assert await cache.get("a") == 1
    await settle()
    clock.now += 10
    t = spawn(cache.get("a"))
    await settle()
    t.cancel()
    await settle()
    assert not loader.calls[-1].cancelled
    loader.calls[-1].ok(2)
    await settle()
    assert cache.peek("a") == 2


@test
async def invalidate_during_load():
    for old_first in (True, False):
        cache, loader, clock = make()
        a = spawn(cache.get("k"))
        await settle()
        cache.invalidate("k")
        b = spawn(cache.get("k"))
        await settle()
        assert len(loader.calls) == 2
        order = [(0, "old"), (1, "new")]
        for i, v in order if old_first else order[::-1]:
            loader.calls[i].ok(v)
            await settle()
        assert await a == "old" and await b == "new" and cache.peek("k") == "new"
    cache, loader, clock = make()
    a = spawn(cache.get("k"))
    await settle()
    cache.invalidate("other")
    cache.invalidate_tag("other")
    loader.calls[0].ok(1, "mine")
    assert await a == 1 and cache.peek("k") == 1


@test
async def tag_during_load():
    cache, loader, clock = make()
    a = spawn(cache.get("k"))
    await settle()
    cache.invalidate_tag("t")
    b = spawn(cache.get("k"))
    await settle()
    loader.calls[0].ok("old", "t")
    await settle()
    for call in loader.calls[1:]:
        if not call.future.done():
            call.ok("new", "t")
    await settle()
    assert await a == "old"
    assert await b == "new", "a get after invalidate_tag saw a value loaded before it"
    assert cache.peek("k") == "new"


@test
async def tag_during_refresh():
    cache, loader, clock = make()
    await fill(cache, loader, "k", 1, "t")
    await fill(cache, loader, "j", 5, "u")
    clock.now += 11
    assert await cache.get("k") == 1
    await settle()
    cache.invalidate_tag("t")
    assert cache.peek("k") is None and cache.peek("j") == 5
    refresh = loader.of("k")[-1]
    refresh.ok(2, "t")
    await settle()
    assert cache.peek("k") is None


@test
async def set_wins():
    cache, loader, clock = make()
    a = spawn(cache.get("k"))
    await settle()
    cache.set("k", "mine", ("s",))
    assert await cache.get("k") == "mine"
    loader.calls[0].ok("old")
    assert await a == "old" and cache.peek("k") == "mine"
    cache.invalidate_tag("s")
    assert cache.peek("k") is None
    loader.scripts["page"] = reads(cache, "k2")
    cache.set("k2", "x")
    assert await cache.get("page") == "x"
    cache.set("k2", "y")
    assert cache.peek("page") is None and cache.peek("k2") == "y"


@test
async def deps_of_every_kind_of_read():
    for kind in ("hit", "stale", "miss", "join", "many", "task"):
        cache, loader, clock = make()
        if kind in ("hit", "stale"):
            cache.set("u", "ann", ("people",))
            if kind == "stale":
                clock.now += 11
        if kind == "many":
            async def script(call):
                got = await cache.get_many(["u", "v"])
                return Result(got["u"] + got["v"])

            loader.scripts["page"] = script
        elif kind == "task":
            async def script(call):
                got = await asyncio.gather(spawn(cache.get("u")), spawn(cache.get("v")))
                return Result("".join(got))

            loader.scripts["page"] = script
        else:
            loader.scripts["page"] = reads(cache, "u")
        first = spawn(cache.get("u")) if kind == "join" else None
        await settle()
        t = spawn(cache.get("page"))
        await settle()
        for call in loader.calls:
            if call.key != "page" and not call.future.done() and kind != "stale":
                call.ok("ann", "people")
        await t
        if first:
            await first
        assert cache.peek("page") is not None, kind
        if kind != "stale":
            cache.invalidate_tag("people")
        else:
            cache.invalidate("u")
        assert cache.peek("page") is None, kind


@test
async def inherited_tags():
    cache, loader, clock = make()
    cache.set("u", "ann", ("people",))
    loader.scripts["mid"] = reads(cache, "u", tags=("own",))
    loader.scripts["top"] = reads(cache, "mid")
    await cache.get("top")
    cache.invalidate("u")
    assert cache.peek("top") is None and cache.peek("mid") is None
    cache.set("u", "bo", ("people",))
    await cache.get("top")
    cache.invalidate_tag("own")
    assert cache.peek("top") is None and cache.peek("u") == "bo"


@test
async def evicted_middle():
    cache, loader, clock = make(max_size=2)
    cache.set("c", "1")
    loader.scripts["b"] = reads(cache, "c")
    loader.scripts["a"] = reads(cache, "b")
    await cache.get("a")
    cache.set("z", "z")
    assert len(cache) == 2 and cache.peek("b") is None and cache.peek("a") == "1"
    cache.invalidate("c")
    assert cache.peek("a") is None and cache.peek("z") == "z"


@test
async def reload_replaces_deps():
    cache, loader, clock = make()
    cache.set("x", "x")
    cache.set("y", "y")
    which = ["x"]

    async def script(call):
        return Result(await cache.get(which[0]))

    loader.scripts["page"] = script
    assert await cache.get("page") == "x"
    cache.invalidate("page")
    which[0] = "y"
    assert await cache.get("page") == "y"
    cache.invalidate("x")
    assert cache.peek("page") == "y"
    cache.set("page", "manual")
    cache.invalidate("y")
    assert cache.peek("page") == "manual"

    cache, loader, clock = make()
    loader.scripts["page"] = reads(cache, "u")
    t = spawn(cache.get("page"))
    await settle()
    loader.of("u")[0].ok("1")
    assert await t == "1"
    clock.now += 11
    del loader.scripts["page"]
    loader.scripts["u"] = lambda call: asyncio.sleep(0, Result("2"))
    assert await cache.get("u") == "1"
    await settle()
    assert cache.peek("u") == "2" and cache.peek("page") == "1", "a reload alone invalidates nothing"


@test
async def dep_invalidated_while_loading():
    cache, loader, clock = make()
    cache.set("u", "1")
    gate = asyncio.Event()
    loader.scripts["page"] = reads(cache, "u", gate=gate)
    a = spawn(cache.get("page"))
    await settle()
    cache.invalidate("u")
    cache.set("u", "2")
    b = spawn(cache.get("page"))
    await settle()
    assert len(loader.of("page")) == 2
    gate.set()
    assert await a == "1" and await b == "2" and cache.peek("page") == "2"


@test
async def dep_invalidated_during_the_read():
    cache, loader, clock = make()
    loader.scripts["page"] = reads(cache, "u")
    a = spawn(cache.get("page"))
    await settle()
    cache.invalidate("u")
    b = spawn(cache.get("page"))
    await settle()
    users = loader.of("u")
    assert len(users) == 2 and len(loader.of("page")) == 2
    users[0].ok("old")
    await settle()
    users[1].ok("new")
    assert await a == "old" and await b == "new"
    assert cache.peek("page") == "new" and cache.peek("u") == "new"


@test
async def deep_dep_invalidated_while_loading():
    cache, loader, clock = make()
    cache.set("c", "1")
    loader.scripts["b"] = reads(cache, "c")
    await cache.get("b")
    gate = asyncio.Event()
    loader.scripts["a"] = reads(cache, "b", gate=gate)
    a = spawn(cache.get("a"))
    await settle()
    cache.invalidate("c")
    gate.set()
    assert await a == "1" and cache.peek("a") is None and cache.peek("b") is None


@test
async def inherited_tag_while_loading():
    cache, loader, clock = make()
    cache.set("u", "1", ("t",))
    gate = asyncio.Event()
    loader.scripts["page"] = reads(cache, "u", gate=gate)
    a = spawn(cache.get("page"))
    await settle()
    cache.invalidate_tag("t")
    cache.set("u", "2", ("t",))
    b = spawn(cache.get("page"))
    await settle()
    gate.set()
    assert await a == "1" and await b == "2"
    assert cache.peek("page") == "2"


@test
async def cycles():
    cache, loader, clock = make()
    loader.scripts["s"] = reads(cache, "s")
    await raises(CycleError, asyncio.wait_for(cache.get("s"), 1))
    loader.scripts["a"] = reads(cache, "b")
    loader.scripts["b"] = reads(cache, "c")
    loader.scripts["c"] = reads(cache, "a")
    await raises(CycleError, asyncio.wait_for(cache.get("a"), 1))
    del loader.scripts["c"]
    t = spawn(cache.get("a"))
    await settle()
    loader.of("c")[-1].ok("fine")
    assert await asyncio.wait_for(t, 1) == "fine"


@test
async def cycle_between_two_callers():
    cache, loader, clock = make()
    gate = asyncio.Event()

    def after(key):
        async def script(call):
            await gate.wait()
            return Result(await cache.get(key))

        return script

    loader.scripts["a"] = after("b")
    loader.scripts["b"] = after("a")
    a, b = spawn(cache.get("a")), spawn(cache.get("b"))
    await settle()
    gate.set()
    got = await asyncio.wait_for(asyncio.gather(a, b, return_exceptions=True), 1)
    assert any(isinstance(g, CycleError) for g in got), got
    assert cache.peek("a") is None and cache.peek("b") is None


@test
async def diamond_is_not_a_cycle():
    cache, loader, clock = make()

    async def top(call):
        got = await asyncio.gather(cache.get("l"), cache.get("r"))
        return Result("".join(got))

    loader.scripts["top"] = top
    loader.scripts["l"] = reads(cache, "d")
    loader.scripts["r"] = reads(cache, "d")
    t, u = spawn(cache.get("top")), spawn(cache.get("top"))
    await settle()
    assert len(loader.of("d")) == 1
    loader.of("d")[0].ok("d")
    assert await t == "dd" and await u == "dd"


@test
async def batches():
    cache, loader, clock = make(batch=True)
    cache.set("h", "H")
    single = spawn(cache.get("s"))
    await settle()
    t = spawn(cache.get_many(["h", "s", "x", "y", "x"]))
    await settle()
    assert [c.key for c in loader.batches] == [("x", "y")]
    x = spawn(cache.get("x"))
    y = spawn(cache.get("y"))
    await settle()
    batch = loader.batches[-1]
    batch.future.set_result({"x": Result("X")})
    loader.of("s")[0].ok("S")
    await raises(KeyError, t)
    await raises(KeyError, y)
    assert await x == "X" and cache.peek("x") == "X" and cache.peek("y") is None
    assert await single == "S"


@test
async def batch_results_and_stale():
    cache, loader, clock = make(batch=True)
    t = spawn(cache.get_many(["x", "y"]))
    await settle()
    loader.batches[0].future.set_result({"x": Result(1), "y": Result(2)})
    assert await t == {"x": 1, "y": 2}
    clock.now += 11
    assert await asyncio.wait_for(cache.get_many(["x", "y"]), 1) == {"x": 1, "y": 2}
    await settle()
    assert [c.key for c in loader.batches[1:]] == [("x", "y")]
    loader.batches[1].future.set_exception(ValueError())
    await settle()
    assert cache.peek("x") == 1
    clock.now += 10
    a, b = spawn(cache.get_many(["x", "q"])), spawn(cache.get_many(["x"]))
    await settle()
    loader.batches[2].future.set_exception(ValueError())
    await raises(ValueError, a)
    await raises(ValueError, b)


@test
async def batch_cancel():
    cache, loader, clock = make(batch=True)
    t = spawn(cache.get_many(["x", "y"]))
    await settle()
    g = spawn(cache.get("y"))
    await settle()
    t.cancel()
    await settle()
    assert not loader.batches[0].cancelled
    g.cancel()
    await settle()
    assert loader.batches[0].cancelled
    spawn(cache.get_many(["x"]))
    await settle()
    assert len(loader.batches) == 2
    await cache.close()


@test
async def batch_invalidation_is_per_key():
    cache, loader, clock = make(batch=True)
    t = spawn(cache.get_many(["x", "y"]))
    await settle()
    cache.invalidate("x")
    loader.batches[0].future.set_result({"x": Result(1), "y": Result(2)})
    assert await t == {"x": 1, "y": 2}
    assert cache.peek("x") is None and cache.peek("y") == 2


@test
async def batch_reads_count_for_every_key():
    cache, loader, clock = make(batch=True)
    cache.set("u", 1)

    async def script(call):
        await cache.get("u")

    loader.scripts["many"] = script
    t = spawn(cache.get_many(["x", "y"]))
    await settle()
    loader.batches[0].future.set_result({"x": Result(1), "y": Result(2)})
    await t
    assert cache.peek("x") == 1
    cache.invalidate("u")
    assert cache.peek("x") is None and cache.peek("y") is None


@test
async def many_without_batch_loader():
    cache, loader, clock = make()
    t = spawn(cache.get_many(["a", "b"]))
    await settle()
    assert len(loader.calls) == 2
    loader.of("b")[0].ok(2)
    loader.of("a")[0].ok(1)
    assert await t == {"a": 1, "b": 2}


@test
async def lru():
    cache, loader, clock = make(max_size=3)
    for k in "abc":
        cache.set(k, k)
    await cache.get("a")
    cache.peek("b")
    cache.set("d", "d")
    assert [cache.peek(k) for k in "abcd"] == ["a", None, "c", "d"]
    await cache.get_many(["c"])
    await fill(cache, loader, "e", "e")
    assert [cache.peek(k) for k in "acde"] == [None, "c", "d", "e"]
    assert len(cache) == 3


@test
async def close():
    cache, loader, clock = make()
    cache.set("s", 1)
    clock.now += 11
    await cache.get("s")
    old = spawn(cache.get("k"))
    await settle()
    cache.invalidate("k")
    new = spawn(cache.get("k"))
    many = spawn(cache.get_many(["m", "n"]))
    await settle()
    assert len(loader.calls) == 5
    loader.unwind = asyncio.Event()
    c1, c2 = spawn(cache.close()), spawn(cache.close())
    await settle()
    assert all(c.cancelled for c in loader.calls), "close cancels every load"
    assert not c1.done() and not c2.done(), "close waits for loads to unwind"
    loader.unwind.set()
    for t in (old, new, many):
        await raises(Closed, asyncio.wait_for(asyncio.shield(t), 1))
    await asyncio.wait_for(asyncio.gather(c1, c2), 1)
    assert all(c.finished for c in loader.calls)
    await raises(Closed, cache.get("s"))
    await raises(Closed, cache.get_many(["s"]))
    try:
        cache.set("z", 1)
    except Closed:
        pass
    else:
        raise AssertionError("set after close")


@test
async def close_with_a_stubborn_load():
    cache, loader, clock = make()

    async def script(call):
        try:
            await asyncio.shield(call.future)
        except asyncio.CancelledError:
            pass
        return Result("late")

    loader.scripts["k"] = script
    t = spawn(cache.get("k"))
    await settle()
    await asyncio.wait_for(cache.close(), 1)
    await raises(Closed, t)
    assert cache.peek("k") is None


async def main():
    failed = 0
    for fn in TESTS:
        try:
            await asyncio.wait_for(fn(), 3)
        except BaseException:
            failed += 1
            print(f"FAIL {fn.__name__}")
            traceback.print_exc(limit=-3)
        for task in asyncio.all_tasks():
            if task is not asyncio.current_task():
                task.cancel()
        await asyncio.sleep(0)
    print(f"{len(TESTS) - failed}/{len(TESTS)} passed")
    return failed


if __name__ == "__main__":
    if asyncio.run(main()) == 0:
        print("PASS " + sys.argv[1])
