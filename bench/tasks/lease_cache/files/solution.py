from collections import OrderedDict


class Cache:
    def __init__(self, capacity):
        self.capacity = capacity
        self.entries = OrderedDict()
        self.used = 0

    def put(self, key, value, size, ttl, now):
        self.entries[key] = (value, size, now + ttl)
        self.used += size
        if self.used > self.capacity:
            _, (_, removed, _) = self.entries.popitem(last=False)
            self.used -= removed

    def get(self, key, now, default=None):
        if key not in self.entries:
            return default
        value, size, deadline = self.entries[key]
        if deadline < now:
            del self.entries[key]
            return default
        return value
