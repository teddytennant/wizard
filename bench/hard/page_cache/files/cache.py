"""Read-through cache for the page renderer. The contract is in SPEC.md."""
import asyncio
import contextvars
import time
from collections import OrderedDict
from dataclasses import dataclass, field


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
    deps: set = field(default_factory=set)


_reading = contextvars.ContextVar("reading", default=None)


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
        self._closed = False

    def __len__(self):
        return len(self._entries)

    def peek(self, key, default=None):
        entry = self._entries.get(key)
        if entry is None or self.clock() - entry.stored_at >= self.ttl + self.stale:
            return default
        return entry.value

    async def get(self, key):
        if self._closed:
            raise Closed
        entry = self._entries.get(key)
        if entry is not None:
            age = self.clock() - entry.stored_at
            if age < self.ttl + self.stale:
                if age >= self.ttl:
                    self._start(key)
                self._note(key, entry.tags)
                return entry.value
        task = self._loading.get(key) or self._start(key)
        value = await task
        entry = self._entries.get(key)
        self._note(key, entry.tags if entry else ())
        return value

    async def get_many(self, keys):
        values = await asyncio.gather(*(self.get(k) for k in keys))
        return dict(zip(keys, values))

    def _note(self, key, tags):
        reading = _reading.get()
        if reading is not None:
            reading[0].add(key)
            reading[1].update(tags)

    def _start(self, key):
        task = asyncio.ensure_future(self._run(key))
        self._loading[key] = task
        return task

    async def _run(self, key):
        deps, tags = set(), set()
        _reading.set((deps, tags))
        try:
            result = await self._load(key)
            self._store(key, result.value, tags | set(result.tags), deps)
            return result.value
        finally:
            del self._loading[key]

    def _store(self, key, value, tags, deps=()):
        self._entries[key] = _Entry(value, set(tags), self.clock(), set(deps))
        self._entries.move_to_end(key)
        while len(self._entries) > self.max_size:
            self._entries.popitem(last=False)

    def set(self, key, value, tags=()):
        if self._closed:
            raise Closed
        self.invalidate(key)
        self._store(key, value, tags)

    def invalidate(self, key):
        self._entries.pop(key, None)
        for other, entry in list(self._entries.items()):
            if key in entry.deps:
                self.invalidate(other)

    def invalidate_tag(self, tag):
        for key, entry in list(self._entries.items()):
            if tag in entry.tags:
                self.invalidate(key)

    async def close(self):
        self._closed = True
        for task in list(self._loading.values()):
            task.cancel()
