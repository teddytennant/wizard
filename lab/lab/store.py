"""Runs on disk. A run is a directory: head.json (what it is), harness.json, log.jsonl (what happened), and its files.

The log is appended to and never edited, and the process writing it holds a lock on it, so a run's status is read off the
disk and cannot be stale: locked is running, an `end` event is ended, anything else died.
"""
import fcntl
import json
import os
import re
import sys
import time
from contextlib import contextmanager
from pathlib import Path

from . import core


def python(code: str) -> list:
    """A command that runs `code` with this package importable, and nothing from the directory it is started in: with `-m`, a
    project's own `lab` or `json.py` would come first."""
    return [sys.executable, "-c", f"import sys; sys.path[:sys.path[0] == ''] = [{str(Path(__file__).parent.parent)!r}]; {code}"]


def surroundings() -> dict:
    """The environment for what is started in the directory of a run. In a git hook these name the repository the hook is of, and git
    would work on that one from anywhere."""
    own = ("DIR", "WORK_TREE", "INDEX_FILE", "PREFIX", "COMMON_DIR", "OBJECT_DIRECTORY", "ALTERNATE_OBJECT_DIRECTORIES", "SHALLOW_FILE", "GRAFT_FILE", "NAMESPACE")
    return {key: value for key, value in os.environ.items() if key not in {f"GIT_{name}" for name in own}}


class LabError(Exception):
    """Something the caller has to fix. The message says what and how."""


def home() -> Path:
    """Without links in it: it is compared with the directories of runs, which have none either."""
    if os.environ.get("LAB_HOME"):
        return Path(os.environ["LAB_HOME"]).resolve()
    return Path(os.environ.get("WIZARD_HOME") or Path.home() / ".wizard").resolve() / "lab"


def clean(words: str) -> str:
    """Text as it can be written down and sent: an argument that was not UTF-8 has its odd bytes replaced."""
    return words.encode("utf-8", "replace").decode()


def write(path: Path, content: str):
    """Replace a file in one step, so a reader sees the old one or the new one."""
    temp = path.with_name(f".{path.name}.{os.getpid()}.{time.monotonic_ns()}")
    temp.write_text(content, errors="surrogateescape")
    os.replace(temp, path)


def unlock(file):
    """Closing it is not enough: a program another thread is just starting has a copy of the file until it runs, and with it the lock."""
    fcntl.flock(file, fcntl.LOCK_UN)


class Busy(LabError):
    """Another process has the run in hand."""


class Damaged(LabError):
    pass


@contextmanager
def at_work(alone=False):
    """Held by every command that may save files, so that `lab rm` knows whether one is under way that no log has yet. With `alone`, gives
    whether nobody else holds it, and until the end nobody else can."""
    home().mkdir(parents=True, exist_ok=True)
    with open(home() / "work.lock", "a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB if alone else fcntl.LOCK_SH)
        except BlockingIOError:
            alone = False
        yield alone


class Run:
    def __init__(self, id: str, root: Path = None):
        if not re.fullmatch(r"r[1-9][0-9]*", id):
            raise LabError(f"'{id}' is not a run id (they look like r12; `lab ls` lists them)")
        self.id = id
        self.path = (root or home()) / "runs" / id
        try:
            self.head = json.loads((self.path / "head.json").read_text())
            self.harness = json.loads((self.path / "harness.json").read_text())
        except FileNotFoundError:
            raise LabError(f"no run {id} (`lab ls` lists them)") from None
        except ValueError as error:
            raise Damaged(f"{self.path} is damaged ({error}), so nothing can be done with it but delete it") from None
        self.lock = None

    @classmethod
    def create(cls, head: dict, harness: dict, events=()) -> "Run":
        runs = home() / "runs"
        runs.mkdir(parents=True, exist_ok=True)
        # A number is never used twice, not even that of a run removed since: a script may still have it.
        last = home() / "last"
        n = max([number(p) for p in runs.iterdir()] + [int(last.read_text()) if last.exists() else 0]) + 1
        while True:
            path = runs / f"r{n}"
            try:
                path.mkdir()
                break
            except FileExistsError:  # another process took the number
                n += 1
        write(last, str(n))
        (path / "tmp").mkdir()
        (path / "log.jsonl").write_text("".join(json.dumps(e, ensure_ascii=False) + "\n" for e in events))
        head = {"id": path.name, "created": int(time.time()), "harness": core.sha(harness)[:12], **head}
        write(path / "harness.json", json.dumps(harness, indent=1, ensure_ascii=False) + "\n")
        write(path / "head.json", json.dumps(head, indent=1) + "\n")  # last: with it the run exists
        return cls(path.name)

    def save_harness(self):
        write(self.path / "harness.json", json.dumps(self.harness, indent=1, ensure_ascii=False) + "\n")

    def update(self, *drop, **head):
        """Change what these say, and not what another process changed since we read it."""
        now = {**json.loads((self.path / "head.json").read_text()), **head}
        for key in drop:
            now.pop(key, None)
        for key in self.head.keys() - now.keys():
            del self.head[key]
        self.head.update(now)
        write(self.path / "head.json", json.dumps(self.head, indent=1) + "\n")

    def log(self) -> list:
        return self.read()[0]

    def read(self) -> tuple:
        """The events, and how many bytes of the file they take up. What follows is a write cut short by a crash or a full disk."""
        events, whole = [], 0
        # Only a newline ends an event: text in one may have any of the other characters `splitlines` breaks at.
        for line in (self.path / "log.jsonl").read_bytes().split(b"\n")[:-1]:
            try:
                events.append(json.loads(line))
            except ValueError:
                break
            whole += len(line) + 1
        return events, whole

    def acquire(self) -> "Run":
        self.lock = open(self.path / "log.jsonl", "r+")
        for patience in range(40, -1, -1):
            try:
                fcntl.flock(self.lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:  # `running` holds it for a moment too, only to look
                if patience:
                    time.sleep(0.01)
        else:
            self.lock.close()
            self.lock = None
            raise Busy(f"{self.id} is running; `lab wait {self.id}` or `lab stop {self.id}` first")
        try:
            self.whole()
        except LabError:
            self.release()
            raise
        # Drop a half-written last line, or the next event would be glued to it.
        self.lock.truncate(self.read()[1])
        self.lock.seek(0, os.SEEK_END)
        (self.path / "stop").unlink(missing_ok=True)
        return self

    def whole(self):
        """Refuse a fork that was cut short while it was being made: files it never got would pass for files it deleted."""
        if self.half_made():
            raise LabError(f"{self.id} was cut short while it was being made, so it has only some of its files; `lab rm {self.id}` and fork again")

    def half_made(self) -> bool:
        if self.head.get("making"):  # it may have been finished since we read this
            self.head = json.loads((self.path / "head.json").read_text())
        return bool(self.head.get("making"))

    def release(self):
        if self.lock:
            unlock(self.lock)
            self.lock.close()
            self.lock = None

    def append(self, event: dict):
        self.lock.write(json.dumps(event, ensure_ascii=False) + "\n")
        self.lock.flush()

    def snaps(self):
        """Every snapshot it needs."""
        yield from (e.get("snap") for e in self.log())
        yield from (self.head.get("start"), self.head.get("final"))
        applied = self.head.get("applied")
        while applied:
            yield from (applied[key] for key in ("before", "old", "final"))
            applied = applied["prior"]

    def running(self) -> bool:
        if self.lock:
            return True
        with open(self.path / "log.jsonl") as f:
            try:
                fcntl.flock(f, fcntl.LOCK_SH | fcntl.LOCK_NB)
                unlock(f)
                return False
            except BlockingIOError:
                return True

    def leave(self, event: dict):
        """Put something where the process driving this run will find it before the next step. It stays there until it is in the log."""
        folder = self.path / "inbox"
        folder.mkdir(exist_ok=True)
        write(folder / f"{time.time_ns()}.json", json.dumps(event))

    def info(self, log=None) -> dict:
        """Everything worth a line in a listing, computed from the log."""
        log = self.log() if log is None else log
        out = {"id": self.id, "status": "died", "passed": None, "steps": 0, "usd": 0.0, "secs": 0.0,
               "model": self.head["model"], "dir": self.head["dir"], "parent": self.head.get("parent"), "task": "", "answer": "", "error": "", "copies": 0}
        for e in log:
            kind = e["kind"]
            if kind == "user":
                out["task"] = out["task"] or e["text"]
                out["passed"], out["status"], out["error"] = None, "died", ""
            elif kind == "reply":
                out["steps"] += 1
                out["usd"] += e["usd"] or 0
                out["secs"] += e["secs"]
                out["answer"] = core.text(e["message"]) or out["answer"]
            elif kind == "result":
                out["secs"] += e["secs"]
            elif kind == "spent":
                out["usd"] += e["usd"]
            elif kind == "end":
                out["status"], out["error"] = e["status"], e.get("why", "")
                if "wall" in e:
                    out["wall"] = round(out.get("wall", 0) + e["wall"], 3)
                out["copies"] = e.get("copies", 0)
                out["secs"] += e.get("secs", 0)
            elif kind == "assessment":
                out["passed"] = e["passed"]
            elif kind == "check" and "goal" not in e:
                out["passed"] = e["exit"] == 0 and out["status"] != "rejected"
        if self.running():
            out["status"] = "open" if self.head.get("session") and (not log or log[-1]["kind"] == "end") else "running"  # an interface keeps it open between turns
        elif self.half_made():
            out["status"], out["error"] = "died", "cut short while it was being made"
        # What a fork inherited was paid for once, by its parent.
        out["own_usd"] = round(out["usd"] - self.head.get("inherited_usd", 0), 6)
        out["usd"], out["secs"] = round(out["usd"], 6), round(out["secs"], 1)
        return out


def number(path: Path) -> int:
    return int(path.name[1:]) if re.fullmatch(r"r[1-9][0-9]*", path.name) else 0


def runs(after=0) -> list:
    """Every run, oldest first, or those with a number above `after`."""
    root = home() / "runs"
    found = []
    for path in sorted((p for p in root.iterdir() if number(p) > after), key=number) if root.exists() else ():
        try:
            found.append(Run(path.name))
        except Damaged as error:
            print(f"lab: {error}", file=sys.stderr)
        except LabError:  # not made yet, or removed just now
            pass
    return found
