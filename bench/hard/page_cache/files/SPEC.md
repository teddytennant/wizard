# Cache

`cache.py` is the read-through cache in front of the page renderer. Everything here is part of its contract.
It runs on one asyncio event loop; nothing uses threads.

## API

    Cache(load, load_many=None, *, ttl, stale=0, max_size=1000, clock=time.monotonic)

- `await load(key)` returns `Result(value, tags)`.
- `await load_many(keys)` returns `{key: Result}`; a key may be left out. `get` loads with `load`, `get_many` with `load_many`.
- `await get(key)` returns a value. `await get_many(keys)` returns `{key: value}` (duplicate keys are fine).
- `set(key, value, tags=())`, `invalidate(key)`, `invalidate_tag(tag)` are plain functions.
- `peek(key, default=None)` returns the stored value if it is fresh or stale, without loading or changing anything.
- `len(cache)` is the number of stored entries.
- `await close()`.

## Freshness

An entry is stored when its load finishes. It is *fresh* while `clock() - stored_at < ttl`, then *stale* while
`< ttl + stale`, then expired, which counts as absent.

A `get` of a fresh entry returns it. A `get` of a stale entry returns the old value at once and starts a refresh
in the background, unless a load of that key is already running. A failed refresh leaves the entry as it was,
raises nowhere and may be retried by the next stale hit. A `get` of an absent or expired key loads it.

## Loads

- At most one load per key is running whose result can still be stored; later calls wait for that one.
  Loads of different keys do not wait for each other.
- An exception from a load reaches every caller waiting for it. Nothing is cached for it.
- Cancelling a caller does not disturb the other callers waiting for the same load. When the last one waiting is
  cancelled, the load is cancelled too, and the next call starts a new one, even if the cancelled load has not
  finished unwinding. A background refresh is not cancelled this way, even if callers joined it and left.
- `get_many` serves what it can from the cache, joins loads already running, and loads all other absent keys with a
  single `load_many` call (or concurrent `load` calls if there is no `load_many`). Its stale keys are served at
  once and refreshed together the same way. While a batch is loading, `get` for one of its keys waits for it.
  A key the batch leaves out raises `KeyError` for the callers waiting on that key; an exception from
  `load_many` reaches the callers waiting on any of its keys. A batch load is one load for cancellation: it is
  cancelled when nobody is waiting for any of its keys. `get_many` raises if any of its keys fails.

## Dependencies

While a load is running, every `get` or `get_many` it makes on the same cache, directly or from tasks it creates,
is a *read* of that load. The key being loaded then *depends on* each key read, and its result also carries
their tags (whether the read was a hit, a stale hit or waited for a load). Reads made by a batch load count for
every key of the batch. Reads made inside another load or refresh that this one started belong to that one only.
A reload of a key replaces its dependencies, and `set` leaves a key with none. Reloading a key does not by
itself invalidate the keys that depend on it, and neither does evicting or expiring it.

A load that reads its own key, directly or through other loads that are waiting on each other, must not hang:
at least one call in the cycle raises `CycleError`.

## Invalidation

- `invalidate(key)` removes `key` and every key that depends on it, transitively, whether or not the keys in the
  middle of the chain are still stored.
- `invalidate_tag(tag)` removes every entry carrying `tag` and everything that depends on those.
- `set(key, value, tags)` stores the value and invalidates everything that depends on `key`.

A load that is running when one of these happens, and whose key is affected (it is that key, has already read
an affected key, or turns out to carry the tag), still gives its result to the callers that were already waiting,
but the result is not stored. No `get` or `get_many` that starts after the invalidating call returns gets a value
from such a load. (A load that was still running and turns out unaffected is stored as usual.)

## Size

`len(cache) <= max_size`. Storing over the limit evicts the least recently used entry; a `get` or `get_many` hit,
`set`, and the storing of a load count as use. `peek` does not.

## Close

`close()` cancels every load and refresh and returns once they have all finished unwinding; this holds for every
call if it is called more than once. Callers waiting in `get` or `get_many` get `Closed`, and so do `get`,
`get_many` and `set` calls made afterwards. Nothing is stored after `close` is called.
