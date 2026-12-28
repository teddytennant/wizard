import unittest
from solution import Cache


class Leases(unittest.TestCase):
    def test_expiry(self):
        c = Cache(3)
        missing = object()
        c.put("x", None, 1, 5, 10)
        self.assertIsNone(c.get("x", 14, missing))
        self.assertIs(c.get("x", 15, missing), missing)
        self.assertIsNone(c.get("x", 16))
        c.put("y", 0, 3, 1, 16)
        self.assertEqual(c.get("y", 16, 7), 0)
        self.assertEqual(c.get("y", 17, 7), 7)

    def test_expired_behind_live(self):
        c = Cache(6)
        c.put("old", "keep", 3, 20, 0)
        c.put("short", "discard", 2, 1, 1)
        c.put("last", "keep", 1, 10, 1)
        c.put("new", 4, 2, 5, 2)
        self.assertEqual([c.get(k, 2) for k in ("old", "short", "last", "new")],
                         ["keep", None, "keep", 4])

    def test_weighted_eviction(self):
        c = Cache(7)
        for k, size in [("a", 2), ("b", 1), ("c", 2), ("d", 2)]:
            c.put(k, k, size, 20, 0)
        self.assertEqual(c.get("a", 1), "a")
        c.put("e", "e", 4, 20, 1)
        self.assertEqual([c.get(k, 1) for k in "abcde"], ["a", None, None, None, "e"])

    def test_replacement(self):
        c = Cache(5)
        c.put("a", 1, 4, 2, 0)
        c.put("b", 2, 1, 30, 0)
        c.put("a", 3, 1, 20, 1)
        c.put("c", 4, 3, 20, 1)
        c.put("c", 5, 4, 20, 2)
        self.assertEqual([c.get(k, 2) for k in "abc"], [3, None, 5])
        self.assertIsNone(c.get("a", 21))

    def test_expired_key_reused(self):
        c = Cache(4)
        c.put("a", 1, 3, 1, 5)
        c.put("b", 2, 1, 9, 5)
        self.assertIsNone(c.get("a", 6))
        c.put("a", 3, 3, 5, 6)
        c.put("oversized", 4, 5, 1, 7)
        self.assertEqual(c.get("b", 7), 2)
        self.assertEqual(c.get("a", 7), 3)
        self.assertIsNone(c.get("oversized", 7))

    def test_ignored_writes(self):
        c = Cache(2)
        c.put("a", 1, 1, 10, 0)
        c.put("b", 2, 1, 10, 0)
        c.put("b", 3, 5, 10, 1)
        self.assertEqual(c.get("b", 1), 2)
        c.put("a", 4, 3, 10, 2)
        c.put("c", 5, 1, 10, 2)
        self.assertEqual([c.get(k, 2) for k in "abc"], [None, 2, 5])
        c.put("c", 6, 3, 0, 2)
        self.assertIsNone(c.get("c", 2))
        self.assertEqual(c.get("b", 2), 2)
        empty = Cache(0)
        empty.put("a", 1, 1, 1, 0)
        self.assertIsNone(empty.get("a", 0))


_ran = unittest.main(exit=False).result
assert _ran.testsRun and _ran.wasSuccessful()
open("_passed", "w").close()
