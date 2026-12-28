"""End to end, through the command line, with a model that follows a script (fake_wizard.py)."""
import ast
import errno
import json
import os
import random
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import contextmanager
from pathlib import Path
from unittest import mock

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent))
import fuzz_fork  # noqa: E402
from lab import apply, box, cli, core, files, run, search, store, verify  # noqa: E402

NO_FORKS = box.private_mounts()
signal.signal(signal.SIGINT, signal.default_int_handler)  # started with `&` from a script it is ignored, and in all we start as well


def alive(marker: str) -> list:
    """Processes whose command line has `marker` in it."""
    out = []
    for p in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            if marker in p.read_bytes().decode(errors="replace") and int(p.parent.name) != os.getpid():
                out.append(int(p.parent.name))
        except OSError:
            pass
    return out


class Lab(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="labtest", dir=os.environ.get("LAB_TEST_DIR")))
        self.addCleanup(self.remove)
        self.work = self.root / "work"
        self.work.mkdir()
        self.env = {**{k: v for k, v in os.environ.items() if not k.startswith("LAB_")}, "LAB_HOME": str(self.root / "home"),
                    "WIZARD_BIN": str(HERE / "fake_wizard.py"), "LAB_MODEL": "fake", "T": "/tmp", "PYTHONPATH": str(HERE.parent)}
        (self.work / "a.txt").write_text("hello\n")

    def remove(self):
        for path in self.root.rglob("work/work"):
            path.chmod(0o700)
        for left in range(20, -1, -1):  # a `git commit` may have left a repack at work in the background
            try:
                return shutil.rmtree(self.root)
            except OSError as err:
                if err.errno != errno.ENOTEMPTY or not left:
                    raise
                time.sleep(0.25)

    def start(self, *args, cwd=None, **more):
        return subprocess.Popen([sys.executable, "-m", "lab", *map(str, args)], cwd=cwd or self.work, env={**self.env, **more}, text=True,
                                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def lab(self, *args, code=0, **more) -> str:
        proc = self.start(*args, **more)
        out, err = proc.communicate(timeout=300)
        self.assertEqual(proc.returncode, code, f"lab {args}\n{out}\n{err}")
        self.err = err
        return out

    def info(self, *args, **more) -> dict:
        return json.loads(self.lab(*args, "--json", **more))

    def log(self, id) -> list:
        return [json.loads(line) for line in (self.root / "home/runs" / id / "log.jsonl").read_bytes().split(b"\n")[:-1]]

    def results(self, id) -> list:
        return [e["text"] for e in self.log(id) if e["kind"] == "result"]

    def patch(self, patcher):
        """`enterContext`, which Python 3.10 has not."""
        patcher.start()
        self.addCleanup(patcher.stop)

    def git(self, *args, cwd=None):
        # Wait for any repack a commit starts before cleanup removes the repository.
        cmd = ["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "maintenance.autoDetach=false", *args]
        return subprocess.run(cmd, cwd=cwd or self.work, check=True, capture_output=True, text=True).stdout

    def until(self, test, what, secs=120):
        end = time.monotonic() + secs
        while not test():
            self.assertLess(time.monotonic(), end, f"waited too long for {what}")
            time.sleep(0.02)


class Code(unittest.TestCase):
    def test_no_name_is_defined_twice(self):
        for path in (HERE.parent / "lab").glob("*.py"):
            for scope in ast.walk(ast.parse(path.read_text())):
                if isinstance(scope, (ast.Module, ast.ClassDef)):
                    names = [d.name for d in scope.body if isinstance(d, (ast.FunctionDef, ast.ClassDef)) and not d.decorator_list]
                    self.assertEqual(sorted(names), sorted(set(names)), path.name)


class Running(Lab):
    def test_does_the_work_and_says_so(self):
        out = self.lab("run", "$ echo two >> a.txt\n= wrote two", "--check", "grep two a.txt")
        self.assertIn("wrote two", out)
        self.assertIn("r1  passed  2 steps", out)
        self.assertEqual((self.work / "a.txt").read_text(), "hello\ntwo\n")

    def test_exit_codes(self):
        self.lab("run", "= nothing to do", "--check", "false", code=1)
        self.lab("run", "= fine")
        self.lab("run", "! not signed in", code=2)
        self.assertIn("not signed in", self.err)
        self.lab("run", "$ true\n$ true\n= x", "--set", "steps=1", code=1)
        self.assertEqual(self.info("show", "r4")["status"], "out of steps")
        self.lab("run", "$ true\n$ true\n$ true\n= x", "--max-usd", "0.02", code=1)
        self.assertEqual(self.info("show", "r5")["steps"], 2)

    def test_mistakes_are_one_line_and_exit_2(self):
        for args, says in {("show", "r9"): "no run r9", ("show", "x"): "not a run id", ("run", " "): "empty", ("run", "x", "--set", "nope=1"): "--set takes",
                           ("run", "x", "--max-usd", "nan"): "at least 0", ("run", "x", "--max-usd", "inf"): "at least 0",
                           ("run", "x", "--set", "timeout=abc"): "not JSON", ("run", "x", "--set", 'timeout="1"'): "should be int",
                           ("run", "x", "--set", 'tools=["fly"]'): "unknown tool", ("run", "x", "--set", "effort=ultra"): "should be one of nothing, low",
                            ("run", "x", "--dir", "/nowhere"): "no directory",
                           ("run", "x", "-n", "2"): "needs --check", ("try",): "which run", ("forget", "1"): "inside a run", 
                           ("run", "x", "--harness", "/nowhere"): "can't read"}.items():
            self.assertEqual(self.lab(*args, code=2), "")
            self.assertIn(says, self.err)
            self.assertNotIn("Traceback", self.err)
        self.lab("run", "x", code=2, LAB_MODEL="")
        self.assertIn("which model", self.err)
        self.lab("run", "x", code=2, WIZARD_BIN="/nowhere/wizard")
        self.assertNotIn("Traceback", self.err)

    def test_any_character_in_the_output(self):
        self.lab("run", "$ printf 'x\\u2028y\\u0085z\\x0b\\x0c\\x1c\\r\\n'\n$ echo second\n= finished")
        self.assertEqual(self.info("show", "r1")["steps"], 3)
        size = (self.root / "home/runs/r1/log.jsonl").stat().st_size
        self.lab("say", "r1", "= more")
        self.assertGreater((self.root / "home/runs/r1/log.jsonl").stat().st_size, size)
        self.assertIn("4 requests, every one the same", self.lab("replay", "r1"))

    def test_say_is_held_to_the_check_too(self):
        self.lab("run", "= no", "--check", "grep two a.txt", code=1)
        self.lab("say", "r1", "= still no", code=1)
        self.assertIn("failed the check", self.lab("say", "r1", "= nor now", code=1))
        self.assertIn("passed", self.lab("say", "r1", "$ echo two >> a.txt\n= yes"))

    def test_several_forks_keep_the_check_they_were_given(self):
        self.lab("run", "$ echo a > a.txt\n= x")
        self.lab("fork", "r1", "-n", "2", "--say", "$ echo two > a.txt\n= ok", "--check", "grep two a.txt")
        self.assertIn("failed the check", self.lab("say", "r2", "$ rm a.txt\n= broke", code=1))
        self.lab("fork", "r1", "-n", "2", "--say", "= x", "--bg", code=2)
        self.assertFalse((self.root / "home/runs/r4").exists())

    def test_started_with_its_streams_closed(self):
        lab = f"{sys.executable} -m lab"
        for command, code in ((f"{lab} run '= x' >&-", 0), (f"{lab} run - <&-", 2), (f"{lab} ls >/dev/full", 2)):
            done = subprocess.run(["bash", "-c", command], cwd=self.work, env=self.env, capture_output=True, text=True)
            self.assertEqual(done.returncode, code, done.stderr)
            self.assertNotIn("Traceback", done.stderr)

    def test_a_run_in_the_open_is_not_told_otherwise(self):
        self.lab("run", "= x", "--plain")
        told = self.lab("show", "r1", "--step", "1", "--full")
        self.assertNotIn("private to you", told)
        self.assertNotIn("lab try", told)
        self.assertIn("lab forget", told)
        if not NO_FORKS:
            self.lab("run", "= x")
            told = self.lab("show", "r2", "--step", "1", "--full")
            self.assertIn("private to you", told)
            self.assertIn("lab try", told)

    def test_a_limit_counts_from_each_say(self):
        self.lab("run", "$ true\n$ true\n$ true\n$ true\n= x", "--max-usd", "0.02", code=1)
        self.assertEqual(self.info("show", "r1")["steps"], 2)
        self.lab("say", "r1", "go on", "--max-usd", "1")
        self.assertEqual(self.info("show", "r1")["status"], "done")

    def test_a_run_that_ended_without_a_reply_can_be_shown(self):
        self.lab("run", "$ echo hi\n~ 30 = never", "--max-time", "1s", code=1)
        self.assertRegex(self.lab("show", "r1"), r"(?s)   1  \$ echo hi\n   2  no reply")
        self.assertEqual(self.lab("show", "r1", "--step", "2"), "no reply\n")
        self.lab("run", "= x", "-n", "2", "--check", "true")
        self.assertIn("> = x", self.lab("show", "r2"))
        self.lab("diff", "r1", "r2")

    def test_a_time_limit_ends_what_is_under_way(self):
        start = time.monotonic()
        for script in ("$ sleep 47\n= x", "~ 47 = x"):
            self.lab("run", script, "--max-time", "1s", code=1)
            self.assertIn("out of time", self.lab("ls"))
        self.assertLess(time.monotonic() - start, 45)

    def test_too_long_for_the_model(self):
        self.lab("run", "$ seq 3000\n$ true\n! context")
        self.assertEqual(self.info("show", "r1")["answer"], "it fits")
        self.assertEqual([e["why"] for e in self.log("r1") if e["kind"] == "rewrite"], ["too long"])
        self.lab("run", "! context", code=1)
        self.assertEqual(self.info("show", "r2")["status"], "out of context")

    def test_trouble_with_the_disk_is_not_a_failed_task(self):
        (self.root / "shut").mkdir(mode=0o500)
        self.lab("run", "= x", code=2, LAB_HOME=str(self.root / "shut/home"))
        self.assertEqual(self.err.count("\n"), 1, self.err)

    def test_a_directory_that_somebody_else_deletes(self):
        gone = self.root / "gone"
        gone.mkdir()
        proc = self.start("run", "$ true\n~ 1 $ true\n= x", "--dir", str(gone))
        self.until(lambda: (self.root / "home/runs/r1/log.jsonl").exists() and len(self.log("r1")) > 3, "the first step")
        gone.rmdir()
        out, err = proc.communicate(timeout=120)
        self.assertEqual((proc.returncode, out[:2]), (0, "x\n"), err)
        self.assertNotIn("Traceback", err)

    def test_a_directory_deleted_while_git_reads_it(self):
        """Whichever of its gits finds it gone, the snapshot is of nothing: not an error, and not the files of the last one."""
        for step in ("add", "ls-files", "update-index", "write-tree"):
            with self.subTest(step):
                gone, bin = self.root / f"gone-{step}", self.root / f"bin-{step}"
                gone.mkdir()
                bin.mkdir()
                (gone / "a.txt").write_text("a\n")
                (bin / "git").write_text(f'#!/bin/sh\ncase " $* " in *" {step} "*) [ -e {gone}/armed ] && rm -rf {gone};; esac\nexec {shutil.which("git")} "$@"\n')
                (bin / "git").chmod(0o755)
                # Files.reread calls update-index only if a file's ctime is at least the index's mtime in whole seconds.
                stamp = 'touch -r a.txt "$LAB_HOME/runs/$LAB_RUN/files.git/index"; ' if step == "update-index" else ""
                info = self.info("run", f"$ {stamp}touch armed; echo b > a.txt\n= x", "--dir", gone, PATH=f"{bin}:{os.environ['PATH']}")
                self.assertFalse(gone.exists())
                head = json.loads((self.root / "home/runs" / info["id"] / "head.json").read_text())
                self.assertEqual(head["final"]["tree"], "4b825dc642cb6eb9a060e54bf8d69288fbee4904")  # git's empty tree

    def test_a_number_is_used_once_and_strangers_are_ignored(self):
        self.lab("run", "= x")
        self.lab("rm", "r1")
        (self.root / "home/runs/notes.txt").write_text("")
        self.lab("run", "= x")
        self.assertIn("r2", self.lab("ls"))
        self.assertNotIn("r1 ", self.lab("ls"))

    def test_listing_while_runs_come_and_go(self):
        self.lab("run", "= x")
        self.lab("run", "= y")
        runs = self.root / "home/runs"
        (runs / "r3").mkdir()  # killed before it was a run
        os.utime(runs / "r3", (1, 1))
        (runs / ".gone-r4/over").mkdir(parents=True)  # what is left of one an `rm` was killed on
        (runs / "r2/head.json").write_text("")
        self.assertEqual(self.lab("ls").split()[0], "r1")
        self.assertIn("runs/r2 is damaged", self.err)
        self.lab("rm", "r1")
        self.assertEqual([path.name for path in runs.iterdir()], ["r2"])

    def test_no_time_at_all_is_refused(self):
        self.lab("run", "= x", "--max-time", "0", code=2)
        self.assertIn("more than 0", self.err)

    def test_said_during_the_check(self):
        proc = self.start("run", "= x", "--check", "sleep 1.5; test -e done")
        self.until(lambda: (self.root / "home/runs/r1/head.json").exists() and self.log("r1")[-1]["kind"] == "end", "the check")
        self.lab("say", "r1", "$ touch done\n= now")
        self.assertEqual(proc.wait(20), 0, proc.communicate())

    def test_a_task_is_text_or_a_file(self):
        self.lab("run", "a long line " * 30 + "= not a script")
        (self.work / "task").write_text("$ echo from the file\n= x")
        self.lab("run", "task")
        self.assertIn("from the file", self.results("r2")[0])
        (self.work / "task").write_bytes(b"\x80\xff")
        self.lab("run", "task", code=2)
        self.assertIn("the task in task is not text", self.err)
        self.lab("run", "= x", "--set", "system=@task", code=2)
        self.assertNotIn("Traceback", self.err)

    def test_a_project_with_our_names_in_it(self):
        for name in ("lab", "json", "subprocess"):
            (self.work / f"{name}.py").write_text("raise SystemExit('the wrong one')\n")
        proc = subprocess.run([self.shim(), "run", "$ lab ls\n= x"], cwd=self.work, env=self.env, capture_output=True, text=True)
        self.assertEqual((proc.returncode, proc.stderr), (0, ""))
        self.assertIn("running", self.results("r1")[0])

    def shim(self):
        env = {**self.env, "LAB_HOME": str(self.root / "home")}
        subprocess.run([sys.executable, "-c", "from lab.run import shim; shim()"], env=env, cwd="/", check=True)
        return str(self.root / "home/bin/lab")

    def test_model_and_provider_come_from_the_caller(self):
        self.lab("run", "$ lab run sub --provider q || echo refused\n= x", "--provider", "p")
        self.assertIn("needs --model", self.results("r1")[0])
        (self.work / "sub").write_text("= x")
        self.lab("run", "$ lab run sub\n= x", "--provider", "p", "--model", "m")
        head = json.loads((self.root / "home/runs/r2/head.json").read_text())
        self.assertEqual((head["model"], head["provider"]), ("m", "p"))

    def test_long_output_is_cut_and_kept(self):
        self.lab("run", '$ seq 1 100000\n$ tail -1 $T/lab/1.1.txt\n= x' if not NO_FORKS else "$ seq 1 100000\n= x")
        first, *rest = self.results("r1")
        self.assertLess(len(first), 17000)
        self.assertIn("[cut here: this is 589k bytes long", first)
        self.assertTrue(first.startswith("1\n2\n"))
        self.assertIn("\n100000", first)
        if rest:
            self.assertTrue(rest[0].startswith("100000"))

    def test_output_that_is_not_text(self):
        self.lab("run", "$ head -c 300 /dev/urandom; printf '\\0\\xff'\n$ printf ''\n= x")
        self.assertIn("[no output]", self.results("r1")[1])

    def test_which_paths_in_tmp_a_text_names(self):
        said = "see /tmp/a. or '/tmp/b', cc -I/tmp/c --out=/tmp/d -o/tmp/e file:///tmp/f /tmp/a/../g curl -d @/tmp/h x"
        self.assertEqual(run.named(said), [f"/tmp/{name}" for name in "abcdefgh"])
        self.assertEqual(run.named("/var/tmp/x ./tmp/x ~/tmp/x a/tmp/x ../tmp/x ${HOME}/tmp/x $HOME/tmp/x --x/tmp/x /tmp/ /tmpx/y"), [])
        for said in ("/tmp/x!", "“/tmp/x”", "[/tmp/x]", "/tmp/x…", "(see /tmp/x.)", "写到/tmp/x。", "*/tmp/x*,"):
            self.assertEqual(run.named(said), ["/tmp/x"], said)
        self.assertEqual(run.named("/tmp/a[1]"), ["/tmp/a[1]"])
        for said in ("in '/tmp/my notes'.", 'in "/tmp/my notes"', "in /tmp/my\\ notes.", "in ‘/tmp/my notes’", "cat '/tmp/my notes' x"):
            self.assertIn("/tmp/my notes", run.named(said), said)

    @unittest.skipIf(NO_FORKS, "/tmp is only private on Linux")
    def test_a_file_left_in_its_own_tmp_is_pointed_at(self):
        name = f"labown{os.getpid()}"
        self.lab("run", f"$ echo x > /t''mp/{name}\n= x")
        with mock.patch.dict(os.environ, self.env):
            one = store.Run("r1")
            self.assertEqual(cli.own_tmp(one, {"answer": f"I wrote it to /tmp/{name}!"}), [f"/tmp/{name} is in its own /tmp, as {one.path / 'tmp' / name}"])
            self.assertEqual(cli.own_tmp(one, {"answer": "I wrote it to /tmp/labnowhere"}), [])

    def test_tmp_is_private_but_for_what_the_task_names(self):
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="labshared") as shared:
            (Path(shared) / "spec").write_text("from outside\n")
            (Path(shared) / "check.sh").write_text("grep -q mine $T/made-by-lab\n")
            (Path(shared) / "note").write_text("not named\n")
            self.lab("run", f"$ cat {shared}/spec; ls {shared[:-3]}*; N={shared[5:]}; echo out > $T/$N/made; echo mine > $T/made-by-lab\n= wrote {shared}/made.",
                     "--check", f"bash {shared}/check.sh")
            self.assertIn("from outside", self.results("r1")[0])
            if not NO_FORKS:
                self.assertNotIn("note", self.results("r1")[0])
                self.assertFalse(Path("/tmp/made-by-lab").exists())
                self.assertEqual((Path(shared) / "made").read_text(), "out\n")
                self.lab("fork", "r1", "--say", f"$ cat {shared}/spec $T/made-by-lab; echo changed > {shared}/spec; cat {shared}/spec\n= x")
                self.assertEqual(self.results("r2")[-1].split("\n")[:3], ["from outside", "mine", "changed"])
                self.assertEqual((Path(shared) / "spec").read_text(), "from outside\n")

    @unittest.skipIf(NO_FORKS, NO_FORKS)
    def test_a_task_about_a_folder_named_as_ours(self):
        there = os.path.exists("/tmp/lab")
        self.lab("run", "$ seq 1 100000\n$ ls -A $T\n= see /tmp/lab/out")
        self.assertIn("/tmp/.lab-output/1.1.txt", self.results("r1")[0])
        self.assertEqual(os.path.exists("/tmp/lab"), there)

    @unittest.skipIf(NO_FORKS, NO_FORKS)
    def test_a_path_in_tmp_named_later(self):
        """Whoever names one and whenever, it is the real one from then on."""
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="labnamed") as shared:
            spec, out, check = (Path(shared, name) for name in ("spec", "out", "check.sh"))
            spec.write_text("from outside\n")
            (Path(shared) / "link").symlink_to(spec)
            check.write_text(f"test -s {out}\n")
            self.lab("run", "$ echo mine > $T/mine\n= x")
            self.lab("say", "r1", f"$ cat $T/mine {spec} {shared}/link; echo made > {out}\n= x")
            self.assertEqual(self.results("r1")[-1].split("\n")[:3], ["mine", "from outside", "from outside"])
            self.assertEqual(out.read_text(), "made\n")
            out.unlink()
            # A fork of a step before it was named, by what is said to it and by its check.
            self.lab("fork", "r1", "--at", "1", "--say", f"$ cat {spec}; echo forked > {out}\n= x", "--check", f"bash {check}")
            self.assertIn("from outside", self.results("r2")[-1])
            self.assertFalse(out.exists())
            self.lab("apply", "r2")
            self.assertEqual(out.read_text(), "forked\n")
            self.lab("run", "$ if [ $LAB_RUN = r3 ]; then rm a.txt; fi\n= x")
            self.assertEqual(self.info("bisect", "r3", "-n", "1", "--check", f"test -e a.txt -a -s {out}")["lost"], 1)

    @unittest.skipIf(NO_FORKS, NO_FORKS)
    def test_a_path_in_tmp_named_while_it_runs(self):
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="labnamed") as shared:
            Path(shared, "spec").write_text("from outside\n")
            proc = self.start("run", "$ touch began; sleep 2\n= x")
            self.until((self.work / "began").exists, "the first command")
            self.lab("say", "r1", f"$ cat {shared}/spec\n= x")
            proc.communicate(timeout=300)
            self.assertIn("from outside", self.results("r1")[-1])

    @unittest.skipUnless(sys.platform == "linux", "reads /proc")
    def test_what_a_background_job_prints_is_kept(self):
        self.lab("run", "$ (echo ready; sleep 1; echo served; exec sleep 63.5) & sleep 0.5\n$ sleep 1; cat $T/lab/1.1.txt\n$ sleep 0.1 & echo over; wait\n= x")
        first, second, third = self.results("r1")
        self.assertEqual(first.split("\n")[:2], ["ready", "[still running in the background; what it prints goes to /tmp/lab/1.1.txt]"])
        self.assertEqual(second.split("\n")[:2], ["ready", "served"])
        self.assertNotIn("background", third)

    @unittest.skipIf(NO_FORKS, "the /tmp would be the real one")
    def test_rm_of_a_path_longer_than_the_kernel_takes(self):
        self.lab("run", "$ cd /tmp; for i in $(seq 25); do mkdir $(printf %0200d 1); cd $(printf %0200d 1); done; echo x > y\n= x")
        self.lab("rm", "r1")
        self.assertFalse((self.root / "home/runs/r1").exists() or list((self.root / "home/runs").glob(".gone*")))

    def test_a_run_that_deletes_its_output(self):
        self.lab("run", "$ rm -rf /tmp/l?b; echo gone\n$ seq 30000; rm -rf /tmp/l?b\n$ wc -l < /tmp/l?b/2.1.txt\n"
                        "$ sleep 62.25 > /dev/null 2>&1 & rm -rf /tmp/l?b\n$ (sleep 0.5; echo late; sleep 62.75) & rm -rf /tmp/l?b\n$ ls -d /tmp/l?b\n$ cd /tmp; rm -rf l?b; touch $(printf l; echo ab)\n$ echo no\n$ rm /tmp/l?b; echo x\n= x")
        got = self.results("r1")
        self.assertTrue(got[0].startswith("gone"), got[0])
        self.assertIn("all of it in /tmp/lab/2.1.txt", re.findall(r"\[.*\]", got[1])[0])
        self.assertTrue(got[2].startswith("30000"), got[2])
        self.assertIn("still running in the background; the file with what it prints was deleted]", got[4])
        self.assertEqual([got[7][:2], got[8][:1]], ["no", "x"])
        self.assertEqual((alive("sleep\x0062.25"), alive("sleep\x0062.75")), ([], []))

    def test_a_command_that_cannot_be_started(self):
        self.patch(mock.patch.object(box.subprocess, "Popen", side_effect=OSError(errno.EAGAIN, "no more processes")))
        done = box.execute({"command": "true", "timeout": 5, "out": str(self.root / "lab/1.txt"), "limit": 100}, str(self.work))
        self.assertEqual((done["exit"], done["start"]), (126, "The command could not be run: [Errno 11] no more processes\n"))

    def test_a_command_too_long_for_the_kernel(self):
        long = "x" * 200_000
        (self.work / "t.txt").write_text("$ " + json.dumps({"command": f"cat > big <<'E'\n{long}\nE\necho $0 $#; exit 3"}) + "\n= x")
        self.lab("run", "t.txt")
        self.assertEqual((self.work / "big").read_text(), long + "\n")
        self.assertEqual(self.results("r1")[0].split("\n")[:2], ["bash 0", "[exit 3]"])

    @unittest.skipUnless(sys.platform == "linux", "reads /proc")
    def test_a_background_job_fills_no_disk(self):
        self.patch(mock.patch.object(box, "MOST", 1000))
        with open(self.root / "out", "w") as out, subprocess.Popen(["sleep", "64.5"], stdout=out) as job:
            box.LOOSE.append(open(self.root / "out", "rb"))
            box.tend()
            self.assertIsNone(job.poll())
            os.truncate(self.root / "out", 2000)
            box.tend()
            self.assertEqual(job.wait(10), -signal.SIGKILL)
        box.tend()
        self.assertEqual(box.LOOSE, [])

    def test_timeout_kills_the_whole_command(self):
        started = time.monotonic()
        self.lab("run", '$ {"command": "echo early; sleep 61.5 & sleep 61.5", "timeout": 1}\n= x')
        self.assertLess(time.monotonic() - started, 60)
        self.assertIn("early", self.results("r1")[0])
        self.assertIn("killed after 1s", self.results("r1")[0])
        self.assertEqual(alive("sleep\x0061.5"), [])

    def test_background_jobs_last_until_the_run_ends(self):
        self.lab("run", "$ (setsid sleep 62.5 &) ; sleep 62.5 & echo started\n$ pgrep -fc 'sleep 62.5'\n= x")
        self.assertEqual(self.results("r1")[1].split("\n")[0], "3")  # both, and pgrep's own shell
        self.assertEqual(alive("sleep\x0062.5"), [])

    def test_bad_calls_are_answered_not_fatal(self):
        self.lab("run", '$ {"command": 5}\n$ {"nope": 1}\n$ {"command": "true", "timeout": "soon"}\n$ {"command": "a\\u0000b"}\n= x')
        self.assertTrue(all("bad arguments" in r for r in self.results("r1")))

    def test_a_call_that_is_cut_off_is_shown_and_answered(self):
        out = self.lab("run", '$ {"command": "ls"\n$ {"nope": 1}\n= x', "-v", "--check", "true")
        self.assertIn("passed", out)
        self.assertIn("ls", self.err)
        self.assertTrue(all("bad arguments" in r for r in self.results("r1")))

    def test_a_directory_that_is_deleted_under_it(self):
        top = Path(tempfile.mkdtemp(dir="/var/tmp", prefix="labtest"))  # one in /tmp is mounted, and stays
        self.addCleanup(shutil.rmtree, top)
        work = top / "work"
        work.mkdir()
        self.lab("run", f"$ cd ..; rm -r {work}\n$ mkdir {work}; echo back > {work}/new\n$ cat new\n= x", cwd=work)
        gone, back = self.results("r1")[1:]
        self.assertIn(f"{work} is gone, so this ran in {top}", gone)
        self.assertTrue(back.startswith("back"))
        self.assertIn("passed", self.lab("run", f"$ cd ..; rm -r {work}\n= gone", "--check", "true", cwd=work))

    def test_a_file_written_twice_in_a_second_with_its_time_put_back(self):
        put = "touch -d @1700000000 a"
        self.lab("run", "\n".join(f"$ echo {n % 10} > a; {put}" for n in range(12)) + "\n= x")
        trees = [e["snap"]["tree"] for e in self.log("r1") if e.get("snap")]
        self.assertEqual(sum(a != b for a, b in zip(trees, trees[1:])), 12 if len(trees) > 12 else 11, trees)

    def test_pipes_and_files_that_vanish_are_not_handed_over(self):
        place = Path(tempfile.mkdtemp(dir="/tmp", prefix="labnamed"))
        self.addCleanup(shutil.rmtree, place)
        busy = f"$ mkdir -p {place}/new; cd {place}/new; mkfifo ctl; python3 -c 'import socket; socket.socket(socket.AF_UNIX).bind(\"s\")'; echo ok > state"
        self.assertIn("passed", self.lab("run", f"Keep it in {place}/new and {place}/pipe\n{busy}; mkfifo {place}/pipe; ls\n= all done", "--check", f"test -f {place}/new/state"))
        self.assertEqual((sorted(p.name for p in place.iterdir()), [p.name for p in (place / "new").iterdir()]), (["new"], ["state"]) if not NO_FORKS else (["new", "pipe"], ["ctl", "s", "state"]))
        self.lab("say", "r1", "= more")

    def test_several_calls_in_one_reply(self):
        self.lab("run", "$ echo a && $ echo b && $ echo c\n= x")
        self.assertEqual([r[0] for r in self.results("r1")], ["a", "b", "c"])
        self.assertEqual([("context" in r) for r in self.results("r1")], [False, False, True])

    def test_in_a_huge_line_free_tree_and_odd_names(self):
        for name in ("sp ace", "new\nline", "-dash", "ünï", "tab\t", '"q"'):
            (self.work / name).write_text(name)
        (self.work / "link").symlink_to("/nowhere")
        self.lab("run", "$ rm -- '-dash'; printf changed > 'sp ace'\n= x", "--check", "true")
        if NO_FORKS:
            return
        self.lab("fork", "r1", "--at", "1", "--say", "= nothing")
        files = self.root / "home/runs/r2/files"
        self.assertEqual(sorted(p.name for p in files.iterdir()), sorted(["a.txt", "sp ace", "new\nline", "-dash", "ünï", "tab\t", '"q"', "link"]))
        self.assertEqual((files / "sp ace").read_text(), "sp ace")
        self.lab("fork", "r1", "--at", "1", "--say", "$ rm -- '-dash'; printf other > 'new\nline'\n= x".replace("\n'", "'"))

    def test_edit_tool(self):
        def edit(**args):
            return "$ " + json.dumps({"tool": "edit", **args})
        # The script speaks bash only, so call the tool directly.
        from lab.run import Driver, create
        from lab.model import Script
        os.environ["LAB_HOME"] = str(self.root / "home")
        self.addCleanup(os.environ.pop, "LAB_HOME")
        (self.work / "crlf").write_bytes(b"one\r\ntwo\r\n")
        replies = [{"tool": "edit", "path": "a.txt", "old": "hello", "new": "bye"}, {"tool": "edit", "path": "a.txt", "old": "nope", "new": "x"},
                   {"tool": "edit", "path": "sub/new", "old": "", "new": "made\n"}, {"tool": "edit", "path": "a.txt", "old": "", "new": "x"},
                   {"tool": "edit", "path": "crlf", "old": "one\ntwo", "new": "1\n2"}, {"tool": "edit", "path": "/nowhere/x", "old": "a", "new": "x"}, "ok"]
        run = create("t", str(self.work), "m", {"tools": ["bash", "edit"], "meter": False})
        with Driver(run, Script(replies)) as driver:
            self.assertEqual(driver.drive(), "done")
        self.assertEqual((self.work / "a.txt").read_text(), "bye\n")
        self.assertEqual((self.work / "sub/new").read_text(), "made\n")
        self.assertEqual((self.work / "crlf").read_bytes(), b"1\r\n2\r\n")
        said = [e["text"] for e in run.log() if e["kind"] == "result"]
        self.assertIn("0 times", said[1])
        self.assertIn("already exists", said[3])
        self.assertIn("No such file", said[5])


    def test_an_edit_on_a_full_disk_changes_nothing(self):
        script = """
import os
from pathlib import Path
from lab import box
box.isolate()
box.mount("tmpfs", os.getcwd(), "tmpfs", 0, "size=1m")
os.chdir(os.getcwd())
text = "".join(f"{n}\\n" for n in range(50000))
Path("f").write_text(text)
Path("f").chmod(0o640)
os.symlink("f", "link")
try:
    Path("fill").write_bytes(bytes(2 << 20))
except OSError:
    pass
edit = lambda old, new, path="link": box.edit({"edit": os.path.abspath(path), "old": old, "new": new})
print(edit("\\n7\\n", "\\n8\\n").get("error"), Path("f").read_text() == text)
print(edit("", "x" * 9000, "new").get("error"), sorted(os.listdir()))
try:  # what is left where the folder takes no second file
    box.within(Path("f"), text.replace("7", "8" * 99).encode())
except OSError as error:
    print(error.strerror, Path("f").read_text() == text)
box.within(Path("f"), text[:9].encode())
print(Path("f").read_text() == text[:9])
os.unlink("fill")
box.within(Path("f"), text.encode())
print(edit("\\n7\\n", "\\n8\\n"), Path("f").read_text() == text.replace("\\n7\\n", "\\n8\\n", 1), os.path.islink("link"), oct(os.stat("f").st_mode)[-3:], len(os.listdir()))
"""
        done = subprocess.run([sys.executable, "-c", script], cwd=self.work, env=self.env, capture_output=True, text=True)
        full = "No space left on device"
        self.assertEqual(done.stdout.splitlines(), [f"{full} True", f"{full} ['f', 'fill', 'link']", f"{full} True", "True", "{'created': False} True True 640 2"], done.stderr)


class Stopping(Lab):
    def test_background_wait_and_stop(self):
        id = self.lab("run", "$ sleep 63.5\n= x", "--bg").strip()
        self.assertEqual(self.info("show", id)["status"], "running")
        self.lab("say", id, "$ echo steered\n= heard you")
        self.lab("wait", id, "--timeout", "0.3", code=1)
        self.assertIn("stopped", self.lab("stop", id))
        self.assertEqual(self.info("show", id)["status"], "stopped")
        self.assertEqual(alive("sleep\x0063.5"), [])
        self.assertIn("heard you", self.lab("say", id, "= x"))  # what was said before the stop comes first, then this

    def test_two_say_something_at_once(self):
        """Whoever is second is heard by the run the first one woke."""
        self.lab("run", "= x")
        both = [self.start("say", "r1", f"$ echo {n}; sleep 0.5\n= y") for n in (1, 2)]
        for proc in both:
            _, err = proc.communicate()
            self.assertEqual(proc.returncode, 0, err)
        self.assertEqual(sum(e["kind"] == "user" for e in self.log("r1")), 3)

    def test_time_that_was_cut_off_counts(self):
        out = self.lab("run", "$ sleep 30\n= x", "--max-time", "1", code=1)
        self.assertIn("`lab say r1 'go on'` continues it", out)
        proc = self.start("run", "$ touch go; sleep 31\n= x")
        self.until((self.work / "go").exists, "the command")
        time.sleep(1)
        proc.send_signal(2)
        proc.communicate()
        self.assertGreater(self.info("show", "r2")["secs"], 0.9)

    def test_say_reaches_a_running_run(self):
        id = self.lab("run", "$ touch go; sleep 1\n$ echo not this\n= x", "--bg").strip()
        self.until((self.work / "go").exists, "the first command")
        self.lab("say", id, "$ echo steered\n= heard you")
        self.assertIn("done", self.lab("wait", id))
        self.assertIn("steered", self.results(id)[1])

    def test_what_was_said_survives_a_kill(self):
        proc = self.start("run", "$ touch one; sleep 0.3 && $ touch two; sleep 30\n= x")
        self.until((self.work / "one").exists, "the first call")
        self.assertIn("will read it", self.lab("say", "r1", "= heard you"))
        self.until((self.work / "two").exists, "the second call")
        proc.kill()
        proc.communicate()
        self.assertIn("heard you", self.lab("say", "r1", "go on") + self.lab("show", "r1"))
        self.assertEqual(sum(e["kind"] == "user" and "heard" in e["text"] for e in self.log("r1")), 1)

    def test_killed_run_is_seen_as_dead_and_goes_on(self):
        proc = self.start("run", "$ echo one >> a.txt\n$ touch go; sleep 64.5\n= x")
        self.until((self.work / "go").exists, "the second command")
        proc.kill()
        self.assertEqual(proc.communicate()[1].count("Traceback"), 0)
        self.until(lambda: not alive("sleep\x0064.5"), "the command to die with its run")
        self.assertEqual(self.info("show", "r1")["status"], "died")
        with open(self.root / "home/runs/r1/log.jsonl", "a") as f:
            f.write('{"kind": "resu')  # and it was writing when it died
        self.assertIn("carried on", self.lab("say", "r1", "= carried on"))
        self.assertIn("Interrupted", self.results("r1")[1])
        self.assertIn("every one the same", self.lab("replay", "r1"))

    def test_a_git_killed_halfway_is_no_trouble(self):
        self.lab("run", "= x")
        for name in ("index.lock", "index-tmp.lock"):
            (self.root / "home/runs/r1/files.git" / name).touch()
        self.lab("say", "r1", "= more")
        (self.root / "home/runs/r1/files.git/info/attributes").unlink()  # or while it made the store
        self.lab("say", "r1", "= more")

    def test_a_program_being_started_does_not_keep_the_lock(self):
        self.lab("run", "= x")
        with mock.patch.dict(os.environ, LAB_HOME=str(self.root / "home")):
            run = store.Run("r1").acquire()
            other = subprocess.Popen(["sleep", "60"], pass_fds=(run.lock.fileno(),))  # as any other is, for a moment
            try:
                self.assertTrue(store.Run("r1").running())
                run.release()
                self.assertFalse(store.Run("r1").running())
            finally:
                other.kill()
                other.wait()

    def test_ctrl_c_stops_cleanly(self):
        was = signal.signal(signal.SIGINT, signal.default_int_handler)  # a shell starts what it runs in the background without
        self.addCleanup(signal.signal, signal.SIGINT, was)
        proc = self.start("run", "$ touch go; sleep 65.5\n= x")
        self.until((self.work / "go").exists, "the command")
        proc.send_signal(signal.SIGINT)
        out, err = proc.communicate(timeout=120)
        self.assertNotIn("Traceback", err)
        self.assertEqual(self.info("show", "r1")["status"], "stopped")
        self.assertEqual(alive("sleep\x0065.5"), [])

    def test_a_running_run_is_not_driven_twice(self):
        id = self.lab("run", "$ touch go; sleep 66.5\n= x", "--bg").strip()
        self.lab("rm", id, code=2)
        self.assertIn("is running", self.err)
        self.lab("stop", id)
        self.lab("rm", id)
        self.lab("show", id, code=2)

    def test_many_at_once_get_their_own_ids(self):
        procs = [self.start("run", f"$ echo {n} > f{n}\n= x", "--json") for n in range(12)]
        infos = [json.loads(p.communicate(timeout=300)[0]) for p in procs]
        self.assertEqual(sorted(i["id"] for i in infos), sorted(f"r{n}" for n in range(1, 13)))
        self.assertTrue(all((self.work / f"f{n}").exists() for n in range(12)))


@unittest.skipIf(NO_FORKS, NO_FORKS)
class Forking(Lab):
    SCRIPT = "$ echo one >> a.txt; echo t1 > $T/note\n$ echo two >> a.txt; echo t2 > $T/note\n$ echo three >> a.txt; rm -f b.txt\n= done"

    def setUp(self):
        super().setUp()
        (self.work / "b.txt").write_text("b\n")
        self.lab("run", self.SCRIPT)

    def files(self, id):
        return self.root / "home/runs" / id / "files"

    def test_starts_from_the_files_and_tmp_of_that_step(self):
        self.lab("fork", "r1", "--at", "3", "--say", f"$ cat a.txt $T/note b.txt; pwd; echo mine > {self.work}/a.txt\n= x")
        self.assertEqual(self.results("r2")[2].split("\n")[:6], ["hello", "one", "two", "t2", "b", str(self.work)])
        self.assertEqual((self.work / "a.txt").read_text(), "hello\none\ntwo\nthree\n")  # the original is not touched
        self.assertEqual((self.files("r2") / "a.txt").read_text(), "mine\n")

    def test_same_history_same_requests(self):
        self.lab("fork", "r1", "--at", "3")
        a, b = ([e["sha"] for e in self.log(id) if e["kind"] == "sample"] for id in ("r1", "r2"))
        self.assertEqual(a[:3], b[:3])
        self.assertIn("files came out the same", self.lab("diff", "r1", "r2"))

    def test_a_fork_with_nothing_to_do(self):
        self.lab("fork", "r1", code=2)
        self.assertIn("--say", self.err)

    def test_fork_of_a_fork(self):
        self.lab("fork", "r1", "--at", "3", "--say", "$ echo x > c.txt\n$ echo y > d.txt\n= x")
        self.lab("fork", "r2", "--at", "4", "--say", "$ ls; cat a.txt\n= x")
        self.assertIn("c.txt", self.results("r3")[-1])
        self.assertNotIn("d.txt", self.results("r3")[-1])

    def test_a_fork_cut_short_is_no_fork(self):
        """Files it never got must not pass for files it deleted."""
        killed = "import os, sys; from lab import cli, files; files.Files.restore = lambda *_: os.kill(os.getpid(), 9); cli.main(['fork', 'r1', '--say', '= y'])"
        self.assertEqual(subprocess.run([sys.executable, "-c", killed], cwd=self.work, env=self.env).returncode, -9)
        self.assertIn("died", self.lab("ls").splitlines()[1])
        for args in (("say", "r2", "= done"), ("fork", "r2", "--say", "= z"), ("apply", "r2")):
            self.lab(*args, code=2)
        self.assertIn("removed 1", self.lab("rm", "r2"))
        with mock.patch.dict(os.environ, self.env), mock.patch.object(files.Files, "restore", side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
            run.fork(store.Run("r1"), say="= y")
        self.assertEqual(len(self.lab("ls").splitlines()), 1)

    def test_every_request_of_a_fork_can_be_rebuilt(self):
        self.lab("run", "$ echo 1\n$ echo 2\n$ echo 3\n= x")
        self.lab("fork", "r1", "--at", "3", "--set", "system=be brief")
        self.lab("fork", "r2", "--at", "4", "--model", "other")
        self.lab("fork", "r3", "--at", "2", "--set", "effort=high")
        for id in ("r2", "r3", "r4"):
            self.assertIn("4 requests, every one the same", self.lab("replay", id))
            for step in range(1, 5):
                request = json.loads(self.lab("show", id, "--step", step, "--full"))
                self.assertEqual(self.err, "")
                self.assertEqual(core.sha(request), next(e["sha"] for e in self.log(id) if e["kind"] == "sample" and e["step"] == step))
        self.assertIn("step 3: a different request", self.lab("replay", "r2", "--set", "effort=low", code=1).replace("step 1", "step 3"))

    def test_costs_are_counted_once(self):
        info = self.info("fork", "r1", "--at", "3")
        self.assertAlmostEqual(info["usd"], 0.04)
        self.assertAlmostEqual(info["own_usd"], 0.02)

    def test_a_changed_harness(self):
        self.lab("fork", "r1", "--at", "2", "--set", "system=Be brief.", "--set", "meter=false")
        self.assertNotIn("[step", self.results("r2")[-1])
        self.assertIn("Be brief.", self.lab("diff", "r1", "r2"))
        self.lab("replay", "r1", "--set", "system=Be brief.", code=1)
        self.assertIn("every one the same", self.lab("replay", "r1"))

    def test_apply_and_undo(self):
        self.lab("fork", "r1", "--say", "$ echo new > c.txt; rm a.txt; mkdir -p d/e; echo f > d/e/f\n= x")
        self.assertEqual(sorted(self.lab("apply", "r2").split("\n")[:3]), ["A c.txt", "A d/e/f", "D a.txt"])
        self.assertFalse((self.work / "a.txt").exists())
        self.lab("apply", "r2", "--undo")
        self.assertEqual((self.work / "a.txt").read_text(), "hello\none\ntwo\nthree\n")
        self.assertFalse((self.work / "d").exists())

    def test_apply_refuses_to_lose_work(self):
        self.lab("fork", "r1", "--say", "$ echo fork >> a.txt; echo c > c.txt\n= x")
        (self.work / "a.txt").write_text("mine now\n")
        (self.work / "z.txt").write_text("unrelated\n")
        self.lab("apply", "r2", code=2)
        self.assertIn("a.txt", self.err)
        self.assertFalse((self.work / "c.txt").exists())
        self.lab("apply", "r2", "--force")
        self.assertIn("fork", (self.work / "a.txt").read_text())
        self.lab("apply", "r2", "--undo")
        self.assertEqual((self.work / "a.txt").read_text(), "mine now\n")
        self.assertEqual((self.work / "z.txt").read_text(), "unrelated\n")

    def test_git_state_goes_with_the_files(self):
        self.git("init", "-q", "-b", "main")
        self.git("add", ".")
        self.git("commit", "-qm", "first")
        commit = "git -c user.name=t -c user.email=t@t commit -q"
        self.lab("run", f"$ echo c > c.txt; git add c.txt; {commit} -m second\n$ git checkout -qb side; echo d > d.txt; git add d.txt\n$ {commit} -m third\n= x")
        self.lab("fork", "r2", "--at", "3", "--say", f"$ git status --short --branch; git log --format=%s\n$ {commit} -m mine; git log --format=%s\n= x")
        self.assertEqual(self.results("r3")[2].split("\n")[:4], ["## side", "A  d.txt", "second", "first"])
        self.assertEqual(self.results("r3")[3].split("\n")[:3], ["mine", "second", "first"])
        self.assertEqual(self.git("log", "--format=%s").split(), ["third", "second", "first"])

    def test_commits_come_along(self):
        self.git("init", "-q", "-b", "main")
        self.git("add", ".")
        self.git("commit", "-qm", "first")
        commit = "git -c user.name=t -c user.email=t@t commit -q"
        script = f"$ echo c > c.txt; git add c.txt; {commit} -m second; git checkout -qb side; echo d > d.txt; git add d.txt\n= x"
        kept = self.info("run", script, "-n", "2", "--check", "test -e d.txt")["kept"]
        self.assertEqual(self.git("log", "--format=%s").split(), ["second", "first"])
        self.assertEqual(self.git("status", "--short", "--branch").split("\n")[:2], ["## side", "A  d.txt"])
        self.git("fsck", "--strict")
        fork = self.info("fork", kept, "--say", f"$ {commit} -m third\n= x")["id"]
        self.assertEqual(self.results(fork)[-1].split("\n")[0], "[no output]")

    def test_undo_takes_commits_back(self):
        self.git("init", "-q", "-b", "main")
        self.git("add", ".")
        self.git("commit", "-qm", "first")
        self.lab("run", "= x")
        self.lab("fork", "r2", "--say", "$ echo c > c.txt; git add c.txt; git -c user.name=t -c user.email=t@t commit -qm second\n= x")
        self.lab("apply", "r3")
        self.assertEqual(self.git("log", "--format=%s").split(), ["second", "first"])
        self.assertEqual(self.git("status", "--short"), "")
        self.lab("apply", "r3", "--undo")
        self.assertEqual(self.git("log", "--format=%s").split(), ["first"])
        self.assertFalse((self.work / "c.txt").exists())
        self.git("commit", "-q", "--allow-empty", "-m", "mine")
        self.lab("apply", "r3", code=2)
        self.assertIn("refs/heads/main", self.err)

    def test_a_fork_that_broke_its_repository(self):
        self.git("init", "-q")
        self.lab("run", "= x")
        before = (self.work / "a.txt").read_text()
        self.lab("fork", "r2", "--say", "$ echo b > a.txt; echo junk > .git/index\n= y")
        self.lab("apply", "r3", code=2)
        self.assertIn("lab: git ls-files failed on the fork's .git: fatal: the fork's .git/index: ", self.err)
        self.assertEqual((self.work / "a.txt").read_text(), before)

    def test_a_git_file_that_leads_nowhere(self):
        for text in (b"gitdir: \xff\xfe\n", b"gitdir: /gone\n", b"gitdir: \0\n", b"\xff"):
            (self.work / ".git").write_bytes(text)
            self.lab("run", "= x")

    def test_in_a_git_worktree(self):
        main = self.root / "main"
        main.mkdir()
        self.git("init", "-q", "-b", "main", cwd=main)
        (main / "f").write_text("f\n")
        self.git("add", ".", cwd=main)
        self.git("commit", "-qm", "first", cwd=main)
        self.git("worktree", "add", "-q", str(self.root / "tree"), "-b", "side", cwd=main)
        self.lab("run", "$ echo g >> f; git add f\n$ true\n= x", "--dir", self.root / "tree")
        self.lab("fork", "r2", "--at", "2", "--say", "$ git status --short --branch; git log --format=%s\n= x")
        self.assertEqual(self.results("r3")[1].split("\n")[:3], ["## side", "M  f", "first"])
        self.lab("fork", "r2", "--say", "$ git -c user.name=t -c user.email=t@t commit -qam second\n= x")
        self.lab("apply", "r4")
        self.assertEqual(self.git("log", "--format=%s", cwd=self.root / "tree").split(), ["second", "first"])
        self.assertEqual(self.git("log", "--format=%s", cwd=main).split(), ["first"])

    def test_ignored_folders_are_shared_until_written(self):
        self.git("init", "-q")
        (self.work / ".gitignore").write_text("target/\n*.o\n")
        (self.work / "target/deep").mkdir(parents=True)
        (self.work / "target/deep/obj").write_text("built")
        (self.work / "x.o").write_text("o")
        self.lab("run", "$ true\n= x")
        self.lab("fork", "r2", "--at", "1", "--say", "$ cat target/deep/obj x.o; echo changed > target/deep/obj; rm x.o; echo new > target/new\n= x")
        self.assertIn("builto", self.results("r3")[0])
        self.assertEqual((self.work / "target/deep/obj").read_text(), "built")
        self.assertFalse((self.work / "target/new").exists())
        self.lab("fork", "r3", "--say", "$ cat target/deep/obj target/new\n= x")
        self.assertEqual(self.results("r4")[-1].split("\n")[:2], ["changed", "new"])
        for id in ("r4", "r3"):
            self.lab("rm", id)

    def test_a_file_ignored_after_the_first_snapshot_stays(self):
        """The parent's index follows it still. A fork whose index did not seemed to have deleted it, and `apply` did."""
        self.git("init", "-q")
        (self.work / "data.csv").write_text("data\n")
        self.lab("run", "= x")
        (self.work / ".gitignore").write_text("data.csv\nvenv\n")
        self.lab("fork", "r2", "--say", "$ echo more >> a.txt\n= x")
        self.assertIn("M a.txt", self.lab("apply", "r3"))
        self.assertEqual((self.work / "data.csv").read_text(), "data\n")
        self.lab("fork", "r2", "--say", "$ echo more >> data.csv\n= x")
        self.assertIn("M data.csv", self.lab("apply", "r4"))
        self.lab("apply", "r4", "--undo")
        self.assertEqual((self.work / "data.csv").read_text(), "data\n")
        self.lab("run", "$ mkdir venv; echo secret > .env; echo mod > venv/mod\n$ echo .env >> .gitignore\n$ " + json.dumps({"command": "lab try -n 2 --check true", "timeout": 900}) + "\n= x")
        self.assertEqual([(self.work / path).read_text() for path in (".env", "venv/mod", "data.csv")], ["secret\n", "mod\n", "data\n"])
        self.lab("fork", "r5", "--say", "$ rm .env\n= x")  # and deleting it is a change like any other
        self.assertIn("D .env", self.lab("apply", "r8"))

    def test_a_folder_with_only_ignored_files_is_not_ignored(self):
        self.git("init", "-q")
        (self.work / ".gitignore").write_text("*.log\n__pycache__\n")
        for path in ("logs/a.log", "logs/deep/b.log", "pkg/__pycache__/x"):
            (self.work / path).parent.mkdir(parents=True, exist_ok=True)
            (self.work / path).write_text("kept\n")
        self.lab("run", "= x")
        self.lab("fork", "r2", "--say", "$ cat logs/a.log logs/deep/b.log pkg/__pycache__/x; echo new > logs/deep/new; echo new > pkg/mod.py\n= x")
        self.assertEqual(self.results("r3")[0].split("\n")[:3], ["kept"] * 3)
        self.assertEqual([layer["path"] for layer in store.Run("r3", self.root / "home").head["layers"]][0], "pkg/__pycache__")
        self.lab("apply", "r3")
        self.assertEqual([(self.work / path).read_text() for path in ("logs/deep/new", "pkg/mod.py", "logs/a.log")], ["new\n", "new\n", "kept\n"])

    def test_undo_leaves_an_ignored_file_that_was_there(self):
        """The fork stops ignoring it, so `apply` seems to bring it."""
        self.git("init", "-q")
        (self.work / ".gitignore").write_text("data\n")
        (self.work / "data").write_text("mine\n")
        self.lab("run", "= x")
        self.lab("fork", "r2", "--say", "$ rm .gitignore; echo v > v; echo v > .gitignore\n= x")
        self.assertNotIn("data", self.lab("apply", "r3"))
        self.lab("apply", "r3", "--undo")
        self.assertEqual(((self.work / "data").read_text(), (self.work / ".gitignore").read_text()), ("mine\n", "data\n"))

    def test_undo_takes_back_a_file_that_is_ignored_by_then(self):
        self.git("init", "-q")
        self.lab("run", "= x")
        self.lab("fork", "r2", "--say", "$ echo v > v\n$ echo v > .gitignore\n= x")
        self.assertIn("A v", self.lab("apply", "r3"))
        self.lab("apply", "r3", "--undo")
        self.assertEqual(sorted(path.name for path in self.work.iterdir()), [".git", "a.txt"])

    def test_like_running_it_in_place(self):
        """The first of the many trials fuzz_fork.py can make up."""
        for seed in range(12):
            fuzz_fork.trial(seed)

    def test_all_of_tmp_goes_with_a_fork(self):
        """What a .gitignore there hides, repositories, empty folders."""
        make = ("$ mkdir -p $T/ve/bin $T/empty $T/repo $T/had; echo '*' > $T/ve/.gitignore; echo tool > $T/ve/bin/tool; echo f > $T/repo/f; echo h > $T/had/h; "
                "cd $T/repo; git init -q; git add f; git -c user.name=t -c user.email=t@t commit -qm kept\n$ cd $T/had; git init -q\n$ true\n= x")
        look = "$ cat $T/ve/bin/tool $T/repo/f; git -C $T/repo log --format=%s; git -C $T/had status --short; ls -d $T/empty\n"
        self.lab("run", make)
        self.lab("fork", "r2", "--at", "3", "--say", look + "$ echo mine > $T/ve/bin/tool; rm -r $T/repo; mkdir $T/repo\n= x")
        self.assertEqual(self.results("r3")[2].split("\n")[:5], ["tool", "f", "kept", "?? h", "/tmp/empty"])
        self.lab("fork", "r2", "--say", look + "= x")
        self.assertEqual(self.results("r4")[-1].split("\n")[:3], ["tool", "f", "kept"])  # nothing r3 did
        self.lab("fork", "r3", "--say", "$ cat $T/ve/bin/tool; ls -A $T/repo; echo end\n= x")
        self.assertEqual(self.results("r5")[-1].split("\n")[:2], ["mine", "end"])

    def test_what_is_made_at_a_named_path_in_tmp_is_applied(self):
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="labnamed") as shared:
            old, new, folder = (Path(shared, name) for name in ("old", "new", "folder"))
            old.write_text("old\n")
            old.chmod(0o600)
            task = f"$ echo mine > {old}; echo made > {new}; mkdir -p {folder}/in; echo deep > {folder}/in/file; cd {folder}; git init -q\n= x"
            said = self.lab("run", task, "--check", f"test -s {new}", "-n", "2")
            for line in (f"M {old}", f"A {new}", f"A {folder}/"):
                self.assertIn(line, said)
            self.assertEqual((old.read_text(), new.read_text(), (folder / "in/file").read_text()), ("mine\n", "made\n", "deep\n"))
            self.assertEqual((old.stat().st_mode & 0o777, (folder / ".git").is_dir(), list(Path("/tmp").glob(".lab-apply-*"))), (0o600, True, []))
            listed = lambda: [json.loads(line) for line in self.lab("ls", "--json").splitlines()]
            winner = next(run["id"] for run in listed() if run["parent"] and run["passed"])
            self.lab("apply", winner, "--undo")
            self.assertEqual((old.read_text(), new.exists(), folder.exists()), ("old\n", False, False))
            old.write_text("someone else's\n")
            self.lab("apply", winner, code=2)
            self.assertIn(str(old), self.err)
            self.assertEqual((old.read_text(), new.exists(), folder.exists()), ("someone else's\n", False, False))
            old.write_text("old\n")
            self.lab("fork", "r2", "--say", f"$ cat {old}; echo again | tee {new} > {old}\n= x")
            last = max((run["id"] for run in listed()), key=lambda id: int(id[1:]))
            self.lab("apply", last)
            self.assertEqual(old.read_text(), "again\n")
            self.lab("say", last, f"$ echo more >> {old}; echo third > {shared}/third\n= x")
            self.lab("apply", last)
            self.assertEqual((old.read_text(), Path(shared, "third").read_text()), ("again\nmore\n", "third\n"))
            self.lab("apply", last, "--undo")
            self.assertEqual((old.read_text(), new.exists(), Path(shared, "third").exists()), ("old\n", False, False))

    def test_a_named_file_in_a_folder_that_exists(self):
        """The folder is there in the run too, or a plain redirect to the file would fail."""
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="labnamed") as shared:
            self.lab("run", f"$ echo out > {shared}/out\n= x")
            self.assertEqual(Path(shared, "out").read_text(), "out\n")
            Path(shared, "out").unlink()
            self.lab("fork", "r2", "--say", f"$ cat {shared}/out; rm {shared}/out\n= x")
            self.assertIn("nothing to change", self.lab("apply", "r3"))

    def test_a_copy_made_in_a_run_hands_over_what_the_task_names(self):
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="labnamed") as shared:
            old, new = Path(shared, "old"), Path(shared, "new")
            old.write_text("old\n")
            call = json.dumps({"command": f"lab try -n 1 --check 'test -s {new}'", "timeout": 900})
            self.lab("run", f"$ {call}\n$ [ $LAB_DEPTH = 1 ] || echo by copy | tee {old} > {new}\n$ cat {old} {new}\n= x")
            self.assertEqual(self.results("r2")[2].split("\n")[:2], ["by copy", "by copy"])
            self.assertEqual((old.read_text(), new.read_text()), ("by copy\n", "by copy\n"))

    def test_worktrees_and_their_submodules(self):
        """A submodule of a worktree has its .git in that of the worktree, named by its whole path."""
        lib, main, tree = self.root / "lib", self.root / "main", self.root / "tree"
        commit = "git -c user.name=t -c user.email=t@t commit -qam"
        for place in (lib, main):
            place.mkdir()
            self.git("init", "-q", "-b", "main", cwd=place)
            (place / "f").write_text("f\n")
            self.git("add", ".", cwd=place)
            self.git("commit", "-qm", "first", cwd=place)
        self.git("-c", "protocol.file.allow=always", "submodule", "add", "-q", str(lib), "sub", cwd=main)
        self.git("commit", "-qam", "sub", cwd=main)
        self.git("worktree", "add", "-q", str(tree), "-b", "side", cwd=main)
        self.git("-c", "protocol.file.allow=always", "submodule", "update", "-q", "--init", cwd=tree)
        self.lab("run", "= x", "--dir", tree)
        self.lab("fork", "r2", "--say", f"$ cd sub && echo g >> f && {commit} second && git log --format=%s\n= x")
        self.assertEqual(self.results("r3")[0].split("\n")[:2], ["second", "first"])
        self.assertEqual((self.git("log", "--format=%s", cwd=tree / "sub"), self.git("status", "--short", cwd=tree)), ("first\n", ""))
        self.lab("fork", "r3", "--say", f"$ cd sub && echo h >> f && {commit} third && git log --format=%s\n= x")
        self.assertEqual(self.results("r4")[-1].split("\n")[:3], ["third", "second", "first"])
        self.lab("apply", "r3")
        self.assertEqual(self.git("log", "--format=%s", "refs/lab/r3", cwd=tree / "sub"), "second\nfirst\n")
        (main / ".gitignore").write_text(".trees\n")
        self.git("worktree", "add", "-q", ".trees/in", "-b", "inner", cwd=main)
        self.lab("run", "= x", "--dir", main)
        self.lab("fork", "r5", "--say", f"$ cd .trees/in && echo g >> f && {commit} inside && git log -1 --format=%s\n= x")
        self.assertIn("inside", self.results("r6")[0])
        self.assertEqual(self.git("log", "-1", "--format=%s", cwd=main / ".trees/in"), "sub\n")

    def test_a_folder_deleted_and_made_again(self):
        """What was in it before is hidden, and must not show through in what `apply` takes from it."""
        self.git("init", "-q")
        (self.work / "dist/js").mkdir(parents=True)
        for name in ("one", "two"):
            (self.work / "dist/js" / name).write_text(name)
        (self.work / ".gitignore").write_text("dist\n")
        self.lab("run", "= x")
        self.lab("fork", "r2", "--say", "$ rm -r dist/js; mkdir dist/js; echo new > dist/js/one\n= x")
        layer = store.Run("r3", self.root / "home").head["layers"][0]
        self.assertEqual((files.through(layer, "js/one").read_text(), files.through(layer, "js/two")), ("new\n", None))

    def test_a_home_that_is_a_link(self):
        """The lab's own store is in it, under another name, and must not be in the snapshots."""
        (self.root / "link").symlink_to(self.work)
        self.lab("run", "$ true\n= x", LAB_HOME=str(self.root / "link/.wizard/lab"))
        head = json.loads((self.work / ".wizard/lab/runs/r1/head.json").read_text())
        listed = subprocess.run(
            ["git", "ls-tree", "-r", "--name-only", head["final"]["tree"]], cwd=self.work / ".wizard/lab/runs/r1/files.git", capture_output=True, text=True,
            env={**os.environ, "GIT_DIR": ".", "GIT_OBJECT_DIRECTORY": str(self.work / ".wizard/lab/objects")}, check=True).stdout
        self.assertEqual(listed, "a.txt\n")

    def test_a_home_whose_gitignore_takes_all_back(self):
        """Its last word is the project's own, and that must not put the lab's store into the snapshots."""
        self.git("init", "-q")
        (self.work / ".gitignore").write_text("*\n!a.txt\n!.wizard\n!.wizard/**\n")
        for id in ("r1", "r2"):
            self.lab("run", "$ echo more >> a.txt\n= x", LAB_HOME=str(self.work / ".wizard/lab"))
            files = self.work / f".wizard/lab/runs/{id}/files.git"
            tree = json.loads((files.parent / "head.json").read_text())["final"]["tree"]
            self.assertNotIn("lab", subprocess.run(["git", "ls-tree", "-r", "--name-only", tree], cwd=files, capture_output=True, text=True, check=True, env={
                **os.environ, "GIT_DIR": ".", "GIT_OBJECT_DIRECTORY": str(self.work / ".wizard/lab/objects")}).stdout)

    def test_rm_older_than_now_is_everything(self):
        self.lab("run", "= x")
        time.sleep(1.1)
        self.assertIn("removed 2 runs", self.lab("rm", "--older", "0"))
        self.assertEqual(self.lab("ls"), "")

    def test_rm_keeps_what_forks_need(self):
        self.lab("fork", "r1", "--at", "2")
        self.lab("rm", "r1", code=2)
        self.assertIn("r2", self.err)
        self.lab("rm", "r1", "r2")
        self.assertEqual(self.lab("ls"), "")

    def test_rm_frees_what_no_run_needs(self):
        objects = self.root / "home/objects"
        (self.work / "big").write_bytes(os.urandom(3_000_000))
        self.lab("run", "= x")
        (self.work / "big").unlink()
        self.lab("run", "= x")
        old = time.time() - 7200
        for path in objects.rglob("*"):
            os.utime(path, (old, old))
        self.assertIn("removed 1 run, 3 MB", self.lab("rm", "r2"))
        for id in ("r1", "r3"):
            self.lab("fork", id, "--at", "1", "--say", "= x")
        self.assertEqual(self.lab("show", "r1", "--diff").count("+three"), 1)

    def test_rm_waits_an_hour_only_when_it_must(self):
        """What was saved just now is kept only while another command may be about to write down that it needs it."""
        size = lambda: sum(path.stat().st_size for path in (self.root / "home/objects").rglob("*") if path.is_file())
        big = "$ head -c 3000000 /dev/urandom > big; rm big.old; ls\n= x"
        for _ in range(2):
            self.lab("run", big)
        proc = self.start("run", "$ touch began; sleep 30\n= x")
        self.until((self.work / "began").exists, "the command")
        (self.work / "big").unlink()
        self.assertIn("Another lab command is at work", self.lab("rm", "r2"))
        self.assertGreater(size(), 5_000_000)
        proc.send_signal(signal.SIGINT)
        proc.communicate(timeout=300)
        self.assertNotIn("Another", self.lab("rm", "r3", "r4"))
        self.assertLess(size(), 1_000_000)

    def aged(self):
        """Everything stored so far was stored hours ago."""
        old = time.time() - 7200
        for path in (self.root / "home/objects").rglob("*"):
            os.utime(path, (old, old))

    def test_rm_keeps_what_only_an_index_has(self):
        """A fork saves its parent's files to compare, and no log says so."""
        (self.work / "d").mkdir()
        (self.work / "d/a.txt").write_text("edited\n")
        for _ in range(2):
            self.lab("fork", "r1", "--at", "2", "--say", "$ echo two > two\n= x")
        self.aged()
        self.lab("rm", "r2")
        self.assertEqual(self.lab("apply", "r3"), "A two\n")
        self.lab("say", "r1", "= more")
        self.aged()
        self.lab("rm", "r3")
        self.lab("fork", "r1", "--say", "= x")

    def test_rm_whatever_the_user_told_git(self):
        """Told to keep the refs of new repositories in another way, git saw none of the snapshots to keep, and deleted every one."""
        (self.root / ".gitconfig").write_text("[init]\n\tdefaultRefFormat = reftable\n")
        self.env["HOME"] = str(self.root)
        self.lab("fork", "r1", "--at", "2", "--say", "$ echo two > two\n= x")
        self.lab("run", "= x")
        self.aged()
        self.lab("rm", "r3")
        self.assertEqual(self.lab("apply", "r2"), "A two\n")
        with mock.patch.dict(os.environ, self.env), mock.patch.object(files, "write"), self.assertRaisesRegex(store.LabError, "nothing was deleted"):
            files.prune([store.Run("r1", self.root / "home")], False)

    def test_many_forks_at_once(self):
        out = self.lab("fork", "r1", "--at", "2", "-n", "8", "--check", "grep three a.txt")
        self.assertIn("8 of 8 passed", out)

    def test_what_a_fork_is_without(self):
        """Sockets between the ignored files are skipped, and a file that can't be read is named."""
        self.git("init", "-q")
        (self.work / ".gitignore").write_text("*.sock\n*.log\nshut\n")
        (self.work / "run").mkdir()
        (self.work / "run/a.log").write_text("log")
        (self.work / "a.txt").write_text("a")
        with socket.socket(socket.AF_UNIX) as made:
            os.chdir(self.work / "run")  # a socket's path may have 108 bytes
            self.addCleanup(os.chdir, HERE)
            made.bind("s.sock")
        self.lab("run", "= x")
        self.lab("fork", "r2", "--say", "$ ls run\n= x")
        self.assertTrue(self.results("r3")[0].startswith("a.log\n"))
        for name in ("shut", "secret"):
            (self.work / name).write_text(name)
            (self.work / name).chmod(0)
            self.addCleanup((self.work / name).chmod, 0o600)
        if os.access(self.work / "shut", os.R_OK):
            return  # root reads everything
        self.assertIn("r4 is without it: secret, shut\n", self.lab("fork", "r2", "--say", "= x"))


@unittest.skipIf(NO_FORKS, NO_FORKS)
class Applying(Lab):
    """What a fork did goes in and comes out again, and nothing anyone else did is lost on the way."""

    def setUp(self):
        super().setUp()
        self.git("init", "-q", "-b", "main")
        for name in "bc":
            (self.work / name).write_text(f"{name}\n")
        self.git("add", "-A")
        self.git("commit", "-qm", "first")

    def forked(self, script, before=""):
        """r1, which did `before`, and r2, a fork of it that did `script`."""
        self.lab("run", f"{before}\n= x")
        self.lab("fork", "r1", "--say", f"{script}\n= y")

    def seen(self) -> dict:
        """All there is to lose: files, HEAD, branches, staged and unstaged state."""
        files = {str(p.relative_to(self.work)): p.read_bytes() for p in self.work.rglob("*") if p.is_file() and ".git" not in p.relative_to(self.work).parts}
        return {"files": files, "refs": self.git("for-each-ref"), "head": (self.work / ".git/HEAD").read_text(), "index": self.git("ls-files", "-s")}

    def test_a_repository_inside_is_left_alone(self):
        inner = self.work / "sub"
        inner.mkdir()
        self.git("init", "-q", cwd=inner)
        (inner / "kept").write_text("committed")
        self.git("add", "-A", cwd=inner)
        self.git("commit", "-qm", "inner", cwd=inner)
        (inner / "loose").write_text("not committed")
        before = {p: p.read_bytes() for p in inner.rglob("*") if p.is_file()}
        self.forked("$ cat sub/kept sub/loose && git -C sub log --oneline\n$ cd sub && echo mine > new && git add -A && git -c user.name=t -c user.email=t@t commit -qm fork\n$ rm -rf sub; echo out > sub.txt")
        self.assertIn("committednot committed", self.results("r2")[0])
        self.assertIn("inner", self.results("r2")[0])
        self.assertEqual(self.lab("apply", "r2"), "A sub.txt\n")
        self.assertEqual({p: p.read_bytes() for p in inner.rglob("*") if p.is_file()}, before)

    def test_a_folder_that_became_a_repository(self):
        (self.work / "plain").mkdir()
        (self.work / "plain/f").write_text("mine")
        self.forked("$ cd plain && git init -q && git add -A && git -c user.name=t -c user.email=t@t commit -qm x")
        self.lab("apply", "r2")
        self.assertEqual((self.work / "plain/f").read_text(), "mine")

        self.assertEqual(self.git("log", "--format=%s", cwd=self.work / "plain"), "x\n")
        self.lab("run", "$ mkdir late; echo 1 > late/f\n$ cd late; git init -q; git add f; git -c user.name=t -c user.email=t@t commit -qm late\n= x")
        self.lab("fork", "r3", "--say", "$ git -C late log --format=%s\n= x")
        self.assertEqual(self.results("r4")[-1].split("\n")[0], "late")

    def test_a_repository_the_fork_made_comes_along(self):
        make = "mkdir -p {0} && cd {0} && git init -q && echo main > main.rs && echo out > .gitignore && echo o > out && git add -A"
        self.forked(f"$ {make.format('new')}\n$ {make.format('in/deep')} && git -c user.name=t -c user.email=t@t commit -qm x")
        before = self.seen()
        self.assertEqual(sorted(self.lab("apply", "r2").splitlines()), ["A in/deep (a repository)", "A new (a repository)"])
        self.assertEqual(self.err, "")
        self.assertEqual(self.git("log", "--format=%s", cwd=self.work / "in/deep"), "x\n")
        self.assertEqual((self.work / "new/out").read_text(), "o\n")
        self.git("status", cwd=self.work / "new")  # writes the index, and changes nothing
        self.assertEqual(self.lab("apply", "r2"), "nothing to change\n")
        self.assertIn("D new (a repository)", self.lab("apply", "r2", "--undo"))
        self.assertEqual(self.seen(), before)
        self.lab("apply", "r2")
        (self.work / "new/main.rs").write_text("mine")
        self.lab("apply", "r2", "--undo", code=2)
        self.assertIn("new (a repository", self.err)
        self.assertEqual((self.work / "new/main.rs").read_text(), "mine")
        self.lab("say", "r2", "$ echo more > in/deep/more\n= x")
        self.lab("apply", "r2")
        self.assertIn("in/deep is a repository of its own", self.err)

    def test_the_first_repository_comes_along(self):
        shutil.rmtree(self.work / ".git")
        out = self.lab("run", "-n", "2", "$ git init -q -b main && echo m > m && git add m && git -c user.name=t -c user.email=t@t commit -qm x\n= y", "--check", "git log")
        self.assertIn("A .git (a repository)", out)
        self.assertNotIn("still in", out)
        self.assertEqual(self.git("log", "--format=%s"), "x\n")
        kept = re.search(r"(r\d)  .*<- kept", out)[1]
        self.lab("say", kept, "$ echo n > n && git add n && git -c user.name=t -c user.email=t@t commit -qm y\n= y")
        self.lab("apply", kept)
        self.assertEqual(self.err, "")
        self.assertEqual(self.git("log", "--format=%s"), "y\nx\n")
        self.lab("apply", kept, "--undo")
        self.assertEqual(sorted(p.name for p in self.work.iterdir()), ["a.txt", "b", "c"])

    def test_a_deleted_git_is_not_brought(self):
        self.forked("$ rm -rf .git; echo new > a.txt")
        before = self.seen()
        self.assertEqual(self.lab("apply", "r2"), "M a.txt\n")
        self.assertIn("deleted .git", self.err)
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.seen(), before)

    def test_it_names_what_it_could_not_read(self):
        self.forked("$ echo x > closed; chmod 0 closed; echo y > open")
        self.assertEqual(self.lab("apply", "r2"), "A open\n")
        self.assertIn("closed could not be read", self.err)

    def test_any_fault_takes_it_back(self):
        self.forked("$ echo one > a.txt; echo one > b")
        before = self.seen()
        with self.cut_short(KeyError("odd"), 1) as run, self.assertRaisesRegex(store.LabError, "KeyError.*\n.* is as it was before"):
            apply.apply(run)
        self.assertEqual(self.seen(), before)

    def test_rm_keeps_the_way_out_of_an_apply_cut_short(self):
        self.forked("$ echo one > a.txt; echo one > b")
        before = self.seen()
        with self.cut_short(SystemExit(), 1) as run, self.assertRaises(SystemExit):
            apply.apply(run)
        self.lab("rm", "r2", code=2)
        self.assertIn("cut short", self.err)
        self.assertIn("removed 0", self.lab("rm", "--older", "0"))
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.seen(), before)
        self.assertIn("removed 2", self.lab("rm", "--older", "0"))

    def test_undo_takes_back_only_the_apply(self):
        self.forked("$ echo fork > a.txt; echo new > n.txt; rm b")
        self.lab("apply", "r2")
        (self.work / "mine.txt").write_text("mine")
        self.git("add", "mine.txt")
        self.git("commit", "-qm", "mine")
        (self.work / "loose.txt").write_text("loose")
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.git("log", "--format=%s"), "mine\nfirst\n")
        self.assertEqual({p.name: p.read_text() for p in self.work.iterdir() if p.is_file()},
                         {"a.txt": "hello\n", "b": "b\n", "c": "c\n", "mine.txt": "mine", "loose.txt": "loose"})
        self.lab("apply", "r2", "--undo", code=2)
        self.assertIn("not applied", self.err)

    def test_twice_then_undo(self):
        self.forked("$ echo fork > a.txt")
        self.lab("apply", "r2")
        self.assertEqual(self.lab("apply", "r2"), "nothing to change\n")
        self.lab("apply", "r2", "--undo")
        self.assertEqual((self.work / "a.txt").read_text(), "hello\n")

    def test_it_says_what_it_did_to_the_repository(self):
        self.forked("$ echo n >> a.txt; git add a.txt; git -c user.name=t -c user.email=t@t commit -qm one; git branch extra; git tag v1; git config x.y z")
        (self.work / "a.txt").write_text("hello\nn\n")  # so that no file is left to write
        old = self.git("rev-parse", "HEAD")[:7]
        out = self.lab("apply", "r2")
        new = self.git("rev-parse", "HEAD")[:7]
        self.assertEqual(out, f"A branch extra ({new})\nM branch main ({old} to {new})\nA tag v1 ({new})\nM .git/config\n")
        self.assertEqual(self.lab("apply", "r2"), "nothing to change\n")
        self.assertIn(f"D branch extra ({new})\nM branch main ({new} to {old})\n", self.lab("apply", "r2", "--undo"))
        self.lab("fork", "r1", "--say", "$ git checkout -qb other; echo s > b; git add b\n= x")
        self.lab("apply", "r3")
        self.assertEqual(self.git("branch", "--show-current"), "other\n")

    def test_private_files_stay_private(self):
        (self.work / "old").write_text("secret\n")
        (self.work / "old").chmod(0o600)
        self.forked("$ rm old; umask 077; echo key > new; mkdir d; echo key > d/new; umask 022; echo key > open")
        mode = lambda path: (self.work / path).stat().st_mode & 0o777
        self.lab("apply", "r2")
        self.assertEqual([mode(p) for p in ("new", "d/new", "open")], [0o600, 0o600, 0o644])
        self.lab("apply", "r2", "--undo")
        self.assertEqual(mode("old"), 0o600)

    def test_an_apply_cut_short_is_in_the_way_of_others(self):
        self.forked("$ echo one > a.txt; echo one > b")
        self.lab("fork", "r1", "--say", "$ echo two > c\n= x")
        before = self.seen()
        with self.cut_short(SystemExit(), 1) as run, self.assertRaises(SystemExit):
            apply.apply(run)
        self.assertIn("cut short", self.lab("show", "r2"))
        for more in ((), ("--undo",)):
            self.lab("apply", "r3", *more, code=2)
            self.assertIn("an apply of r2", self.err)
        self.lab("apply", "r3", "--instead")
        self.assertIn(f"applied to {self.work}", self.lab("show", "r3"))
        self.lab("apply", "r3", "--undo")
        self.assertEqual(self.seen(), before)

    def test_interrupted_it_takes_itself_back(self):
        self.forked("$ echo one > a.txt; echo one > b")
        before = self.seen()
        with self.cut_short(KeyboardInterrupt(), 1) as run, self.assertRaisesRegex(store.LabError, "interrupted\n.* is as it was before"):
            apply.apply(run)
        self.assertEqual(self.seen(), before)
        self.lab("apply", "r2")
        with self.cut_short(KeyboardInterrupt(), 1) as run, self.assertRaisesRegex(store.LabError, "apply r2 --undo` goes on"):
            apply.undo(run)
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.seen(), before)

    def test_a_second_interrupt_waits(self):
        self.forked("$ echo one > a.txt; echo one > b")
        before, back = self.seen(), apply.take_back

        def pressed_again(*args, **options):
            os.kill(os.getpid(), signal.SIGINT)
            return back(*args, **options)
        with self.cut_short(KeyboardInterrupt(), 1) as run, mock.patch.object(apply, "take_back", pressed_again), self.assertRaisesRegex(store.LabError, "is as it was before"):
            apply.apply(run)
        self.assertEqual(self.seen(), before)

    def test_undo_refuses_what_was_built_on(self):
        self.forked("$ echo fork > a.txt; git -c user.name=t -c user.email=t@t commit -qam fork")
        self.lab("apply", "r2")
        (self.work / "a.txt").write_text("fork and me\n")
        self.git("commit", "-qam", "on top")
        before = self.seen()
        self.lab("apply", "r2", "--undo", code=2)
        self.assertIn("a.txt", self.err)
        self.assertIn("refs/heads/main", self.err)
        self.assertEqual(self.seen(), before)

    def test_staged_changes_of_both_sides(self):
        self.forked("$ echo fork > c; git add c")
        (self.work / "b").write_text("fixed\n")
        self.git("commit", "-qam", "fix b")
        self.lab("apply", "r2")
        self.assertEqual(self.git("status", "--short"), "M  c\n")
        self.git("commit", "-qm", "add c")
        self.assertEqual(self.git("show", "--format=", "--name-only"), "c\n")
        self.assertEqual(self.git("show", "HEAD:b"), "fixed\n")

    def test_a_branch_moved_by_both_is_refused(self):
        self.forked("$ echo fork > c; git -c user.name=t -c user.email=t@t commit -qam fork")
        (self.work / "b").write_text("fixed\n")
        self.git("commit", "-qam", "fix b")
        before = self.seen()
        self.lab("apply", "r2", code=2)
        self.assertIn("refs/heads/main", self.err)
        self.assertEqual(self.seen(), before)
        self.lab("apply", "r2", "--force")
        self.assertIn("fix b", self.git("reflog"))  # still there to go back to
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.seen(), before)

    def test_two_at_once_do_not_mix(self):
        self.lab("run", "$ for i in $(seq 40); do echo old > f$i; done\n= x")
        for word in ("one", "two"):
            self.lab("fork", "r1", "--say", f"$ for i in $(seq 40); do echo {word} > f$i; done\n= x")
        procs = [self.start("apply", id) for id in ("r2", "r3")]
        for proc in procs:
            proc.communicate()
        self.assertEqual(sorted(p.returncode for p in procs), [0, 2])
        self.assertEqual(len({(self.work / f"f{i}").read_text() for i in range(1, 41)}), 1)

    def test_an_apply_cut_short_can_be_finished_or_undone(self):
        self.lab("run", "= x")
        self.lab("fork", "r1", "--say", "$ for i in $(seq 400); do echo $i > f$i; done; rm b; git add -A; git -c user.name=t -c user.email=t@t commit -qm fork\n= x")
        before = self.seen()
        for n in range(16):
            proc = self.start("apply", "r2")
            time.sleep(0.08 + n // 2 * 0.03)
            proc.kill()
            proc.communicate()
            self.until(lambda: not (self.work / ".git/index.lock").exists(), "git to finish")
            if n % 2:
                self.lab("apply", "r2")
                self.assertEqual(self.git("status", "--short"), "")
                self.assertEqual(len(self.git("ls-files").splitlines()), 402)
            undone = self.start("apply", "r2", "--undo")
            _, err = undone.communicate()
            self.assertTrue(undone.returncode == 0 or "not applied" in err, err)
            self.assertEqual(self.seen(), before)

    @contextmanager
    def cut_short(self, error, after):
        """The process gets `error` once it has put `after` files in place."""
        count = [0]

        def counted(real):
            def put(source, target, *more):
                if str(target).startswith(str(self.work)):
                    count[0] += 1
                    if count[0] == after + 1:
                        raise error
                return real(source, target, *more)
            return put
        with mock.patch.dict(os.environ, LAB_HOME=str(self.root / "home")), mock.patch("os.replace", counted(os.replace)), \
                mock.patch.object(files, "exchange", counted(files.exchange)):
            yield store.Run("r2")

    def test_a_run_that_went_on_is_applied_again(self):
        self.forked("$ echo one > a.txt; echo n > n; git add -A; git -c user.name=t -c user.email=t@t commit -qm one")
        before = self.seen()
        self.lab("apply", "r2")
        one = self.git("rev-parse", "HEAD")[:7]
        (self.work / "c").write_text("mine\n")
        self.lab("say", "r2", "$ echo two > a.txt; rm n; echo b2 > b; git add -A; git -c user.name=t -c user.email=t@t commit -qm two\n= x")
        self.assertEqual(self.lab("apply", "r2"), f"M a.txt\nM b\nD n\nM branch main ({one} to {self.git('rev-parse', 'HEAD')[:7]})\n")
        self.assertEqual(self.git("log", "--format=%s"), "two\none\nfirst\n")
        self.assertEqual(self.lab("apply", "r2"), "nothing to change\n")
        self.lab("say", "r2", "$ echo three > c\n= x")
        self.lab("apply", "r2", code=2)
        self.assertIn("\n  c\n", self.err)
        self.lab("apply", "r2", "--force")
        self.assertEqual((self.work / "c").read_text(), "three\n")
        self.lab("apply", "r2", "--undo")
        self.assertEqual((self.work / "c").read_text(), "mine\n")
        (self.work / "c").write_text("c\n")
        self.assertEqual(self.seen(), before)
        self.lab("apply", "r2", "--undo", code=2)

    def test_what_was_put_back_by_hand_can_be_applied_again(self):
        self.forked("$ echo one > a.txt; echo one > b")
        before = self.seen()
        self.lab("apply", "r2")
        (self.work / "a.txt").write_text("hello\n")
        self.assertEqual(self.lab("apply", "r2"), "M a.txt\n")
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.seen(), before)

    def test_what_is_applied_to_a_fork_is_part_of_it(self):
        self.forked("$ echo r2 > a.txt")
        self.lab("fork", "r2", "--say", "$ echo r3 > n\n= x")
        self.lab("apply", "r3")
        self.assertEqual(self.lab("apply", "r2"), "M a.txt\nA n\n")
        self.lab("apply", "r2", "--undo")
        self.lab("apply", "r3", "--undo")
        self.assertEqual(self.lab("apply", "r2"), "M a.txt\n")

    def test_it_does_not_matter_where_lab_is_started(self):
        """A submodule keeps its history in the .git above it."""
        lib = self.root / "lib"
        lib.mkdir()
        self.git("init", "-q", cwd=lib)
        self.git("commit", "-qm", "of the module", "--allow-empty", cwd=lib)
        self.git("-c", "protocol.file.allow=always", "submodule", "add", "-q", str(lib), "mod")
        self.lab("run", "= x")
        for at in (self.root, self.work / "mod"):
            fork = self.start("fork", "r1", "--say", "$ git -C mod log --format=%s\n= x", cwd=at)
            _, err = fork.communicate()
            self.assertEqual(fork.returncode, 0, err)
        self.assertEqual([self.results(id)[0].split("\n")[0] for id in ("r2", "r3")], ["of the module"] * 2)

    def test_a_run_in_a_submodule(self):
        """Its .git says where its files are by a path from its place in the one above it, which from a fork's is some other folder."""
        lib, own = self.root / "lib", self.root / "mod"  # what that path is from the fork's .git
        lib.mkdir()
        self.git("init", "-q", cwd=lib)
        self.git("commit", "-qm", "of the module", "--allow-empty", cwd=lib)
        self.git("-c", "protocol.file.allow=always", "submodule", "add", "-q", str(lib), "mod")
        self.git("clone", "-q", str(lib), str(own))
        (own / "mine").write_text("not committed\n")
        mod, commit = self.work / "mod", "git -c user.name=t -c user.email=t@t commit -qm"
        for sparse in (False, True):  # which moves that path to another file
            if sparse:
                self.git("sparse-checkout", "set", "--no-cone", "/*", cwd=mod)
            settings = {name: (path.read_bytes() if path.exists() else None) for name in files.CONFIGS for path in [self.work / ".git/modules/mod" / name]}
            first = self.info("run", "= x", "--dir", mod)["id"]
            fork = self.info("fork", first, "--say", f"$ git status --short; git reset -q --hard; git clean -fdq; echo fix > fix{sparse}; git add -A; {commit} fix && git ls-files\n= x")["id"]
            self.assertIn(f"fix{sparse}", self.results(fork)[0])
            again = self.info("fork", fork, "--say", f"$ git config lab.who me{sparse}; git status --short; git log -1 --format=%s\n= x")["id"]
            self.assertEqual(self.results(again)[-1].split("\n")[0], "fix")
            self.assertEqual((own / "mine").read_text(), "not committed\n")
            self.assertEqual(self.lab("apply", again), "M .git/config\n")  # to the fork, which goes on being one
            self.lab("say", fork, "$ git status --short; git config lab.who\n= x")
            self.assertEqual(self.results(fork)[-1].split("\n")[0], f"me{sparse}")
            self.lab("apply", fork)
            self.assertEqual((self.git("status", "--short", cwd=mod), self.git("config", "lab.who", cwd=mod)), ("", f"me{sparse}\n"))
            self.lab("apply", fork, "--undo")
            self.assertEqual({name: (path.read_bytes() if path.exists() else None) for name in files.CONFIGS for path in [self.work / ".git/modules/mod" / name]}, settings)

    def test_a_worktree_of_a_bare_repository(self):
        """What it borrows from the main one says that there are no files."""
        self.git("clone", "-q", "--bare", ".", str(self.root / "bare"))
        bare, tree = self.root / "bare", self.root / "tree"
        self.git("worktree", "add", "-q", str(tree), "-b", "side", cwd=bare)
        for moved in (False, True):
            if moved:  # as `git sparse-checkout` does
                self.git("config", "extensions.worktreeConfig", "true", cwd=bare)
                self.git("config", "--unset", "core.bare", cwd=bare)
                self.git("config", "--file", str(bare / "config.worktree"), "core.bare", "true", cwd=bare)
            settings = (bare / "config").read_bytes()
            first = self.info("run", "= x", "--dir", tree)["id"]
            fork = self.info("fork", first, "--say", f"$ echo {moved} >> a.txt; git -c user.name=t -c user.email=t@t commit -qam two && git log --format=%s | wc -l\n= x")["id"]
            self.assertNotIn("config", self.lab("apply", fork))
            self.assertEqual(self.results(fork)[0].split("\n")[0], self.git("rev-list", "--count", "HEAD", cwd=tree).strip())
            self.assertEqual((bare / "config").read_bytes(), settings)

    def test_a_worktree_of_a_shallow_clone(self):
        for n in range(3):
            self.git("commit", "-qm", f"c{n}", "--allow-empty")
        shallow, tree = self.root / "shallow", self.root / "tree"
        self.git("clone", "-q", "--depth", "2", f"file://{self.work}", str(shallow))
        self.git("worktree", "add", "-q", str(tree), "-b", "side", cwd=shallow)
        self.lab("run", "= x", "--dir", tree)
        self.lab("fork", "r1", "--say", "$ git log --format=%s\n= x")
        self.assertEqual(self.results("r2")[0].split("\n")[:2], ["c2", "c1"])

    def test_files_that_are_only_announced(self):
        """`git add -N` puts a file in the index that is to all appearances an empty one."""
        self.lab("run", "= x")
        self.lab("fork", "r1", "--say", "$ echo new > n; echo new > $'odd\\nname'; : > empty; git add empty; git add -N n odd*\n= x")
        self.lab("apply", "r2")
        self.assertEqual(self.git("status", "--short", "-z"), "A  empty\0 A n\0 A odd\nname\0")
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.git("status", "--short"), "")

    def test_commits_in_a_submodule_come_along(self):
        """Or the branch would name a commit nobody has once the fork is deleted."""
        lib = self.root / "lib"
        lib.mkdir()
        self.git("init", "-q", cwd=lib)
        self.git("commit", "-qm", "one", "--allow-empty", cwd=lib)
        self.git("-c", "protocol.file.allow=always", "submodule", "add", "-q", str(lib), "mod")
        self.git("clone", "-q", str(lib), "own")  # one with a .git of its own
        self.git("add", ".")
        self.git("commit", "-qm", "with mod")
        commit = "git -c user.name=t -c user.email=t@t commit -qm"
        self.lab("run", "= x")
        self.lab("fork", "r1", "--say", f"$ for r in mod own; do (cd $r; echo l > l; git add l; {commit} two); done; git add mod own; {commit} bump\n= x")
        self.lab("apply", "r2")
        self.assertIn("mod is a repository of its own, so it was left as it is", self.err)
        self.lab("rm", "r2", "r1")
        for name in ("mod", "own"):
            named = self.git("ls-tree", "HEAD", name).split()[2]
            self.assertEqual(self.git("log", "-1", "--format=%s", named, cwd=self.work / name), "two\n")
        self.git("submodule", "update", "mod")
        self.assertTrue((self.work / "mod/l").exists())

    def test_what_git_ignores_is_named(self):
        (self.work / ".gitignore").write_text("*.env\n/cache/\n/quiet/\n")
        for name in ("a.env", "same.env", "cache/x", "quiet/x"):
            (self.work / name).parent.mkdir(exist_ok=True)
            (self.work / name).write_text("1\n")
        self.forked("$ echo 2 > a.env; echo 2 > new.env; echo 2 > cache/x; cat quiet/x")
        self.lab("apply", "r2")
        self.assertIn(f"were left in {self.root}/home/runs/r2: a.env, new.env, cache/\n", self.err)

    def test_the_way_out_says_what_it_costs(self):
        self.forked("$ echo fork > b\n$ echo x > $T/scratch")
        (self.work / "b").write_text("mine\n")
        (self.work / "c").write_text("mine too\n")
        self.lab("apply", "r2", code=2)
        self.assertIn("It also undoes what else was done here: M c", self.err)

    def test_killed_at_every_write(self):
        """Before each thing it writes in turn, the process is gone. `apply` and `--undo` both get out of all of it."""
        self.git("branch", "old")
        (self.work / "b").write_text("mine\n")
        self.git("stash")
        shared = Path(tempfile.mkdtemp(dir="/tmp", prefix="labnamed"))  # what the task names in the real /tmp is a part of it as well
        self.addCleanup(shutil.rmtree, shared)
        (shared / "old").write_text("old\n")
        self.lab("run", f"$ true\n= {shared}/old, {shared}/new and {shared}/folder")
        self.lab("fork", "r1", "--say", f"$ echo mine > {shared}/old; echo new > {shared}/new; mkdir {shared}/folder; echo in > {shared}/folder/in\n"
                    "$ git config user.name t; git config user.email t; git checkout -qb feature; echo n > n; rm c; git add -A; git commit -qm new\n"
                    "$ echo s1 > n; git stash -q; echo s2 > n; git stash -q; git branch -D old; git branch old/er; git tag t; echo staged > a.txt; git add a.txt; echo loose > a.txt\n"
                    "$ git init -q sub; echo s > sub/s; mkdir -p in; git init -q in/sub; git -C in/sub config user.name x\n= y")
        inner = lambda: [(self.work / name / ".git/config").exists() for name in ("sub", "in/sub")]
        seen = lambda: {**self.seen(), "stash": self.git("stash", "list", "--format=%gs %H"), "inner": inner(),
                        "named": {str(p.relative_to(shared)): p.read_text() for p in shared.rglob("*") if p.is_file()}}
        before, real_git, real_replace, real_rename, real_exchange = seen(), apply.git, os.replace, os.rename, files.exchange
        writes = {"update-ref", "symbolic-ref", "update-index"}
        with mock.patch.dict(os.environ, LAB_HOME=str(self.root / "home")):
            apply.apply(store.Run("r2"))
            after = seen()
            self.assertEqual(len({str(x) for x in (before, after)}), 2)

            def killed(work, at) -> bool:
                left = [at]

                def tick(real, wanted):
                    def call(*args, **more):
                        if wanted(*args):
                            left[0] -= 1
                            if left[0] < 0:
                                raise SystemExit
                        return real(*args, **more)
                    return call
                with mock.patch.object(apply, "git", tick(real_git, lambda own, name, *_: name in writes)), \
                        mock.patch.object(files, "exchange", tick(real_exchange, lambda *_: True)), \
                        mock.patch("os.replace", tick(real_replace, lambda _, to: str(to).startswith((str(self.work), str(shared))))), \
                        mock.patch("os.rename", tick(real_rename, lambda _, to: str(to).startswith((str(self.work), str(shared))))):
                    try:
                        work(store.Run("r2"))
                    except SystemExit:
                        return True
                return False
            points = 0
            for start, work, other in ((after, apply.undo, apply.apply), (before, apply.apply, apply.undo)):
                for on in (work, other):  # carry on, or turn back
                    at = 0
                    while True:
                        self.assertEqual(seen(), start)
                        if not killed(work, at):
                            other(store.Run("r2"))
                            break
                        points, at = points + 1, at + 1
                        with self.subTest(work=work.__name__, at=at, then=on.__name__):
                            if on is apply.apply or store.Run("r2").head["applied"]:
                                on(store.Run("r2"))
                            self.assertEqual(seen(), after if on is apply.apply else before)
                        if seen() != start:
                            other(store.Run("r2"))
                apply.undo(store.Run("r2")) if work is apply.undo else None
            self.assertGreater(points, 40)

    def test_forcing_it_through_keeps_the_way_back(self):
        self.forked("$ echo theirs > a.txt; echo theirs > b; echo theirs > c")
        for name in ("a.txt", "b", "c"):
            (self.work / name).write_text("mine\n")
        with self.cut_short(SystemExit(), 2) as run, self.assertRaises(SystemExit):  # as good as killed
            apply.apply(run, force=True)
        now = {(self.work / name).read_text() for name in ("a.txt", "b", "c")}
        self.assertEqual(now, {"mine\n", "theirs\n"})
        (self.work / "a.txt").write_text("mine, later\n")
        self.lab("apply", "r2", "--undo", code=2)
        self.lab("apply", "r2", "--force")
        self.assertEqual({(self.work / name).read_text() for name in ("a.txt", "b", "c")}, {"theirs\n"})
        self.lab("apply", "r2", "--undo")
        self.assertEqual([(self.work / name).read_text() for name in ("a.txt", "b", "c")], ["mine, later\n", "mine\n", "mine\n"])

    def test_trouble_halfway_takes_it_back(self):
        self.forked("$ echo theirs > a.txt; rm b; echo theirs > c")
        before = self.seen()
        with self.cut_short(PermissionError(13, "Permission denied"), 1) as run, self.assertRaisesRegex(store.LabError, "as it was before"):
            apply.apply(run)
        self.assertEqual(self.seen(), before)
        self.lab("apply", "r2", "--undo", code=2)
        self.assertIn("not applied", self.err)

    def test_a_full_disk_changes_nothing(self):
        """On a disk of 4 MB, with a fork that made a file of 6."""
        script = r"""
            set -e; cd "$W"; echo hello > a.txt; echo b > b
            python3 -m lab run '= x' > /dev/null
            python3 -m lab fork r1 --say "\$ echo theirs > a.txt; echo theirs > b; head -c 6000000 /dev/urandom > z.bin
            = x" > /dev/null
            echo mine > a.txt; echo mine > b
            python3 -m lab apply r2 --force && exit 9
            echo "$? $(cat a.txt b) $(ls -A)"
            python3 -m lab apply r2 --undo || echo "$? $(cat a.txt b)"
        """
        code = f"from lab.box import isolate, mount; import os; isolate(); mount('tmpfs', {str(self.work)!r}, 'tmpfs', 0, 'size=4m'); os.execvp('bash', ['bash', '-c', os.environ['SCRIPT']])"
        done = subprocess.run([sys.executable, "-c", code], env={**self.env, "SCRIPT": script, "W": str(self.work)}, capture_output=True, text=True)
        self.assertEqual(done.stdout.split(), ["2", "mine", "mine", "a.txt", "b", "2", "mine", "mine"], done.stderr)
        self.assertIn("not applied", done.stderr)

    def test_a_step_whose_commits_are_gone(self):
        """The project has them, and git deletes what nothing refers to. A fork without them would have a git that fails at everything."""
        self.git("config", "user.name", "t")
        self.git("config", "user.email", "t@t")
        (self.work / "kept").mkdir()  # what `git archive` leaves out, or fills in, when it is asked for a release
        (self.work / "kept/v").write_text("$Format:%H$\n")
        (self.work / ".gitattributes").write_text("kept/ export-ignore\nv export-subst\n")
        self.git("add", ".")
        self.git("commit", "-qm", "kept")
        self.lab("run", "$ echo b2 > b; git add -A; git commit -qm second\n$ echo c2 > c; git add c; git stash -q\n$ true\n= x")
        self.lab("fork", "r1", "--at", "2", "--say", "$ git checkout -qb feature; git commit -q --allow-empty -m third\n= y")
        self.git("reset", "-q", "--hard", "HEAD~1")
        self.lab("fork", "r1", "--at", "3", "--no-run")  # only the reflog has them now
        self.git("stash", "drop", "-q")
        self.git("reflog", "expire", "--expire=now", "--all")
        self.git("gc", "-q", "--prune=now")
        for step in ("2", "3"):
            self.lab("fork", "r1", "--at", step, "--no-run", code=2)
            self.assertIn("has since deleted commits", self.err)
        self.lab("fork", "r1", "--at", "1", "--no-run")
        self.lab("apply", "r2", code=2)
        self.assertIn("built on, so nothing was written", self.err)
        self.assertNotIn("feature", self.git("branch"))
        shutil.rmtree(self.work / ".git")
        self.lab("fork", "r1", "--at", "2", "--no-run", code=2)
        self.assertIn("is none now", self.err)
        shutil.rmtree(self.work)
        self.lab("fork", "r1", "--at", "2", "--no-run", code=2, cwd=self.root)
        self.assertIn("is gone", self.err)
        (self.root / "out").mkdir()
        (self.root / "home/runs/r1/files.git/info/attributes").write_text("* -text\n")  # as a store made before had it
        self.lab("fork", "r1", "--at", "2", "--no-run", code=2, cwd=self.root)
        subprocess.run(["bash", "-c", self.err.partition("the files it had: ")[2].replace("-C DIR", f"-C {self.root}/out")], check=True)
        self.assertEqual((self.root / "out/b").read_text(), "b2\n")
        self.assertEqual((self.root / "out/kept/v").read_text(), "$Format:%H$\n")

    def test_git_works_in_the_files_of_a_fork(self):
        """Where `fork --no-run` says they are, however many forks deep: git gives up on repositories that borrow from each other at five."""
        self.lab("run", "= x")
        for n in range(1, 9):
            self.lab("fork", f"r{n}", "--say", f"$ git -c user.name=t -c user.email=t@t commit -q --allow-empty -m n{n}; git status --short 2>&1\n= y")
        self.assertIn("[no output]", [line for line in (self.root / "home/runs/r9/log.jsonl").read_text().splitlines() if '"result"' in line][-1])
        done = subprocess.run(["git", "log", "--format=%s"], cwd=self.root / "home/runs/r9/files", capture_output=True, text=True)
        self.assertEqual((done.stdout.split(), done.stderr), ([*(f"n{n}" for n in range(8, 0, -1)), "first"], ""))

    def test_a_worktree_the_fork_made_stays_there(self):
        self.forked("$ git worktree add -qb side in/side; echo n > in/side/n; echo top > top")
        self.lab("fork", "r2", "--say", "$ cat in/side/n; git -C in/side status --short; git worktree list\n= x")
        self.assertRegex(self.results("r3")[-1], r"^n\n\?\? n\n.*\[main\]\n.*in/side.*\[side\]\n")
        self.assertRegex(self.lab("apply", "r2"), r"^A top\nA branch side \(\w+\)\n$")
        self.assertEqual(self.err.count("\n"), 1, self.err)
        self.assertIn("in/side is a repository of its own", self.err)
        self.assertEqual(self.git("status", "--short"), "?? top\n")

    def test_a_link_that_becomes_the_folder_it_led_to(self):
        (self.work / "e/sub").mkdir(parents=True)
        for name in ("x", "sub/y"):
            (self.work / "e" / name).write_text(f"{name}\n")
        (self.work / "d").symlink_to("e")
        self.forked("$ rm d; cp -r e d; echo more > d/z")
        before = self.look()
        self.assertEqual(self.lab("apply", "r2"), "D d\nA d/sub/y\nA d/x\nA d/z\n")
        self.assertEqual({k: v for k, v in self.look().items() if k.startswith("d")}, {"d/x": "x\n", "d/sub/y": "sub/y\n", "d/z": "more\n"})
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.look(), before)

    def test_a_folder_that_becomes_a_link_to_its_like(self):
        for folder in "de":
            (self.work / folder / "x").mkdir(parents=True)
            (self.work / folder / "x/y").write_text("y\n")
        self.forked("$ rm -r d; mkdir f; mv e/x f; rmdir e; ln -s f d")
        before = self.look()
        self.lab("apply", "r2")
        self.assertEqual({k: v for k, v in self.look().items() if k[0] in "def"}, {"d": "-> f", "f/x/y": "y\n"})
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.look(), before)

    def look(self) -> dict:
        """The files as they are, links as links."""
        paths = [p for p in self.work.rglob("*") if ".git" not in p.relative_to(self.work).parts and (p.is_symlink() or p.is_file())]
        return {str(p.relative_to(self.work)): f"-> {os.readlink(p)}" if p.is_symlink() else p.read_text() for p in paths}

    def test_a_link_in_tmp_that_the_task_names(self):
        shared = Path(tempfile.mkdtemp(dir="/tmp", prefix="labnamed"))
        self.addCleanup(shutil.rmtree, shared)
        (shared / "real").write_text("old\n")
        (shared / "link").symlink_to(shared / "real")
        (shared / "nowhere").symlink_to(shared / "none")
        look = lambda: (os.path.islink(shared / "link"), (shared / "real").read_text(), os.readlink(shared / "nowhere"))
        self.lab("run", f"$ cat {shared}/link; echo {shared}/nowhere\n= x")
        before = look()
        self.lab("fork", "r1", "--say", f"$ echo new >> {shared}/link\n= x")
        self.lab("fork", "r1", "--say", "= x")
        self.assertEqual(self.lab("apply", "r3"), "nothing to change\n")
        self.assertEqual(look(), before)
        self.assertEqual(self.lab("apply", "r2"), f"M {shared}/real\n")
        self.assertEqual(look(), (True, "old\nnew\n", before[2]))
        self.lab("apply", "r2", "--undo")
        self.assertEqual(look(), before)

    def test_what_is_written_meanwhile_is_kept(self):
        """Somebody writes, saves or deletes a file, or commits, while `apply` or `--undo` puts its files in place."""
        self.git("config", "user.name", "t")
        self.git("config", "user.email", "t@t")
        self.forked("$ echo theirs > a.txt; echo theirs > b; rm c; echo theirs > new; git commit -qam theirs; git config x.y theirs")
        kept, noticed, real = self.root / "kept", 0, files.exchange
        write = lambda name: lambda: (self.work / name).write_text("mine\n")
        ways = {**{name: write(name) for name in ("a.txt", "b", "c", "new")}, "save": lambda: os.replace(shutil.copy(__file__, self.work / "saved"), self.work / "b"),
                "delete": (self.work / "b").unlink, "commit": lambda: self.git("commit", "-q", "--allow-empty", "-m", "mine"), "config": lambda: self.git("config", "x.y", "mine")}
        found = {"save": lambda: (self.work / "b").read_text() == Path(__file__).read_text(), "delete": lambda: not (self.work / "b").exists(),
                 "commit": lambda: self.git("log", "-1", "--format=%s") == "mine\n", "config": lambda: self.git("config", "x.y") == "mine\n"}
        with mock.patch.dict(os.environ, LAB_HOME=str(self.root / "home")):
            for work in (apply.apply, apply.undo):
                if work is apply.undo:
                    apply.apply(store.Run("r2"))
                was, before = store.Run("r2").head.get("applied"), self.seen()
                shutil.copytree(self.work, kept)
                for supported in (True, False):  # by the disk, to put two files in each other's place
                    for way, act in ways.items():
                        for at in range(3):
                            left, said = [at], ""

                            def exchange(*args):
                                left[0] -= 1
                                if left[0] == -1:
                                    act()
                                return supported and real(*args)
                            with self.subTest(work=work.__name__, supported=supported, way=way, at=at), mock.patch.object(files, "exchange", exchange):
                                try:
                                    work(store.Run("r2"))
                                except store.LabError as error:
                                    said = str(error)
                                self.assertLess(left[0], 0)
                                self.assertTrue(found.get(way, lambda: (self.work / way).read_text() == "mine\n")())
                                if said and work is apply.apply:
                                    self.assertIn("so that was taken back", said)
                                    for path, data in before["files"].items():
                                        self.assertTrue(path in (way, "b" if way in ("save", "delete") else "") or (self.work / path).read_bytes() == data, path)
                                    self.assertEqual(store.Run("r2").head["applied"], was)
                            noticed += bool(said)
                            shutil.rmtree(self.work)
                            shutil.copytree(kept, self.work)
                            store.Run("r2").update(applied=was)
                shutil.rmtree(kept)
        self.assertGreater(noticed, 40)

    @unittest.skipIf(os.geteuid() == 0, "root can read any file")
    def test_a_file_it_cannot_read_is_not_written_over(self):
        self.forked("$ echo theirs > b; rm c")
        for name in ("b", "c"):
            (self.work / name).write_text("precious")
            (self.work / name).chmod(0)
        for way in ((), ("--force",)):
            self.lab("apply", "r2", *way, code=2)
            self.assertIn("would be lost", self.err)
        for name in ("b", "c"):
            (self.work / name).chmod(0o600)
            self.assertEqual((self.work / name).read_text(), "precious")

    def test_it_says_what_stays_behind(self):
        inner = self.work / "sub"
        inner.mkdir()
        self.git("init", "-q", cwd=inner)
        (inner / "kept").write_text("committed")
        self.git("add", "-A", cwd=inner)
        self.git("commit", "-qm", "inner", cwd=inner)
        self.forked("$ echo new > sub/new; echo new > a.txt")
        self.lab("apply", "r2")
        self.assertIn("sub is a repository of its own", self.err)
        self.assertEqual((self.root / "home/runs/r2").joinpath(*Path(self.err.split("/runs/r2/")[1].strip()).parts, "new").read_text(), "new\n")

    def test_the_labs_home_inside_the_directory(self):
        home = {"LAB_HOME": str(self.work / ".wizard/lab")}
        self.lab("run", "= x", **home)
        call = json.dumps({"command": "lab try -n 2", "timeout": 900})
        self.lab("fork", "r1", "--say", f"$ lab ls\n$ {call}\n= x", **home)
        said = [e["text"] for e in map(json.loads, (self.work / ".wizard/lab/runs/r2/log.jsonl").read_text().splitlines()) if e["kind"] == "result"]
        self.assertIn("running", said[0])
        self.assertIn("<- kept", said[1])
        self.lab("apply", "r2", **home)

    def test_another_one_instead(self):
        self.lab("run", "= x")
        self.lab("fork", "r1", "--say", "$ echo two > two\n= x")
        self.lab("fork", "r1", "--say", "$ echo three > three\n= x")
        self.lab("apply", "r2")
        self.lab("apply", "r3", "--instead")
        self.assertEqual([(self.work / n).exists() for n in ("two", "three")], [False, True])

    def test_the_other_one_is_back_if_this_one_cannot_be_applied(self):
        self.lab("run", "= x")
        self.lab("fork", "r1", "--say", "$ echo two > two\n= x")
        self.lab("fork", "r1", "--say", "$ echo three > b\n= x")
        self.lab("apply", "r2")
        self.lab("say", "r2", "$ echo later > later\n= x")
        (self.work / "b").write_text("mine\n")
        before = self.seen()
        self.lab("apply", "r3", "--instead", code=2)
        self.assertIn("nothing was written", self.err)
        self.assertEqual(self.seen(), before)  # and without what r2 did since
        self.assertIn("applied to", self.lab("show", "r2"))
        self.lab("apply", "r2", "--undo")
        self.assertFalse((self.work / "two").exists())

    def test_the_result_is_that_of_the_last_turn(self):
        self.forked("$ echo one > one")
        self.lab("say", "r2", "$ echo two > two\n! busy", code=2)
        self.assertEqual(self.lab("apply", "r2"), "A one\nA two\n")
        proc = self.start("say", "r2", "$ echo three > three; sleep 41\n= x")
        self.until(lambda: alive("sleep\x0041"), "the command")
        self.lab("apply", "r2", code=2)
        self.assertIn("r2 is running", self.err)
        proc.kill()
        proc.communicate()
        self.until(lambda: not store.Run("r2", self.root / "home").running(), "the lock to go")
        self.lab("apply", "r2", code=2)
        self.assertIn("lab say r2", self.err)
        self.assertEqual(self.lab("apply", "r2", "--undo"), "D one\nD two\n")
        self.lab("say", "r2", "= x")
        self.assertEqual(self.lab("apply", "r2"), "A one\nA three\nA two\n")

    def test_a_branch_another_worktree_is_on(self):
        """Moved, it would show the fork's work there as if someone had taken it back."""
        commit = "git -c user.name=t -c user.email=t@t commit -q --allow-empty -m"
        self.git("branch", "side")
        self.forked(f"$ {commit} here; git checkout -q side; {commit} there; git checkout -q main")
        before = self.seen()
        self.git("worktree", "add", "-q", str(self.root / "tree"), "side")
        for how in ((), ("--force",)):
            self.lab("apply", "r2", *how, code=2)
            self.assertIn(f"branch side (in {self.root / 'tree'})", self.err)
            self.assertEqual(self.seen(), before)
        self.git("checkout", "-q", "--detach", cwd=self.root / "tree")
        self.lab("apply", "r2")
        self.assertEqual(self.git("log", "--format=%s", "side").split(), ["there", "first"])
        self.lab("run", "= x", "--dir", self.root / "tree")
        self.lab("fork", "r3", "--say", "$ git checkout -q main\n= x")
        self.lab("apply", "r4", code=2)
        self.assertIn(f"branch main (in {self.work})", self.err)
        shutil.rmtree(self.root / "tree")  # and never pruned
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.seen(), before)

    @unittest.skipUnless(os.getuid(), "root may write anywhere")
    def test_an_undo_that_fails_halfway_says_so(self):
        (self.work / "sub").mkdir()
        (self.work / "sub/f").write_text("f\n")
        self.forked("$ echo b2 > b; echo f2 > sub/f")
        before = self.seen()
        self.lab("apply", "r2")
        (self.work / "sub").chmod(0o500)
        self.lab("apply", "r2", "--undo", code=2)
        (self.work / "sub").chmod(0o700)
        self.assertIn("only partly put back", self.err)
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.seen(), before)

    def test_hooks_come_along(self):
        hooks = self.work / ".git/hooks"
        (hooks / "pre-push").write_text("#!/bin/sh\nexit 0\n")
        (self.work / "check.sh").write_text("true\n")
        (hooks / "post-merge").symlink_to("../../check.sh")
        self.forked("$ cd .git/hooks; printf '#!/bin/sh\\nexit 1\\n' > pre-commit; chmod +x pre-commit; echo exit 2 >> pre-push")
        self.assertEqual(self.lab("apply", "r2"), "A .git/hooks/pre-commit\nM .git/hooks/pre-push\n")
        self.assertRaises(subprocess.CalledProcessError, self.git, "commit", "--allow-empty", "-m", "x")
        self.assertFalse(os.access(hooks / "pre-push", os.X_OK))
        self.lab("apply", "r2", "--undo")
        self.git("commit", "--allow-empty", "-m", "x")
        self.assertEqual((hooks / "pre-push").read_text(), "#!/bin/sh\nexit 0\n")
        self.assertFalse((self.work / ".git/lab-apply").exists())
        self.lab("fork", "r1", "--say", "$ echo exit 3 > .git/hooks/post-merge\n= x")
        self.lab("apply", "r3", "--force", code=2)
        self.assertIn(".git/hooks/post-merge (a link", self.err)
        self.assertTrue((hooks / "post-merge").is_symlink())

    def test_what_a_killed_apply_leaves_is_not_in_git_status(self):
        self.forked("$ echo two > two; echo x > .gitignore")
        with mock.patch.dict(os.environ, LAB_HOME=str(self.root / "home")):
            fork = store.Run("r2")
            place = files.Files(store.Run("r1"))
            place.stage(self.work, place.diff(fork.head["start"]["tree"], fork.head["final"]["tree"]), fork.head["final"]["tree"])
        self.assertTrue((self.work / ".lab-apply/new/two").exists())
        (self.work / ".git/lab-apply").mkdir(exist_ok=True)
        (self.work / ".git/lab-apply/pre-commit").write_text("half")
        self.assertEqual(self.git("status", "--short"), "")
        self.lab("apply", "r2")
        self.assertFalse((self.work / ".lab-apply").exists() or (self.work / ".git/lab-apply").exists())
        self.assertEqual((self.work / ".gitignore").read_text(), "x\n")

    def test_ignored_files_are_not_written_over(self):
        (self.work / ".gitignore").write_text("secret\nout/\n")
        (self.work / "secret").write_text("mine")
        (self.work / "out").mkdir()
        (self.work / "out/built").write_text("mine")
        self.forked("$ echo > .gitignore; echo theirs > secret; rm -rf out; echo file > out")
        self.lab("apply", "r2", code=2)
        self.assertIn("in the way", self.err)
        self.lab("apply", "r2", "--force", code=2)
        self.assertEqual(((self.work / "secret").read_text(), (self.work / "out/built").read_text()), ("mine", "mine"))

    def test_a_folder_of_the_users_named_as_ours(self):
        (self.work / ".lab-apply").mkdir()
        (self.work / ".lab-apply/mine").write_text("mine\n")
        self.forked("$ echo two > two")
        self.lab("apply", "r2", code=2)
        self.assertIn(".lab-apply is not the lab's", self.err)
        self.assertEqual((self.work / ".lab-apply/mine").read_text(), "mine\n")
        (self.work / ".lab-apply").rename(self.root / "mine")
        self.lab("apply", "r2")
        self.assertEqual((self.work / "two").read_text(), "two\n")

    def test_forced_from_another_branch(self):
        """What that branch had is not left staged on the fork's."""
        self.forked("$ git checkout -qb theirs; echo two > two; git add two; git -c user.name=t -c user.email=t@t commit -qm two")
        self.git("checkout", "-qb", "mine")
        (self.work / "m").write_text("m\n")
        self.git("add", "m")
        self.git("commit", "-qm", "m")
        (self.work / "staged").write_text("staged\n")
        self.git("add", "staged")
        before = self.seen()
        self.lab("apply", "r2", "--force")
        self.assertEqual(self.git("status", "--short"), "")
        self.assertEqual((self.git("branch", "--show-current"), self.git("ls-files")), ("theirs\n", "a.txt\nb\nc\ntwo\n"))
        self.assertEqual(self.git("log", "--format=%s", "mine").split()[0], "m")
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.seen(), before)

    def test_below_the_top_of_a_repository(self):
        top = self.root / "work2"
        (top / "pkg").mkdir(parents=True)
        self.git("init", "-q", "-b", "main", cwd=top)
        (top / "pkg/f").write_text("1\n")
        self.git("add", "-A", cwd=top)
        self.git("commit", "-qm", "first", cwd=top)
        self.lab("run", "= x", "--dir", str(top / "pkg"))
        self.lab("fork", "r1", "--say", "$ echo 2 > f; git -c user.name=t -c user.email=t@t commit -qam fork; git checkout -qb other; git log --oneline --all\n= y")
        self.assertIn("fork", self.results("r2")[0])
        self.assertEqual(self.git("log", "--all", "--format=%s", cwd=top), "first\n")
        self.assertEqual(self.git("branch", "--format=%(refname:short)", cwd=top), "main\n")
        self.lab("fork", "r2", "--say", "$ git log --format=%s; git branch\n= z")
        self.assertIn("fork\nfirst", self.results("r3")[-1])
        self.lab("apply", "r2")
        self.assertEqual(self.git("log", "--format=%s", cwd=top), "fork\nfirst\n")
        self.assertEqual(self.git("status", "--short", "--branch", cwd=top), "## other\n")

    def test_a_finished_rebase_is_finished(self):
        self.git("checkout", "-qb", "side")
        (self.work / "b").write_text("side\n")
        self.git("commit", "-qam", "side")
        self.git("checkout", "-q", "main")
        (self.work / "b").write_text("main\n")
        self.git("commit", "-qam", "main")
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "rebase", "side"], cwd=self.work, capture_output=True)
        self.assertIn("rebas", self.git("status"))
        self.forked("$ echo both > b; git add b; GIT_EDITOR=true git -c user.name=t -c user.email=t@t rebase --continue 2>&1")
        self.lab("apply", "r2")
        self.assertNotIn("rebas", self.git("status"))
        self.assertEqual(self.git("log", "--format=%s"), "main\nside\nfirst\n")

    def test_stashes_come_along(self):
        script = "$ for i in 1 2; do echo $i > b; git -c user.name=t -c user.email=t@t stash -q; done"
        self.forked(script)
        self.lab("apply", "r2")
        self.assertEqual(len(self.git("stash", "list").splitlines()), 2)
        self.assertIn("+1", self.git("stash", "show", "-p", "stash@{1}"))
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.git("stash", "list"), "")

    def test_an_ignored_file_that_the_fork_deleted(self):
        (self.work / ".gitignore").write_text(".env\n")
        (self.work / ".env").write_text("KEY=1\n")
        self.forked("$ rm .env; echo 2 > b")
        out = self.lab("apply", "r2")
        self.assertIn("r2 deleted .env, which git ignores, so here it stays", out + self.err)
        self.assertTrue((self.work / ".env").exists())

    def test_in_a_git_hook(self):
        """Git tells a hook which repository it is of, and a run is of another."""
        self.git("init", "-q", str(self.root / "outer"))
        outer = str(self.root / "outer/.git")
        self.lab("run", "$ git rev-parse --absolute-git-dir\n= x", GIT_DIR=outer, GIT_INDEX_FILE=f"{outer}/index", GIT_PREFIX="")
        self.assertIn(f"{self.work}/.git", self.results("r1")[0])

    def test_a_stash_below_the_first(self):
        for n in "123":
            (self.work / "b").write_text(n)
            self.git("stash", "push", "-qm", f"s{n}")
        stashes = lambda: self.git("stash", "list", "--date=raw", "--format=%gd %H %gs")
        before = stashes()
        self.forked("$ git stash drop -q stash@{1}")
        self.assertEqual(self.lab("apply", "r2"), "M the stash\n")
        self.assertEqual(self.git("stash", "list", "--format=%gs"), "On main: s3\nOn main: s1\n")
        self.lab("apply", "r2", "--undo")
        self.assertEqual([line.split(" ", 2)[2] for line in stashes().splitlines()], [line.split(" ", 2)[2] for line in before.splitlines()])
        self.git("stash", "drop", "-q", "stash@{2}")
        self.lab("apply", "r2", code=2)
        self.assertIn("refs/stash", self.err)

    def test_a_file_the_run_made_in_tmp_is_the_users_from_then_on(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as folder:
            file = Path(folder, "f")
            self.lab("run", f"$ echo made > {file}; chmod 400 {file}\n= {file}")
            self.assertEqual(file.read_text(), "made\n")
            file.chmod(0o600)
            file.write_text("edited\n")
            self.lab("fork", "r1", "--say", f"$ cat {file}; echo forked >> {file}\n= x")
            self.assertIn("edited", self.results("r2")[-1])
            self.lab("apply", "r2")
            self.assertEqual(file.read_text(), "edited\nforked\n")
            file.unlink()
            self.lab("say", "r1", f"$ cat {file}\n= y")
            self.assertFalse(file.exists())

    def test_a_deleted_file_in_tmp_stays_deleted_in_a_fork_of_the_fork(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as folder:
            file = Path(folder, "f")
            file.write_text("1\n")
            self.lab("run", f"= {file}")
            self.lab("fork", "r1", "--say", f"$ rm {file}\n= gone")
            self.lab("fork", "r2", "--say", "$ true\n= still gone")
            self.lab("apply", "r3")
            self.lab("apply", "r2")
            self.assertFalse(file.exists())

    def test_a_fork_has_no_edits_to_git(self):
        """`git diff-files` and `git sparse-checkout` go by the times in the index alone, and leave a file that looks edited where it is."""
        (self.work / "b").write_text("1\n")
        self.git("add", "-A")
        self.git("commit", "-qm", "two")
        self.forked("$ git diff-files --name-only; git sparse-checkout set --no-cone '/*' '!/b'; ls")
        self.assertNotIn("b", self.results("r2")[0].split())
        self.lab("apply", "r2")
        self.assertFalse((self.work / "b").exists())

    def test_undo_after_git_gc(self):
        """What a fork's commit, reset or `branch -D` left unreachable, undo refers to again."""
        def everything():
            return self.git("for-each-ref"), self.git("ls-files", "-s"), self.git("status", "--porcelain"), self.git("stash", "list")
        self.git("checkout", "-qb", "side")
        (self.work / "b").write_text("side\n")
        self.git("add", "b")
        self.git("commit", "-qm", "side")
        self.git("checkout", "-q", "main")
        (self.work / "a").write_text("stashed\n")
        self.git("stash", "-q")
        (self.work / "a").write_text("staged\n")
        self.git("add", "a")
        (self.work / "a").write_text("edited\n")
        before = everything()
        self.forked("$ git stash drop -q; git branch -qD side; git commit -qam done; git commit -q --amend -m again")
        self.lab("apply", "r2")
        self.git("reflog", "expire", "--expire=now", "--all")
        self.git("gc", "-q", "--prune=now")
        self.lab("apply", "r2", "--undo")
        self.assertEqual(everything(), before)
        self.git("fsck", "--connectivity-only")
        self.git("commit", "-qm", "works")

    def test_a_sparse_checkout(self):
        """What git was told not to look at is in its index, and a file there that it isn't told of is work that nobody sees."""
        for name in ("in/a", "out/b"):
            (self.work / name).parent.mkdir()
            (self.work / name).write_text("1\n")
        self.git("add", "-A")
        self.git("commit", "-qm", "two")
        self.git("checkout", "-qb", "side")
        (self.work / "out/b").write_text("side\n")
        self.git("commit", "-qam", "side")
        self.git("checkout", "-q", "main")
        self.git("sparse-checkout", "set", "in")
        self.git("update-index", "--assume-unchanged", "in/a")
        before = self.git("ls-files", "-v", "-s"), self.git("status", "--porcelain")
        self.forked("$ git sparse-checkout disable; echo fix >> out/b")
        self.lab("apply", "r2")
        self.assertEqual(self.git("status", "--porcelain"), " M out/b\n")
        self.lab("apply", "r2", "--undo")
        self.assertEqual((self.git("ls-files", "-v", "-s"), self.git("status", "--porcelain")), before)
        self.lab("fork", "r1", "--say", "$ git merge -q side; git status --porcelain\n= y")
        self.lab("apply", "r3")
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.assertEqual(self.git("show", ":out/b"), "side\n")
        self.lab("apply", "r3", "--undo")
        self.assertEqual((self.git("ls-files", "-v", "-s"), self.git("status", "--porcelain")), before)

    def test_a_branch_in_the_way_of_its_new_name(self):
        self.git("checkout", "-qb", "a")
        self.git("tag", "x/y")
        before = self.seen()
        self.forked("$ git branch -m a a/b; git tag -d x/y; git tag x; echo n > n; git add n; git -c user.name=t -c user.email=t@t commit -qm new")
        self.lab("apply", "r2")
        self.assertEqual(self.git("for-each-ref", "--format=%(refname)"), "refs/heads/a/b\nrefs/heads/main\nrefs/tags/x\n")
        self.assertEqual(self.git("log", "-1", "--format=%s %D"), "new HEAD -> a/b\n")
        self.lab("apply", "r2", "--undo")
        self.assertEqual(self.seen(), before)

    def test_a_remote_with_a_new_name(self):
        """refs/remotes/origin/HEAD names another ref, and it moves too."""
        self.git("init", "-q", "--bare", "-b", "main", str(self.root / "there"))
        self.git("remote", "add", "origin", str(self.root / "there"))
        self.git("push", "-q", "origin", "main")
        self.git("remote", "set-head", "origin", "main")
        links = lambda: self.git("for-each-ref", "refs/remotes", "--format=%(refname) %(symref)")
        before = links()
        self.assertIn("refs/remotes/origin/HEAD refs/remotes/origin/main", before)
        self.forked("$ git remote rename origin up")
        self.lab("apply", "r2")
        self.assertEqual(links(), before.replace("origin", "up"))
        self.lab("apply", "r2", "--undo")
        self.assertEqual(links(), before)

    def test_a_fork_that_keeps_its_refs_another_way(self):
        """`git refs migrate` is no change to the project, and its settings without its refs would break the original."""
        if tuple(map(int, re.findall(r"\d+", self.git("version"))[:2])) < (2, 48):
            self.skipTest("this git can't migrate a repository with a reflog")
        for of, to, run, fork in (("files", "reftable", "r1", "r2"), ("reftable", "files", "r3", "r4")):
            with self.subTest(to=to):
                shutil.rmtree(self.work / ".git")
                self.git("init", "-q", "-b", "main", f"--ref-format={of}")
                (self.work / "b").write_text("b\n")
                self.git("add", "-A")
                self.git("commit", "-qm", "first")
                (self.work / "b").write_text("stashed\n")
                self.git("stash", "push", "-qm", "s1")
                config = (self.work / ".git/config").read_bytes()
                self.lab("run", "= x")
                self.lab("fork", run, "--say", f"$ git refs migrate --ref-format={to} && git config lab.new yes && echo 2 > b && "
                         "git -c user.name=t -c user.email=t@t stash push -qm s2 && git tag t\n= y")
                self.lab("apply", fork)
                self.assertEqual(self.git("rev-parse", "--show-ref-format"), f"{of}\n")
                self.assertEqual(self.git("config", "lab.new"), "yes\n")
                self.assertEqual(self.git("stash", "list", "--format=%gs"), "On main: s2\nOn main: s1\n")
                self.assertEqual(self.git("log", "-1", "--format=%s %D"), "first HEAD -> main, tag: t\n")
                self.lab("apply", fork, "--undo")
                self.assertEqual((self.work / ".git/config").read_bytes(), config)
                self.assertEqual(self.git("stash", "list", "--format=%gs"), "On main: s1\n")

    def test_stashes_in_the_other_ref_format(self):
        shutil.rmtree(self.work / ".git")
        self.git("init", "-q", "-b", "main", "--ref-format=reftable")
        self.git("add", "-A")
        self.git("commit", "-qm", "first")
        self.forked("$ for i in 1 2; do echo $i > b; git -c user.name=t -c user.email=t@t stash push -qm s$i; done")
        self.lab("apply", "r2")
        self.assertEqual(self.git("stash", "list", "--format=%gs"), "On main: s2\nOn main: s1\n")
        self.git("stash", "pop", "-q")
        self.assertEqual((self.work / "b").read_text(), "2\n")
        self.git("stash", "push", "-qm", "mine")
        self.lab("apply", "r2", "--undo", code=2)
        self.git("stash", "drop", "-q")
        self.git("stash", "drop", "-q")
        self.forked("$ echo 3 > b; git -c user.name=t -c user.email=t@t stash push -qm s3")
        self.lab("apply", "r4")
        self.lab("apply", "r4", "--undo")
        self.assertEqual(self.git("stash", "list"), "")

    def test_a_tracked_file_is_not_ignored(self):
        """Whatever .gitignore says of it: dist/ may be committed, and a file added with -f."""
        (self.work / ".gitignore").write_text("*.gen\ndist/\nbuild/\n")
        for name in ("api.gen", "dist/one", "dist/two"):
            (self.work / name).parent.mkdir(exist_ok=True)
            (self.work / name).write_text("1\n")
        (self.work / "build").mkdir()
        (self.work / "build/made").write_text("1\n")
        (self.work / "other.gen").write_text("ignored\n")
        self.git("add", "-A")
        self.git("add", "-f", "api.gen", "dist/one")
        self.git("commit", "-qm", "with dist")
        out = self.lab("run", "$ echo 2 > api.gen; echo 2 > dist/one\n= x", "-n", "2", "--check", "grep 2 api.gen dist/one")
        self.assertIn("changed: M api.gen, M dist/one", out)
        self.assertEqual(self.git("status", "--short"), " M api.gen\n M dist/one\n")
        self.lab("run", "$ echo 3 > api.gen\n$ echo 4 > api.gen\n= x")
        self.lab("fork", "r4", "--at", "2", "--say", "$ cat api.gen; git -c user.name=t -c user.email=t@t commit -qam fork; echo log > keep.gen; echo 5 > build/kept; "
                 "git add -f keep.gen build/kept; git -c user.name=t -c user.email=t@t commit -qm more; rm dist/one; git status --short\n= y")
        self.assertEqual(self.results("r5")[-1].split("\n")[:2], ["3", " D dist/one"])
        (self.work / "api.gen").write_text("3\n")
        out = self.lab("apply", "r5")
        self.assertNotIn("could not be read", out)
        self.assertEqual(self.git("status", "--short"), " D dist/one\n")
        self.assertEqual((self.work / "build/kept").read_text(), "5\n")
        self.lab("fork", "r5", "--say", "$ cat build/kept keep.gen\n= z")
        self.assertIn("5\nlog", self.results("r6")[-1])
        before = (self.work / "other.gen").read_text()
        self.lab("apply", "r5", "--undo")
        self.assertEqual((self.git("log", "--format=%s"), before), ("with dist\nfirst\n", "ignored\n"))
        self.assertFalse((self.work / "keep.gen").exists())

    def test_a_run_below_the_top_of_its_repository(self):
        """It is one of the whole repository: what a copy does beside its directory stays in the copy, and comes along."""
        pkg = self.work / "pkg"
        pkg.mkdir()
        (pkg / "b").write_text("b\n")
        self.git("add", ".")
        self.git("commit", "-qm", "x")
        self.lab("run", "$ git status --short; cat ../a.txt; pwd\n= x", "--dir", pkg)
        self.assertTrue(self.results("r1")[0].startswith(f"hello\n{pkg}\n"), self.results("r1"))
        self.lab("fork", "r1", "--say", "$ echo c > b; echo more >> ../a.txt; git -c user.name=t -c user.email=t@t commit -qam y; git status --short; pwd\n= x")
        self.assertTrue(self.results("r2")[-1].startswith(f"{pkg}\n"), self.results("r2"))
        self.assertEqual(((pkg / "b").read_text(), (self.work / "a.txt").read_text()), ("b\n", "hello\n"))
        self.assertIn("M a.txt\nM pkg/b\n", self.lab("apply", "r2"))
        self.assertEqual((self.git("log", "-1", "--format=%s"), self.git("status", "--short")), ("y\n", ""))

    def test_a_directory_its_repository_ignores(self):
        """A home directory kept in git ignores all but a few files, and what is below is no less work for that."""
        (self.work / ".gitignore").write_text("*\n")
        (self.work / "sub").mkdir()
        (self.work / "sub/f").write_text("one\n")
        self.lab("run", "$ git status 2>&1 | head -1\n= x", "--dir", self.work / "sub")
        self.assertIn("not a git repository", self.results("r1")[0])
        (self.work / "sub/f").write_text("mine\n")
        self.lab("fork", "r1", "--at", "1", "--say", "$ cat f; echo new > g; git init -q; git add g\n= x")
        self.assertIn("one\n", self.results("r2")[-1])
        self.lab("apply", "r2")
        self.assertEqual(((self.work / "sub/f").read_text(), (self.work / "sub/g").read_text()), ("mine\n", "new\n"))

    def test_what_the_check_leaves_is_not_the_runs(self):
        self.lab("run", "= x")
        self.lab("fork", "r1", "--say", "$ echo b > b\n= x", "--check", "echo x > left")
        self.assertNotIn("still in", self.lab("apply", "r2"))
        self.assertFalse((self.work / "left").exists())

    def test_what_is_ignored(self):
        """By patterns for a folder, and by the lists that are in no .gitignore."""
        (self.work / ".gitignore").write_text("__pycache__/\n/pkg/node_modules\npkg/**/deep\n/node\n*.log\n!pkg/keep.log\n")
        (self.work / ".git/info/exclude").write_text("pkg/local\n")
        pkg = self.work / "pkg"
        for name in ("calc.py", "node/x", "sub/deep/x", "node_modules/x", "keep.log", "no.log", "local", "__pycache__/x", "everywhere"):
            (pkg / name).parent.mkdir(parents=True, exist_ok=True)
            (pkg / name).write_text("1\n")
        settings = self.root / "gitconfig"
        settings.write_text(f"[core]\nexcludesFile = {self.root}/mine\n")
        (self.root / "mine").write_text("everywhere\n")
        more = {"GIT_CONFIG_GLOBAL": str(settings)}
        self.lab("run", "$ echo log > $T/x.log\n= x", "--dir", str(pkg), **more)
        tree = self.log("r1")[1]["snap"]["tree"]
        listed = subprocess.run(["git", "ls-tree", "-r", "--name-only", tree], cwd=self.root, capture_output=True, text=True,
                                env={**os.environ, "GIT_DIR": str(self.root / "home/runs/r1/files.git"), "GIT_OBJECT_DIRECTORY": str(self.root / "home/objects")}).stdout
        self.assertEqual([path for path in listed.split() if path.startswith("pkg")], ["pkg/calc.py", "pkg/keep.log", "pkg/node/x"])
        self.lab("fork", "r1", "--say", "$ echo 2 > calc.py; echo 2 > __pycache__/x; cat node_modules/x $T/x.log\n= y", **more)
        self.assertIn("1\nlog", self.results("r2")[-1])
        (pkg / "__pycache__/x").write_text("mine\n")
        self.lab("apply", "r2", **more)
        self.assertEqual(((pkg / "calc.py").read_text(), (pkg / "__pycache__/x").read_text()), ("2\n", "mine\n"))

    def test_files_keep_what_git_forgets(self):
        (self.work / ".gitattributes").write_text("* text=auto\n")
        (self.work / "dos").write_bytes(b"one\r\ntwo\r\n")
        (self.work / "a.txt").chmod(0o600)
        (self.work / "empty/deep").mkdir(parents=True)
        (self.work / ".git/hooks/pre-commit").write_text("#!/bin/sh\necho hooked >&2\n")
        (self.work / ".git/hooks/pre-commit").chmod(0o755)
        self.forked("$ od -c dos | head -1; stat -c %a a.txt; ls -d empty/deep; git -c user.name=t -c user.email=t@t commit --allow-empty -m x 2>&1\n$ echo more >> a.txt")
        for part in ("\\r  \\n", "600", "empty/deep", "hooked"):
            self.assertIn(part, self.results("r2")[0])
        self.lab("apply", "r2")
        self.assertEqual((self.work / "a.txt").stat().st_mode & 0o777, 0o600)

    @unittest.skipUnless(shutil.which("make"), "no make")
    def test_a_fork_does_not_build_again(self):
        (self.work / ".gitignore").write_text("out\n")
        (self.work / "Makefile").write_text("out: b c\n\tcat b c > out\n")
        self.lab("run", "$ make\n$ echo changed > b\n= x")
        self.lab("fork", "r1", "--at", "1", "--say", "$ make\n= y")
        self.assertIn("cat b c", self.results("r2")[-1])  # b is not what `out` was made of any more
        self.lab("run", "$ make\n$ make\n= x")
        self.lab("fork", "r3", "--at", "2", "--say", "$ make\n= y")
        self.assertIn("up to date", self.results("r4")[-1])

    def test_random_work_on_both_sides(self):
        """Either nothing is written, or both sides' work is there, and undo leaves exactly what was there before."""
        rng, refused = random.Random(int(os.environ.get("LAB_TEST_SEED", 5))), 0

        def script():
            out = []
            for _ in range(rng.randrange(2, 7)):
                name = rng.choice(["b", "c", "d/e", "d", "f"])
                write = f"mkdir -p $(dirname {name}) && echo {rng.random()} > {name}"
                out.append(rng.choice([f"rm -rf {name}", write, write, write, "git add -A && git -c user.name=t -c user.email=t@t commit -qm all", f"git add -A {name}", "git add -A",
                                       "git -c user.name=t -c user.email=t@t commit -qm x", f"git checkout -qb x{rng.randrange(9)}", f"git branch y{rng.randrange(9)}",
                                       f"git init -q g; echo {rng.random()} > g/x"]))
            return "; ".join(f"({command}) 2>/dev/null" for command in out)
        self.lab("run", "= x")
        for n in range(2, 27):
            start = self.seen()
            self.lab("fork", "r1", "--say", f"$ {script()}\n= y")
            subprocess.run(["bash", "-c", script() if n % 3 else "true"], cwd=self.work, capture_output=True)
            before, proc = self.seen(), self.start("apply", f"r{n}")
            _, err = proc.communicate()
            after = self.seen()
            if proc.returncode:
                refused += 1
                self.assertEqual(proc.returncode, 2, err)
                self.assertNotIn("Traceback", err)
                self.assertTrue(n % 3, err)  # with nothing done here there is nothing to refuse for
                self.assertEqual(after, before)
                continue
            for path, words in before["files"].items():
                if start["files"].get(path) != words:
                    self.assertEqual(after["files"].get(path), words, path)
            out = self.start("apply", f"r{n}", "--undo")
            _, err = out.communicate()
            if out.returncode:
                self.assertIn("not applied", err)  # it had changed nothing
            self.assertEqual(self.seen(), before)
        self.assertTrue(2 < refused < 21, refused)


@unittest.skipIf(NO_FORKS, NO_FORKS)
class Trying(Lab):
    def test_run_n_keeps_one_that_passes(self):
        info = self.info("run", "$ echo $LAB_RUN > who; test $LAB_RUN = r3 && echo good > a.txt; true\n= I did it", "-n", "3", "--check", "grep good a.txt")
        self.assertEqual((info["id"], info["kept"], info["passed"], info["answer"]), ("r1", "r3", True, "I did it"))
        self.assertEqual((self.work / "who").read_text(), "r3\n")
        self.assertGreater(info["usd"], 0)

    def test_run_n_changes_nothing_when_none_pass(self):
        out = self.lab("run", "$ echo bad > a.txt\n= x", "-n", "2", "--check", "false", code=1)
        self.assertRegex(out, r"^r1  failed the check  2 copies")
        self.lab("apply", "r1", code=2)
        self.assertIn("r1's work is in its copies", self.err)
        self.assertIn("r1 left no files to compare", self.lab("diff", "r1", "r2"))
        self.assertEqual((self.work / "a.txt").read_text(), "hello\n")

    def test_a_copy_that_breaks_is_not_the_end_of_the_others(self):
        out = self.lab("run", "$ if [ $LAB_RUN = r2 ]; then kill -9 $PPID; else echo good > a.txt; fi\n= x", "-n", "3", "--check", "sleep 1; grep good a.txt")
        self.assertIn("r2  ", out)
        self.assertIn("the process running this run's commands died", out)
        self.assertRegex(out, "r[34]  passed .*<- kept")
        self.assertEqual((self.work / "a.txt").read_text(), "good\n")
        self.lab("run", "$ kill -9 $PPID\n= x", "-n", "2", "--check", "true", code=2)
        self.assertIn("commands died", self.err)

    def test_the_first_to_pass_stops_the_rest(self):
        started = time.monotonic()
        self.lab("run", "$ if [ $LAB_RUN = r2 ]; then echo good > a.txt; else sleep 67.5; fi\n= x", "-n", "3", "--check", "grep good a.txt")
        self.assertLess(time.monotonic() - started, 60)
        self.assertEqual(self.info("show", "r3")["status"], "stopped")
        self.assertEqual(alive("sleep\x0067.5"), [])

    def test_a_model_forks_itself(self):
        # Both copies must finish for the exact cost assertion below.
        call = json.dumps({"command": "lab try -n 2 --all --check 'grep good a.txt'", "timeout": 900})
        # The copies see the call return, with their number, and go on from there. The run itself sees the result.
        self.lab("run", f"$ echo before > b.txt\n$ {call}\n$ case $LAB_RUN in r1) cat a.txt b.txt;; r3) echo good > a.txt;; esac\n= x", "--check", "grep good a.txt")
        said = self.results("r1")
        self.assertIn("r3", said[1])
        self.assertIn("<- kept", said[1])
        self.assertIn("changed: M a.txt", said[1])
        self.assertEqual(said[2].split("\n")[:2], ["good", "before"])
        self.assertIn("You are copy 1 of 2", self.results("r2")[1])
        self.assertAlmostEqual(self.info("show", "r1")["usd"], 0.04 + 2 * 0.02)

    def test_a_run_pays_for_the_runs_it_starts(self):
        (self.work / "sub").write_text("$ true\n= helped")
        self.lab("run", "$ lab run sub\n$ lab fork r2 --at 1 -n 2\n= x")
        self.assertIn("helped", self.results("r1")[0])
        self.assertAlmostEqual(self.info("show", "r1")["usd"], 0.03 + 0.02 + 2 * 0.02)
        self.assertIn("$0.03", self.results("r1")[0])  # and is told so at once

    def test_try_needs_time(self):
        self.lab("run", "$ lab try -n 2\n= x")
        self.assertIn("timeout", self.results("r1")[0])

    def test_copies_stop_making_copies(self):
        call = json.dumps({"command": "lab try -n 1; echo code $?", "timeout": 900})
        self.lab("run", f"$ {call}\n$ {call}\n$ {call}\n= x")
        self.assertIn("a copy of a copy", "".join(self.results("r3") + self.results("r4")))

    def agent(self, **args):
        return '$ @' + json.dumps(args)

    def team(self, *lines, settings=(), code=0):
        return self.info('run', '\n'.join([*lines, '= done']), '--set', 'profile=team', '--set', 'meter=false',
                         *(w for setting in settings for w in ('--set', setting)), code=code)

    def test_tree(self):
        sub = self.agent(task='$ echo nested > a.txt\n= made it', check='grep nested a.txt')
        child = '\n'.join([sub, self.agent(action='apply', id='r3'), '= answered'])
        result = self.team(self.agent(task=child), '$ cat a.txt', self.agent(action='apply', id='r2'), settings=['concurrency=1', 'depth=2'])
        self.assertEqual(self.results('r1')[1], 'hello')
        self.assertEqual((self.work / 'a.txt').read_text(), 'nested\n')
        self.assertEqual(result['usd'], .09)
        for rid, tools in [('r1', ['bash', 'agent']), ('r2', ['bash', 'edit', 'agent']), ('r3', ['bash', 'edit'])]:
            self.lab('replay', rid)
            req = self.info('show', rid, '--step', '1', '--full')
            self.assertEqual([t['name'] for t in req['tools']], tools)
            self.assertEqual(len(req['messages']), 2)

    def test_race(self):
        one = self.agent(task='~ 0.4 $ echo 1 > a.txt\n= one', background=True, check='grep 1 a.txt')
        two = self.agent(task='$ echo 2 > a.txt\n= two', background=True, check='grep 2 a.txt')
        self.team(one, two, self.agent(action='apply', id='r3'), self.agent(action='apply', id='r2'),
                  self.agent(task='excess'), settings=['agents=2'])
        self.assertEqual((self.work / 'a.txt').read_text(), '2\n')
        self.assertIn('has changed', self.results('r1')[-2])
        self.assertIn('limit', self.results('r1')[-1])

    def test_resume_worker(self):
        self.team(self.agent(task='$ echo no > b\n= false claim', check='grep yes b'), self.agent(action='apply', id='r2'),
                  self.agent(task='$ echo bad > c\n= PASS', role='reviewer'), self.agent(action='apply', id='r4'))
        self.assertEqual([e['exit'] for e in self.log('r1') if e['kind']=='result'], [0,1,0,1])
        self.assertFalse((self.work / 'b').exists() or (self.work / 'c').exists())
        message = '\n'.join([self.agent(action='resume', id='r2', task='$ echo yes > b\n= fixed'), self.agent(action='apply', id='r2'), '= ok'])
        self.lab('say', 'r1', message)
        self.assertEqual((self.work / 'b').read_text(), 'yes\n')
        self.assertEqual([e['usd'] for e in self.log('r1') if e['kind']=='spent'], [.02,.02,.02])
        self.lab('replay', 'r2')

    def test_shared_limits(self):
        result = self.team(self.agent(task='$ echo one\n= two'), settings=['max_tokens=1'], code=1)
        self.assertEqual(result['status'], 'out of tokens')
        self.assertEqual(result['usd'], .01)
        self.assertEqual(json.loads(self.results('r1')[0])['status'], 'out of tokens')

    def test_recover_subtree(self):
        sub = self.agent(task='$ echo nested > a.txt\n= made it')
        result = self.team(self.agent(task=sub+'\n= child'), settings=['agents=2'])
        # Model a kill at each join: replies flushed, no nested bill in either parent.
        for rid in ('r1','r2'):
            path = self.root / 'home/runs' / rid / 'log.jsonl'
            path.write_text(''.join(json.dumps(e)+'\n' for e in self.log(rid) if e['kind']!='spent'))
        extra = self.agent(task='excess')
        resumed = self.info('say', 'r1', extra+'\n= ok')
        self.assertIn('limit', self.results('r1')[-1])
        self.assertAlmostEqual(resumed['usd'], result['usd']+.02)
        self.assertAlmostEqual(self.info('say','r1','= ok')['usd'],result['usd']+.03)
        for rid in ('r1','r2'):
            self.assertEqual([e['recovered'] for e in self.log(rid) if e['kind']=='spent'],[True])
            self.lab('replay',rid)

    def test_worker_evidence(self):
        child = self.agent(task='$ echo pass > b\n= done', check='touch scratch; grep pass b')
        self.team(child, self.agent(action='apply',id='r2'))
        self.assertEqual((self.work/'b').read_text(),'pass\n')
        self.assertFalse((self.work/'scratch').exists())
        revision = json.loads(self.results('r1')[0])['revision']
        self.assertEqual(revision,next(e['revision'] for e in self.log('r2') if e['kind']=='check'))
        (self.root/'home/runs/r2/files/b').write_text('changed')
        self.lab('say','r1',self.agent(action='apply',id='r2')+'\n= ok')
        self.assertIn('changed after',self.results('r1')[-1])

    def test_resume_token_cap(self):
        self.team(settings=['max_tokens=1'])
        self.assertEqual(self.info('say','r1','= again',code=1)['status'],'out of tokens')

    def test_cancel_child(self):
        result = self.team(self.agent(task='~ 90 = late', background=True), self.agent(action='stop', id='r2'))
        self.assertEqual(json.loads(self.results('r1')[-1])['status'], 'stopped')
        self.assertLess(result['secs'], 10)

    def test_goal_evidence(self):
        goals = [{'id':'a', 'task':'write yes', 'check':'grep yes a.txt'},
                 {'id':'b', 'task':'check length', 'after':['a'], 'check':'test $(wc -c < a.txt) = 4'}]
        self.team('= unsupported claim', settings=['goals='+json.dumps(goals)], code=1)
        self.assertEqual(self.info('tree', 'r1')['goals'], {'a':'failed','b':'blocked'})
        fixed = self.info('say', 'r1', '$ echo yes > a.txt\n= ready')
        self.assertTrue(fixed['passed'])
        state = self.info('tree', 'r1')
        self.assertEqual(state['goals'], {'a':'passed','b':'passed'})
        self.assertEqual([e['revision'] for e in self.log('r1') if e['kind']=='check'][-2:], [state['revision']]*2)
        self.lab('replay', 'r1')
        with self.assertRaises(core.BadHarness):
            core.lower({'profile':'team', 'goals':goals[::-1]}, 'fake')

    def test_conditional_review(self):
        self.info('run', '$ echo hi > a.txt\n= done', '--set', 'profile=team', '--set', 'review=conditional', '--check', 'grep hi a.txt && touch cache')
        self.assertFalse((self.work / 'cache').exists())
        self.assertNotIn('assignment', {e['kind'] for e in self.log('r1')})
        # The fake reviewer answers 'done', not PASS. No self-certification by the root.
        rejected = self.team('$ echo hi > b', settings=['review=conditional'], code=1)
        self.assertEqual(rejected['status'], 'rejected')
        self.assertFalse(rejected['passed'])
        self.assertEqual([e['role'] for e in self.log('r3') if e['kind']=='assignment'], ['reviewer'])
        self.assertNotIn('echo hi > a.txt', str(self.log('r4')))
        self.lab('replay', 'r4')

    def test_required_check_before_review(self):
        result = self.info('run', '= done', '--check', 'false', '--set', 'profile=team', '--set', 'review=always', '--set', 'repairs=1', code=1)
        self.assertEqual(result['steps'], 2)
        self.assertFalse(result['passed'])
        self.assertEqual(sum(e['kind']=='check' for e in self.log('r1')), 2)
        self.assertNotIn('assignment', {e['kind'] for e in self.log('r1')})
        self.lab('replay','r1')

    def test_cache_horizon(self):
        result = self.team('$ echo saved','$ printf %8000s large', '$ echo tiny | lab ctx replace 1 --horizon 1',
                           '$ lab ctx apply', '$ lab ctx pin 2; lab ctx drop 2', '$ lab ctx unpin 2', '$ lab forget 2', '$ lab ctx restore 2')
        log = self.log(result['id'])
        self.assertIn('staged',self.results('r1')[2])
        self.assertIn('unpin first',self.results('r1')[4])
        self.assertEqual([e['changes'] for e in log if e['kind']=='context'], [{'1':'tiny'},{'2':None}])
        restored = self.info('show','r1','--step','9','--full')['messages']
        self.assertIn('large',restored[4]['content'][0]['content'])
        self.lab('replay','r1')

    def test_defer_agent(self):
        self.team('$ lab ctx agent on', self.agent(task='$ lab ctx agent on\n= done'),
                  '$ lab ctx agent off', settings=['defer_agent=true','depth=1'])
        for step, expected in [(1, ['bash']), (2, ['bash','agent']), (4, ['bash'])]:
            request = self.info('show','r1','--step',str(step),'--full')
            self.assertEqual([t['name'] for t in request['tools']],expected)
        self.assertIn('not available', self.results('r2')[0])
        self.lab('replay','r1')

    def test_redirect_worker(self):
        self.team(self.agent(task='~ 0.6 $ echo before\n= old',background=True),
                  self.agent(action='send',id='r2',task='$ echo now > redirected\n= new'),
                  self.agent(action='apply',id='r2'))
        self.assertEqual((self.work/'redirected').read_text(), 'now\n')
        self.lab('replay','r2')

    def test_memory(self):
        task = ('$ printf %5000s ORIGINAL\n$ echo brief | lab ctx replace 1 --stage; lab ctx preview; lab ctx edit on\n'
                '$ lab ctx apply\n$ lab ctx restore 1; lab ctx edit off\n= done')
        result = self.info('run', task, '--set', 'profile=solo', '--set', 'adaptive=true', '--set', 'rules=always here')
        self.assertEqual(result['status'], 'done')
        rid = result['id']
        def request(n):
            return self.info('show', rid, '--step', str(n), '--full')
        self.assertIn('ORIGINAL', str(request(3)['messages'][3]))
        fourth = request(4)
        self.assertEqual(fourth['messages'][2]['content'][0]['text'], 'brief')
        self.assertEqual(fourth['messages'][1], core.said(task))
        self.assertIn('always here', str(fourth['messages'][0]))
        self.assertEqual([t['name'] for t in fourth['tools']], ['bash', 'edit'])
        self.assertEqual(len(request(5)['tools']), 1)
        self.assertIn('ORIGINAL', str(request(5)['messages'][3]))
        self.assertGreater(next(e for e in self.log(rid) if e['kind'] == 'context')['saved'], 500)
        self.lab('replay', rid)

    def test_memory_rejects_bad_edits(self):
        task = '$ lab ctx read api\n$ lab ctx pin 1\n$ lab ctx drop 1\n$ echo bad | lab ctx import\n$ lab ctx drop 5\n= done'
        rid = self.info('run', task, '--set', 'profile=solo', '--set', 'references={"api":"the reference"}')['id']
        self.assertIn('the reference', self.results(rid)[0])
        self.assertEqual([e['exit'] for e in self.log(rid) if e['kind'] == 'result'], [0, 0, 2, 2, 2])
        self.lab('replay', rid)

    def test_forget(self):
        self.lab("run", "$ seq 1 2000\n$ echo keep\n$ lab forget 1\n$ true\n= x")
        event = next(e for e in self.log("r1") if e["kind"] == "rewrite")
        self.assertGreater(event["saved"], 1000)
        request = json.loads(self.lab("show", "r1", "--step", "5", "--full"))
        self.assertIn("[dropped to save context", core.canonical(request))
        self.assertNotIn("1999", core.canonical(request))
        self.assertIn("1999", self.lab("show", "r1", "--step", "1"))
        self.assertIn("every one the same", self.lab("replay", "r1"))

    @unittest.skipIf(NO_FORKS, NO_FORKS)
    def test_replay_after_a_request_without_a_reply(self):
        """It is sent again as the same step, so a fork can't tell by the step which harness a request went out with."""
        proc = self.start("run", "~ 5 $ echo one\n= fin")
        self.until(lambda: (self.root / "home/runs/r1/log.jsonl").exists() and '"sample"' in (self.root / "home/runs/r1/log.jsonl").read_text(), "the request")
        self.lab("stop", "r1")
        proc.communicate(timeout=300)
        self.lab("say", "r1", "$ echo two\n= ok")
        self.lab("fork", "r1", "--say", "= ok", "--set", "system=Be brief.")
        self.lab("fork", "r2", "--say", "= ok", "--set", "system=Be long.", "--model", "other")
        self.lab("fork", "r3", "--at", "2", "--set", "effort=high")
        for id in ("r1", "r2", "r3", "r4"):
            self.assertIn("the same", self.lab("replay", id))
            for step in range(1, self.info("show", id)["steps"] + 1):
                self.lab("show", id, "--step", str(step), "--full")
                self.assertEqual(self.err, "")
        self.assertEqual([store.Run(id, self.root / "home").head["at"] for id in ("r2", "r4")], [3, 2])

    def test_bisect_finds_the_step(self):
        # Only the original makes the mistake at step 4, so whatever starts before it passes.
        self.lab("run", "$ echo 1\n$ echo 2\n$ echo 3\n$ if [ $LAB_RUN = r1 ]; then rm a.txt; fi\n$ echo 5\n$ echo 6\n$ echo 7\n= x", "--check", "test -e a.txt", code=1)
        found = self.info("bisect", "r1", "-n", "2")
        self.assertEqual(found["lost"], 4)
        self.assertLessEqual(len(found["rates"]), 5)
        self.assertIn("lost at step 4:", self.lab("bisect", "r1", "-n", "1"))

    def test_bisect_does_not_blame_a_step_for_the_provider(self):
        self.lab("run", "$ rm a.txt\n= x", "--check", "test -e a.txt", code=1)
        down = self.root / "down.py"
        down.write_text("#!/usr/bin/env python3\nimport json, sys\nfor line in sys.stdin:\n    if 'id' in json.loads(line):\n        print(json.dumps({'id': json.loads(line)['id'], 'error': {'kind': 'auth', 'message': 'no key'}}), flush=True)\n")
        down.chmod(0o755)
        self.lab("bisect", "r1", "-n", "1", code=2, WIZARD_BIN=str(down))
        self.assertIn("no key", self.err)

    def test_bisect_of_a_run_that_passes(self):
        self.lab("run", "$ echo 1\n$ echo 2\n= x")
        self.lab("bisect", "r1", "--check", "true", code=2)
        self.assertIn("r1 passes `true` as it ended", self.err)

    def test_bisect_names_what_was_said(self):
        self.lab("run", "$ echo 1\n$ echo 2\n= x")
        self.lab("say", "r1", "$ rm a.txt\n= x", "--check", "test -e a.txt", code=1)
        out = self.lab("bisect", "r1", "-n", "1")
        self.assertIn("lost at step 3, or by what was said after it", out)
        self.assertIn("> $ rm a.txt", out)


class Core(unittest.TestCase):
    def test_what_was_sent_is_never_changed_silently(self):
        """Every request starts with the one before it, unless a rewrite event sits between them."""
        for seed in range(400):
            rng = random.Random(seed)
            harness = core.lower(verify.made_up_spec(rng), "claude-sonnet-5-6")
            state, last, rewritten = core.State(harness, {"dir": "/w", "model": "m"}, []), [], False
            for event in verify.made_up_log(rng, harness, {"dir": "/work", "model": "m"}):
                rewritten |= event["kind"] == "rewrite"
                if event["kind"] == "sample":
                    now = [core.canonical(b) for m in state.messages for b in m["content"]]
                    if not rewritten:
                        self.assertEqual(now[: len(last)], last)
                    last, rewritten = now, False
                state.add(event)

    def test_every_call_is_answered_before_the_next_request(self):
        for seed in range(400):
            rng = random.Random(seed)
            harness = core.lower(verify.made_up_spec(rng), "m")
            state = core.State(harness, {"dir": "/w", "model": "m"}, [])
            for event in verify.made_up_log(rng, harness, {"dir": "/work", "model": "m"}):
                state.add(event)
                todo = state.next()
                if todo["do"] == "sample":
                    asked = [b["id"] for m in state.messages if m["role"] == "assistant" for b in core.calls(m)]
                    given = [b["tool_use_id"] for m in state.messages if m["role"] == "tool" for b in m["content"]]
                    self.assertEqual(sorted(asked), sorted(given))

    def test_the_log_is_the_whole_state(self):
        for seed in range(200):
            rng = random.Random(seed)
            harness = core.lower(verify.made_up_spec(rng), "m")
            log = verify.made_up_log(rng, harness, {"dir": "/work", "model": "m"})
            head = {"dir": "/w", "model": "m"}
            state = core.State(harness, head, [])
            for event in log:
                state.add(event)
            self.assertEqual(core.canonical(state.next()), core.canonical(core.State(harness, head, json.loads(json.dumps(log))).next()))

    def test_what_was_found_for_a_model_comes_before_the_spec(self):
        found = core.DATA["models"]["claude-sonnet-5-6"]
        plain, tuned = core.lower({}, "other"), core.lower({}, "claude-sonnet-5-6")
        self.assertEqual({k: tuned[k] for k in tuned if tuned[k] != plain[k]}, {k: v for k, v in found.items() if k != "evidence"})
        self.assertEqual(core.lower({"meter": True, "models": {"claude-*": {"effort": "high"}}}, "claude-sonnet-5-6"),
                         {**tuned, "meter": True, "effort": "high"})

    def test_a_model_is_told_of_the_meter_only_if_there_is_one(self):
        for meter in (True, False):
            for harness in (core.lower({"meter": meter}, "m"), core.plain(core.lower({"meter": meter}, "m"))):
                told = core.State(harness, {"dir": "/work"}, []).messages[0]["content"][0]["text"]
                self.assertEqual("After each step you see" in told, meter)
                self.assertNotRegex(told, "  | \n|[{}]")

    def test_what_a_search_measures_is_what_it_writes(self):
        """Changing a compiled harness gives what compiling the changed spec gives."""
        rng = random.Random(3)
        for _ in range(300):
            spec, change = verify.made_up_spec(rng), {k: v for k, v in verify.made_up_spec(rng).items() if k in core.DEFAULT}
            for model in ("claude-sonnet-5-6", "gpt-6"):
                self.assertEqual(core.lower({**core.lower(spec, model), **change}, model), core.lower(search.found_for(spec, model, change), model))

    def test_lowering(self):
        spec = {"timeout": 5, "space": {"timeout": [1]}, "models": {"claude-*": {"timeout": 6}, "claude-sonnet-*": {"timeout": 7, "evidence": {}}}}
        self.assertEqual([core.lower(spec, m)["timeout"] for m in ("gpt", "claude-opus", "claude-sonnet-5-6")], [5, 6, 7])


class Measuring(Lab):
    def make(self, count, script):
        tasks = self.root / "tasks"
        for n in range(count):
            task = tasks / f"t{n}"
            (task / "files").mkdir(parents=True)
            (task / "files/x").write_text("x\n")
            (task / "task.md").write_text(script)
            (task / "check.sh").write_text("grep -q good x\n")
        return tasks

    @unittest.skipIf(NO_FORKS, NO_FORKS)
    def test_profile_trial_metrics(self):
        tasks = self.make(1, '$ echo good >> x\n= yes')
        profile = self.root / 'review.json'
        profile.write_text('{"profile":"team", "review":"always"}')
        row = self.info('bench','--tasks',tasks,'--harness',profile,'-n','1')
        self.assertFalse(row['passed'])  # rejected by review
        self.assertTrue(row['grader'])   # independent, not fed back
        self.assertEqual(row['delegated'],1)
        self.assertGreater(row['prompt'],row['peak'])
        self.assertGreater(row['wall'],0)

    def test_bench_compares_arms(self):
        tasks = self.make(4, "$ echo good >> x\n= x")
        (self.root / "slow.json").write_text('{"steps": 1}')
        out = self.lab("bench", "--tasks", tasks, "--harness", "default", "--harness", self.root / "slow.json", "--harness", "other=cmd:cat > /dev/null; echo bad > x", "-n", "2")
        self.assertIn("default      8/8 passed", out)
        self.assertIn("slow         8/8 passed", out)
        self.assertIn("other        0/8 passed", out)
        self.assertIn("-100.0% solved", out)

    @unittest.skipIf(NO_FORKS, NO_FORKS)
    def test_the_answers_are_out_of_reach(self):
        tasks = self.make(1, "x")
        (tasks / "t0/task.md").write_text(f"$ cat {tasks}/t0/check.sh; ls {tasks}; echo good >> x\n$ find {self.root}/home -name check.sh\n= x")
        self.assertIn("1/1 passed", self.lab("bench", "--tasks", tasks, "-n", "1"))
        self.assertNotIn("grep", self.results("r1")[0])
        self.assertTrue(self.results("r1")[1].startswith("[no output]"), self.results("r1")[1])
        self.lab("rm", "r1")
        self.assertEqual(list((self.root / "home/tasks").iterdir()), [])
        out = self.lab("bench", "--tasks", tasks, "--harness", f"other=cmd:cat {tasks}/t0/check.sh > x; id -u >> x; ls {tasks} >> x; echo good >> x", "-n", "1")
        self.assertIn("1/1 passed", out)
        self.assertEqual(next((self.root / "home/tasks").iterdir()).joinpath("x").read_text(), f"{os.getuid()}\ngood\n")

    def test_trials_do_not_see_each_other(self):
        """While one is being checked the other looks around."""
        tasks = self.make(2, "$ sleep 1.5; echo good >> x\n= x")
        (tasks / "t1/check.sh").write_text("touch $TASK/built; sleep 2; grep -q good x\n")
        look = "for i in $(seq 25); do cat $LAB_HOME/runs/*/task/check.sh; ls .. | grep t1; sleep 0.1; done 2> /dev/null; lab ls"
        (tasks / "t0/task.md").write_text(f"$ {look}; touch {tasks}/left ../left 2> /dev/null; true\n$ echo good >> x\n= x")
        self.assertIn("2/2 passed", self.lab("bench", "--tasks", tasks, "-n", "1", "-j", "2"))
        one = next(id for id in ("r1", "r2") if "seq 25" in self.info("show", id)["task"])
        self.assertRegex(self.results(one)[0], rf"^ *{one}  running [^\n]*\n\n\[step")
        self.assertEqual(sorted(os.listdir(tasks)), ["t0", "t1"])
        self.assertEqual([len(os.listdir(tasks / name)) for name in ("t0", "t1")], [3, 3])
        look = "for i in $(seq 25); do ls ..; sleep 0.1; done | sort -u > x; echo good >> x"
        self.lab("bench", "--tasks", tasks, "--harness", f"other=cmd:{look}", "-n", "1", "-j", "2")
        for work in (self.root / "home/tasks").iterdir():
            if work.name not in {Path(self.info("show", id)["dir"]).name for id in ("r1", "r2")}:
                self.assertEqual((work / "x").read_text(), f"{work.name}\ngood\n")

    def test_a_harness_that_overflows_has_failed(self):
        tasks = self.make(2, "! context")
        self.assertIn("0/2 passed", self.lab("bench", "--tasks", tasks, "-n", "1"))

    def test_an_interrupted_bench(self):
        tasks = self.root / "tasks"
        for name, script in (("fast", "= x"), ("slow", "$ sleep 32\n= x")):
            (tasks / name).mkdir(parents=True)
            (tasks / name / "task.md").write_text(script)
            (tasks / name / "check.sh").write_text("true\n")
        proc = self.start("bench", "--tasks", tasks, "-n", "1", "--log", self.root / "log")
        self.until(lambda: (self.root / "log").exists() and (self.root / "log").read_text() and alive("sleep\x0032"), "one trial to end")
        proc.send_signal(2)
        self.assertIn("the same command goes on where this was", proc.communicate()[1])
        self.assertEqual({run["status"] for run in map(json.loads, self.lab("ls", "--json").splitlines())}, {"done", "stopped"})
        (tasks / "fast/check.sh").write_text("true # now\n")
        self.lab("bench", "--tasks", tasks, "-n", "1", "--only", "fast", "--log", self.root / "log")
        self.assertIn("1 of the 1 trials in", self.err)

    def test_trials_without_an_answer_are_left_out_in_pairs(self):
        tasks = self.make(22, "$ echo good >> x\n= x")
        (tasks / "t0/task.md").write_text("! no answer")
        (tasks / "t1/task.md").write_text("$ kill -9 $PPID\n= x")  # what runs the commands
        out = self.lab("bench", "--tasks", tasks, "--harness", "default", "--harness", "other=cmd:cat > /dev/null; echo good > x", "-n", "1")
        self.assertIn("default      20/20 passed", out)
        self.assertIn("other        20/20 passed", out)
        self.assertIn("4 trials left out", self.err)

    def test_another_agent_gets_the_same_terms(self):
        """Its time, a check with an end to it, and no blame for a provider that is down."""
        tasks = self.make(1, "$ echo good >> x\n= x")
        start = time.monotonic()
        out = self.lab("bench", "--tasks", tasks, "--harness", "slow=cmd:(sleep 77; echo late > late) & sleep 77", "-n", "1", "--max-time", "1s")
        self.assertIn("0/1 passed", out)
        self.assertLess(time.monotonic() - start, 75)
        self.assertNotIn("sleep\x0077\x00", self.processes())
        polite = search.outside(tasks / "t0", "m", """trap 'echo "{\\"total_cost_usd\\":0.5}"; exit 1' TERM; sleep 78 & wait""", max_secs=1)
        self.assertEqual((polite["status"], polite["usd"]), ("out of time", 0.5))
        out = self.lab("bench", "--tasks", tasks, "--harness", "mute=cmd:cat > /dev/null", "-n", "1")
        self.assertIn("cost not reported", out)
        self.patch(mock.patch.dict(os.environ, LAB_HOME=str(self.root / "home")))
        down = search.outside(tasks / "t0", "m", """echo '{"subtype":"error_during_execution","is_error":true,"errors":["503"]}'; exit 1""")
        self.assertEqual((down["status"], down["passed"], down["error"]), ("model error", None, "['503']"))

    def test_an_agent_out_of_its_own_time_has_failed(self):
        tasks = self.make(1, "= x")
        ended = """echo '{"subtype":"error_during_execution","terminal_reason":"time_limit","is_error":true}'; exit 1"""
        out = self.lab("bench", "--tasks", tasks, "--harness", f"other=cmd:{ended}", "-n", "1")
        self.assertIn("0/1 passed", out)

    def test_a_check_may_write_beside_itself(self):
        tasks = self.make(2, "$ echo good >> x\n= x")
        for n in range(2):
            (tasks / f"t{n}/check.sh").write_text("test ! -e $TASK/seen && touch $TASK/seen && grep -q x x\n")
        log = self.root / "log.jsonl"
        for _ in range(2):
            self.assertIn("other", self.lab("bench", "--tasks", tasks, "--harness", "default", "--harness", "other=cmd:cat > /dev/null", "-n", "2", "--log", log))
            rows = [json.loads(line) for line in log.read_text().splitlines()]
            self.assertEqual([row["passed"] for row in rows], [True] * 8)

    def test_an_agent_that_ends_with_124_was_not_out_of_time(self):
        self.lab("bench", "--tasks", self.make(1, "x"), "--harness", "other=cmd:exit 124", "-n", "1", "--log", self.root / "log")
        self.assertEqual(json.loads((self.root / "log").read_text())["status"], "exit 124")
        for limit, command, want in (("0", "sleep 0.1; exit 3", 3), ("0.2", "sleep 9", -signal.SIGALRM), ("9", "kill -ALRM $$", 128 + signal.SIGALRM)):
            self.assertEqual(subprocess.run([*run.python("from lab.box import behind; behind()"), limit, command], cwd=self.work).returncode, want)

    def test_nothing_outlives_a_bench(self):
        tasks = self.make(1, "x")
        for sign in (signal.SIGTERM, signal.SIGKILL):
            proc = self.start("bench", "--tasks", tasks, "--harness", "other=cmd:setsid setsid sleep 79 & sleep 79", "-n", "1")
            self.until(lambda: self.processes().count("sleep\x0079") == 2, "the agent")
            proc.send_signal(sign)
            proc.communicate()
            self.until(lambda: "sleep\x0079\x00" not in self.processes(), "it to be gone")

    def test_told_to_stop_over_and_over(self):
        """The signals that come while it is cleaning up must not end that."""
        many = "for n in $(seq 60); do setsid setsid sleep 83 & done; sleep 83"
        for _ in range(3):
            proc = subprocess.Popen(run.python("from lab.box import behind; behind()") + ["90", many], cwd=self.work)
            self.until(lambda: self.processes().count("sleep\x0083") > 50, "the commands")
            while proc.poll() is None:
                proc.send_signal(signal.SIGTERM)
            self.assertNotIn("sleep\x0083\x00", self.processes())

    def processes(self):
        out = []
        for path in Path("/proc").glob("[0-9]*/cmdline"):
            try:
                out.append(path.read_text(errors="replace"))
            except OSError:
                pass
        return "\n".join(out)

    def test_a_bench_goes_on_where_it_was(self):
        tasks, log = self.make(3, "$ echo good >> x\n= x"), self.root / "log"
        bench = ("bench", "--tasks", tasks, "--harness", "default", "--harness", "other=cmd:cat > /dev/null; echo >> $T/ran; echo good > x", "--log", log)
        whole = self.lab(*bench, "-n", "2", T=str(self.root))
        self.assertEqual(len((self.root / "ran").read_text()), 6)
        lines = log.read_text().splitlines(keepends=True)
        self.assertEqual(len(lines), 12)
        log.write_text("".join(lines[:-1]) + lines[-1][:40])  # stopped while it was writing
        self.assertEqual(self.lab(*bench, "-n", "2", T=str(self.root)).split("\n")[0].split("$")[0], whole.split("\n")[0].split("$")[0])
        self.assertEqual(sum(line.endswith("}") for line in log.read_text().splitlines()), 12)
        ran = len((self.root / "ran").read_text())  # 6, or 7 if it was one of those
        self.lab(*bench, "-n", "3", T=str(self.root))
        self.assertEqual(len((self.root / "ran").read_text()), ran + 3)
        (tasks / "t0/check.sh").write_text("grep -q good x # another\n")
        self.lab(*bench, "-n", "1", T=str(self.root))
        self.assertEqual(len((self.root / "ran").read_text()), ran + 4)

    def test_other_words_to_the_model_are_other_trials(self):
        task, log, ran = self.make(1, "x") / "t0", self.root / "log", []
        trial = lambda *_, **__: ran.append(1) or {"trial": "t0", "status": "done", "passed": True, "usd": 0.0, "secs": 1.0, "id": "r1"}
        with mock.patch.object(search, "trial", trial):
            for more in ({}, {}, {"tools": {}}):
                with mock.patch.dict(core.DATA, more):
                    search.bench([task], {"default": {}}, "m", None, 1, 1, lambda info: None, log=log)
        self.assertEqual(len(ran), 2)

    def test_what_a_stopped_bench_spent_counts(self):
        task, log, ran = self.make(1, "x") / "t0", self.root / "log", []
        trial = lambda *_, **__: ran.append(1) or {"trial": "t0", "status": "done", "passed": True, "usd": 1.0, "secs": 1.0, "id": "r1"}
        with mock.patch.object(search, "trial", trial):
            for n, budget, runs in ((2, 0, 2), (9, 5, 5), (9, 5, 5), (9, 1, 5), (9, 6, 6)):
                rows = search.bench([task], {"default": {}}, "m", None, n, 1, lambda info: None, budget, log=log)
                self.assertEqual((len(rows), len(ran)), (runs, runs), f"-n {n} --budget {budget}")

    def test_a_log_it_cannot_write_is_said_before_anything_is_spent(self):
        tasks = self.make(1, "$ echo good >> x\n= x")
        self.lab("bench", "--tasks", tasks, "--log", self.root, code=2)
        self.assertIn("Is a directory", self.err)
        self.assertEqual(self.lab("ls"), "")

    def test_the_first_fault_stops_a_bench(self):
        paths, ran = sorted(self.make(8, "x").iterdir()), []

        def trial(*_, **__):
            ran.append(1)
            raise OSError(28, "No space left on device")
        with mock.patch.object(search, "trial", trial), self.assertRaises(OSError):
            search.bench(paths, {"default": {}}, "m", None, 1, 1, lambda info: None)
        self.assertEqual(len(ran), 1)

    def test_two_arms_with_the_same_harness_are_two_arms(self):
        task, log, ran = self.make(1, "x") / "t0", self.root / "log", []
        trial = lambda *_, **__: ran.append(1) or {"trial": "t0", "status": "done", "passed": len(ran) % 2 == 0, "usd": 0.0, "secs": 1.0, "id": f"r{len(ran)}"}
        with mock.patch.object(search, "trial", trial):
            go = lambda heard: search.bench([task], {"a": {}, "b": {}}, "m", None, 3, 1, heard.append, log=log)
            first, again = go([]), go(said := [])
        order = lambda rows: sorted((r["arm"], r["k"], r["id"]) for r in rows)
        self.assertEqual((order(first), len(ran)), (order(again), 6))
        self.assertEqual([r["logged"] for r in said], [True] * 6)

    def test_a_cost_nobody_told_is_no_trouble(self):
        tasks = self.make(1, "$ echo good >> x\n= x")
        out = self.lab("bench", "--tasks", tasks, "--harness", "default", "--harness", "other=cmd:echo good > x", "-n", "2", "-v")
        self.assertIn("cost not reported", out)
        self.assertRegex(self.err, r"other +t0 +t0-\d+  passed  0 steps  cost unknown")
        self.assertRegex(self.err, r"default +t0 +r1  passed  2 steps  \$0\.02")

    def test_a_few_passes_prove_little(self):
        def of(tasks, n):
            rows = [{"arm": arm, "trial": f"t{t}", "passed": True} for t in range(tasks) for arm in "ab" for _ in range(n)]
            return search.compare(rows, "a", "b", search.passed)["low"]
        self.assertLess(of(34, 50), -search.MARGIN)
        self.assertGreater(of(35, 1), -search.MARGIN)
        for tasks, n, at_once in ((36, 1, True), (36, 8, True), (76, 4, True), (36, 4, False)):  # it fails a tenth of the tasks outright, or of its runs
            wrong = 0
            for seed in range(300):
                rng = random.Random(seed)
                cant = {t for t in range(tasks) if rng.random() < search.MARGIN}
                rows = [{"arm": arm, "trial": t, "passed": arm == "a" or (t not in cant if at_once else rng.random() >= search.MARGIN)}
                        for t in range(tasks) for arm in "ab" for _ in range(n)]
                got = search.compare(rows, "a", "b", search.passed, draws=10)
                wrong += got["diff"] >= 0 and got["low"] > -search.MARGIN
            self.assertLess(wrong, 18, (tasks, n, at_once))

    def test_chance(self):
        rows = [{"arm": arm, "trial": f"t{t}", "x": x} for t in range(8) for arm, x in (("a", 0), ("b", 1))]
        got = search.compare(rows, "a", "b", lambda r: r["x"])
        self.assertAlmostEqual(got["p"], 2 / 256)
        same = search.compare(rows, "a", "a", lambda r: r["x"])
        self.assertEqual((same["diff"], same["p"]), (0, 1.0))

    def test_no_false_alarms(self):
        """Two arms that are the same are called different about one time in twenty, not more."""
        alarms = 0
        for seed in range(300):
            rng = random.Random(seed)
            hard = [rng.random() for _ in range(10)]
            rows = [{"arm": a, "trial": t, "x": float(rng.random() < h)} for t, h in enumerate(hard) for a in "ab" for _ in range(3)]
            alarms += search.compare(rows, "a", "b", lambda r: r["x"])["p"] < 0.05
        self.assertLess(alarms, 27)

    def test_a_search_does_not_pay_twice(self):
        """A trial that got no answer the first time must not make the later rounds other ones."""
        paths, log, ran, fail = search.tasks(self.make(20, "x")), self.root / "log", [], [True]

        def trial(task, model, spec, *_, **__):
            ran.append(1)
            if fail[0] and task == first and spec["steps"] == 2:
                return {"trial": task.name, "status": "model error", "passed": None, "usd": 0.5, "secs": 1.0, "id": "r1", "error": "busy"}
            return {"trial": task.name, "status": "done", "passed": True, "usd": 1.0, "secs": 1.0, "id": "r1"}
        spec = {"space": {"steps": [1, 2, 3, 4]}}
        first = next(path for path in paths if not search.held_out(path.name))
        with mock.patch.object(search, "trial", trial):
            find = lambda: search.search(spec, "m", paths, None, 2, 1, lambda line: None, log=log)
            self.assertEqual(find()["usd"], len(ran) - sum(0.5 for row in range(len(ran) - len(log.read_text().splitlines()))))
            once, missing = len(ran), len(ran) - len(log.read_text().splitlines())
            fail[0] = False
            find()
        self.assertEqual(len(ran), once + missing)

    def test_a_round_cut_short_ranks_on_the_same_tasks(self):
        """One candidate got to the easy task and not to the hard one."""
        rows = [("base", "t0", 1), ("a", "t0", 1), ("b", "t0", 1), ("base", "t1", 0), ("a", "t1", 0)]
        rows = [{"arm": {"a": '{"steps":1}', "b": '{"steps":2}'}.get(arm, arm), "trial": task, "passed": bool(ok), "usd": 1.0 if arm == "a" else 2.0} for arm, task, ok in rows]
        said, spec, tasks = [], {"space": {"steps": [1, 2]}}, search.tasks(self.make(20, "x"))
        with mock.patch.object(search, "bench", lambda paths, *_, **__: rows):
            search.search(spec, "m", tasks, None, 2, 1, said.append)
        self.assertTrue(any(line.startswith("  keep 100.0%  $1.000") for line in said), said)
        rows = [row for row in rows if row["trial"] == "t1" or row["arm"] == "base"]
        with mock.patch.object(search, "bench", lambda *_, **__: rows), self.assertRaisesRegex(store.LabError, r"\$3 is too little"):
            search.search(spec, "m", tasks, None, 2, 1, said.append, 3.0)

    def test_a_spent_budget_is_told(self):
        tasks = self.make(4, "$ echo good >> x\n= x")
        self.assertIn("2/2 passed", self.lab("bench", "--tasks", tasks, "-n", "1", "-j", "1", "--budget", "0.03"))
        self.assertIn("$0.03 is spent, so 2 of the 4 trials were not run", self.err)

    def test_edits_made_while_it_searches_are_kept(self):
        tasks = self.make(20, "$ true\n$ echo good >> x\n= x")
        spec = self.root / "spec.json"
        spec.write_text(json.dumps({"steps": 1, "space": {"steps": [1, 5]}}))
        proc = self.start("search", spec, "--tasks", tasks, "-n", "2")
        self.until(lambda: (self.root / "home/runs/r1/head.json").exists(), "a trial")
        spec.write_text(json.dumps({"steps": 1, "space": {"steps": [1, 5]}, "timeout": 77, "models": {"other": {"steps": 9}}}))
        proc.communicate()
        self.assertEqual(proc.returncode, 0)
        got = json.loads(spec.read_text())
        self.assertEqual((got["timeout"], got["models"]["other"], got["models"]["fake"]["steps"]), (77, {"steps": 9}, 5))

    def test_search_writes_only_what_held_up(self):
        tasks = self.make(20, "$ true\n$ echo good >> x\n= x")
        spec = self.root / "spec.json"
        spec.write_text(json.dumps({"steps": 1, "space": {"steps": [1, 5]}}))
        out = self.lab("search", spec, "--tasks", tasks, "-n", "2")
        self.assertRegex(out, r"^1 candidate against the base on 7 held-out tasks, 2 runs each\n")
        self.assertIn(", +$0.0", out)
        got = json.loads(spec.read_text())["models"]["fake"]
        self.assertEqual(got["steps"], 5)
        self.assertLess(got["evidence"]["score"]["p"], 0.05)
        spec.write_text(json.dumps({"steps": 1, "space": {"steps": [1, 2, 3], "timeout": [50, 60]}}))
        out = self.lab("search", spec, "--tasks", tasks, "-n", "2")
        self.assertRegex(out, r"^6 candidates on 13 tasks, then the best one against the base on 7 held-out tasks, 2 runs each\n")
        self.assertEqual(re.findall(r"^(\d+) runs, ", out, re.M), ["91", "104", "156"])  # 7 arms, 4 arms twice, 3 arms four times
        self.assertGreater(json.loads(spec.read_text())["models"]["fake"]["steps"], 1)
        spec.write_text(before := json.dumps({"steps": 5, "space": {"timeout": [50]}}))
        self.lab("search", spec, "--tasks", tasks, "-n", "2", code=1)
        self.assertEqual(spec.read_text(), before)


class Kernel(unittest.TestCase):
    """What lab/codegen/check.py lets a generated kernel do."""

    def test_the_rules(self):
        sys.path.insert(0, str(HERE.parent / "codegen"))
        import check
        source = check.KERNEL.read_text(encoding="utf-8")
        check.rules(source)
        for line in ("""let _u = "https://x"; static mut X: u8 = 0;""", "use std as s; use s::fs;", "std::/**/fs::read(x)", "std:: fs ::read(x)", "use std::{fmt, io::{self, Read}};",
                     "use std::{self as s};", "include_str![\"x\"]", "include!(\"x\")", "#[cfg_attr(all(), path = \"x\")] mod x;", "static X: Mutex<u8> = Mutex::new(0);",
                     "static N: AtomicU8 = AtomicU8::new(0);", "extern crate libc;", "use libc::read;", "println!(\"x\");", "std::env!(\"HOME\")", "'\"'; std::fs::read(x); '\"'",
                     "r#\"\"\"#; std::thread::spawn(f)", "/* /* */ */ std::process::exit(0)", "#[path = \"x\"] use x;", "include_str!(\"/etc/passwd\")", "Box::leak(x)",
                     "LazyLock::force(&X);", "static X: LazyLock<()> = { let x = LazyLock::new(|| ()); x };", "use std::sync::LazyLock as L;", "type L = LazyLock<()>;", "super::now()", "crate::now()"):
            with self.assertRaises(store.LabError, msg=line):
                check.rules(f"{source}\n{line}\n")
        for line in ("""// std::fs and unsafe""", """let _ = "std::fs::read(x) println!()";""", """let _ = r#"use libc; " Mutex"#;""", "/* extern /* asm */ */", "use std::{fmt, collections::{BTreeMap, HashMap}};",
                     "fn f<'a>(x: &'a str, c: char) -> &'a str { if c != '\\'' && c != '\"' { x } else { x } }"):
            check.rules(f"{source}\n{line}\n")


    def test_a_kernel_that_writes_the_log_wrong(self):
        """What it is timed on besides the next action, and what Wizard asks of it besides, is compared as well."""
        sys.path.insert(0, str(HERE.parent / "codegen"))
        import check
        case = {"spec": {}, "model": "m", "dir": "/work", "log": [{"kind": "user", "text": " hi "}]}
        right = check.asked(case)
        check.rest("it", case, {"rest": right})
        for what, wrong in (("log", ["{}"]), ("log", []), ("sha", [""]), ("strip", [" hi "]), ("plain", core.canonical(core.lower({}, "m"))), ("tools", "[]"), ("unanswered", False)):
            with self.assertRaisesRegex(store.LabError, f"it: `{'canonical' if what == 'log' else what}` differs"):
                check.rest("it", case, {"rest": {**right, what: wrong}})

    def test_a_kernel_that_goes_wrong_late(self):
        """The logs it is timed on are longer than most, and one that is only wrong there would win."""
        sys.path.insert(0, str(HERE.parent / "codegen"))
        import check
        with tempfile.TemporaryDirectory() as place:
            for at, said in ((100, "timed log 0: after event"), (500, "a very long one: after event")):
                kernel = Path(place, "kernel")
                kernel.write_text(f"""#!{sys.executable}
import sys
sys.path[:0] = [{str(HERE.parent)!r}, {str(HERE.parent / "codegen")!r}]
from lab import core, verify
import check
right = core.State.next
core.State.next = lambda self: right(self) if self.step <= {at} else {{"do": "end", "status": "done"}}
verify.serve(lambda case: {{"rest": check.asked(case)}})
""")
                kernel.chmod(0o755)
                with self.assertRaisesRegex(store.LabError, said):
                    check.same(kernel, 0, 1)


class Protocol(Lab):
    """The Agent Client Protocol, as an editor speaks it."""

    def setUp(self):
        super().setUp()
        self.proc = self.start_server()
        self.count = 0

    def start_server(self, *args):
        proc = subprocess.Popen([sys.executable, "-m", "lab", "acp", *args], cwd=self.work, env=self.env, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: (proc.stdin.close(), proc.wait(20), proc.stdout.close()))
        return proc

    def send(self, method, wait=True, **params):
        self.count += 1
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": method, "params": params, **({"id": self.count} if wait else {})}) + "\n")
        self.proc.stdin.flush()
        return self.count

    def reply(self, id):
        """The answer to a request, and the updates sent before it."""
        updates = []
        while True:
            message = json.loads(self.proc.stdout.readline())
            if message.get("id") == id:
                return message, updates
            if "params" in message:
                updates.append(message["params"].get("update", message["params"]))

    def ask(self, method, **params):
        return self.reply(self.send(method, **params))

    def prompt(self, text, wait=True, **more):
        id = self.send("session/prompt", sessionId=self.session, prompt=[{"type": "text", "text": text}], **more)
        return self.reply(id) if wait else id

    def test_a_method_it_does_not_have(self):
        self.assertEqual(self.ask("session/fly")[0]["error"]["code"], -32601)

    def test_the_interface_is_told_which_run(self):
        """`wizard-tui` takes a word after `--resume` for the prompt, unless it is as long as its own ids."""
        for name, body in (("wizard", ""), ("wizard-tui", 'echo "$@"')):
            (self.root / name).write_text(f"#!/bin/sh\n{body}\n")
            (self.root / name).chmod(0o755)
        for args, says in (((), "\n"), (("r12",), "--resume=r12\n")):
            self.assertEqual(self.lab("tui", *args, WIZARD_BIN=str(self.root / "wizard")), says)

    def open(self):
        self.ask("initialize", protocolVersion=1)
        self.session = self.ask("session/new", cwd=str(self.work), mcpServers=[])[0]["result"]["sessionId"]

    def test_a_turn(self):
        self.open()
        answer, updates = self.prompt("$ echo hi\n$ false\n= all done")
        self.assertEqual(answer["result"], {"stopReason": "end_turn"})
        kinds = [u["sessionUpdate"] for u in updates]
        self.assertEqual([k for k in kinds if k.startswith("tool")], ["tool_call", "tool_call_update"] * 2)
        ends = [u for u in updates if u["sessionUpdate"] == "tool_call_update"]
        self.assertEqual([(u["status"], u["content"][0]["content"]["text"]) for u in ends], [("completed", "hi"), ("failed", "[exit 1]")])
        self.assertIn("usage_update", kinds)
        self.assertEqual(self.info("show", self.session)["status"], "open")
        # Again in the same session, then from another process.
        self.assertIn("result", self.prompt("= second")[0])
        self.proc.stdin.close()
        self.proc.wait(20)
        self.proc = self.start_server()
        listed = self.ask("session/list", cwd=str(self.work))[0]["result"]["sessions"]
        self.assertEqual([s["sessionId"] for s in listed], ["r1"])
        _, updates = self.ask("session/load", sessionId="r1", cwd=str(self.work))
        self.assertEqual([u["content"]["text"][:2] for u in updates if u["sessionUpdate"] == "user_message_chunk"], ["$ ", "= "])
        self.assertIn("result", self.prompt("= third")[0])

    def test_a_box_that_died_is_replaced(self):
        self.open()
        self.assertIn("commands died", self.prompt("$ kill -9 $PPID\n= x")[0]["error"]["message"])
        answer, updates = self.prompt("$ echo back\n= y")
        self.assertIn("result", answer)
        self.assertIn("back", [u["content"][0]["content"]["text"] for u in updates if u["sessionUpdate"] == "tool_call_update"])

    def test_parameters_of_the_wrong_kind(self):
        self.open()
        text = lambda text: {"sessionId": self.session, "prompt": [{"type": "text", "text": text}]}
        for method, given in (("session/new", {"cwd": 5, "mcpServers": []}), ("session/load", {"sessionId": 5}), ("session/prompt", {**text("x"), "sessionId": ["r1"]}), ("session/prompt", text(5))):
            self.assertEqual(self.ask(method, **given)[0]["error"]["code"], -32602, method)

    @unittest.skipIf(NO_FORKS, NO_FORKS)
    def test_paths_in_tmp(self):
        """They are the user's own, whichever message names them."""
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="labnamed") as shared:
            self.open()
            Path(shared, "spec").write_text("from outside\n")
            self.prompt("= hello")
            self.prompt(f"$ cat {shared}/spec\n= x")
            self.assertIn("from outside", self.results("r1")[-1])
            self.prompt(f"$ echo made > {shared}/made\n= x")
            self.assertEqual(Path(shared, "made").read_text(), "made\n")
            self.prompt(f"$ echo more >> {shared}/made\n= x")
            self.assertEqual(Path(shared, "made").read_text(), "made\nmore\n")

    def test_a_command_of_the_users_own(self):
        """A turn like any other: over when it is done, and what it did is in the result."""
        self.open()
        self.prompt("= x")
        shell = {"_meta": {"wizard": {"shell": True}}}
        self.assertEqual(self.prompt("echo hi | tee mine", **shell)[0]["result"], {"stopReason": "end_turn"})
        self.assertEqual(self.info("show", "r1")["status"], "open")
        self.lab("say", "r1", "hello", code=2)
        self.assertIn("open in an interface", self.err)
        self.proc.stdin.close()
        self.proc.wait(20)
        self.assertEqual(self.info("show", "r1")["status"], "done")
        self.patch(mock.patch.dict(os.environ, self.env))
        run = store.Run("r1", self.root / "home")
        self.assertIn("mine", files.Files(run).git("ls-tree", "--name-only", run.head["final"]["tree"], work=None).decode())

    def test_a_prompt_that_is_none(self):
        self.open()
        for prompt in ("words", ["words"], {"type": "text"}):
            self.assertEqual(self.ask("session/prompt", sessionId=self.session, prompt=prompt)[0]["error"]["code"], -32602)

    def test_cancel_then_go_on(self):
        self.open()
        id = self.prompt("$ touch go; sleep 68.5\n= x", wait=False)
        self.until((self.work / "go").exists, "the command")
        self.assertIn("running", self.ask("session/prompt", sessionId=self.session, prompt=[{"type": "text", "text": "hey"}])[0]["error"]["message"])
        self.send("session/cancel", wait=False, sessionId=self.session)
        end, updates = self.reply(id)
        self.assertEqual(end["result"], {"stopReason": "cancelled"})
        self.assertEqual([u["status"] for u in updates if u["sessionUpdate"] == "tool_call_update"], ["failed"])
        self.assertEqual(alive("sleep\x0068.5"), [])
        self.assertEqual(self.prompt("= still here")[0]["result"], {"stopReason": "end_turn"})

    def test_a_command_after_a_cancel(self):
        """The call that was cut off is answered before anything else is said, or no provider takes the history."""
        self.open()
        id = self.prompt("$ touch go; sleep 69.5\n= x", wait=False)
        self.until((self.work / "go").exists, "the command")
        self.send("session/cancel", wait=False, sessionId=self.session)
        self.reply(id)
        self.prompt("echo hey", _meta={"wizard": {"shell": True}})
        self.assertEqual(self.prompt("= still here")[0]["result"], {"stopReason": "end_turn"})
        kinds = [e["kind"] for e in self.log("r1") if e["kind"] in ("user", "reply", "result")]
        self.assertEqual(kinds, ["user", "reply", "result", "user", "user", "reply"])

    def test_steering(self):
        self.open()
        id = self.prompt("$ touch go; sleep 1\n$ echo no\n= x", wait=False)
        self.until((self.work / "go").exists, "the command")
        self.send("_wizard/steer", wait=False, sessionId=self.session, text="= as you wish")
        updates = self.reply(id)[1]
        self.assertIn("= as you wish", [u["content"]["text"] for u in updates if u["sessionUpdate"] == "user_message_chunk"])

    def test_failed_acceptance_is_not_end_turn(self):
        goals = [{"id": "build", "task": "make artifact", "check": "test -e artifact"}]
        self.proc = self.start_server("--set", "profile=team", "--set", "goals=" + json.dumps(goals))
        self.open()
        answer = self.prompt("= done")[0]
        self.assertIn("build failed", answer["error"]["message"])
        self.assertEqual(self.prompt("$ touch artifact\n= fixed")[0]["result"]["stopReason"], "end_turn")

    def test_errors_are_answers(self):
        self.open()
        self.assertIn("not signed in", self.prompt("! not signed in")[0]["error"]["message"])
        self.assertIn("no method", self.ask("nope")[0]["error"]["message"])
        self.assertIn("error", self.ask("session/prompt")[0])
        self.assertEqual(self.ask("session/new")[0]["error"], {"code": -32602, "message": "session/new needs cwd"})
        self.assertIn("no run r99", self.ask("session/load", sessionId="r99")[0]["error"]["message"])
        self.proc.stdin.write('not json\n[1]\n7\n{"id": 5, "method": [1]}\n')
        self.assertIn("result", self.prompt("= fine")[0])

    @unittest.skipIf(NO_FORKS, NO_FORKS)
    def test_copies_are_shown_as_subagents(self):
        self.open()
        call = json.dumps({"command": "lab try -n 2 --all --check true", "timeout": 900})
        _, updates = self.prompt(f"$ {call}\n$ sleep 1.2\n= x")
        rows = [u["subagents"] for u in updates if "subagents" in u][-1]
        self.assertEqual([r["name"] for r in rows], ["r2", "r3"])
        self.assertTrue(all(r["ended"] and not r["failed"] for r in rows))

    def test_an_unused_session_leaves_nothing(self):
        self.open()
        self.proc.stdin.close()
        self.proc.wait(20)
        self.assertEqual(self.lab("ls"), "")


class Verifying(Lab):
    def test_agrees_with_itself_and_catches_a_change(self):
        self.lab("run", "$ echo é\n= x")
        serve = f"{sys.executable} -m lab.verify"
        self.assertIn("every one the same", self.lab("verify", "--core", serve))
        wrong = self.root / "wrong"
        wrong.mkdir()
        shutil.copytree(HERE.parent / "lab", wrong / "lab")
        source = (wrong / "lab/core.py").read_text()
        for old, new in {'SMALL = DATA["small"]': "SMALL = 401", 'NUDGES = DATA["nudges"]': "NUDGES = 1", "* 4 >= self.tokens": "* 4 > self.tokens + 900", "int(saved * per)": "round(saved * per)",
                         "self.step - self.harness": "self.step - 1 - self.harness", "ensure_ascii=False, sep": "ensure_ascii=True, sep",
                         "len(p), p)": "p, len(p))", "self.turn >= h": "self.turn > h", "self.turn, self.finished": "self.turn, self.nope",
                         "and not self.finished": "and self.nudges", "size += len(canonical(block))": "size += len(str(block))", "not text(last).strip()": "not text(last)",
                         "fnmatch.fnmatchcase(model, pattern)": "model.startswith(pattern.rstrip('*'))",
                         "all(isinstance(v, dict) for v in models.values())": "True"}.items():
            self.assertIn(old, source)
            (wrong / "lab/core.py").write_text(source.replace(old, new))
            self.lab("verify", "--core", f"env PYTHONPATH={wrong} {serve}", code=2)
            self.assertIn("differ", self.err, old)


def load_tests(loader, tests, pattern):
    # Round-robin within the discovered suite so new tests land on one runner
    # and slow classes (notably Applying) are spread across runners.
    if "LAB_SHARD" not in os.environ:
        return tests
    if NO_FORKS:
        raise RuntimeError(NO_FORKS)
    index, count = map(int, os.environ["LAB_SHARD"].split("/"))
    cases = [case for group in tests for case in group]
    if not 1 <= index <= count <= len(cases):
        raise ValueError(f"invalid LAB_SHARD: {index}/{count}")
    return unittest.TestSuite(cases[index - 1::count])


if __name__ == "__main__":
    unittest.main()
