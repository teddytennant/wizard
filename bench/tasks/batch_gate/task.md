Fix the asyncio read-through loader in loader.py. One running event loop;
Loader(fetch, size, concurrency), with positive integer limits. Its methods are
synchronous (no await needed to submit work). Keys are arbitrary hashables.

* get(key) returns a NEW asyncio.Future each time. On a cache hit it's already
  successful. Otherwise join that key's current pending job (even if sealed or
  running), or append a new job to the open queue. No automatic flushes.
* invalidate(key) immediately forgets the cached value and detaches any current
  job. Do not drop or cancel its work/waiters; it must never populate the cache
  or disturb a newer job, even if it finishes first. The next miss starts fresh.
* flush() seals the entire open queue NOW. Skip jobs whose waiters are all
  cancelled at that instant (not earlier); forget such jobs. Pack the rest in
  first-request order, greedily starting another batch before exceeding size
  OR repeating a key in a batch. Never combine batches across flushes. After
  sealing, even cancelling ALL waiters must not stop execution or caching.
* Call async fetch(keys) once per batch with a tuple of keys. Start in FIFO
  order across flushes, filling up to concurrency calls at a time and refilling
  as each finishes (no lockstep waves). Fetch returns a dict. Deliver and cache
  successes including None and falsey values; ignore extras. For each missing
  key fail its waiters with KeyError(key). A raised Exception fails the whole
  batch with that same exception object; asyncio.CancelledError from fetch
  instead cancels those waiters. Never cache failures/cancellations. Publish
  results, cache and job cleanup before waiter callbacks can reenter.
* flush returns a fresh asyncio.Future resolving to None once ALL work sealed
  up through that call has settled (even earlier flushes, detached jobs, failures
  and jobs without remaining waiters), NOT waiting for later batches. Already
  done if nothing outstanding. A cancelled waiter or flush future stays cancelled
  and must not affect anything else. No leaked tasks or unhandled loop errors.

Example: get('x'), invalidate('x'), get('x'), flush() fetches two batches,
even for size 10; only the second result may be reused. Keep the API in loader.py.
Work only in this directory. Use Python 3 standard library. Change only loader.py. Verify your work. No network.
