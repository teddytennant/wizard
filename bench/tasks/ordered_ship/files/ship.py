import asyncio
from window import prefetch, discard


async def ship(items, width, load, send, drop):
    tasks = prefetch(items, width, load)
    sent = 0
    try:
        for task in tasks:
            handle = await task
            await send(handle)
            await drop(handle)
            sent += 1
    finally:
        await discard(tasks)
    return sent


if __name__ == '__main__':
    seen = []
    async def load(x): return x
    async def send(x): raise OSError(x)
    async def drop(x): seen.append(x)
    try:
        asyncio.run(ship([4], 1, load, send, drop))
    except OSError:
        assert seen == [4]
    else:
        raise AssertionError
