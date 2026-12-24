"""Several continuations of one run: `try` keeps one that works, `bisect` finds the step where a run was lost."""
import os
import threading
import time
from pathlib import Path

from .files import Files
from .run import Driver, fork
from .store import LabError, Run


def together(jobs: list, limit: int = 8):
    """Run functions at once, at most `limit`, giving (index, result) as each ends. The first error is raised after all stop."""
    results, ready, gate = [], threading.Condition(), threading.Semaphore(limit)

    def work(n, job):
        with gate:
            try:
                out = (n, job(), None)
            except BaseException as error:
                out = (n, None, error)
        with ready:
            results.append(out)
            ready.notify()

    for n, job in enumerate(jobs):
        threading.Thread(target=work, args=(n, job), daemon=True).start()
    failure = None
    for _ in jobs:
        with ready:
            while not results:
                ready.wait(0.2)  # a wait with no timeout would not see Ctrl-C
            n, result, error = results.pop(0)
        if error:
            failure = failure or error
        else:
            yield n, result
    if failure:
        raise failure


class Attempts:
    """Drive several runs at once and judge each with the same command."""

    def __init__(self, runs: list, source, check: str, listen=None):
        self.runs, self.check, self.live = runs, check, {}
        self.source, self.listen = source, listen or (lambda run, event: None)
        self.over = False

    def one(self, run: Run) -> dict:
        if self.over:
            return run.info()
        with Driver(run, self.source, lambda event: self.listen(run, event)) as driver:
            self.live[run.id] = driver
            if self.over:  # stopped while this one was starting
                driver.cancel()
            if driver.drive() not in ("stopped", "model error") and self.check:
                driver.check(self.check)
        return run.info()

    def stop(self):
        self.over = True
        for driver in self.live.values():
            driver.cancel()

    def drive(self, first=False, jobs=8) -> list:
        """The info of every run. With `first`, the rest are stopped as soon as one passes."""
        infos = [None] * len(self.runs)
        try:
            for n, info in together([lambda run=run: self.one(run) for run in self.runs], jobs):
                infos[n] = info
                if first and info["passed"] and not self.over:
                    self.stop()
        except BaseException:
            self.stop()
            limit = time.monotonic() + 15
            while any(run.running() for run in self.runs) and time.monotonic() < limit:
                time.sleep(0.05)  # let each write down that it was stopped
            raise
        return infos


def attempt(parent: Run, n: int, check: str, source, hints=(), first=True, listen=None, changes=None, jobs=8, **limits) -> tuple:
    """Fork `parent` where it is, `n` times, and put the files of one that passes into its directory. Gives (winner or None, infos)."""
    runs = []
    for i in range(n):
        hint = hints[i % len(hints)] if hints else ""
        words = f"You are copy {i + 1} of {n}, on your own copy of the files. Finish the task here, then stop." + (f" Try this: {hint}" if hint else "")
        runs.append(fork(parent, answer=words, changes=changes, **limits))
    infos = Attempts(runs, source, check, listen).drive(first, jobs)
    winner = next((i for i in sorted(infos, key=lambda i: (i["own_usd"], i["id"])) if i["passed"] or (not check and i["status"] == "done")), None)
    if winner:
        winner = {**winner, "changed": apply(Run(winner["id"]))}
    return winner, infos


def apply(run: Run, force=False, undo=False) -> list:
    """Bring a fork's changes into the directory it was forked from, unless a file it changed was changed there too.

    `force` makes the directory exactly the run's. Either way what was there is kept, and `undo` puts it back.
    """
    head = run.head
    if not head.get("parent"):
        raise LabError(f"{run.id} worked in {head['dir']} itself, so its changes are already there")
    if "final" not in head:
        raise LabError(f"{run.id} has not finished, so it has no result to apply")
    parent = Run(head["parent"])
    target = Path(parent.head["files"])
    files = Files(run.path / "files.git", target, parent.path / "tmp")
    start, final, now = head["start"], head["final"], files.save()
    made = Path(head["files"]) / ".git/objects"

    def adopt(old: dict, new: dict) -> list:
        files.adopt_git(old, new, made if made.is_dir() else None)
        Files(run.path / "files.git", parent.path / "tmp", parent.path / "tmp").adopt(old["tmp"], new["tmp"])
        return files.adopt(old["tree"], new["tree"])
    if undo:
        if "before" not in head:
            raise LabError(f"{run.id} was not applied")
        return adopt(now, head["before"])
    if force:
        run.update(before=now)
        return adopt(now, final)

    def changes(old: dict, new: dict) -> set:
        a, b = files.git_state(old), files.git_state(new)
        moved = {f".git/{n}" for n in a.keys() | b.keys() if a.get(n) != b.get(n) and (n == "HEAD" or n.startswith("refs/"))}
        return moved | {path for _, path in files.changes(old["tree"], new["tree"])}
    clash = sorted(changes(start, final) & changes(start, now) & changes(now, final))
    if clash:
        raise LabError(f"{target} has changed since {run.id} was forked: {', '.join(clash[:5])}{' ...' if len(clash) > 5 else ''}\n"
                       f"`lab apply {run.id} --force` makes the directory exactly {run.id}'s (`--undo` puts it back)")
    run.update(before=now)
    return adopt(start, final)


def bisect(run: Run, check: str, source, n: int, report, jobs=8, **limits) -> dict:
    """Find the last model call from which at least half of `n` fresh continuations still pass `check`.

    The reply recorded there is the one that lost the run: before it the run could be saved, after it not.
    """
    last = sum(e["kind"] == "sample" for e in run.log())
    rates = {}

    def saved(step: int) -> bool:
        infos = Attempts([fork(run, step, **limits) for _ in range(n)], source, check).drive(jobs=jobs)
        rates[step] = (sum(bool(i["passed"]) for i in infos), [i["id"] for i in infos], sum(i["own_usd"] for i in infos))
        report(step, *rates[step])
        return rates[step][0] * 2 >= n

    if not saved(1):
        return {"lost": None, "rates": rates}
    low, high = 1, last + 1
    while high - low > 1:
        middle = (low + high) // 2
        if saved(middle):
            low = middle
        else:
            high = middle
    return {"lost": low, "rates": rates}


def depth_left() -> int:
    """How many more levels of copies may be made. A run can make copies, and those can make one more level, then no more."""
    return 2 - max(int(os.environ.get("LAB_DEPTH", 0)) - 1, 0)
