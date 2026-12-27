"""Run a harness over a set of tasks, and search for the harness a model does best with.

A task is a folder: `task.md` (what the model is told), `files/` (what it starts with), and `check.sh`, run afterwards in the
run's directory with $TASK set to the task folder. The model never sees check.sh or anything beside files/.

Search only believes held-out tasks. It picks a candidate on one part of the tasks, then measures that one candidate against
the base on the rest, and writes it into the spec only if the difference would be a surprise under chance.
"""
import hashlib
import itertools
import json
import math
import random
import shlex
import shutil
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from . import core
from .attempts import together
from .box import OVERTIME, private_mounts
from .run import CHECK_TIMEOUT, Driver, create
from .store import LabError, home, python, surroundings


def tasks(folder: str, names=()) -> list:
    found = sorted(p.parent for p in Path(folder).glob("*/task.md"))
    if not found:
        raise LabError(f"no tasks in {folder} (a task is a folder with task.md, files/ and check.sh)")
    unknown = set(names) - {p.name for p in found}
    if unknown:
        raise LabError(f"no task {', '.join(sorted(unknown))} in {folder}")
    chosen = [p for p in found if not names or p.name in names]
    for path in chosen:
        if not (path / "check.sh").exists():
            raise LabError(f"{path} has no check.sh")
    return chosen


def held_out(name: str) -> bool:
    """Four tasks in ten, by name, so adding a task never moves another one."""
    return hashlib.sha256(name.encode()).digest()[0] % 10 < 4


def copy(task: Path) -> Path:
    """A task's files in a fresh directory."""
    place = home() / "tasks"
    place.mkdir(parents=True, exist_ok=True)
    while True:  # other processes may be using this folder
        work = place / f"{task.name}-{next(SERIAL)}"
        try:
            work.mkdir()
            break
        except FileExistsError:
            pass
    if (task / "files").exists():
        shutil.copytree(task / "files", work, dirs_exist_ok=True, symlinks=True)
    return work


def out_of_sight(task: Path) -> list:
    """What a trial has no business reading: the tasks with their answers, and what other trials are making of them."""
    return [str(task.resolve().parent), str(home() / "tasks")]


def trial(task: Path, model: str, spec: dict, source, live: set, **limits) -> dict:
    """One run of one task in a fresh copy of its files, checked. Its driver is in `live` meanwhile."""
    started = time.monotonic()
    work = copy(task)
    run = create((task / "task.md").read_text().strip(), str(work), model, spec, **limits)
    run.update(trial=task.name, hide=out_of_sight(task))
    driver, answers = None, run.path / "task"  # beside the run's files, where its own /tmp can't hide it
    try:
        with Driver(run, source) as driver:
            live.add(driver)
            result = driver.drive()
            elapsed = time.monotonic() - started
            if result not in ("model error", "stopped"):
                if run.head["private"]:
                    driver.box.reveal(str(task.resolve()), str(answers))
                else:
                    shutil.copytree(task, answers, symlinks=True)
                driver.check(f"TASK={shlex.quote(str(answers))} bash {shlex.quote(str(answers / 'check.sh'))}")
    except LabError as error:  # one box that died is one trial lost, not the whole night's
        return {**run.info(), "status": "lab error", "error": str(error), "trial": task.name}
    finally:
        live.discard(driver)
        shutil.rmtree(answers, ignore_errors=True)
    info = {**run.info(), "wall": round(elapsed, 3)}
    if "profile" in run.harness:
        from .team import family

        events = [e for member in family(run) for e in member.log()]
        usage = [e['usage'] for e in events if e['kind'] == 'reply']
        info.update(delegated=sum(e['kind']=='assignment' for e in events),
                    integrated=sum(e['kind']=='integration' for e in events), edits=sum(e['kind']=='context' for e in events),
                    prompt=sum(u['prompt'] for u in usage), cached=sum(u['cache_read'] for u in usage),
                    output=sum(u['output'] for u in usage), peak=max((u['prompt'] for u in usage), default=0),
                    grader=next((e['exit']==0 for e in reversed(run.log()) if e['kind']=='check' and e['command'].startswith('TASK=')), None))
    return {**info, "trial": task.name}


def outside(task: Path, model: str, command: str, max_secs=0.0, **_) -> dict:
    """The same trial for any other agent: `command` is run in the copy with the task on stdin. A JSON reply's cost is read.

    It gets the time any run gets, and can't see the task's folder either. What it spends is only known at the end, so `--max-usd`
    can't stop it.
    """
    work = copy(task)
    env, start = {**surroundings(), "MODEL": model}, time.monotonic()
    hide = [] if private_mounts() else out_of_sight(task)
    code, output = finish(command, hide, work, env, (task / "task.md").read_text().strip(), max_secs)
    secs, reply = time.monotonic() - start, {}
    try:
        reply = json.loads(output.strip().split("\n")[-1])
        usd, steps = float(reply.get("total_cost_usd", reply.get("cost_usd"))), int(reply.get("num_turns") or 0)
    except (ValueError, IndexError, AttributeError, TypeError):
        reply, usd, steps = reply if isinstance(reply, dict) else {}, None, 0
    info = {"id": work.name, "dir": str(work), "usd": usd, "wall": round(secs, 3), "secs": round(secs, 1), "steps": steps, "trial": task.name}
    # No answer from the provider. Wizard ends its own time limit with the same subtype.
    if code and (reply.get("api_error_status") or reply.get("subtype") == "error_during_execution" and reply.get("terminal_reason") != "time_limit"):
        return {**info, "status": "model error", "passed": None, "error": str(reply.get("result") or reply.get("errors") or "")[:300]}
    with tempfile.TemporaryDirectory(prefix="check-", dir=home() / "tasks") as place:  # a check may write beside itself
        answers = shutil.copytree(task, Path(place, "task"), symlinks=True)
        checked, _ = finish(f"bash {shlex.quote(str(answers / 'check.sh'))}", [], work, {**env, "TASK": str(answers)}, "", CHECK_TIMEOUT)
    return {**info, "status": "out of time" if code is None else f"exit {code}" if code else "done", "passed": checked == 0}


def finish(command: str, hide: list, cwd: Path, env: dict, given: str, timeout: float) -> tuple:
    """The exit code (None when it ran out of time, which it can't with a `timeout` of 0) and stdout."""
    with tempfile.TemporaryFile("w+", errors="replace") as out, tempfile.TemporaryFile("w+") as told:
        told.write(given)
        told.seek(0)
        code = subprocess.run([*python("from lab.box import behind; behind()"), str(timeout), command, *hide], cwd=cwd, env=env, stdin=told, stdout=out,
                              stderr=subprocess.DEVNULL).returncode
        out.seek(0)
        return None if code == -OVERTIME else code, out.read()


SERIAL = itertools.count(1)
MARGIN = 0.1  # a cheaper harness is taken if it solved no fewer, and the interval rules out that it really solves this much less


def digest(folder: Path) -> str:
    seen = hashlib.sha256()
    for path in sorted(p for p in folder.rglob("*") if p.is_file()):
        seen.update(f"{path.relative_to(folder)}\0{hashlib.sha256(path.read_bytes()).hexdigest()}\n".encode())
    return seen.hexdigest()


class Kept:
    """The trials of earlier benches in a file, one JSON object a line, so that one cut short goes on where it was.

    A trial is found again by everything that could change how it goes: the task's files, the model, the harness, the limits.
    """

    def __init__(self, path, *fixed):
        self.path, self.fixed, self.rows, self.guard = path, fixed, {}, threading.Lock()
        if path:
            open(path, "a").close()  # before anything is paid for
        if path and path.exists():
            text = path.read_text(errors="replace")
            if text and not text.endswith("\n"):  # stopped while it was writing
                with path.open("a") as file:
                    file.write("\n")
            for line in text.split("\n"):
                try:
                    row = json.loads(line)
                    self.rows[row["key"]] = row
                except (ValueError, KeyError, TypeError):
                    pass

    def key(self, *trial) -> str:
        return hashlib.sha256(core.canonical([*self.fixed, *trial]).encode()).hexdigest()[:20]

    def add(self, key: str, row: dict):
        if self.path and row["status"] not in BROKEN:
            with self.guard, self.path.open("a") as file:
                file.write(json.dumps({"key": key, **row}, ensure_ascii=False) + "\n")


BROKEN = ("model error", "lab error", "stopped")


def bench(paths: list, arms: dict, model: str, source, n: int, jobs: int, report, budget=0.0, share="", seed=0, log=None, **limits) -> list:
    """`n` trials of every task under every arm, shuffled inside each task so a slow hour hits all arms alike.

    An arm is a harness spec, or a command that runs some other agent. A trial the provider gave no answer in says nothing about
    its arm, so it is left out, and so are the trials it was to be compared with; `report` is told which. The trials already in
    the file `log` are not run again, and reported as `logged`, but what they cost counts towards `budget`: a bench cut short ends up spending the same.
    """
    kept, digests = Kept(log, model, getattr(source, "provider", ""), limits, seed), {path: digest(path) for path in paths}
    words = {key: value for key, value in core.DATA.items() if key not in ("harness", "models")}  # what the model is told that no harness can change
    compiled = {arm: spec if isinstance(spec, str) else [core.lower(spec, model), words] for arm, spec in arms.items()}
    # Profiles change without touching default.json. Don't reuse old trials after an engine change.
    if any(not isinstance(c, str) and "profile" in c[0] for c in compiled.values()):
        engine = hashlib.sha256(b"".join(p.read_bytes() for p in sorted(Path(__file__).parent.glob("*.py")))).hexdigest()
        for c in compiled.values():
            if not isinstance(c, str) and "profile" in c[0]:
                c.append(engine)
    twin = {arm: sum(compiled[other] == compiled[arm] for other in list(arms)[:n]) for n, arm in enumerate(arms)}  # how many before it are the same
    order, rng = [], random.Random(seed)
    for k in range(n):
        for path in rng.sample(paths, len(paths)):
            for arm in rng.sample(list(arms), len(arms)):
                order.append((path, arm, k, kept.key(path.name, digests[path], compiled[arm], k, *([twin[arm]] if twin[arm] else []))))
    spent, guard = [sum(kept.rows[key]["usd"] or 0 for *_, key in order if key in kept.rows)], threading.Lock()
    failed, live = threading.Event(), set()
    others = len(kept.rows) - sum(key in kept.rows for *_, key in order)
    if others:
        report({"note": f"{others} of the {len(kept.rows)} trials in {log} are of other tasks, harnesses, models or limits than these", "others": others})

    def one(path, arm, k, key):
        if key in kept.rows:
            info = {**kept.rows[key], "arm": arm}
            report({**info, "logged": True})
            return info
        if failed.is_set() or budget and spent[0] >= budget:
            return None
        spec = arms[arm]
        try:
            info = {**(outside(path, model, spec, **limits) if isinstance(spec, str) else trial(path, model, spec, source, live, **limits)), "arm": arm, "k": k}
            kept.add(key, info)
        except BaseException:  # not the model's doing, so it would go the same way with all the others
            failed.set()
            raise
        with guard:
            spent[0] += info["usd"] or 0
        report(info)
        return info

    try:
        rows = [row for _, row in together([lambda job=job: one(*job) for job in order], jobs)]
    except BaseException:
        failed.set()
        limit = time.monotonic() + 15
        while live and time.monotonic() < limit:
            for driver in list(live):
                driver.cancel()
            time.sleep(0.1)  # let each write down that it was stopped
        raise
    if None in rows:
        report({"note": f"${budget:g}{share} is spent, so {rows.count(None)} of the {len(order)} trials were not run"})
        rows = [row for row in rows if row]
    broken = [r for r in rows if r["status"] in BROKEN]
    if len(broken) * 10 > len(rows):
        raise LabError(f"{len(broken)} of {len(rows)} trials never got an answer, so there is no result. {broken[0]['id']}: {broken[0]['error']}")
    out = {(r["trial"], r["k"]) for r in broken}
    if out:
        report({"note": f"{sum((r['trial'], r['k']) in out for r in rows)} trials left out, the ones without an answer from the model and those they were to be "
                        f"compared with: {', '.join([r['id'] for r in broken][:5])}"})
    return [r for r in rows if (r["trial"], r["k"]) not in out]


def by_task(rows: list, arm: str, key) -> dict:
    out = {}
    for row in rows:
        if row["arm"] == arm and (value := key(row)) is not None:
            out.setdefault(row["trial"], []).append(value)
    return {task: sum(values) / len(values) for task, values in out.items()}


def compare(rows: list, base: str, other: str, key, draws=20000) -> dict:
    """`other` minus `base`, task by task: the mean difference, its 95% interval, and how often chance alone does as well.

    Trials of one task are not independent, so the task is the unit. The p-value flips the sign of whole tasks, the interval
    resamples them. For `passed` the interval is never narrower than one for a single trial of each task: a harness that can't do
    one kind of task at all fails it every time, so more trials of the same tasks don't show that there is no such kind.
    """
    a, b = by_task(rows, base, key), by_task(rows, other, key)
    diffs = [b[t] - a[t] for t in sorted(a.keys() & b.keys())]
    if not diffs:
        return {"diff": 0.0, "low": 0.0, "high": 0.0, "p": 1.0, "tasks": 0}
    mean, rng = sum(diffs) / len(diffs), random.Random(1)
    moved = [d for d in diffs if d]
    if len(moved) <= 14:
        sums = [abs(sum(s * d for s, d in zip(signs, moved))) for signs in itertools.product((1, -1), repeat=len(moved))]
        p = sum(s >= abs(sum(diffs)) - 1e-12 for s in sums) / len(sums)
    else:
        hits = sum(abs(sum(d if rng.random() < 0.5 else -d for d in moved)) >= abs(sum(diffs)) - 1e-12 for _ in range(draws))
        p = (hits + 1) / (draws + 1)
    means = sorted(sum(rng.choices(diffs, k=len(diffs))) / len(diffs) for _ in range(2000))
    low, high = means[49], means[1949]
    if key is passed:
        less, more = spread(*((sum(rates[t] for t in a.keys() & b.keys()), len(diffs)) for rates in (a, b)))
        low, high = min(low, less), max(high, more)
    return {"diff": mean, "low": low, "high": high, "p": p, "tasks": len(diffs)}


def spread(a: tuple, b: tuple) -> tuple:
    """The 95% interval of the difference between two pass rates, each (passes, tasks): Newcombe's, from the Wilson score of each."""
    def score(k, n, z=1.96):
        rate, scale = k / n, 1 + z * z / n
        middle, half = (rate + z * z / (2 * n)) / scale, z / scale * math.sqrt(rate * (1 - rate) / n + z * z / (4 * n * n))
        return rate, max(middle - half, 0), min(middle + half, 1)
    (p, p_low, p_high), (q, q_low, q_high) = score(*a), score(*b)
    return q - p - math.hypot(q - q_low, p_high - p), q - p + math.hypot(q_high - q, p - p_low)


def passed(row) -> float:
    return float(bool(row["passed"]))


def price(row):
    """None if nobody knows: another agent that was killed, or doesn't say."""
    return row["usd"]


def candidates(space: dict) -> list:
    """Every combination of the choices in a spec's `space`, the spec's own values left out as the base."""
    keys = sorted(space)
    out = []
    for values in itertools.product(*(space[k] for k in keys)):
        out.append(dict(zip(keys, values)))
    return out


def found_for(spec: dict, model: str, change: dict, evidence=None) -> dict:
    """The spec with what was found for a model."""
    models = spec.get("models", {})
    return {**spec, "models": {**models, model: {**models.get(model, {}), **change, **({"evidence": evidence} if evidence else {})}}}


def search(spec: dict, model: str, paths: list, source, n: int, jobs: int, say, budget=0.0, report=lambda info: None, **limits) -> dict:
    """The best overrides for `model`, and the evidence. Halves the field each round, doubling the trials the rest get.

    `say` gets a line for each round, `report` every trial.
    """
    if not spec.get("space"):
        raise LabError('the spec has nothing to search: add "space", for example {"space": {"meter": [true, false]}}')
    base, space = core.lower(spec, model), spec["space"]
    if not isinstance(space, dict) or not all(isinstance(v, list) and v for v in space.values()):
        raise LabError('"space" should give a list of values for each key, for example {"meter": [true, false]}')
    unknown = set(space) - set(core.KEYS)
    if unknown:
        raise LabError(f"\"space\" has unknown keys: {', '.join(sorted(unknown))}")
    field = [c for c in candidates(spec["space"]) if any(base.get(k) != v for k, v in c.items())]
    if not field:
        raise LabError("every choice in \"space\" is what the spec has already, so there is nothing to compare")
    for change in field:
        core.lower({**base, **change}, model)  # refuse a bad candidate before paying for the good ones
    train = [p for p in paths if not held_out(p.name)]
    held = [p for p in paths if held_out(p.name)]
    if len(held) < 6:
        raise LabError(f"only {len(held)} held-out tasks of {len(paths)}: no result on so few could be told from chance (6 is the least)")
    against = f"against the base on {len(held)} held-out tasks, {n} runs each" + (f", for up to ${budget:g}" if budget else "")
    say(f"{len(field)} candidates on {len(train)} tasks, then the best one {against}" if len(field) > 1 else f"1 candidate {against}")
    least = next(k for k in itertools.count(1) if spread((k, k), (k, k))[0] > -MARGIN)
    if len(held) < least:
        say(f"a harness that only costs less can't be shown to solve as many on so few: that takes {least} held-out tasks, whatever -n is")
    spent, rows, trials, turn = 0.0, [], max(1, n // 2), 0
    paid = []  # what every trial cost, those left out of the comparison too

    def heard(info):
        if "note" in info:
            if "others" not in info:  # those are its own, of another round
                say(info["note"])
        else:
            paid.append(info["usd"] or 0)
            report(info)
    arms = {"base": base, **{core.canonical(c): {**base, **c} for c in field}}
    for name, arm in arms.items():
        if name != "base" and core.lower(arm, model) != core.lower(found_for(spec, model, json.loads(name)), model):
            raise LabError(f"{name} would not run as it would be written down, so there is no use in measuring it")
    while len(arms) > 2:
        got = bench(train, arms, model, source, trials, jobs, heard, budget * 0.6 - spent if budget else 0, " of the budget, the share for this round,", seed=turn, **limits)
        turn += 1
        spent = sum(paid)
        rows += got
        say(f"{len(got)} runs, ${spent:.2f} so far")
        done = [set(by_task(rows, a, passed)) for a in arms]
        both = [row for row in rows if row["trial"] in set.intersection(*done)]  # a budget that ran out may have left some with the easier tasks
        if not both:
            raise LabError("no task was finished under every candidate, so there is no telling them apart" + (f": ${budget:g} is too little for this" if budget else ""))
        order = sorted((a for a in arms if a != "base"), key=lambda a: (-mean(by_task(both, a, passed)), mean(by_task(both, a, price))))
        keep = order[: max(1, math.ceil(len(order) / 2))]
        for name in ("base", *order):
            say(f"  {'keep' if name in keep else '    '} {mean(by_task(both, name, passed)):6.1%}  ${mean(by_task(both, name, price)):.3f}  {name}")
        arms = {"base": base, **{a: arms[a] for a in keep}}
        trials *= 2
        if budget and spent >= budget * 0.6:
            arms = {"base": base, keep[0]: arms[keep[0]]}
    best = next(a for a in arms if a != "base")
    say(f"held out: {best} against the base, {len(held)} tasks x {n}")
    final = bench(held, arms, model, source, n, jobs, heard, max(budget - spent, 0.01) if budget else 0, " of the budget, the share for the last round,", seed=7, **limits)
    score, cost = compare(final, "base", best, passed), compare(final, "base", best, price)
    better = score["p"] < 0.05 and score["diff"] > 0
    cheaper = cost["p"] < 0.05 and cost["diff"] < 0 and score["low"] > -MARGIN and score["diff"] >= 0
    return {"change": json.loads(best), "accept": better or cheaper, "why": "solves more" if better else "costs less" if cheaper else "no difference that chance does not explain",
            "score": score, "cost": cost, "base": {"passed": mean(by_task(final, "base", passed)), "usd": mean(by_task(final, "base", price))},
            "trials": len(rows) + len(final), "usd": round(sum(paid), 4), "held_out": len(held)}


def mean(values: dict) -> float:
    return sum(values.values()) / len(values) if values else 0.0
