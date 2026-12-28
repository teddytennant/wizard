Repair async ship(items, width, load, send, drop) in window.py and ship.py.
One asyncio loop. Run ship.py. Fill a rolling window from a finite synchronous
one-pass iterable: pull up to width items initially (positive int), then one
replacement after EACH successful send AND drop, until exhausted. Schedule
async load(item) concurrently for the window. A producer exception ends pulls
and acts like a failed load at that position. Observe outcomes strictly in
input order, regardless of completion: await send(handle) then drop(handle)
serially for each success. Return the number sent. Handles are opaque, even
Exception objects are possible values.

On the first in-order error (including send/drop), stop and propagate that
same exception AFTER cleanup. On caller cancellation stop too; interrupt a
pending send. Cancel all unfinished loads, then join ALL outstanding loads
and retrieve their outcomes. Drop every acquired but not yet dropped handle
exactly once in input order, including a failed send's handle and late load
successes. Cleanup failures never mask the cause or stop cleanup. A failed
drop counts as dropped. Callbacks raise ordinary Exceptions; loads may also
catch cancellation, finish asynchronously and return a handle or fail.

Caller cancellation wins even during cleanup. Repeated cancellation must not
interrupt drops or cleanup, leak work or change cancellation to success. If
cancelled during a normal drop, may finish that drop before aborting. No
polling or unbounded buffering.
Work only in this directory. Use Python 3 standard library. Change only window.py, ship.py. Verify your work. No network.
