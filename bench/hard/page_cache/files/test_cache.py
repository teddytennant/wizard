import asyncio
import unittest

from cache import Cache, Result


class CacheTest(unittest.IsolatedAsyncioTestCase):
    async def test_shares_a_load(self):
        calls = []

        async def load(key):
            calls.append(key)
            await asyncio.sleep(0)
            return Result(key.upper())

        cache = Cache(load, ttl=10)
        self.assertEqual(await asyncio.gather(cache.get("a"), cache.get("a")), ["A", "A"])
        self.assertEqual(calls, ["a"])

    async def test_dependency(self):
        async def load(key):
            if key == "page":
                return Result("<" + await cache.get("user") + ">")
            return Result("ann", ("users",))

        cache = Cache(load, ttl=10)
        self.assertEqual(await cache.get("page"), "<ann>")
        cache.invalidate_tag("users")
        self.assertIsNone(cache.peek("page"))


if __name__ == "__main__":
    unittest.main()
