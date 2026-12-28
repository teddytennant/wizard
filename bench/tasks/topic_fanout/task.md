Repair Hub(capacity) in hub.py on one running asyncio loop. subscribe(topics)
returns a new sub with an empty FIFO of size capacity. sub.tune(topics)
replaces its filter; snapshot each supplied set of string topics.
publish(topic, value) returns a new asyncio Future. Queue publications in ONE
global FIFO, targeting exactly subscriptions matching at submission. Commit
the head only when ALL its still-open targets have space: enqueue (topic,value)
everywhere atomically and resolve with recipient count. Preserve payload
identity. Even zero recipients wait their turn.
Cancelling an uncommitted Future removes just that publication.

Only sub.recv() is async: return oldest pair, waiting if needed. Serve concurrent
calls in coroutine entry order. A wakeup doesn't consume or free space: cancelling
a call before it resumes must propagate CancelledError and leave the item for
the next receiver. sub.close() drops backlog, removes sub even from pending
targets and ends receives (including woken ones) with EOFError. hub.close()
fails pending and future publications with EOFError via Future, rejects new
subscriptions with EOFError, but lets existing subs drain then receive EOFError.
Closes idempotent. Capacity positive. Pump as far as possible synchronously on
publish, subscription close and consumption, skipping already cancelled entries;
also make progress on cancellation alone via loop callbacks. Run hub.py.
Work only in this directory. Use Python 3 standard library. Change only hub.py. Verify your work. No network.
