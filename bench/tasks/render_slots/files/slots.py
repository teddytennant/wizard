import asyncio


class Lease:
    def __init__(self, pool, needs):
        self.pool, self.needs = pool, needs

    def release(self):
        for key, qty in self.needs.items():
            self.pool.used[key] -= qty
        self.pool.changed.set()


class Pool:
    def __init__(self, limits):
        self.limits = limits.copy()
        self.used = dict.fromkeys(limits, 0)
        self.changed = asyncio.Event()

    def free(self):
        return {k: self.limits[k]-u for k,u in self.used.items()}

    def resize(self, name, limit):
        self.limits[name] = limit
        self.changed.set()

    def submit(self, needs):
        async def run():
            while any(self.free()[k] < n for k,n in needs.items()):
                self.changed.clear()
                await self.changed.wait()
            for key, qty in needs.items():
                self.used[key] += qty
            return Lease(self, needs)
        return asyncio.create_task(run())


if __name__ == '__main__':
    async def main():
        p = Pool({'gpu': 2})
        job = p.submit({'gpu': 1})
        assert p.free()['gpu'] == 1
        lease = await job
        lease.release()
        lease.release()
        assert p.free()['gpu'] == 2
    asyncio.run(main())
