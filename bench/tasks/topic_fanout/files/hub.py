import asyncio

class Sub:
    def __init__(self, topics, n):
        self.q = asyncio.Queue(n)
        self.tune(topics)
    def tune(self, topics): self.topics = topics
    async def recv(self): return await self.q.get()
    def close(self): self.topics = set()

class Hub:
    def __init__(self, capacity): self.n, self.subs = capacity, []
    def subscribe(self, topics):
        self.subs.append(Sub(topics, self.n))
        return self.subs[-1]
    def publish(self, topic, value):
        targets = [s for s in self.subs if topic in s.topics]
        async def send():
            for s in targets: await s.q.put((topic,value))
            return len(targets)
        return asyncio.create_task(send())
    def close(self):
        for s in self.subs: s.close()

if __name__ == '__main__':
    async def smoke(): assert Hub(1).publish('',0).result() == 0
    asyncio.run(smoke())
