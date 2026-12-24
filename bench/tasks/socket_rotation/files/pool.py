import asyncio
from inventory import Inventory

class Pool:
    def __init__(self, limit, dial, retire):
        self.limit, self.dial, self.retire = limit, dial, retire
        self.stock, self.waiting = Inventory(), []

    async def take(self):
        if self.stock.idle:
            return self.stock.idle.pop()
        if self.stock.opened < self.limit:
            self.stock.opened += 1
            return await self.dial(self.stock.generation)
        waiter = asyncio.get_running_loop().create_future()
        self.waiting.append(waiter)
        return await waiter

    def give(self, socket):
        if self.waiting: self.waiting.pop(0).set_result(socket)
        else: self.stock.idle.append(socket)

    def rotate(self):
        for s in self.stock.rotate():
            asyncio.create_task(self.retire(s))

async def smoke():
    p = Pool(2, lambda g: asyncio.sleep(0, object()), lambda s: asyncio.sleep(0))
    a, b = await p.take(), await p.take()
    p.give(a); p.give(b)
    assert await p.take() is a

if __name__ == '__main__': asyncio.run(smoke())
