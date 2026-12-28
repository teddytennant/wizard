import asyncio
from offsets import Cursor


class Checkpoints:
    def __init__(self, store):
        self.store = store
        self.topics = {}

    def track(self, topic, n):
        self.topics.setdefault(topic, Cursor()).track(n)

    def finish(self, topic, n):
        self.topics[topic].finish(n)

    def durable(self, topic):
        return self.topics[topic].saved if topic in self.topics else None

    def flush(self):
        batch = tuple((t, c.ready) for t, c in self.topics.items() if c.ready != c.saved)
        return asyncio.create_task(self._write(batch))

    async def _write(self, batch):
        result = await self.store(batch)
        for topic, n in result.items():
            self.topics[topic].saved = n


async def smoke():
    calls = []

    async def save(batch):
        calls.append(batch)
        return {'a': 0 if len(calls) == 1 else 9}

    c = Checkpoints(save)
    c.track('a', 0)
    c.track('a', 9)
    c.finish('a', 9)
    assert c.flush().done() and not calls
    c.finish('a', 0)
    f = c.flush()
    f.cancel()
    await c.flush()
    assert calls == [(('a', 9),)] * 2 and c.durable('a') == 9


if __name__ == '__main__':
    asyncio.run(smoke())
