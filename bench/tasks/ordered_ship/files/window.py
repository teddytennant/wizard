import asyncio


def prefetch(items, width, load):
    return [asyncio.create_task(load(item)) for item in items]


async def discard(tasks):
    for task in tasks:
        task.cancel()
