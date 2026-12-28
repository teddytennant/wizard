"""lab: run a coding agent whose every step can be looked at, replayed and forked.

  lab run TASK            run the agent on a directory (TASK is text, a file, or - for stdin)
  lab try -n 3            copies of a run from where it is now; keep the result of one that passes
  lab tree ID             assignment tree, goal evidence and cumulative cost
  lab ctx -h              working memory commands inside a profile run
  lab show ID             what a run did, step by step
  lab fork ID --at 17     go again from before step 17, with a different harness, model or message
  lab say ID TEXT         tell a run something, or continue one that ended
  lab bisect ID           find the step where a run was lost
  lab diff A B            where two runs part, and how their files differ
  lab replay ID           rebuild every request a run sent and compare it with what was sent
  lab apply ID            bring a fork's files into the directory it came from
  lab ls, wait, stop, rm, forget
  lab bench, search       measure harnesses on a set of tasks, or find the best one for a model
  lab harness, verify     print a harness as compiled for a model, or check another implementation of it
  lab tui, acp            the same runs in Wizard's interface, or in an editor

`lab COMMAND -h` has the options. The result is on stdout; --json gives it as JSON.
Exit code: 0 it worked, 1 the task failed (its check did, or it ran out of steps, time or money), 2 it could not be done.
"""
import argparse
import contextlib
import difflib
import errno
import fcntl
import json
import math
import os
import re
import shutil
import signal
import stat
import sys
import tempfile
import time
import traceback
from pathlib import Path

from . import core
from .apply import apply, halfway, instead, left, some, undo
from .attempts import Attempts, attempt, bisect, depth_left
from .files import Files, prune
from .model import Wizard
from .run import Driver, asked, count, create, fork, named, span, watch
from .store import Busy, LabError, Run, at_work, home, number as number_of, runs, write

WORKED, FAILED, BROKE = 0, 1, 2


# Reading what was asked

def number(kind, least):
    def parse(word):
        value = kind(word)
        if not least <= value < float("inf"):  # nor is `nan`
            raise argparse.ArgumentTypeError(f"should be at least {least}")
        return value
    parse.__name__ = "number"
    return parse


def duration(word: str) -> float:
    found = re.fullmatch(r"([0-9.]+)([smh]?)", word)
    if not found:
        raise argparse.ArgumentTypeError(f"'{word}' is not a time (90, 90s, 10m, 2h)")
    secs = float(found[1]) * {"": 1, "s": 1, "m": 60, "h": 3600}[found[2]]
    if not secs:
        raise argparse.ArgumentTypeError("should be more than 0")
    return secs


def spec_file(path: str) -> dict:
    try:
        spec = json.loads(Path(path).read_text())
    except (OSError, ValueError) as error:
        raise LabError(f"can't read the harness {path}: {error}") from None
    if not isinstance(spec, dict):
        raise LabError(f"the harness {path} should be a JSON object")
    return spec


def settings(words: list) -> dict:
    """KEY=VALUE pairs. The value is JSON for the keys that are not text, and @FILE is the text of a file."""
    out = {}
    for word in words or ():
        key, eq, value = word.partition("=")
        if not eq or key not in core.KEYS:
            raise LabError(f"--set takes KEY=VALUE with one of {', '.join(core.KEYS)}, not '{word}'")
        if value.startswith("@"):
            try:
                value = Path(value[1:]).read_text()
            except (OSError, UnicodeDecodeError) as error:
                raise LabError(f"--set {key}: {error}") from None
        if not isinstance(core.KEYS[key], str):
            try:
                value = json.loads(value)
            except ValueError:
                raise LabError(f"--set {key}: '{value}' is not JSON ({key} is {type(core.KEYS[key]).__name__}, for example {json.dumps(core.KEYS[key])})") from None
        out[key] = value
    return out


def task_text(word: str) -> str:
    try:
        if word == "-":
            text = sys.stdin.read()
        elif len(word) < 1000 and "\n" not in word and os.path.isfile(word):
            text = Path(word).read_text()
        else:
            text = word
    except UnicodeDecodeError as error:
        raise LabError(f"the task in {'stdin' if word == '-' else word} is not text: {error}") from None
    if not text.strip():
        raise LabError("the task is empty")
    return text.strip()


def model_of(args) -> str:
    """--model, else the model of the run we are called from, else the user's default. The provider goes the same way."""
    if args.model:
        return args.model
    if os.environ.get("LAB_RUN"):
        if getattr(args, "provider", None):  # the calling run's model may not be one this provider has
            raise LabError(f"--provider {args.provider} needs --model too")
        head = Run(os.environ["LAB_RUN"]).head
        args.provider = head["provider"]
        return head["model"]
    model = os.environ.get("LAB_MODEL")
    if not model:
        raise LabError("which model? Pass --model, or set LAB_MODEL (for example claude-sonnet-5-6)")
    return model


def limits(args) -> dict:
    """The limits that were given. A fork without its own has those of the run it came from."""
    return {key: value for key, value in (("max_usd", args.max_usd), ("max_secs", args.max_time)) if value is not None}


def source(args, provider="") -> Wizard:
    def waiting(retry):
        print(f"lab: {retry.get('error', 'the provider is busy')}; again in {retry.get('in_secs', '?')}s", file=sys.stderr, flush=True)
    return Wizard(provider, waiting)


# Saying what happened

def first_line(text: str, width=100) -> str:
    line = " ".join(text.split())
    return line if len(line) <= width else line[: width - 3] + "..."


def on_one_line(command: str, width: int) -> str:
    return first_line(" ⏎ ".join(line for line in command.splitlines() if line.strip()), width)


def verdict(info: dict) -> str:
    return "passed" if info["passed"] else "failed the check" if info["passed"] is False else info["status"]


def dollars(usd) -> str:
    return "cost unknown" if usd is None else f"${usd:.2f}"


def many(n: int, what: str) -> str:
    return f"{n} {what}" if n == 1 else f"{n} {what}s"


def summary(info: dict) -> str:
    size = f"{info['copies']} {'copy' if info['copies'] == 1 else 'copies'}" if info.get("copies") else many(info["steps"], "step")
    return f"{info['id']}  {verdict(info)}  {size}  {dollars(info['own_usd'])}  {span(info['secs'])}"


def code(info: dict) -> int:
    if info["status"] in ("model error", "died"):
        return BROKE
    good = info["passed"] if info["passed"] is not None else info["status"] in ("done", "running", "open")
    return WORKED if good else FAILED


def tell(args, info: dict, extra=()):
    """The outcome of one run: its answer, then one line about it."""
    if args.json:
        print(json.dumps(info, ensure_ascii=False))
        return
    if info["answer"]:
        print(info["answer"].strip() + "\n")
    print(summary(info))
    for line in extra:
        print(line)
    if info["status"] in ("stopped", "out of steps", "out of money", "out of time") and not info["copies"]:
        print(f"`lab say {info['id']} 'go on'` continues it")
    if info["error"] and info["status"] != "out of context":
        print(f"lab: {info['error']}\n`lab say {info['id']} 'go on'` picks it up again", file=sys.stderr)
    elif info["passed"] is False and not info.get("copies"):  # each copy has its own
        print(f"the check's output: {home() / 'runs' / info['id'] / 'check.txt'}")


def progress(args):
    """What to do with each event of a run: charge it to the run we were called from, and show it to a person watching.

    Steps go to stderr only on a terminal. An agent gets both streams in one, and would pay to read them.
    """
    caller = Run(os.environ["LAB_RUN"]) if os.environ.get("LAB_RUN") else None
    watched = not args.quiet and (args.verbose or sys.stderr.isatty())

    def show(run, event):
        if caller and event["kind"] in ("reply", "spent") and event["usd"]:
            caller.leave({"kind": "spent", "usd": event["usd"]})
        if not watched:
            return
        kind, line = event["kind"], ""
        if kind == "start":
            name, given = event["name"], event["arguments"]
            line = on_one_line(f"edit {given['path']}" if name == "edit" and isinstance(given, dict) and "path" in given else called({"function": event}), 100)
        elif kind == "result" and event["exit"]:
            line = f"  exit {event['exit']}, {span(event['secs'])}"
        elif kind == "check":
            line = "check passed" if event["exit"] == 0 else f"check failed (exit {event['exit']})"
        elif kind == "rewrite":
            line = f"dropped {count(event['saved'])} tokens of old output ({count(event['uncached'])} to be cached again)"
        elif kind == "end":
            line = event["status"]
        if line:
            print(f"{run.id}  {line}", file=sys.stderr, flush=True)
    return show


# Running

def detach(run: Run) -> bool:
    """Split in two. The caller's half returns True once the other has the run in hand; the other goes on alone."""
    sys.stdout.flush()
    sys.stderr.flush()
    pid = os.fork()
    if pid:
        while not run.running():
            done, _ = os.waitpid(pid, os.WNOHANG)
            if done:
                if any(e["kind"] == "end" for e in run.log()):
                    break
                raise LabError(f"{run.id} did not start: {(run.path / 'driver.txt').read_text().strip()[-500:]}")
            time.sleep(0.02)
        return True
    os.setsid()
    null, out = os.open(os.devnull, os.O_RDWR), os.open(run.path / "driver.txt", os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    os.dup2(null, 0), os.dup2(out, 1), os.dup2(out, 2)
    return False


def background(args, run: Run) -> bool:
    if not args.bg or not detach(run):
        return False
    print(json.dumps({"id": run.id}) if args.json else run.id)
    return True


def own_tmp(run: Run, info: dict) -> list:
    """Where the files in /tmp are that a run says it wrote and nobody outside will find."""
    mine = [(path, run.path / "tmp" / Path(path).relative_to("/tmp")) for path in named(info["answer"] or "")] if run.head["private"] else []
    return [f"{path} is in its own /tmp, as {real}" for path, real in mine if real.exists() and not os.path.lexists(path)]


def one(args, run: Run, words="") -> int:
    """Drive a run to its end here, check it, report it."""
    args.check = args.check or run.head.get("check", "")
    run.update(check=args.check)
    if background(args, run):
        return WORKED
    show, model = progress(args), source(args, run.head["provider"])
    try:
        with Driver(run, model, lambda event: show(run, event)) as driver:
            if words:
                driver.say(words)
            driver.finish(args.check)
    finally:
        model.close()
    info = run.info()
    extra = without(run) + [f"`lab apply {run.id}` brings its files into {Run(run.head['parent']).head['files']}"] if run.head.get("parent") and code(info) == WORKED else []
    tell(args, info, own_tmp(run, info) + extra)
    return code(info)


def several(args, parent: Run, n: int, changes=None) -> tuple:
    """Copies of `parent`, the best one's files applied. Gives (winner or None, infos)."""
    model = source(args, parent.head["provider"])
    try:
        return attempt(parent, n, args.check, model, args.hint or (), not args.all, progress(args), changes, args.jobs, **limits(args))
    finally:
        model.close()


def without(run: Run) -> list:
    """What a fork does not have of its parent's, in a line."""
    names = run.head.get("unread")
    return [f"{run.head['parent']} has what can't be read, so {run.id} is without it: {some(names)}"] if names else []


def outcome(winner, infos: list) -> list:
    lines = [f"  {summary(i)}" + ("  <- kept" if winner and i["id"] == winner["id"] else f"  {first_line(i['error'])}" if i["error"] else "") for i in infos]
    if winner and "unapplied" not in winner:
        names = [f"{status} {path}" for status, path in winner["changed"]]
        if sum(bool(i["passed"]) for i in infos) > 1:
            lines.append("`lab apply ID --instead` takes another one")
        lines += without(Run(winner["id"])) + left(Run(winner["id"]))
        lines.append("changed: " + (", ".join(names[:20]) + (f" and {len(names) - 20} more" if len(names) > 20 else "") if names else "nothing"))
    return lines


def cmd_run(args) -> int:
    if depth_left() <= 0:
        raise LabError("a copy of a copy can't start more runs; do the work here")
    if args.n > 1 and not args.check:
        raise LabError("-n needs --check CMD: something has to say which run worked")
    spec = {**(spec_file(args.harness) if args.harness else {}), **settings(args.set)}
    model = model_of(args)
    run = create(task_text(args.task), args.dir, model, spec, args.provider or "", args.plain, args.check, **limits(args))
    if args.n == 1:
        return one(args, run)
    # The run itself only holds the task. Its copies do the work, and it ends with the result of the one kept.
    if background(args, run):
        return WORKED
    run.acquire()
    started = time.monotonic()
    try:
        stop = watch(run, lambda: os.kill(os.getpid(), signal.SIGTERM))
        winner, infos, status, failure = None, [], "stopped", None
        try:
            winner, infos = several(args, run, args.n)
            status = "not applied" if winner and "unapplied" in winner else "done" if winner else infos[0]["status"]
        except (KeyboardInterrupt, LabError) as error:
            failure = error if isinstance(error, LabError) else None
            infos = [r.info() for r in runs() if r.head.get("parent") == run.id]
        stop.set()
        run.append({"kind": "spent", "usd": round(sum(i["own_usd"] for i in infos), 6)})
        run.append({"kind": "end", "status": status, "kept": winner and winner["id"], "copies": args.n, "secs": round(time.monotonic() - started, 1),
                    **({"why": str(failure)} if failure else {})})
        if failure:
            raise failure
        if status not in ("stopped", "not applied") and any(i["passed"] is not None for i in infos):  # or there was nothing to check
            run.append({"kind": "check", "command": args.check, "exit": 0 if winner else 1, "text": "", "secs": 0.0})
    finally:
        run.release()
    info = {**run.info(), "tries": infos, "kept": winner and winner["id"], "answer": winner["answer"] if winner else ""}
    if args.json:
        print(json.dumps(info, ensure_ascii=False))
    else:
        tell(args, info, outcome(winner, infos))
    return unapplied(winner) or code(info)


def unapplied(winner) -> int:
    if not winner or "unapplied" not in winner:
        return 0
    print(f"lab: {winner['id']} worked, but {winner['unapplied']}", file=sys.stderr)
    return BROKE


def cmd_try(args) -> int:
    inside = os.environ.get("LAB_RUN")
    if not (args.id or inside):
        raise LabError("which run? `lab try ID`, or call it from a command inside a run")
    if depth_left() <= 0:
        raise LabError("a copy of a copy can't make more copies; do the work here")
    parent = Run(args.id or inside)
    mine = parent.id == inside
    if mine:
        # Our caller will be killed when its command's time is up, and the copies' work with it.
        left = float(os.environ.get("LAB_LIMIT", "inf"))
        if left < 300 and not args.max_time:
            raise LabError(f"this command has {left:.0f}s, and copies need longer: call it again with `timeout` set to 1800 or so")
        args.max_time = args.max_time or (max(left - 60, 60) if left < float("inf") else None)
        head, info = parent.head, parent.info()
        if head["max_usd"]:
            args.max_usd = args.max_usd or max((head["max_usd"] - info["own_usd"] + head.get("paid", 0)) / args.n, 0.01)
    winner, infos = several(args, parent, args.n, settings(args.set))
    if args.json:
        print(json.dumps({"kept": winner and winner["id"], "tries": infos}, ensure_ascii=False))
    else:
        if winner and winner["answer"]:
            print(winner["answer"].strip() + "\n")
        print("\n".join(outcome(winner, infos)))
        if not winner:
            print("none worked, so nothing here changed. `lab show ID` has what each one did.")
    return unapplied(winner) or (WORKED if winner else BROKE if all(code(i) == BROKE for i in infos) else FAILED)


def cmd_fork(args) -> int:
    parent = Run(args.id)
    changes = {**(spec_file(args.harness) if args.harness else {}), **settings(args.set)}
    if not args.at and not args.say and parent.info()["status"] == "done":
        raise LabError(f"{parent.id} is done, so a fork from its end has nothing to do: give it --say TEXT, or an earlier step with --at")
    args.check = args.check or parent.head.get("check", "")
    if args.bg and args.n > 1 and not args.no_run:
        raise LabError("--bg starts one run; leave out -n, or call it once for each")
    children = [fork(parent, args.at, args.say or "", changes, args.model or "", **limits(args)) for _ in range(args.n)]
    if args.no_run:
        print("\n".join(without(children[0])), end="\n" if without(children[0]) else "", file=sys.stderr)
        print("\n".join(json.dumps(c.info()) if args.json else f"{c.id}  {c.head['files']}" for c in children))
        return WORKED
    if args.n == 1:
        return one(args, children[0])
    model = source(args, parent.head["provider"])
    try:
        infos = Attempts(children, model, args.check, progress(args)).drive(jobs=args.jobs)
    finally:
        model.close()
    for info in infos:
        print(json.dumps(info, ensure_ascii=False) if args.json else summary(info))
    good = sum(code(i) == WORKED for i in infos)
    if not args.json:
        print(f"{good} of {len(infos)} {'passed' if args.check else 'finished'}  ${sum(i['own_usd'] for i in infos):.2f}")
    return WORKED if good else BROKE if all(code(i) == BROKE for i in infos) else FAILED


def cmd_say(args) -> int:
    run, words = Run(args.id), task_text(args.text)
    if not run.running():
        run.update(**limits(args))
        try:
            return one(args, run, words)
        except Busy:
            pass  # somebody else was quicker, and their agent can hear this too
    if run.info()["status"] == "open":
        raise LabError(f"{run.id} is open in an interface; write it there, or close that first")
    run.leave({"kind": "user", "text": words})
    deadline = time.monotonic() + 1
    while run.running() and time.monotonic() < deadline:
        time.sleep(0.05)
    if run.running():
        print(f"{run.id} will read it after the step or check it is on")
        return WORKED
    return one(args, run)  # it ended just now; what was left for it is read when it goes on


# Looking

SAID = ("user", "note", "rewrite")


def answered(log: list) -> list:
    """The log as steps: (sample event or None, what was said before it, reply or None, results and notes after)."""
    out = [[None, [], None, []]]
    for e in log:
        if e["kind"] == "sample":
            before = [x for x in out[-1][3] if x["kind"] in SAID] if out[-1][2] else out[-1][1]
            if out[-1][2]:
                out[-1][3] = [x for x in out[-1][3] if x not in before]
            else:
                out.pop()
            out.append([e, before, None, []])
        elif e["kind"] == "reply":
            out[-1][2] = e
        else:  # a step whose reply never came can still be followed by the end of the run
            out[-1][3 if out[-1][2] or e["kind"] not in SAID else 1].append(e)
    return out


def called(call: dict) -> str:
    args = call["function"]["arguments"]
    if call["function"]["name"] == "bash" and isinstance(args, dict) and "command" in args:
        return f"$ {args['command']}"
    return f"{call['function']['name']} {core.canonical(args)}"


def usage(reply: dict) -> str:
    u = reply["usage"]
    cached = f", {100 * u['cache_read'] // u['prompt']}% from cache" if u["prompt"] else ""
    return f"{count(u['prompt'])} tokens in{cached}, {count(u['output'])} out, ${reply['usd'] or 0:.3f}, {span(reply['secs'])}"


def print_steps(log: list):
    for sample, before, reply, after in answered(log):
        for e in before:
            if e["kind"] == "rewrite":
                print(f"      dropped {count(e['saved'])} tokens of old output, {count(e['uncached'])} to be cached again ({e['why']})")
            else:
                print(f"      > {first_line(e['text'], 150)}")
        if not sample:
            continue
        if not reply:
            print(f"{sample['step']:4}  no reply")
            continue
        results = {e["id"]: e for e in after if e["kind"] == "result"}
        calls = core.calls(reply["message"])
        if not calls:
            print(f"{sample['step']:4}  {first_line(core.text(reply['message']), 150) or '(empty reply)'}")
        for n, call in enumerate(calls):
            done = results.get(call["id"])
            mark = "  no result" if not done else f"  exit {done['exit']}" if done["exit"] else ""
            print(f"{sample['step'] if not n else '':4}  {on_one_line(called(call), 130)}{mark}" + (f"  {span(done['secs'])}" if done and done["secs"] >= 1 else ""))


def by(log: list) -> str:
    """Who answered. It is whoever was the default then, unless the run names one."""
    names = dict.fromkeys(e["provider"] for e in log if e.get("provider"))
    return f" by {', '.join(names)}" if names else ""


def cmd_show(args) -> int:
    run = Run(args.id)
    log = run.log()
    if args.step:
        return show_step(run, log, args)
    info = run.info(log)
    if args.json:
        print(json.dumps({**info, "head": run.head, "log": log} if args.full else info, ensure_ascii=False))
        return WORKED
    head = run.head
    came = f", forked from {head['parent']} at step {head['at']}" if head.get("parent") else ""
    print(f"{summary(info)}  {info['model']}{by(log)}  harness {head['harness']}{came}\n{head['dir']}" + (f" (files in {head['files']})" if head["files"] != head["dir"] else ""))
    if head.get("applied"):
        where = Run(head["parent"]).head["files"]
        print(f"an apply to {where} was cut short: `lab apply {run.id}` finishes it, with --undo takes it back" if head["applied"].get("under_way") else f"applied to {where}")
    print()
    print_steps(log)
    if info["error"]:
        print(f"      {info['error']}")
    if info["answer"] and info["status"] != "running":
        print(f"\n{info['answer'].strip()}")
    if "final" in head:
        start = head.get("start") or next((e["snap"] for e in log if e["kind"] == "sample"), None)
        stat = start and Files(run).patch(start["tree"], head["final"]["tree"], *(["--stat"] if not args.diff else []))
        if stat:
            print("\n" + stat.rstrip())
    return WORKED


def show_step(run: Run, log: list, args) -> int:
    step = next((s for s in answered(log) if s[0] and s[0]["step"] == args.step), None)
    if not step:
        raise LabError(f"{run.id} has no step {args.step} (it has {run.info(log)['steps']})")
    sample, before, reply, after = step
    if args.full:
        before = log[: next(i for i, e in enumerate(log) if e is sample)]
        harness, model = asked(run, sum(e["kind"] == "sample" for e in before) + 1)
        request = core.State(harness, {**run.head, "model": model}, before).request()
        if core.sha(request) != sample["sha"]:
            print(f"lab: this is not byte for byte what was sent, the harness code has changed since {run.id} ran", file=sys.stderr)
        print(core.canonical(request))
        return WORKED
    if args.json:
        print(json.dumps({"sample": sample, "before": before, "reply": reply, "after": after}, ensure_ascii=False))
        return WORKED
    for e in before:
        print(f"> {e['text']}\n" if "text" in e else f"[{e['why']}: {len(e['results'])} old results dropped]\n")
    if not reply:
        print("no reply")
        return WORKED
    results = {e["id"]: e for e in after if e["kind"] == "result"}
    for block in reply["message"]["content"]:
        if block["type"] == "tool_use":
            print(f"{called(block)}\n{results.get(block['id'], {}).get('text', '(no result)')}\n")
        elif block["type"] == "text" and block["text"].strip():
            print(f"{block['text'].strip()}\n")
        elif block["type"] == "thinking" and block.get("thinking"):
            print("".join(f"| {line}\n" for line in block["thinking"].strip().splitlines()))
    print(f"[{usage(reply)}]")
    return WORKED


def within_trial(every: list) -> list:
    """All of them, but from inside a trial only it and the copies it made: the others may be at the same task."""
    inside = os.environ.get("LAB_RUN")
    while inside and not Run(inside).head.get("trial"):
        inside = Run(inside).head.get("parent")
    if not inside:
        return every
    family = {inside}
    for run in every:  # oldest first, so a parent comes before its forks
        if run.head.get("parent") in family:
            family.add(run.id)
    return [run for run in every if run.id in family]


def cmd_ls(args) -> int:
    chosen = [run for run in within_trial(runs()) if not args.running or run.path.exists() and run.running()]
    for run in chosen if args.all else chosen[-20:]:
        try:
            info = run.info()
        except FileNotFoundError:  # removed just now
            continue
        if args.json:
            print(json.dumps(info, ensure_ascii=False))
        else:
            came = f"  <{info['parent']}" if info["parent"] else ""
            print(f"{info['id']:>5}  {verdict(info):<16}  {info['copies'] or info['steps']:>3} {('copy' if info['copies'] == 1 else 'copies') if info['copies'] else 'step' if info['steps'] == 1 else 'steps':<6}  ${info['own_usd']:<6.2f}  {span(info['secs']):>7}  {first_line(info['task'], 60)}{came}")
    return WORKED


def bare(event: dict) -> dict:
    return {k: v for k, v in event.items() if k not in ("secs", "at", "snap", "usd", "window")}


def cmd_diff(args) -> int:
    a, b = Run(args.a), Run(args.b)
    one, two = a.log(), b.log()
    same = next((i for i, (x, y) in enumerate(zip(one, two)) if bare(x) != bare(y)), min(len(one), len(two)))
    step = sum(e["kind"] == "reply" for e in one[:same])
    changed = {k: (a.harness[k], b.harness[k]) for k in a.harness if a.harness[k] != b.harness.get(k)}
    patch, ends = "", [r.head.get("final") for r in (a, b)]
    if all(ends):
        patch = Files(a).patch(ends[0]["tree"], ends[1]["tree"], *(["--stat"] if args.stat else []))
    if args.json:
        print(json.dumps({"same_steps": step, "harness": changed, "a": a.info(one), "b": b.info(two), "patch": patch}, ensure_ascii=False))
        return WORKED
    for key, (x, y) in changed.items():
        if isinstance(x, str):
            print("".join(f"{line}\n" for line in difflib.unified_diff(x.splitlines(), y.splitlines(), f"{a.id} {key}", f"{b.id} {key}", lineterm="", n=1)), end="")
        else:
            print(f"{key}: {json.dumps(x)} in {a.id}, {json.dumps(y)} in {b.id}")
    print(f"the same through step {step}, then:" if step else "different from the start:")
    for run, log in ((a, one), (b, two)):
        print(f"\n{summary(run.info(log))}")
        print_steps(log[same:] if log[same:] and log[same]["kind"] != "reply" else log[max(same - 1, 0):])
    print("\n" + (patch.rstrip() if patch else "the files came out the same" if all(ends) else
                  f"{' and '.join(r.id for r, end in zip((a, b), ends) if not end)} left no files to compare"))
    return WORKED


def flat(request: dict) -> list:
    """A request as lines, for a diff someone can read."""
    out = [f"model {request['model']}", f"effort {request['effort']}", f"tools {core.canonical(request['tools'])}"]
    for message in request["messages"]:
        for block in message["content"]:
            out.append(f"--- {message['role']} {block['type']}")
            out += str(block.get("text") or block.get("content") or core.canonical(block)).splitlines()
    return out


def cmd_replay(args) -> int:
    run = Run(args.id)
    log, changes = run.log(), {**(spec_file(args.harness) if args.harness else {}), **settings(args.set)}
    sent, used = 0, None
    for n, event in enumerate(log):
        if event["kind"] == "sample":
            sent += 1
            if used != (used := asked(run, sent)):  # a fork goes on with another harness than what it inherited was sent with
                harness, head = used[0], {**run.head, "model": used[1]}
                old, new = (core.State(h, head, log[:n]) for h in (harness, core.lower({**harness, **changes}, used[1])))
            request = new.request()
            if core.sha(request) != event["sha"]:
                before = old.request()
                print(f"step {event['step']}: a different request")
                if core.sha(before) != event["sha"]:
                    print(f"the harness code itself has changed since {run.id} ran, so what was sent is not known any more")
                    return FAILED
                print("\n".join(difflib.unified_diff(flat(before), flat(request), "sent", "now", lineterm="", n=2)))
                return FAILED
        if used:
            old.add(event), new.add(event)
    print(f"{many(sent, 'request')}, {'every one ' if sent > 1 else ''}the same as {'it was ' if sent > 1 else ''}sent")
    return WORKED


# Handling runs

def cmd_wait(args) -> int:
    chosen, seen = [Run(id) for id in args.ids], {}
    deadline = time.monotonic() + args.timeout if args.timeout else None
    while len(seen) < (1 if args.any else len(chosen)):
        for run in chosen:
            if run.id not in seen and not run.running():
                info = seen[run.id] = Run(run.id).info()
                print(json.dumps(info, ensure_ascii=False) if args.json else summary(info), flush=True)
                if args.any:
                    break
        else:
            if deadline and time.monotonic() > deadline:
                print(f"still running: {' '.join(r.id for r in chosen if r.id not in seen)}", file=sys.stderr)
                return FAILED
            if len(seen) < len(chosen):
                time.sleep(0.1)
    return max(code(i) for i in seen.values())


def cmd_stop(args) -> int:
    chosen = [Run(id) for id in args.ids]
    live = [run for run in chosen if run.running()]
    for run in live:
        (run.path / "stop").touch()
    deadline = time.monotonic() + 30
    while any(run.running() for run in live) and time.monotonic() < deadline:
        time.sleep(0.05)
    for run in chosen:
        print(f"{run.id}  {'still stopping' if run.running() else 'stopped' if run in live else 'was not running'}")
    return FAILED if any(run.running() for run in live) else WORKED


def cmd_apply(args) -> int:
    run = Run(args.id)
    if not args.undo and run.head.get("role") in ("reviewer", "gate"):
        raise LabError("cannot apply a verification snapshot")
    changed = undo(run) if args.undo else instead(run) if args.instead else apply(run, args.force)
    print("\n".join(f"{status} {path}" for status, path in changed) or "nothing to change")
    for line in () if args.undo else left(run):
        print(f"lab: {line}", file=sys.stderr)
    return WORKED


def cmd_rm(args) -> int:
    with at_work(alone=True) as alone:
        return remove(args, alone)


def remove(args, alone: bool) -> int:
    every = runs()
    if args.older is not None:
        chosen = {r.id for r in every if r.head["created"] < time.time() - args.older * 86400 and not r.running() and not halfway(r)}
        while keep := {r.head["parent"] for r in every if r.id not in chosen and r.head.get("parent")} & chosen:
            chosen -= keep  # a fork that stays needs the files of the run it came from
    else:
        chosen = {Run(id).id for id in args.ids}
    if not chosen and args.older is None:
        raise LabError("which runs? `lab rm ID...`, or --older DAYS")
    for run in every:
        if run.id in chosen and run.running():
            raise LabError(f"{run.id} is running; `lab stop {run.id}` first")
        if run.id in chosen and (place := halfway(run)):
            raise LabError(f"an apply of {run.id} to {place} was cut short, and only {run.id} knows how to end it: "
                           f"`lab apply {run.id}` finishes it, `lab apply {run.id} --undo` takes it back")
        if run.id not in chosen and run.head.get("parent") in chosen:
            raise LabError(f"{run.id} was forked from {run.head['parent']} and still uses its files; remove it too")
    freed = 0
    for path in (home() / "runs").iterdir() if every else ():  # what an `rm` that was killed left, or a run killed before it was one
        if path.name.startswith(".gone-") or number_of(path) and not (path / "head.json").exists() and path.stat().st_mtime < time.time() - 3600:
            shutil.rmtree(path, ignore_errors=True)
    for run in reversed(every):
        if run.id in chosen:
            for _, folders, files, fd in os.fwalk(run.path):  # by their folder, since a path may be longer than the kernel takes
                freed += sum(was.st_size for file in files if stat.S_ISREG((was := os.stat(file, dir_fd=fd, follow_symlinks=False)).st_mode))
                for folder in folders:
                    if not os.access(folder, os.W_OK | os.X_OK, dir_fd=fd) and not stat.S_ISLNK(os.stat(folder, dir_fd=fd, follow_symlinks=False).st_mode):
                        os.chmod(folder, 0o700, dir_fd=fd)  # the kernel leaves an overlay's work folder closed
            gone = run.path.with_name(f".gone-{run.id}")  # in one step, so that there are no runs with only some of their files
            run.path.rename(gone)
            shutil.rmtree(gone)
            if run.head.get("trial"):
                shutil.rmtree(run.head["dir"], ignore_errors=True)  # a copy made for it
    kept = [run for run in every if run.id not in chosen]
    try:
        freed += prune(kept, alone)
    finally:
        print(f"removed {len(chosen)} run{'' if len(chosen) == 1 else 's'}, {freed / 1e6:.0f} MB" +
              ("" if alone else ". Another lab command is at work, so files saved in the last hour stay until the next `lab rm`"))
    return WORKED


def cmd_forget(args) -> int:
    inside = os.environ.get("LAB_RUN")
    if not inside:
        raise LabError("`lab forget` is for a command inside a run, which then drops the output of its own old steps")
    Run(inside).leave({"kind": "forget", "steps": args.steps})
    print("ok, from the next step on. The commands' effects stay.")
    return WORKED


def cmd_bisect(args) -> int:
    run = Run(args.id)
    test = args.check or next((e["command"] for e in reversed(run.log()) if e["kind"] == "check"), "")
    if not test:
        raise LabError(f"{run.id} was not checked, so say what passing means: --check CMD")
    model = source(args, run.head["provider"])

    def report(step, passed, ids, usd):
        if not args.json:
            print(f"from step {step:>3}  {passed} of {len(ids)} pass  ${usd:.2f}  ({' '.join(ids)})", flush=True)
    try:
        found = bisect(run, test, model, args.n, report, args.jobs, **limits(args))
    finally:
        model.close()
    if args.json:
        print(json.dumps({**found, "rates": {str(k): {"passed": v[0], "runs": v[1], "usd": v[2]} for k, v in found["rates"].items()}}))
    elif found["lost"] is None:
        print("it is not a step: fresh runs from the start fail too, so look at the task, the model or the check")
    else:
        lost = found["lost"]
        told = next((s[1] for s in answered(run.log()) if s[0] and s[0]["step"] == lost + 1), [])
        words = [first_line(e["text"], 120) for e in told if e["kind"] == "user"]
        print(f"lost at step {lost}{', or by what was said after it' if words else ''}: runs from before it mostly pass, runs from after it mostly don't")
        for line in words:
            print(f"  > {line}")
        print(f"`lab show {run.id} --step {lost}` has the step")
    return WORKED


# Harnesses

def cmd_harness(args) -> int:
    spec = {**(spec_file(args.file) if args.file else {}), **settings(args.set)}
    flat = core.lower(spec, args.model or os.environ.get("LAB_MODEL", ""))
    print(json.dumps(flat, indent=1, ensure_ascii=False))
    print(core.sha(flat)[:12], file=sys.stderr)
    return WORKED


def arms_of(args) -> dict:
    arms = {}
    for word in args.harness or ["default"]:
        name, eq, value = word.partition("=")
        if eq and value.startswith("cmd:"):
            arms[name] = value[4:]
        else:
            arms[Path(word).stem] = {} if word == "default" else spec_file(word)
    if len(arms) < len(args.harness or [1]):
        raise LabError("two harnesses have the same name")
    return arms


def signed(usd: float) -> str:
    return f"{'-' if usd < 0 else '+'}${abs(usd):.3f}"


def trial_line(args, info):
    if (args.verbose or sys.stderr.isatty()) and not info.get("logged"):
        print(f"{info['arm']:<12} {info['trial']:<28} {summary({'own_usd': info['usd'], **info})}", file=sys.stderr, flush=True)


def cmd_bench(args) -> int:
    from . import search
    os.nice(10)  # hours of work that nobody waits for at the keyboard
    arms, model = arms_of(args), model_of(args)
    for spec in arms.values():
        if isinstance(spec, dict):
            core.lower(spec, model)
    paths, provider = search.tasks(args.tasks, args.only or ()), source(args, args.provider or "")

    def report(info):
        if "note" in info:
            print(info["note"], file=sys.stderr)
        elif args.json:
            print(json.dumps(info, ensure_ascii=False), flush=True)
        else:
            trial_line(args, info)
    try:
        rows = search.bench(paths, arms, model, provider, args.n, args.jobs, report, args.budget, log=args.log, **limits(args))
    except KeyboardInterrupt:
        print("stopped" + (f"; the same command goes on where this was, with the trials in {args.log}" if args.log else ", and without --log nothing of it is kept"), file=sys.stderr)
        raise
    finally:
        provider.close()
    if args.json:
        return WORKED
    base = next(iter(arms))
    for arm in arms:
        got = [r for r in rows if r["arm"] == arm]
        if not got:
            continue
        solved, known = sum(bool(r["passed"]) for r in got), [r["usd"] for r in got if r["usd"] is not None]
        usd = f"${sum(known) / len(known):.3f}" + (f" (of {len(known)} runs, the rest didn't say)" if len(known) < len(got) else "") if known else "cost not reported"
        line = f"{arm:<12} {solved}/{len(got)} passed  {usd} and {span(sum(r['secs'] for r in got) / len(got))} a run"
        if arm != base:
            score, cost = search.compare(rows, base, arm, search.passed), search.compare(rows, base, arm, search.price)
            line += (f"\n{'':<12} against {base}: {score['diff']:+.1%} solved (95% {score['low']:+.1%} to {score['high']:+.1%}, p {score['p']:.2g}), "
                     + (f"{signed(cost['diff'])} (p {cost['p']:.2g}), " if cost["tasks"] else "") + f"{score['tasks']} tasks")
        print(line)
    return WORKED


def cmd_search(args) -> int:
    from . import search
    os.nice(10)
    spec, model = spec_file(args.spec), model_of(args)
    if not (os.access(args.spec, os.W_OK) and os.access(Path(args.spec).resolve().parent, os.W_OK)):
        raise LabError(f"{args.spec} can't be written to, and that is where the result goes")
    provider = source(args, args.provider or "")
    say = (lambda line: None) if args.json else (lambda line: print(line, flush=True))
    try:
        found = search.search(spec, model, search.tasks(args.tasks, args.only or ()), provider, args.n, args.jobs, say, args.budget,
                              lambda info: trial_line(args, info), log=args.log, **limits(args))
    finally:
        provider.close()
    if found["accept"]:
        spec = search.found_for(spec_file(args.spec), model, found["change"], {k: found[k] for k in ("why", "score", "cost", "base", "trials", "held_out")})  # it may have been edited meanwhile
        write(Path(args.spec), json.dumps(spec, indent=1, ensure_ascii=False) + "\n")
    if args.json:
        print(json.dumps(found))
    else:
        score, cost = found["score"], found["cost"]
        print(f"{score['diff']:+.1%} solved (95% {score['low']:+.1%} to {score['high']:+.1%}, p {score['p']:.2g}), {signed(cost['diff'])} a run (p {cost['p']:.2g})")
        print(f"{found['why']}: {'written to ' + args.spec if found['accept'] else args.spec + ' is unchanged'}  ({found['trials']} runs, ${found['usd']:.2f})")
    return WORKED if found["accept"] else FAILED


def cmd_verify(args) -> int:
    from . import verify
    return verify.main(args)


def cmd_acp(args) -> int:
    from . import acp
    return acp.main(args)


def cmd_tui(args) -> int:
    from . import acp
    return acp.tui(args)


# The command line

def parser() -> argparse.ArgumentParser:
    top = argparse.ArgumentParser(prog="lab", usage="lab COMMAND ...", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter, add_help=False)
    top.add_argument("-h", "--help", action="help", help=argparse.SUPPRESS)
    commands = top.add_subparsers(dest="command", prog="lab", metavar="COMMAND", help=argparse.SUPPRESS)

    def command(name, func, about, *parents):
        p = commands.add_parser(name, description=about, parents=parents)
        p.set_defaults(func=func)
        return p

    say = argparse.ArgumentParser(add_help=False)
    say.add_argument("--json", action="store_true", help="print the result as JSON, one object a line where there are several")
    terms = argparse.ArgumentParser(add_help=False, parents=[say])
    terms.add_argument("--max-usd", metavar="USD", type=number(float, 0.01), help="stop a run once it has spent this much; `say` starts a new count")
    terms.add_argument("--max-time", metavar="TIME", type=duration, help="stop a run after this long (90s, 10m, 2h)")
    terms.add_argument("-v", "--verbose", action="store_true", help="steps on stderr as they happen (the default on a terminal)")
    terms.add_argument("-q", "--quiet", action="store_true", help="no steps on stderr")
    drive = argparse.ArgumentParser(add_help=False, parents=[terms])
    drive.add_argument("--check", metavar="CMD", default="", help="a command that exits 0 if the work is right, run when the agent is done, for 30 minutes at most (for `say` and `fork`: the run's last one)")
    change = argparse.ArgumentParser(add_help=False)
    change.add_argument("--harness", metavar="FILE", help="a harness spec (`lab harness` prints the default)")
    alter = argparse.ArgumentParser(add_help=False)
    alter.add_argument("--set", metavar="KEY=VALUE", action="append", help="change one harness key; @FILE takes the value from a file")
    which = argparse.ArgumentParser(add_help=False)
    which.add_argument("--model", help="default: $LAB_MODEL, or the calling run's")
    where = argparse.ArgumentParser(add_help=False)
    where.add_argument("--provider", help="default: the one Wizard would use for the model")
    many = argparse.ArgumentParser(add_help=False)
    many.add_argument("-j", "--jobs", metavar="N", type=number(int, 1), default=8, help="runs at once (8)")
    pick = argparse.ArgumentParser(add_help=False)
    pick.add_argument("--hint", metavar="TEXT", action="append", help="something for one copy to try; give it once per copy")
    pick.add_argument("--all", action="store_true", help="let every copy finish and keep the cheapest that passes")
    behind = argparse.ArgumentParser(add_help=False)
    behind.add_argument("--bg", action="store_true", help="print the run's id and go on without waiting (`lab wait ID`)")

    from .audit import tree
    p = command("tree", tree, "Assignments, cumulative spend and goal checks by run.", say)
    p.add_argument("id")
    from .context import command as context_command
    p = command("ctx", context_command, "Edit completed steps next turn. replace reads a summary on stdin, import reads {step: summary} (empty drops, null restores). Preview estimates tokens and equal-price break-even turns.")
    p.add_argument("op", choices="ls export drop replace restore pin unpin import preview apply reset read edit agent".split())
    p.add_argument("keys", nargs="*", help="step numbers or inclusive ranges A:B, reference name, or on/off for edit or agent")
    p.add_argument("--horizon", type=number(int, 1), help="stage if the estimated cache refill takes more turns than this to repay")
    p.add_argument("--stage", action="store_true", help="accumulate edits until lab ctx apply")
    p = command("run", cmd_run, "Run the agent on a task in a directory, which it changes in place.", drive, which, where, change, alter, many, pick, behind)
    p.add_argument("task", help="what to do: text, a file with it, or - for stdin")
    p.add_argument("--dir", default=".", help="where to work (here)")
    p.add_argument("-n", type=number(int, 1), default=1, help="run this many at once, each on its own copy, and keep one that passes --check")
    p.add_argument("--plain", action="store_true", help="use the real /tmp; the run can't be forked")
    p = command("try", cmd_try, "Fork a run where it is now, several times, and keep the files of one that passes. Without --check, of the cheapest that finishes.",
                drive, alter, many, pick)
    p.add_argument("id", nargs="?", help="default: the run this is called from")
    p.add_argument("-n", type=number(int, 1), default=3, help="copies (3)")
    p = command("fork", cmd_fork, "Continue a run from an earlier step on a copy of its files as they were then. The original is not touched.",
                drive, which, change, alter, many, behind)
    p.add_argument("id")
    p.add_argument("--at", metavar="STEP", type=number(int, 1), help="go again from before this step (default: from where the run is)")
    p.add_argument("--say", metavar="TEXT", help="a message to continue with")
    p.add_argument("-n", type=number(int, 1), default=1, help="this many forks at once")
    p.add_argument("--no-run", action="store_true", help="only make the forks and print where their files are")
    p = command("say", cmd_say, "Tell a running run something, or continue one that ended.", drive, behind)
    p.add_argument("id")
    p.add_argument("text", help="text, a file with it, or - for stdin")
    p = command("show", cmd_show, "What a run did. With --step, everything about one step.", say)
    p.add_argument("id")
    p.add_argument("--step", type=number(int, 1), metavar="STEP")
    p.add_argument("--full", action="store_true", help="with --step: the exact request sent. With --json: the whole log")
    p.add_argument("--diff", action="store_true", help="the changes to the files, not only their names")
    p = command("ls", cmd_ls, "The last 20 runs.", say)
    p.add_argument("--all", action="store_true", help="all of them")
    p.add_argument("--running", action="store_true", help="only the ones running")
    p = command("diff", cmd_diff, "Where two runs part, and how their files differ in the end.", say)
    p.add_argument("a")
    p.add_argument("b")
    p.add_argument("--stat", action="store_true", help="name the files that differ, without the patch")
    p = command("replay", cmd_replay, "Rebuild every request of a run from its log and compare with what was sent. With a change, show the first request it alters.", change, alter)
    p.add_argument("id")
    p = command("wait", cmd_wait, "Wait for runs to end and print how each went.", say)
    p.add_argument("ids", nargs="+", metavar="ID")
    p.add_argument("--any", action="store_true", help="return when one has ended")
    p.add_argument("--timeout", type=duration, default=0.0, metavar="TIME", help="give up after this long (exit 1)")
    p = command("stop", cmd_stop, "Stop runs. What they did so far is kept, and `lab say` continues them.")
    p.add_argument("ids", nargs="+", metavar="ID")
    p = command("apply", cmd_apply, "Bring a fork's changes into the directory it was forked from.")
    p.add_argument("id")
    p = p.add_mutually_exclusive_group()
    p.add_argument("--force", action="store_true", help="make the files exactly the fork's, whatever changed there since")
    p.add_argument("--instead", action="store_true", help="first take back the other fork of the same run that is applied")
    p.add_argument("--undo", action="store_true", help="take back what the apply changed, and nothing else")
    p = command("rm", cmd_rm, "Delete runs and their snapshots.")
    p.add_argument("ids", nargs="*", metavar="ID")
    p.add_argument("--older", type=number(float, 0), metavar="DAYS", help="every run started longer ago than this")
    p = command("forget", cmd_forget, "Inside a run: drop the output of old steps from the context.")
    p.add_argument("steps", nargs="+", type=int, metavar="STEP")
    p = command("bisect", cmd_bisect, "Find the step where a run went wrong, by continuing from earlier steps and seeing how often that still works.", drive, many)
    p.add_argument("id")
    p.add_argument("-n", type=number(int, 1), default=4, help="continuations from each step tried (4)")
    p = command("harness", cmd_harness, "Print a harness as compiled for a model, its hash on stderr.", which, alter)
    p.formatter_class = argparse.RawDescriptionHelpFormatter
    p.epilog = "A harness is a JSON object with any of these keys, and optionally `models`, {PATTERN: {KEY: VALUE}},\nfor what one model gets instead, and `space`, {KEY: [VALUE...]}, for `lab search` to try. The default has an\nentry for claude-sonnet-5-6 already; what a file sets wins over it.\n\n  system        what the model is told first; {dir} is the directory and {meter} says that it sees what it\n                used, if `meter` is on\n" \
        + "\n".join(f"  {k:<12}  {v['about']} ({json.dumps(v['default'])})" for k, v in core.DATA["harness"].items())
    p.add_argument("file", nargs="?")
    p = command("bench", cmd_bench, "Run harnesses over a folder of tasks and compare them.", terms, which, where, many)
    p.add_argument("--tasks", metavar="DIR", required=True, help="a folder of tasks, each with task.md, files/ and check.sh")
    p.add_argument("--harness", metavar="FILE", action="append", help="one per arm, the first is the base: a spec, `default`, or NAME=cmd:COMMAND for another agent (the task is on its stdin)")
    p.add_argument("--only", metavar="TASK", action="append", help="just this task")
    p.add_argument("-n", type=number(int, 1), default=3, help="runs of each task under each harness (3)")
    p.add_argument("--budget", type=number(float, 0.01), default=0.0, metavar="USD", help="start no more runs once this much is spent, the ones in --log included")
    p.add_argument("--log", type=Path, metavar="FILE", help="keep each finished trial here, and don't run the ones that are in it again")
    p = command("search", cmd_search, 'Find what a model does best with, from the choices in the spec\'s "space", and write it into the spec if held-out tasks agree.',
                terms, which, where, many)
    p.add_argument("spec")
    p.add_argument("--tasks", metavar="DIR", required=True)
    p.add_argument("--only", metavar="TASK", action="append", help="just this task")
    p.add_argument("-n", type=number(int, 1), default=4, help="runs of each held-out task (4)")
    p.add_argument("--budget", type=number(float, 0.01), default=0.0, metavar="USD", help="spend about this much at most, the runs in --log included")
    p.add_argument("--log", type=Path, metavar="FILE", help="keep each finished trial here, and don't run the ones that are in it again")
    p = command("verify", cmd_verify, "Check that another implementation of the harness takes the same next action after every event of recorded and made-up logs.")
    p.add_argument("ids", nargs="*", metavar="ID", help="recorded runs (default: all)")
    p.add_argument("--core", metavar="CMD", required=True, help="a command that reads one {spec, model, dir, log} a line and answers {harness, next}")
    p.add_argument("--fuzz", type=number(int, 0), default=200, metavar="N", help="made-up logs to try as well (200)")
    p.add_argument("--seed", type=int, default=0)
    command("acp", cmd_acp, "Speak the Agent Client Protocol on stdin and stdout.", which, where, change, alter)
    p = command("tui", cmd_tui, "Open Wizard's interface on a new run, or on an old one.", which)
    p.add_argument("id", nargs="?")
    return top


def full() -> str:
    """The folder whose disk is full. A write that fails doesn't say."""
    def left(path):
        try:
            return shutil.disk_usage(path).free
        except OSError:
            return math.inf
    return min((str(home()), os.getcwd(), tempfile.gettempdir()), key=left)


SAVES = (cmd_run, cmd_try, cmd_fork, cmd_say, cmd_bisect, cmd_diff, cmd_apply, cmd_bench, cmd_search, cmd_acp)


def main(argv=None) -> int:
    for fd, (name, mode) in enumerate((("stdin", "r"), ("stdout", "w"), ("stderr", "w"))):
        try:
            usable = fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_ACCMODE != (os.O_WRONLY if mode == "r" else os.O_RDONLY)
        except OSError:
            usable = False
        if not usable:  # started with it closed, or it has since become some file the loader opened (nix-ld does that)
            os.dup2(os.open(os.devnull, os.O_RDWR), fd)
            setattr(sys, name, open(fd, mode, closefd=False))
    top = parser()
    args = top.parse_args(argv)
    if not args.command:
        top.print_help()
        return BROKE

    def interrupt(*_):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, interrupt)
    if signal.getsignal(signal.SIGHUP) == signal.SIG_DFL:  # its terminal was closed, and nobody said `nohup`
        signal.signal(signal.SIGHUP, interrupt)
    sys.stdout.reconfigure(errors="backslashreplace")  # a file's name can be any bytes
    sys.stderr.reconfigure(errors="backslashreplace")
    try:
        with at_work() if args.func in SAVES else contextlib.nullcontext():
            code = args.func(args)
        sys.stdout.flush()
        return code
    except (LabError, core.BadHarness) as error:
        print(f"lab: {error}", file=sys.stderr)
        return BROKE
    except KeyboardInterrupt:
        return 130
    except BrokenPipeError:
        os.dup2(os.open(os.devnull, os.O_WRONLY), 1)  # `lab show r1 | head`
        return WORKED
    except OSError as error:  # a full disk, a folder that is gone or not ours
        where = error.filename or (full() if error.errno == errno.ENOSPC else "")
        print(f"lab: {error.strerror or error}" + (f": {where}" if where else ""), file=sys.stderr)
        if error.errno == errno.ENOSPC:
            os.dup2(os.open(os.devnull, os.O_WRONLY), 1)  # or Python tries once more on the way out
        return BROKE
    except Exception:  # ours to fix, but 1 would say the task failed
        traceback.print_exc()
        return BROKE
