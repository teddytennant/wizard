Repair Pool in slots.py for a single asyncio loop. Limits and requests
are nonempty dicts from resource names (strings) to positive int units. Requests
use known names and fit the original limits in isolation. All public calls are synchronous.

submit(needs) snapshots the dict and returns a new asyncio Task. Queue at CALL
time. Reserve all requested units atomically as soon as they fit AND the request
is oldest still queued on EACH requested resource. Even a blocked request bars
followers on those resources; unrelated jobs proceed. Drain to a fixed point on
each state change. The task returns a distinct lease with idempotent release().
free() returns a fresh dict of currently unreserved units, including zeros.
resize(name, limit) sets a nonnegative limit without revocation (free may go
negative). Submissions may wait through any number of resizes.

Calling cancel() before task completion must work even before its first turn
or between reservation and delivery. Never leak units or block successors;
clean up by the time a caller awaiting the still-pending task receives
CancelledError. Allow loop callbacks for cleanup; simultaneous cancellations
may take effect in any order.
Cancelling a completed task has no effect. Keep no background workers or
unhandled errors. Handle 50k calls with long queues; don't rescan waiters on
release or resize. Run slots.py for a failing example.
Work only in this directory. Use Python 3 standard library. Change only slots.py. Verify your work. No network.
