"""Read-through cache for the page renderer. The contract is in SPEC.md."""
import asyncio
import contextvars
import time
from collections import OrderedDict
from dataclasses import dataclass


class Closed(Exception):
    pass


class CycleError(Exception):
    pass


@dataclass(frozen=True)
class Result:
    value: object
    tags: tuple = ()


@dataclass
class _Entry:
    value: object
    tags: set
    stored_at: float


class _Flight:
    def __init__(self, start, background):
        self.start = start
        self.background = background
        self.done = asyncio.get_running_loop().create_future()
        self.task = None
        self.waiters = 0
        self.reads = {}  # key -> sequence number of the first read
        self.tags = set()
        self.waiting_on = []


_current = contextvars.ContextVar("flight", default=None)


class Cache:
    def __init__(self, load, load_many=None, *, ttl, stale=0, max_size=1000, clock=time.monotonic):
        self._load = load
        self._load_many = load_many
        self.ttl = ttl
        self.stale = stale
        self.max_size = max_size
        self.clock = clock
        self._entries = OrderedDict()
        self._loading = {}
        self._tasks = {}  # task -> flight
        self._deps = {}
        self._rdeps = {}
        self._seq = 0
        self._key_at = {}
        self._tag_at = {}
        self._closed = False

    def __len__(self):
        return len(self._entries)

    def _tick(self):
        self._seq += 1
        return self._seq

    def _fresh_or_stale(self, key):
        entry = self._entries.get(key)
        if entry is None:
            return None, False
        age = self.clock() - entry.stored_at
        if age >= self.ttl + self.stale:
            del self._entries[key]
            return None, False
        return entry, age >= self.ttl

    def peek(self, key, default=None):
        entry = self._entries.get(key)
        if entry is None or self.clock() - entry.stored_at >= self.ttl + self.stale:
            return default
        return entry.value

    async def get(self, key):
        return (await self._get([key], False))[key]

    async def get_many(self, keys):
        return await self._get(keys, self._load_many is not None)

    async def _get(self, keys, batch):
        if self._closed:
            raise Closed
        keys = list(dict.fromkeys(keys))
        reader = _current.get()
        arrived = self._tick()
        if reader is not None:
            for key in keys:
                reader.reads.setdefault(key, arrived)
        out, todo = {}, keys
        while todo:
            todo = await self._round(todo, out, reader, arrived, batch)
            arrived = self._tick()
        return out

    async def _round(self, keys, out, reader, arrived, batch):
        missing, stale, joined = [], [], {}
        for key in keys:
            entry, is_stale = self._fresh_or_stale(key)
            if entry is not None:
                out[key] = entry.value
                self._entries.move_to_end(key)
                if reader is not None:
                    reader.tags |= entry.tags
                if is_stale and key not in self._loading:
                    stale.append(key)
            elif key in self._loading:
                joined.setdefault(self._loading[key], []).append(key)
            else:
                missing.append(key)
        if stale:
            self._start(stale, True, batch)
        if missing:
            for flight, group in self._start(missing, False, batch):
                joined[flight] = group
        if not joined:
            return []
        if reader is not None and any(self._reaches(f, reader, set()) for f in joined):
            for flight in joined:
                if not flight.waiters and not flight.background:
                    self._drop(flight)
            raise CycleError(keys)
        for flight in joined:
            flight.waiters += 1
            if reader is not None:
                reader.waiting_on.append(flight)
        again = []
        try:
            for flight, group in joined.items():
                results = await asyncio.shield(flight.done)
                if self._closed:
                    raise Closed
                for key in group:
                    ok, payload, tags = results[key]
                    if not ok:
                        raise payload
                    if any(flight.start < self._tag_at.get(t, 0) < arrived for t in tags):
                        again.append(key)
                        continue
                    out[key] = payload
                    if reader is not None:
                        reader.tags |= tags
        finally:
            for flight in joined:
                flight.waiters -= 1
                if reader is not None:
                    reader.waiting_on.remove(flight)
                if not flight.waiters and not flight.background and not flight.done.done():
                    self._drop(flight)
        return again

    def _reaches(self, flight, target, seen):
        if flight is target:
            return True
        seen.add(flight)
        return any(f not in seen and self._reaches(f, target, seen) for f in flight.waiting_on)

    def _drop(self, flight):
        for key, current in list(self._loading.items()):
            if current is flight:
                del self._loading[key]
        flight.task.cancel()

    def _start(self, keys, background, batch):
        groups = [keys] if batch else [[k] for k in keys]
        started = []
        for group in groups:
            flight = _Flight(self._tick(), background)
            flight.task = asyncio.ensure_future(self._run(flight, group, batch))
            flight.task.add_done_callback(self._tasks.pop)
            self._tasks[flight.task] = flight
            for key in group:
                self._loading[key] = flight
            started.append((flight, group))
        return started

    async def _run(self, flight, keys, batch):
        _current.set(flight)
        results = {}
        try:
            if batch:
                loaded = await self._load_many(list(keys))
            else:
                loaded = {keys[0]: await self._load(keys[0])}
            for key in keys:
                if key in loaded:
                    result = loaded[key]
                    results[key] = (True, result.value, flight.tags | set(result.tags))
                else:
                    results[key] = (False, KeyError(key), set())
        except BaseException as error:
            results = {key: (False, error, set()) for key in keys}
        for key in keys:
            ok, value, tags = results[key]
            if ok and self._loading.get(key) is flight and not self._closed and not self._outdated(flight, key, tags):
                self._set_deps(key, set(flight.reads))
                self._store(key, value, tags)
            if self._loading.get(key) is flight:
                del self._loading[key]
        if not flight.done.done():
            flight.done.set_result(results)

    def _outdated(self, flight, key, tags):
        return (
            self._key_at.get(key, 0) > flight.start
            or any(self._key_at.get(k, 0) > at for k, at in flight.reads.items())
            or any(self._tag_at.get(t, 0) > flight.start for t in tags)
        )

    def _set_deps(self, key, deps):
        for old in self._deps.pop(key, ()):
            self._rdeps[old].discard(key)
        if deps:
            self._deps[key] = deps
            for dep in deps:
                self._rdeps.setdefault(dep, set()).add(key)

    def _store(self, key, value, tags):
        self._entries[key] = _Entry(value, set(tags), self.clock())
        self._entries.move_to_end(key)
        while len(self._entries) > self.max_size:
            self._entries.popitem(last=False)

    def set(self, key, value, tags=()):
        if self._closed:
            raise Closed
        self.invalidate(key)
        self._set_deps(key, set())
        self._store(key, value, tags)

    def invalidate(self, key):
        self._invalidate({key})

    def invalidate_tag(self, tag):
        self._tag_at[tag] = self._tick()
        hit = {k for k, e in self._entries.items() if tag in e.tags}
        for key, flight in self._loading.items():
            if tag in flight.tags:
                hit.add(key)
        self._invalidate(hit)

    def _invalidate(self, affected):
        at = self._tick()
        pending = list(affected)
        while pending:
            key = pending.pop()
            more = set(self._rdeps.get(key, ()))
            more |= {k for k, f in self._loading.items() if key in f.reads}
            for other in more - affected:
                affected.add(other)
                pending.append(other)
        for key in affected:
            self._key_at[key] = at
            self._entries.pop(key, None)
            self._loading.pop(key, None)

    async def close(self):
        if not self._closed:
            self._closed = True
            for task, flight in self._tasks.items():
                if not flight.done.done():
                    flight.done.set_result({})
                task.cancel()
            self._loading.clear()
        if self._tasks:
            await asyncio.wait(set(self._tasks))
