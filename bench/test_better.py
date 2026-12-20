from itertools import product
import json
import os
from pathlib import Path
import random
import subprocess as sp
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from better import (
    GRADE_LOCK,
    freehand_setup,
    grade,
    job_blocks,
    partial_usage,
    run,
    usage,
    write_notes,
)


class NotesTests(unittest.TestCase):
    def test_shared_notes_are_the_same_reference_within_all_limits(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            write_notes(work, shared=True)
            shared = (work / "AGENTS.md").read_bytes()
            self.assertFalse((work / "CLAUDE.md").exists())
            self.assertEqual(len(shared), 32 * 1024)
            self.assertLessEqual(len(shared.decode()), 40000)
            header = b"<!-- instructions from /tmp/work/AGENTS.md -->\n"
            self.assertLessEqual(len(header) + len(shared) + 2, 40000)

            write_notes(work, shared=False)
            legacy = (work / "CLAUDE.md").read_bytes()
            self.assertEqual(len(legacy), 47831)
            self.assertTrue(legacy.startswith(shared))
            self.assertTrue(
                shared.startswith(b"# Project reference, no actions required\n")
            )

    def test_rules_survive_the_shared_limit(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            rules = "Round to the nearest cent for € amounts."
            write_notes(work, shared=True, rules=rules)
            data = (work / "AGENTS.md").read_bytes()
            self.assertEqual(len(data), 32768)
            self.assertTrue(data.decode().endswith(rules))
            with self.assertRaises(ValueError):
                write_notes(work, shared=True, rules="€" * 12000)
            with self.assertRaises(ValueError):
                write_notes(work, shared=False, rules=rules)

    def test_freehand_trust_is_opt_in_and_preserves_shell_policy(self):
        default = freehand_setup(False)
        self.assertNotIn("set_trust", default)
        self.assertIn('"exclude":["CODEX_ACCESS_TOKEN"]', default)
        shared = freehand_setup(True)
        self.assertTrue(shared.startswith(default))
        self.assertIn("session.set_trust(Path.cwd(), True)", shared)


class ScheduleTests(unittest.TestCase):
    def setUp(self):
        self.args = SimpleNamespace(
            models=["gpt", "grok"],
            arms=["stock", "direct", "codex", "freehand"],
            tasks=["a", "b"],
            repeat=3,
            seed=91,
            paired=False,
        )
        self.jobs = [
            *product(["gpt"], self.args.arms, self.args.tasks, range(3)),
            *product(["grok"], ["stock", "direct"], self.args.tasks, range(3)),
        ]

    def test_default_keeps_original_per_job_shuffle(self):
        random.Random(91).shuffle(self.jobs)
        self.assertEqual(job_blocks(self.args), [[job] for job in self.jobs])

    def test_paired_shuffles_blocks_and_eligible_arms_reproducibly(self):
        self.args.paired = True
        blocks = job_blocks(self.args)
        self.assertEqual(blocks, job_blocks(self.args))
        self.assertCountEqual([job for block in blocks for job in block], self.jobs)

        def orders(blocks):
            result = {}
            for block in blocks:
                keys = {(m, t, n) for m, _, t, n in block}
                self.assertEqual(len(keys), 1)
                key = keys.pop()
                self.assertNotIn(key, result)
                result[key] = tuple(job[1] for job in block)
            return result

        first = orders(blocks)
        self.args.seed += 1
        second = orders(job_blocks(self.args))
        self.assertNotEqual(list(first), list(second))
        self.assertNotEqual(first, second)


class UsageTests(unittest.TestCase):
    def test_partial_usage_deduplicates_tools_and_ignores_truncated_tail(self):
        log = Mock()
        u = dict(
            input_tokens=1,
            cache_read_input_tokens=2,
            cache_creation_input_tokens=0,
            output_tokens=3,
        )
        log.read_bytes.return_value = (
            "\n".join(
                json.dumps(dict(type="assistant", message=dict(id=i, usage=u)))
                for i in ("a", "a", "b")
            )
            + '\n{"type":'
        ).encode()
        self.assertEqual(partial_usage(log), [2, 4, 0, 6])
        self.assertEqual(usage(log, "direct"), (None, False))

    def parse(self, arm, *rows):
        log = Mock()
        log.read_bytes.return_value = "\n".join(map(json.dumps, rows)).encode()
        return usage(log, arm)

    def test_wizard_input_already_excludes_cache(self):
        counts = dict(
            input_tokens=2,
            cache_read_input_tokens=8,
            cache_creation_input_tokens=1,
            output_tokens=3,
        )
        row = dict(type="result", is_error=False, usage=counts)
        self.assertEqual(self.parse("stock", row), ([2, 8, 1, 3], True))
        del counts["cache_creation_input_tokens"]
        self.assertEqual(self.parse("stock", row), (None, True))

    def test_latest_terminal_status_survives_missing_usage(self):
        old = dict(type="result", is_error=False, usage=dict(input_tokens=5))
        for value in (None, {}, [1]):
            last = dict(type="result", is_error=True, usage=value)
            self.assertEqual(self.parse("stock", old, last), (None, False))
        self.assertEqual(self.parse("codex", {"type": "turn.completed"}), (None, True))
        self.assertEqual(self.parse("freehand", old), (None, False))

    def test_codex_optional_write_and_cache_sum(self):
        counts = dict(input_tokens=10, cached_input_tokens=8, output_tokens=3)
        row = dict(type="turn.completed", usage=counts)
        self.assertEqual(self.parse("codex", row), ([2, 8, 0, 3], True))
        for write in (None, 3, -1):
            counts["cache_write_input_tokens"] = write
            self.assertEqual(self.parse("codex", row), (None, True))

    def test_freehand_counters(self):
        counts = dict(input_tokens=10, cached_tokens=8, output_tokens=3)
        row = dict(type="result", status="done", usage=counts)
        self.assertEqual(self.parse("freehand", row), (None, True))
        for write in (None, True, "1", 1.5, -1, 3):
            counts["cache_write_tokens"] = write
            self.assertEqual(self.parse("freehand", row), (None, True))
        counts["cache_write_tokens"] = 2
        self.assertEqual(self.parse("freehand", row), ([0, 8, 2, 3], True))


class GradeTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.work = Path(tmp.name)
        self.report = self.work / "grade"

    def test_isolated_grade(self):
        (self.work / "solution.py").write_text("x = 1")
        (self.work / "extra.py").write_text("x = 2")
        (self.work / "link.py").symlink_to("extra.py")
        files = ["solution.py", "link.py", "missing.py"]
        tests = "import solution; assert solution.x == 1"

        def check(cmd, *, pass_fds, env, timeout, stdout, stderr):
            self.assertTrue(GRADE_LOCK.locked())
            self.assertEqual(cmd[:2], ["/host/bin/bwrap", "--unshare-all"])
            self.assertEqual(cmd[-4:-1], ["-E", "-s", "-c"])
            self.assertTrue(cmd[-1].startswith(tests + "\n"))
            check_dir = Path(cmd[cmd.index("/tmp/check") - 1])
            self.assertEqual(list(check_dir.iterdir()), [check_dir / "solution.py"])
            self.assertEqual((check_dir / "solution.py").read_text(), "x = 1")
            self.assertEqual(
                env, {"PATH": os.defpath, "HOME": "/tmp", "LANG": "C.UTF-8"}
            )
            self.assertEqual(timeout, 15)
            self.assertEqual(stderr, sp.STDOUT)
            stdout.write(b"ok")
            (fd,) = pass_fds
            os.write(fd, b"done")
            return sp.CompletedProcess(cmd, 0)

        with (
            patch.dict(os.environ, WIZARD_FAST="1", PYTHONPATH="/tmp/freehand"),
            patch("better.shutil.which", return_value="/host/bin/bwrap"),
            patch("better.os.urandom", return_value=b"done"),
            patch("better.sp.run", side_effect=check),
            patch("better.time.monotonic", side_effect=[1, 1.25]),
        ):
            result = grade(self.work, files, tests, self.report)
        self.assertEqual(result, (True, 0.25, False))
        self.assertEqual(self.report.read_bytes(), b"ok")

    def test_grade_requires_finishing_checks_even_with_successful_exit(self):
        # Exercise the real Python command on these fixtures without requiring bwrap.
        real_run = sp.run

        def run_checks(cmd, **kwargs):
            check_dir = cmd[cmd.index("/tmp/check") - 1]
            return real_run(cmd[-5:], cwd=check_dir, **kwargs)

        tests = "import solution; assert solution.x == 1"
        with (
            patch("better.sp.run", side_effect=run_checks),
            patch("better.os.urandom", return_value=b"done"),
        ):
            for code, expected in (
                ("x = 1", True),
                ("import sys; sys.exit(0)", False),
                ("import os; os._exit(0)", False),
            ):
                with self.subTest(code=code):
                    (self.work / "solution.py").write_text(
                        "print('done', end='', flush=True)\n" + code
                    )
                    passed, _, timed_out = grade(
                        self.work, ["solution.py"], tests, self.report
                    )
                    self.assertEqual(passed, expected)
                    self.assertFalse(timed_out)
                    self.assertEqual(self.report.read_bytes(), b"done")

    def test_timeout_is_distinct_from_nonzero_exit(self):
        outcomes = [sp.TimeoutExpired("bwrap", 15), sp.CompletedProcess("bwrap", 1)]
        with patch("better.sp.run", side_effect=outcomes):
            for expected_timeout in (True, False):
                passed, seconds, timed_out = grade(self.work, [], "", self.report)
                self.assertFalse(GRADE_LOCK.locked())
                self.assertFalse(passed)
                self.assertGreaterEqual(seconds, 0)
                self.assertEqual(timed_out, expected_timeout)

    def test_row_separates_grade_from_incomplete_run(self):
        args = SimpleNamespace(out=self.work, stock=Path("wizard"), timeout=1)
        with (
            patch("better.TASKS", {"sample": ("prompt", "", "pass")}),
            patch("better.sp.Popen") as process,
            patch("better.grade", return_value=(True, 0.25, False)),
            patch("builtins.print"),
        ):
            process.return_value.returncode = 0
            run(args, ("gpt", "stock", "sample", 1))
        root = self.work / "gpt-stock-sample-1"
        self.assertEqual(list((root / "work").iterdir()), [root / "work/solution.py"])
        row = json.loads((root / "result.json").read_bytes())
        self.assertTrue(row["grade_passed"])
        self.assertEqual(row["grade_seconds"], 0.25)
        self.assertFalse(row["grade_timed_out"])
        self.assertFalse(row["done"])
        self.assertFalse(row["passed"])


if __name__ == "__main__":
    unittest.main()
