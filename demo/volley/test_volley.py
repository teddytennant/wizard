from unittest import TestCase

from volley import step


class PaddleTests(TestCase):
    def test_fast_ball(self):
        self.assertEqual(step(90, 16, 100), (94, -16))

    def test_very_fast_ball(self):
        self.assertEqual(step(0, 300, 100), (-100, -300))

    def test_exact_hit(self):
        self.assertEqual(step(96, 4, 100), (100, -4))

    def test_above(self):
        self.assertEqual(step(90, 4, 100), (94, 4))

    def test_wide(self):
        self.assertEqual(step(90, 16, None), (106, 16))

    def test_behind_paddle(self):
        self.assertEqual(step(110, 5, 100), (115, 5))

    def test_leaving(self):
        self.assertEqual(step(100, -4, 100), (96, -4))
