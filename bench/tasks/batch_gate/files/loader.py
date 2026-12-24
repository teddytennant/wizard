import asyncio


class Loader:
    def __init__(self, fetch, size, concurrency):
        self.fetch = fetch
        self.size = size
        self.concurrency = concurrency
        self.pending = {}
        self.cache = {}

    def get(self, key):
        if key not in self.pending:
            self.pending[key] = asyncio.get_running_loop().create_future()
        return self.pending[key]

    def invalidate(self, key):
        self.cache.pop(key, None)

    def flush(self):
        return asyncio.create_task(self._send())

    async def _send(self):
        keys = tuple(self.pending)
        for i in range(0, len(keys), self.size):
            values = await self.fetch(keys[i:i+self.size])
            self.cache.update(values)
            for key in values:
                self.pending.pop(key).set_result(values[key])
