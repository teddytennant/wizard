import unittest
from solution import bind


class Bindings(unittest.TestCase):
    def test_occurrences(self):
        params = {"id": 0, "ID": "a'b", "_k2": None, "unused": 7}
        before = params.copy()
        sql = "SELECT :ID, :_k2, :id, :ID WHERE x=:id;"
        self.assertEqual(bind(sql, params),
                         ("SELECT ?, ?, ?, ? WHERE x=?;", ["a'b", None, 0, "a'b", 0]))
        self.assertEqual(params, before)
        self.assertEqual(bind("", {}), ("", []))

    def test_names_and_casts(self):
        sql = ":a::int :::a :9 :é :aé :_ :a2 : ::b ?"
        self.assertEqual(bind(sql, {"a": 3, "_": 0, "a2": 6}),
                         ("?::int ::? :9 :é ?é ? ? : ::b ?", [3, 3, 3, 0, 6]))

    def test_quotes(self):
        prefix = "'can''t :x -- /*' \"it\"\"s :y\" 'a\\' "
        self.assertEqual(bind(prefix + ":ok", {"ok": 1}), (prefix + "?", [1]))
        quoted = "'line\n:x'\"' :a\""
        self.assertEqual(bind(quoted, {}), (quoted, []))

    def test_comments(self):
        block = "/* :x -- '\n /* :y */"
        line = "-- :b ' /*\r\n"
        tail = "-- missing :name \""
        sql = block + ":x" + line + ":y" + tail
        self.assertEqual(bind(sql, {"x": 1, "y": 2}),
                         (block + "?" + line + "?" + tail, [1, 2]))
        self.assertEqual(bind("/**/:x/*:y*/:x", {"x": 8}), ("/**/?/*:y*/?", [8, 8]))

    def test_errors(self):
        with self.assertRaises(KeyError) as err:
            bind(":yes ':skip' :no", {"yes": None})
        self.assertEqual(err.exception.args, ("no",))
        for sql in ("a 'b", '"open', "/*", "/*/", "'" * 3):
            with self.subTest(sql=sql), self.assertRaises(ValueError):
                bind(sql, {})


_ran = unittest.main(exit=False).result
assert _ran.testsRun and _ran.wasSuccessful()
open("_passed", "w").close()
