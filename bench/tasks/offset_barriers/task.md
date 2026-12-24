Repair Checkpoints(store) in offsets.py and checkpoints.py. One running
asyncio loop. Run checkpoints.py. All public methods synchronous. track(topic,n)
registers an offset, strictly increasing per string topic but NOT necessarily
consecutive. finish(topic,n) marks a tracked offset complete, once, in any
order. durable(topic) returns last stored offset or None. No automatic writes
from track/finish. Offsets are nonnegative integers.

flush() returns a fresh asyncio.Future. Freeze a barrier: for each topic take
the last offset in its longest all-finished prefix of registrations, excluding
already durable targets. Include pending writes. Empty barrier succeeds with
None immediately. Cancellation cancels observation only, never work.

When idle, seal a batch synchronously on nonempty flush. Run async store(batch)
in background, one call at a time. Batch is tuple of (topic,highest outstanding
barrier target) in first track order across topics. While busy accumulate other
barriers. After each result, settle covered targets across ALL barriers (even
new ones), then if anything remains immediately seal the next combined batch.
Never include progress not captured by flush.

Store returns a dict for exactly the batch topics. Per topic, an offset means
success through that offset (registered, strictly advances durability, may be
short but never beyond request). Automatically continue toward uncovered targets. An Exception
value fails every still-outstanding target for that topic, even higher ones,
without advancing it. A raised Exception means that error on every batch topic.
Failed offsets stay finished; future flushes retry. Each barrier waits for ALL
its targets to succeed or fail; resolve with None or fail with its first error
in topic order (same object, not first in time). Don't poll or leak loop errors.
Work only in this directory. Use Python 3 standard library. Change only offsets.py, checkpoints.py. Verify your work. No network.
