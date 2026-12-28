import unittest
from copy import deepcopy
from solution import build_waves


class Builds(unittest.TestCase):
    def test_shared_inputs(self):
        deps = {
            "image": ["ui", "api", "ui"], "api": ["db", "lib"],
            "ui": ["lib"], "lib": ["gen", "gen"], "gen": [], "db": [],
            "test": ["db"], "lint": [], "unused": ["missing"], "bad": ["bad"],
        }
        before = deepcopy(deps)
        targets = iter(["image", "lint", "api", "image", "test"])
        expected = [["db", "gen", "lint"], ["lib", "test"], ["api", "ui"], ["image"]]
        self.assertEqual(build_waves(deps, targets), expected)
        self.assertEqual(deps, before)
        self.assertEqual(build_waves(deps, []), [])
        self.assertEqual(build_waves(deps, ["ui"]), [["gen"], ["lib"], ["ui"]])

    def test_no_early_release(self):
        deps = {"a": ["b"], "b": [], "z": [], "x": ["z", "a"], "Z": []}
        self.assertEqual(build_waves(deps, ["x", "Z"]), [["Z", "b", "z"], ["a"], ["x"]])

    def test_unknown(self):
        deps = {"app": ["lib"], "lib": ["gone"], "loop": ["loop"]}
        for roots in (["gone"], ["app"], ["loop", "app"]):
            with self.assertRaises(KeyError) as err:
                build_waves(deps, roots)
            self.assertEqual(err.exception.args, ("gone",))

    def test_cycles(self):
        deps = {"a": ["b"], "b": ["c", "leaf"], "c": ["b"], "leaf": [], "s": ["s"]}
        for job in ("a", "s"):
            with self.assertRaises(ValueError):
                build_waves(deps, ["leaf", job])

    def test_long_chain(self):
        names = [str(i) for i in range(3000)]
        deps = {name: names[i + 1:i + 2] for i, name in enumerate(names)}
        self.assertEqual(build_waves(deps, ["0"]), [[x] for x in reversed(names)])


_ran = unittest.main(exit=False).result
assert _ran.testsRun and _ran.wasSuccessful()
open("_passed", "w").close()
