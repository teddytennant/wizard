"""Several continuations of one run: `try` keeps one that works, `bisect` finds the step where a run was lost."""
import os
import threading
import time

from .apply import apply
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
        self.over, self.trouble = False, {}

    def one(self, run: Run) -> dict:
        """The info of a run that was driven. Trouble with this one is no reason to give up the others, so it is only its `error`."""
        try:
            return self.driven(run)
        except LabError as error:
            self.trouble[run.id] = error
            return {**run.info(), "error": str(error), "passed": None}

    def driven(self, run: Run) -> dict:
        if self.over:
            return run.info()
        if self.check:  # what a later `say` holds it to
            run.update(check=self.check)
        with Driver(run, self.source, lambda event: self.listen(run, event)) as driver:
            self.live[run.id] = driver
            if self.over:  # stopped while this one was starting
                driver.cancel()
            driver.finish(self.check)
        return run.info()

    def stop(self):
        self.over = True
        for driver in list(self.live.values()):  # others may be starting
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
        if len(self.trouble) == len(self.runs):  # it was not theirs
            raise next(iter(self.trouble.values()))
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
        try:
            winner = {**winner, "changed": apply(Run(winner["id"]))}
        except LabError as error:
            winner = {**winner, "changed": [], "unapplied": str(error)}
    return winner, infos


def bisect(run: Run, check: str, source, n: int, report, jobs=8, **limits) -> dict:
    """Find the last model call from which at least half of `n` fresh continuations still pass `check`.

    The reply recorded there is the one that lost the run: before it the run could be saved, after it not.
    """
    last = max((e["step"] for e in run.log() if e["kind"] == "sample"), default=0)
    if not last:
        raise LabError(f"{run.id} has no steps")
    own = next((e for e in reversed(run.log()) if e["kind"] == "check"), None)
    if not own or own["command"] != check or own["exit"] == 0:  # not known to fail
        end = Attempts([fork(run, **limits)], source, check).drive()[0]
        if end["passed"]:
            raise LabError(f"{run.id} passes `{check if len(check) < 60 else check[:57] + '...'}` as it ended ({end['id']} is where that was checked), so no step lost it")
    rates = {}

    def saved(step: int) -> bool:
        attempts = Attempts([fork(run, step, **limits) for _ in range(n)], source, check)
        infos = attempts.drive(jobs=jobs)
        for error in attempts.trouble.values():  # nor does this say anything about the step
            raise error
        failed = next((i for i in infos if i["status"] == "model error"), None)
        if failed:  # it says nothing about the step
            raise LabError(f"{failed['id']}, a run from step {step}, got no answer from the model, so there is no telling: {failed['error']}")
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
