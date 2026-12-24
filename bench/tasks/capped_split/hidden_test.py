import unittest
from solution import allocate


class Allocation(unittest.TestCase):
    def check(self, total, weights, caps, expected):
        before = weights[:], caps[:]
        result = allocate(total, weights, caps)
        self.assertEqual(result, expected)
        self.assertIsInstance(result, list)
        self.assertTrue(all(type(n) is int for n in result))
        self.assertIsNot(result, weights)
        self.assertIsNot(result, caps)
        self.assertEqual((weights, caps), before)

    def test_rounding(self):
        self.check(13, [1, 2, 3, 4], [20] * 4, [1, 3, 4, 5])
        self.check(5, [3, 1, 3, 1], [99] * 4, [2, 1, 2, 0])
        self.check(2, [1] * 5, [2] * 5, [1, 1, 0, 0, 0])

    def test_reallocate(self):
        self.check(19, [30, 10, 4, 3, 2], [2, 5, 20, 20, 20], [2, 5, 5, 4, 3])
        self.check(15, [3, 9, 2, 6], [10, 2, 10, 4], [5, 2, 4, 4])
        self.check(21, [1, 5, 1, 3, 2], [0, 8, 4, 6, 8], [0, 8, 2, 6, 5])
        self.check(40, [99, 1, 1], [1, 2, 100], [1, 2, 37])

    def test_precision(self):
        n = 10**18
        self.check(1, [n, n + 1], [1, 1], [0, 1])
        self.check(100*n, [n + 1, n - 1], [100*n]*2, [50*n + 50, 50*n - 50])
        self.check(3*n + 2, [1, 1, 1], [2*n]*3, [n + 1, n + 1, n])

    def test_endpoints(self):
        self.check(0, [], [], [])
        self.check(0, [4, 1], [5, 0], [0, 0])
        self.check(10, [4, 1, 3], [0, 7, 3], [0, 7, 3])

    def test_invalid(self):
        for args in [(0, [1], []), (0, [], [0]), (1, [], []), (-1, [1], [1]),
                     (3, [2], [2]), (0, [0], [1]), (1, [-1, 3], [2, 2]),
                     (1, [2, 2], [3, -1])]:
            with self.subTest(args=args), self.assertRaises(ValueError):
                allocate(*args)


_ran = unittest.main(exit=False).result
assert _ran.testsRun and _ran.wasSuccessful()
open("_passed", "w").close()
