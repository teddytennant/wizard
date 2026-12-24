Repair Pool(limit, dial, retire) for one asyncio loop. Positive limit counts
ALL sockets, including borrowed, being dialed and being retired (until await
retire(socket) finishes; reliable). Start empty in generation 0. Run pool.py.

async take() queues in execution order. Serve oldest waiter with oldest idle
socket. For outstanding waiters not covered by current-generation dials, start
as many parallel async dial(generation) calls as capacity permits. Keep making
progress without further API calls. Dials are shared, not tied to requesters:
each current success (distinct object) goes to the oldest waiter or becomes
idle. Each current Exception fails just the oldest waiter (same exception;
discard if none). Never cancel dials. Callbacks non-reentrant.

Synchronous give(socket) returns a borrowed socket once, handing directly to
the oldest waiter if current and needed. A handoff counts as borrowed even
before resumption. Cancelling a take must propagate cancellation without
losing a socket: skip cancelled waiters and return any handoff lost in this
race as if given back. Synchronous rotate() increments generation; preserve
waiters but retire all idle sockets, old loans on return and obsolete dial
successes on arrival. Ignore obsolete failures. Retire exactly once, in
background; don't block unrelated slots. No polling.
Work only in this directory. Use Python 3 standard library. Change only inventory.py, pool.py. Verify your work. No network.
