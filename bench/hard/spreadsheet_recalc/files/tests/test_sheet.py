import unittest

from sheet import Error, Sheet


class SheetTest(unittest.TestCase):
    def test_sum_follows_edits(self):
        s = Sheet()
        s.set("A1", "2")
        s.set("B1", "=SUM(A1:A3)*10")
        self.assertEqual(s.get("B1"), 20)
        s.set("A3", "5")
        self.assertEqual(s.get("B1"), 70)

    def test_chain(self):
        s = Sheet()
        s.set("A1", "1")
        s.set("A2", "=A1+1")
        s.set("A3", "=A2+A1")
        s.set("A1", "10")
        self.assertEqual(s.get("A3"), 21)

    def test_cycle(self):
        s = Sheet()
        s.set("A1", "=B1")
        s.set("B1", "=A1")
        self.assertEqual(s.get("A1"), Error("#CYCLE!"))
        s.set("B1", "3")
        self.assertEqual(s.get("A1"), 3)

    def test_replaced_formula_forgets_old_references(self):
        s = Sheet()
        s.set("B1", "=A1")
        s.set("B1", "=C1")
        s.set("A1", "=B1")
        self.assertEqual(s.get("A1"), 0)


if __name__ == "__main__":
    unittest.main()
