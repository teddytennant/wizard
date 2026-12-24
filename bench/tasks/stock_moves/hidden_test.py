import sqlite3
import unittest
from solution import transfer


class Transfers(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.execute("CREATE TABLE stock(sku TEXT PRIMARY KEY, units INTEGER NOT NULL)")
        self.initial = {"A": 8, "B": 0, "C'3": 2}
        self.db.executemany("INSERT INTO stock VALUES (?, ?)", self.initial.items())
        self.db.commit()

    def stock(self):
        return dict(self.db.execute("SELECT sku, units FROM stock"))

    def test_order_and_commit(self):
        transfer(self.db, iter([("A", "B", 8), ("B", "C'3", 6), ("C'3", "A", 7)]))
        self.assertFalse(self.db.in_transaction)
        self.db.rollback()
        self.assertEqual(self.stock(), {"A": 7, "B": 2, "C'3": 1})
        transfer(self.db, iter([]))
        self.assertFalse(self.db.in_transaction)
        self.assertEqual(self.stock(), {"A": 7, "B": 2, "C'3": 1})

    def test_invalid_batches(self):
        for bad in [("A", "B", 6), ("A", "A", 1), ("A", "B", 0), ("B", "A", -2),
                    ("unknown", "A", 1), ("A", "unknown", 1)]:
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    transfer(self.db, [("A", "B", 3), bad, ("B", "A", 3)])
                self.assertFalse(self.db.in_transaction)
                self.assertEqual(self.stock(), self.initial)

    def begin(self):
        self.db.execute("BEGIN")
        self.db.execute("UPDATE stock SET units = 12 WHERE sku = 'A'")

    def test_outer_success(self):
        self.begin()
        transfer(self.db, [("A", "B", 10)])
        self.assertTrue(self.db.in_transaction)
        self.assertEqual(self.stock(), {"A": 2, "B": 10, "C'3": 2})
        self.db.rollback()
        self.assertEqual(self.stock(), self.initial)

    def test_outer_failure(self):
        self.begin()
        with self.assertRaises(ValueError):
            transfer(self.db, [("A", "B", 12), ("A", "B", 1)])
        self.assertTrue(self.db.in_transaction)
        self.assertEqual(self.stock(), {"A": 12, "B": 0, "C'3": 2})
        self.db.commit()
        self.assertEqual(self.stock()["A"], 12)

    def test_iterator_error(self):
        failure = RuntimeError("disconnected")
        def broken():
            yield "A", "B", 1
            raise failure

        self.db.isolation_level = None
        with self.assertRaises(RuntimeError) as err:
            transfer(self.db, broken())
        self.assertIs(err.exception, failure)
        self.assertFalse(self.db.in_transaction)
        self.assertEqual(self.stock(), self.initial)

    def test_database_error(self):
        self.begin()
        self.db.execute("""CREATE TRIGGER frozen BEFORE UPDATE ON stock
            WHEN OLD.sku = 'B' BEGIN SELECT RAISE(ABORT, 'frozen'); END""")
        with self.assertRaises(sqlite3.IntegrityError):
            transfer(self.db, [("A", "C'3", 2), ("A", "B", 1)])
        self.assertTrue(self.db.in_transaction)
        self.assertEqual(self.stock(), {"A": 12, "B": 0, "C'3": 2})


_ran = unittest.main(exit=False).result
assert _ran.testsRun and _ran.wasSuccessful()
open("_passed", "w").close()
