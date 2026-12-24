Fix Cache(capacity) in solution.py (stdlib only). Total stored size must not
exceed capacity. put(key, value, size, ttl, now) inserts or replaces as most
recent, expiring at now + ttl. Remove expired entries before evicting least
recently used entries until it fits. Zero ttl deletes the key; otherwise ignore
oversized puts entirely, even on replacement. get(key, now, default=None) returns
the value (possibly None) and promotes a hit without extending expiry, or returns
default if missing or expired. Expiry is inclusive (now >= deadline). Assume
nondecreasing times, positive sizes and nonnegative capacity and ttl, all integers.
Work only in this directory. Use Python 3 standard library. Change only solution.py. Verify your work. No network.
