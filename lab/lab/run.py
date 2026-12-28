"""Drive a run: ask the core what to do next, do it, write down what happened."""
import fcntl
import json
import math
import os
import re
import shlex
import shutil
import signal
import threading
import time
from pathlib import Path

from . import audit, core
from .apply import missing
from .box import Box, private_mounts
from .files import TMP, Files, checkout, copy_live, git_dirs
from .files import named as named_in
from .model import Refused, timed
from .store import LabError, Run, clean, home, python, unlock, write

CHECK_TIMEOUT = 1800


def clip(done: dict, limit: int, path: str) -> str:
    """A command's output as the model gets it: all of it, or the start and the end, cut where a line ends if it can be."""
    if not done["end"]:
        return done["start"]
    head, tail = done["start"][: limit // 2], done["end"][-(limit // 2):]
    head = head[: head.rfind("\n") + 1] or head
    tail = tail[tail.find("\n") + 1:] or tail
    where = "and the file with all of it was deleted" if done["lost"] else f"all of it in {path}"
    return f"{head}\n[cut here: this is {count(done['size'])} bytes long, {where}]\n\n{tail}"


def span(secs: float) -> str:
    secs = int(secs)
    return f"{secs}s" if secs < 60 else f"{secs // 60}m {secs % 60:02}s" if secs < 3600 else f"{secs // 3600}h {secs % 3600 // 60:02}m"


def count(n: int) -> str:
    return str(n) if n < 1000 else f"{n / 1000:.0f}k" if n < 1e6 else f"{n / 1e6:.1f}M"


class Driver:
    """One run and everything alive because of it: its command box, its model, its lock."""

    def __init__(self, run: Run, source, listen=None, session=False, team=None):
        self.team, self.children = team, {}
        self.session = session  # held by an interface, between turns too
        self.run, self.source, self.listen = run, source, listen or (lambda event: None)
        self.max_usd, self.max_secs = run.head.get("max_usd", 0), run.head.get("max_secs", 0)
        self.queue = {}  # what others left for this run, by its file, waiting for the calls in progress to be answered
        self.stop, self.box, self.checking = threading.Event(), None, None
        if "top" not in run.head:  # made by `wizard -p --harness`, which takes no snapshots and has no use for it
            top = str(checkout(Path(run.head["dir"])))
            run.update(top=top, files=top)
        self.work = Path(run.head["files"])
        self.files = Files(run) if run.head["snapshots"] else None

    def __enter__(self):
        self.run.acquire()
        try:
            if not self.team and "profile" in self.run.harness:
                from .team import recover
                recover(self.run)
            self.log, self.since = self.run.log(), time.monotonic()
            self.state = core.State(self.run.harness, self.run.head, self.log)
            info = self.run.info(self.log)
            self.usd = self.paid = info["own_usd"]  # the limit is on what this goes on to spend
            self.run.update(paid=self.paid, session=self.session)
            self.window = next((e["window"] for e in reversed(self.log) if e.get("window")), 0)
            self.started = time.monotonic()
            shim()
            head = self.run.head
            scratch = ".lab-output" if any(Path(path).is_relative_to("/tmp/lab") for path in head["named"]) else "lab"  # the task's own, not ours
            self.scratch = f"/tmp/{scratch}" if head["private"] else str(self.run.path / "tmp" / scratch)
            (self.run.path / "tmp" / scratch).mkdir(exist_ok=True)
            self.real = self.shared()
            self.box = Box(head["dir"], head["top"], head["files"], self.run.path / "tmp", head.get("layers", ()), head["private"], {**head.get("lent", {}), **self.real}, head.get("hide", ()), {
                **({} if git_dirs(self.work) else {"GIT_CEILING_DIRECTORIES": os.path.dirname(head["top"])}),  # see `checkout`
                "LAB_RUN": self.run.id, "LAB_HOME": str(home()), "LAB_DEPTH": "3" if "profile" in self.run.harness else str(int(os.environ.get("LAB_DEPTH", 0)) + 1),
                "PATH": f"{home() / 'bin'}:{os.environ.get('PATH', '/usr/bin:/bin')}",
                "PAGER": "cat", "GIT_PAGER": "cat", "TERM": "dumb"})
        except BaseException:
            self.run.release()
            raise
        if "profile" in self.run.harness and not self.team:
            from .team import Team
            self.team = Team(self)
        self.watch = watch(self.run, self.cancel)
        return self

    def shared(self) -> dict:
        """The paths in /tmp the run was told of that exist. It works on the real ones, a fork on copies of the files and in the real folders."""
        if not self.run.head["private"]:
            return {}
        for path in self.run.head["named"]:  # a path in a folder that exists can be written to without making the folder first
            if os.path.isdir(os.path.dirname(path)):
                (self.run.path / "tmp" / os.path.relpath(path, TMP)).parent.mkdir(parents=True, exist_ok=True)
        for path in self.run.head.get("given", ()):
            if not os.path.lexists(path):  # deleted since, so what is left of it here goes too, or it would be handed over again
                mine = self.run.path / "tmp" / os.path.relpath(path, TMP)
                shutil.rmtree(mine, ignore_errors=True) if mine.is_dir() and not mine.is_symlink() else mine.unlink(missing_ok=True)
        paths = {path: path for path in self.run.head["named"] if os.path.exists(path)}
        if self.run.head.get("parent"):
            own_copies(self.run)
            paths = {path: path for path in paths if os.path.isdir(path)}
        else:
            self.give(paths)
        for path in map(str, git_dirs(self.work) or () if not self.run.head.get("parent") else ()):  # it may be somewhere else
            if path.startswith("/tmp/"):
                paths[path] = path
        return paths

    def name(self, text: str):
        """Make the paths in /tmp a text mentions the real ones from here on, whoever says it and whenever: a task, a message, a check."""
        found = [path for path in named(text) if not Path(path).is_relative_to(self.run.head["top"])]
        if new := set(found) - set(self.run.head["named"]):
            self.run.update(named=sorted({*self.run.head["named"], *new}))
        if not found or not self.run.head["private"]:
            return
        if self.scratch == "/tmp/lab" and any(Path(path).is_relative_to(self.scratch) for path in found):
            self.scratch = "/tmp/.lab-output"
            (self.run.path / "tmp/.lab-output").mkdir(exist_ok=True)
        self.bind({path: real for path, real in self.shared().items() if path in found and path not in self.real})

    def give(self, paths):
        """Write down which paths in /tmp it works on the real ones of."""
        if new := {*paths} - {*self.run.head.get("given", ())}:
            self.run.update(given=sorted({*self.run.head.get("given", ()), *new}))

    def bind(self, paths: dict):
        for path in paths:
            self.box.bind(path)
        self.real.update(paths)

    def hand_over(self):
        """What the run made at a path in /tmp it was told of goes where whoever named it will look for it, and it goes on with that one."""
        for path in self.run.head["named"] if self.run.head["private"] and not self.run.head.get("parent") else ():
            made = self.run.path / "tmp" / os.path.relpath(path, "/tmp")
            if made.exists() and not os.path.exists(path):
                os.makedirs(os.path.dirname(path), exist_ok=True)
                near = Path(f"{path}.lab-{self.run.id}")  # whole or not at all, or the rest would never follow
                try:
                    copy_live(made.resolve(), near)
                    if not near.exists():  # a pipe, or gone by now
                        continue
                    os.rename(near, path)
                finally:
                    shutil.rmtree(near) if near.is_dir() else near.unlink(missing_ok=True)
                self.bind({path: path})
                self.give([path])
                if made.is_file() and not made.is_symlink():
                    made.chmod(0o600)
                    os.truncate(made, 0)  # like the others that are mounted, or a fork would take it for the file as it is now

    def __exit__(self, *_):
        self.watch.set()
        if self.children:
            self.team.close(self)
        if self.box:
            self.box.close()
        self.run.release()

    def cancel(self):
        """Stop from another thread: the reply in flight is dropped and the command running is killed."""
        self.stop.set()
        for job in list(self.children.values()):
            job.cancel()
        for box in (self.box, self.checking):
            if box and box.proc.poll() is None:
                box.proc.send_signal(signal.SIGTERM)

    def add(self, event: dict):
        self.since = time.monotonic()
        self.run.append(event)
        self.log.append(event)
        self.state.add(event)
        if self.team:
            self.team.record(self, event)
        self.listen(event)

    def say(self, words: str):
        """What the user says next."""
        self.name(words)
        self.hear(words)

    def hear(self, words: str):
        """A message for the model. Calls a crash or an interrupt left open are answered first, or no provider takes the history."""
        self.settle("Interrupted. It may have run in part.")
        self.add({"kind": "user", "text": clean(words)})

    def settle(self, why: str):
        for call in list(self.state.pending):
            self.add({"kind": "result", "id": call["id"], "text": why, "exit": None, "secs": 0.0})

    def drive(self, check="") -> str:
        """Run until the model is done or something stops it. Returns the status."""
        lost = 0
        if "final" in self.run.head:  # that of the turn before
            self.run.update("final")
        try:
            if self.log and self.log[-1]["kind"] not in ("user", "end", "check"):
                self.settle("Interrupted. It may have run in part.")
            repairs = 0
            while True:
                while (status := self.step()) is None:
                    pass
                if status != "done" or not audit.active(self):
                    break
                self.team.close(self)
                reason = audit.assess(self, check)
                if self.stop.is_set():
                    raise KeyboardInterrupt
                # Never certify a stale revision if the user changed the brief during review.
                self.inbox()
                if self.queue:
                    self.deliver()
                    if self.state.messages[-1]["role"] == "user":
                        repairs = 0
                        continue
                self.add({"kind": "assessment", "passed": not reason, "why": reason})
                if not reason:
                    break
                if repairs >= self.run.harness["repairs"]:
                    return self.ended("rejected", why=reason)
                self.add({"kind": "note", "why": "repair", "text": reason + "\nFix this and verify again."})
                repairs += 1
        except KeyboardInterrupt:
            lost = self.lost()
            status = "stopped" if self.stop.is_set() or self.left() > 0 else "out of time"
        except Refused as error:
            status = "out of context" if error.kind == "context" else "model error"
            return self.ended(status, why=str(error), secs=self.lost())
        return self.ended(status, **({"secs": lost} if lost else {}))

    def ended(self, status: str, **more) -> str:
        """Close a turn: what the files are now is the run's result until it goes on."""
        if self.children:
            self.team.close(self)
        if self.team:
            more["wall"] = round(time.monotonic() - self.started, 3)
        self.add({"kind": "end", "status": status, **more})
        self.hand_over()
        if self.files:
            self.run.update(final=self.files.save())
        return status

    def finish(self, check="") -> str:
        """Drive the run and check it, and go on if somebody spoke to it meanwhile."""
        self.name(check)
        while True:
            status = self.drive(check)
            if check and status not in ("stopped", "model error") and not (audit.active(self) and status in ("done", "rejected")):
                self.check(check)
            if status in ("stopped", "model error"):
                return status
            self.inbox()
            if not any(e["kind"] == "user" for e in self.queue.values()):
                return status
            self.deliver()

    def left(self) -> float:
        own = self.started + self.max_secs - time.monotonic() if self.max_secs else float("inf")
        return min(own, self.team.until(self) - time.monotonic()) if self.team else own

    def lost(self) -> float:
        """What the reply or the command that was cut off has taken, which nothing else in the log says."""
        return round(time.monotonic() - self.since, 1)

    def step(self):
        if self.stop.is_set():
            raise KeyboardInterrupt
        if not self.state.pending:
            self.inbox()
            self.deliver()
        todo = self.state.next()
        do = todo["do"]
        if do == "end":
            return todo["status"]
        if do == "note":
            self.add({"kind": "note", "why": todo["why"], "text": todo["text"]})
        elif do == "rewrite":
            self.add(todo["event"])
        elif do == "refuse":
            for call in list(todo["calls"]):
                self.add({"kind": "result", "id": call["id"], "text": todo["text"], "exit": None, "secs": 0.0})
        elif do == "exec":
            self.execute(list(todo["calls"]))
        else:
            if self.max_usd and self.usd - self.paid >= self.max_usd:
                return "out of money"
            if self.left() <= 0:
                return "out of time"
            if self.team:
                with self.team.slot(self):
                    if reason := self.team.exhausted(self):
                        return reason
                    self.sample(todo["request"])
            else:
                self.sample(todo["request"])

    def sample(self, request: dict):
        snap = self.files.save() if self.files else None
        self.add({"kind": "sample", "step": self.state.step + 1, "sha": core.sha(request), "snap": snap, "at": round(time.time(), 1)})
        try:
            done = timed(self.source, request, lambda part: self.listen({"kind": "part", **part}), Until(self))
        except Refused as error:
            # Too long for the model. Old output goes, and if there is none, all but the last step's.
            results = error.kind == "context" and (self.state.droppable() or self.state.droppable(set(range(self.state.step))))
            if not results:
                raise
            self.add(self.state.rewrite(results, "too long"))
            return
        for call in core.calls(done["message"]):  # some providers number the calls of each reply from 0
            if call["id"] in self.state.where:
                call["id"] = f"{call['id']}_{self.state.step + 1}"
        self.window = done["window"] or self.window
        self.usd += done["cost_usd"] or 0
        self.add({"kind": "reply", "message": done["message"], "stop": done["stop"] or "", "model": done["model"], "provider": done.get("provider", ""), "usage": done["usage"],
                  "usd": done["cost_usd"], "window": done["window"], "secs": done["secs"]})

    def execute(self, calls: list):
        for n, call in enumerate(calls):
            name, args = call["function"]["name"], call["function"]["arguments"]
            self.listen({"kind": "start", "id": call["id"], "name": name, "arguments": args})
            try:
                words, code, secs = getattr(self, f"tool_{name}")(args, f"{self.state.step}.{n + 1}") if name in self.state.visible \
                    else (f"There is no tool '{name}'.", None, 0.0)
            except (KeyError, TypeError, ValueError, AttributeError, OverflowError) as error:
                words, code, secs = f"Not run: bad arguments for {name} ({error}).", None, 0.0
            except LabError:
                if self.stop.is_set():
                    raise KeyboardInterrupt from None
                raise
            self.inbox()
            if self.children and (finished := self.team.collect(self)):
                words += f"\n[finished: {', '.join(finished)}; agent wait for reports]"
            if n == len(calls) - 1 and self.run.harness["meter"]:
                words += f"\n\n{self.meter()}"
            self.add({"kind": "result", "id": call["id"], "text": words, "exit": code, "secs": secs})

    def inbox(self):
        """Take what `lab` commands left for this run: money spent on copies, steps to forget, something the user said."""
        folder, spent = self.run.path / "inbox", {}
        for path in sorted(folder.glob("*.json")) if folder.exists() else []:
            if path not in self.queue:
                event = json.loads(path.read_text())
                (spent if event["kind"] == "spent" else self.queue)[path] = event
        if spent:
            usd = sum(event["usd"] for event in spent.values())
            self.usd += usd
            self.add({"kind": "spent", "usd": round(usd, 6)})
            for path in spent:
                path.unlink()

    def deliver(self):
        for path, event in list(self.queue.items()):
            if event["kind"] == "user":
                self.name(event["text"])
                self.hear(event["text"])
            elif event["kind"] in ("visibility", "delegation", "pins", "context"):
                self.add(event)
            else:
                results = self.state.droppable(set(event["steps"]))
                if results:
                    self.add(self.state.rewrite(results, "forget"))
            path.unlink()  # not before it is in the log, or a kill in between would lose it
            del self.queue[path]

    def meter(self) -> str:
        used = f"{count(self.state.tokens)} of {count(self.window)} tokens" if self.window else f"{count(self.state.tokens)} tokens"
        return f"[step {self.state.step}, context {used}, ${self.usd:.2f}, {span(time.monotonic() - self.started)}]"

    def tool_agent(self, args, name):
        start = time.monotonic()
        try:
            result = self.team.command(self, args)
            return core.canonical(result), 0, round(time.monotonic() - start, 2)
        except LabError as error:
            return str(error), 1, round(time.monotonic() - start, 2)

    def command(self, box, command, limit, path, output):
        # Workers share the root's provider and policy. A model-supplied worker
        # check is a shell command too, even when run in a disposable copy.
        hooks = getattr(self.source, "hooks", None)
        if not hooks:
            return box.run(command, limit, path, output)
        try:
            hooks("pre_tool_use", command)
        except LabError as error:
            return dict(start=f"Blocked: {error}", end="", exit=2, secs=0, writes=False, killed=False)
        if self.stop.is_set():
            raise KeyboardInterrupt
        done = box.run(command, min(limit, self.run.harness["max_timeout"]), path, output, hook_output=True)
        note = hooks("post_tool_use", command, tool_output=done.pop("hook_output", done["start"]), is_error=done["exit"] != 0)
        if note:
            done["start"] = note + "\n" + done["start"]
        return done

    def tool_bash(self, args: dict, name: str):
        command = args["command"]
        if not isinstance(command, str) or "\0" in command:
            raise TypeError("`command` must be text")
        limit = max(1, min(int(args.get("timeout") or self.run.harness["timeout"]), self.run.harness["max_timeout"]))
        limit = max(1, math.ceil(min(self.left(), limit)))
        done = self.command(self.box, command, limit, f"{self.scratch}/{name}.txt", self.run.harness["output"])
        words = clip(done, self.run.harness["output"], f"{self.scratch}/{name}.txt").rstrip("\n")
        if done["writes"]:
            words += "\n[still running in the background; " + ("the file with what it prints was deleted]" if done["lost"] else f"what it prints goes to {self.scratch}/{name}.txt]")
        if done["killed"]:
            words += f"\n[killed {done['killed']}]"
        elif done["exit"]:
            words += f"\n[exit {done['exit']}]"
        return words.lstrip("\n") or "[no output]", done["exit"], done["secs"]

    def tool_edit(self, args: dict, name: str):
        path, old, new = args["path"], args["old"], args["new"]
        if not all(isinstance(x, str) for x in (path, old, new)) or "\0" in path:
            raise TypeError("`path`, `old` and `new` must be text")
        done = self.box.edit(path, old, new)
        if "error" in done:
            return f"{path} was not changed: {done['error']}.", 1, 0.0
        return f"{'Created' if done['created'] else 'Edited'} {path}.", 0, 0.0

    def check(self, command: str, box=None, **evidence) -> bool:
        """Run the test of the outcome where the run's commands ran."""
        path = str(self.run.path / "check.txt")
        try:
            limit = min(CHECK_TIMEOUT, max(1, math.ceil(self.left()))) if self.team and (self.team.root is not self or evidence) and math.isfinite(self.left()) else CHECK_TIMEOUT
            self.checking = box or self.box
            try:
                if self.stop.is_set():
                    return False
                done = self.command(self.checking, command, limit, path, 8000)
            finally:
                self.checking = None
        except LabError:
            if self.stop.is_set():
                return False
            raise
        if "trouble" in done:  # says nothing about the work
            raise LabError(f"the check could not be run: {done['trouble']}")
        words = clip(done, 8000, path)
        if not done["end"]:
            write(Path(path), words)
        self.add({"kind": "check", **evidence, "command": command, "exit": done["exit"], "text": words, "secs": done["secs"]})
        if self.files:
            self.files.save()  # what the check left behind is not the run's work, and `unread` need not tell of it
        return done["exit"] == 0


class Until:
    """Set when the run is told to stop, and when its time is up."""

    def __init__(self, driver: Driver):
        self.driver = driver

    def is_set(self) -> bool:
        return self.driver.stop.is_set() or self.driver.left() <= 0


def watch(run: Run, action) -> threading.Event:
    """Call `action` once if `lab stop` asks for this run. Set the event to stop watching."""
    over = threading.Event()

    def look():
        while not over.wait(0.3):
            if (run.path / "stop").exists():
                action()
                return
    threading.Thread(target=look, daemon=True).start()
    return over


def shim():
    """`lab` on the PATH of every command, running this same code."""
    path = home() / "bin" / "lab"
    path.parent.mkdir(parents=True, exist_ok=True)
    body = f'#!/bin/sh\nexec {shlex.join(python("from lab.cli import main; sys.exit(main())"))} "$@"\n'
    if not path.exists() or path.read_text() != body:
        write(path, body)
        path.chmod(0o755)


QUOTES = ("''", '""', "``", "“”", "‘’", "„“", "«»")
AFTER = ".!…]}。，、！；：）」』】"  # what ends a sentence or closes a bracket after a path


def named(text: str) -> list:
    """The paths in /tmp a text mentions, and where one is a link, what it leads to if that is there as well. Not /var/tmp/x or ./tmp/x, but -I/tmp/x.

    One with spaces has to be in quotes or have backslashes. What is in quotes may be a command as well, so its words are looked at too."""
    start = r"(?:(?<![\w.~}\-])|(?<=(?<![\w\-])-\w))/tmp/"
    found = set()
    for path in re.findall(start + r"""(?:\\.|[^\s'"`“”‘’„«»;|&<>()$*?,:\\])+""", text, re.ASCII):
        plain = re.sub(r"\\(.)", r"\1", path)
        short = plain.rstrip(AFTER)
        while plain[len(short):len(short) + 1] in ("]", "}") and short.count("[{"["]}".index(plain[len(short)])]) > short.count(plain[len(short)]):
            short += plain[len(short)]  # as in /tmp/a[1]
        found |= {short, *([plain] if os.path.lexists(plain) else [])}
    for left, right in QUOTES:
        found |= {path for path in re.findall(rf"(?<!\w){left}(/tmp/[^{right}\n]*[^{right}\s]){right}", text, re.ASCII) if " " in path}
    found = {os.path.normpath(path) for path in found} - {"/tmp"}
    return sorted(found | {real for path in found if os.path.islink(path) and (real := os.path.realpath(path)).startswith("/tmp/")})


def create(task: str, dir: str, model: str, spec: dict, provider="", plain=False, check="", max_usd=0.0, max_secs=0.0) -> Run:
    """A new run on a directory, which it changes in place."""
    work = Path(dir).resolve()
    if not work.is_dir():
        raise LabError(f"no directory {clean(dir)}")
    if clean(str(work)) != str(work):
        raise LabError(f"the name of {clean(dir)} is not UTF-8, so no model could be told it")
    task = clean(task)
    why = "asked to run without private mounts" if plain else private_mounts()
    harness = core.lower(spec, model)
    top = checkout(work)
    run = Run.create({"dir": str(work), "top": str(top), "files": str(top), "model": model, "provider": provider, "private": not why, "snapshots": True, "why_plain": why,
                      "max_usd": max_usd, "max_secs": max_secs, "check": check,
                      "named": [p for p in named(f"{task}\n{check}") if not Path(p).is_relative_to(top)]},
                     core.plain(harness) if why else harness, [{"kind": "user", "text": task}] if task else [])
    if harness.get("profile"):
        run.update(agent_protocol=2)
    big = Files(run).too_big()
    if big and top != work and not Files(run).tracks(work.relative_to(top)):  # a new project in a home directory that happens to be a repository
        run.update(top=str(work), files=str(work))
        big = Files(run).too_big()
    if big:
        run.update(snapshots=False)
    return run


def own_copies(run: Run):
    """Give a fork its own copy of every file in /tmp that its task names. If its parent worked on the real ones, `start` says what those
    were, for `apply` to tell what the fork did to them."""
    mine, start, had = run.path / "tmp", run.head["start"], run.head.get("copied", [])  # looked at before, by this one or its parent: if it is not there now, it was deleted
    names, files = named_in(run.head), Files(run)
    parent = Run(run.head["parent"]).head
    if names and "named" not in start and not parent.get("parent"):  # one that isn't done has yet to hand over what it made
        gone = {*named_in(parent)} if "final" in parent else ()  # it was told of these, so if one is not there now it was deleted
        for name in names:
            if name in gone and not os.path.lexists(TMP / name) and (mine / name).is_file() and not (mine / name).stat().st_size:
                (mine / name).unlink()  # where one was mounted that has since been deleted
        start = {**start, "named": files.pick(mine, [name for name in names if name in gone or os.path.lexists(TMP / name)])}
    shared = [name for name in names if (TMP / name).is_dir()]
    outside = [name for name in names if name not in had and ((TMP / name).is_file() or (TMP / name).is_symlink()) and name not in shared and not any(Path(name).is_relative_to(folder) for folder in shared)]
    new = [name for name in outside if not (mine / name).exists() or not (mine / name).stat().st_size]  # an empty one is where the original was mounted
    for name in new:
        (mine / name).parent.mkdir(parents=True, exist_ok=True)
        (mine / name).unlink(missing_ok=True)
        shutil.copy2(TMP / name, mine / name, follow_symlinks=False)
    if "named" in start:
        start = {**start, "named": files.pick(mine, new, start["named"])}
    if start != run.head["start"] or set(names) - set(had):
        run.update(start=start, copied=sorted({*had, *names}))


def fork(parent: Run, at: int = None, say: str = "", changes: dict = None, model: str = "", answer: str = "", assignment=None, **limits) -> Run:
    """A new run that starts where `parent` was before model call `at` (default: where it is now)."""
    parent.whole()
    log = parent.log()
    if not parent.head["private"]:
        raise LabError(f"{parent.id} can't be forked: {parent.head['why_plain'] or 'it ran without private mounts'}")
    if not parent.head["snapshots"]:
        raise LabError(f"{parent.id} has no file snapshots ({parent.head['top']} is too large for them), so it can't be forked")
    if at is None:
        cut = next((i for i in range(len(log) - 1, -1, -1) if log[i]["kind"] not in ("end", "check")), 0) + 1
        snap = parent.head.get("final") or next((e["snap"] for e in reversed(log) if e["kind"] == "sample"), None)
    else:
        cut, snap = next(((i, e["snap"]) for i, e in enumerate(log) if e["kind"] == "sample" and e["step"] == at), (None, None))
        if cut is None:
            raise LabError(f"{parent.id} has no step {at} (it has {max((e['step'] for e in log if e['kind'] == 'sample'), default=0)})")
    files = Files(parent)
    if not files.work.is_dir():
        raise LabError(f"{files.work} is gone, so {parent.id} can't be forked" + (f". This writes out the files it had: {files.way_to(snap)}" if snap else ""))
    now = files.save()
    snap = now if at is None else snap
    if lost := missing(files, snap, now, parent.head.get("lent", {}).values()):
        raise LabError(f"{parent.id} can't be forked at step {at}: {lost}. This writes out the files of that step: {files.way_to(snap)}")
    head = {**{k: parent.head[k] for k in ("dir", "top", "provider", "private", "snapshots", "why_plain", "max_usd", "max_secs", "named", "copied", "hide", "check") if k in parent.head}, **limits}
    head["named"] = sorted({*head["named"], *(path for path in named(f"{say}\n{answer}") if not Path(path).is_relative_to(head["top"]))})
    model = model or parent.head["model"]
    log = log[:cut]
    if "agent_protocol" in parent.head:
        head["agent_protocol"] = parent.head["agent_protocol"]
    if assignment:
        # Same filesystem machinery as a fork, but no inherited transcript or outstanding calls.
        log = [{"kind": "user", "text": clean(assignment)}]
    elif "role" in parent.head:
        head.update(role=parent.head["role"], depth=parent.head["depth"])
    harness = core.lower({**parent.harness, **(changes or {})}, model)
    # Counted in requests and not in steps: one that got no reply was sent again as the same step.
    sent = sum(e["kind"] == "sample" for e in log)
    past = [p for p in parent.head.get("past", ()) if p["until"] <= sent]
    if sent:
        used, by = asked(parent, sent)
        if past or (used, by) != (harness, model):
            past.append({"until": sent + 1, "harness": used, "model": by})
    run = Run.create({**head, "files": "", "model": model, "parent": parent.id, "at": at or sum(e["kind"] == "reply" for e in log) + 1, "making": True,
                      "inherited_usd": round(sum(e.get("usd") or 0 for e in log), 6), "start": {k: v for k, v in snap.items() if k != "named"}, **({"past": past} if past else {})}, harness, log)
    try:
        with open(run.path / "log.jsonl", "a") as held:  # until it is whole it counts as running
            fcntl.flock(held, fcntl.LOCK_EX)
            fill(run, parent, files, snap, now, log, say, answer)
            unlock(held)
    except BaseException:
        shutil.rmtree(run.path, ignore_errors=True)
        raise
    return run


def fill(run: Run, parent: Run, files: Files, snap: dict, now: dict, log: list, say: str, answer: str):
    """All that makes a new fork one: the files, what is mounted, and the end of its log. A kill in here leaves it marked as `making`."""
    work = run.path / "files"
    run.update(files=str(work))
    files.restore(snap, now, run)
    (work / Path(run.head["dir"]).relative_to(run.head["top"])).mkdir(parents=True, exist_ok=True)
    # The projects' objects this fork reads, by the path each is mounted at: its parent's, and those its parent read.
    lent = {**parent.head.get("lent", {}), str(run.path / "objects"): str(files.repo()[1] / "objects")} if "git" in snap else {}
    run.update(layers=layers(parent, files, run), lent=lent)
    Files(run).seed(snap)
    own_copies(run)
    with open(run.path / "log.jsonl", "a") as out:
        def add(event):
            log.append(event)
            out.write(json.dumps(event, ensure_ascii=False) + "\n")
        pending = core.State(run.harness, run.head, log).pending
        for call in pending:  # the parent is inside this very call: the copy sees it return
            add({"kind": "result", "id": call["id"], "text": answer or "Not run in this copy.", "exit": 0, "secs": 0.0})
        if say:
            add({"kind": "user", "text": clean(say)})
    run.update("making")


def asked(run: Run, nth: int) -> tuple:
    """The harness and the model of the `nth` request in the log. Those a fork inherited went out with the ones of the run they are from."""
    past = next((p for p in run.head.get("past", ()) if nth < p["until"]), None)
    return (past["harness"], past["model"]) if past else (run.harness, run.head["model"])


def layers(parent: Run, files: Files, run: Run) -> list:
    """An overlay for each ignored folder and each repository inside: the parent's below, this run's changes on top. Ignored
    files are copied, but for those that can't be read: the fork's `unread`. A path is relative to the project, or absolute: something in the run's own directory, such as its /tmp, or in a .git elsewhere."""
    ours = lambda path: str(run.path / Path(path).relative_to(parent.path)) if Path(path).is_relative_to(parent.path) else path
    unread = [path for path in files.unread() if not os.access(files.work / path, os.R_OK)]
    copied, out, above = [], [], {ours(l["path"]): l for l in parent.head.get("layers", ())}
    outside = lambda part: {p.rstrip("/") for p in files.ignored(part)} | {*files.loose(part)[0], *files.loose(part)[2]}
    paths = {path: Path(parent.head["files"]) / path for path in outside("tree") | set(above)}
    paths.update({str(run.path / "tmp" / path): parent.path / "tmp" / path for path in outside("tmp")})
    top = Path(parent.head["top"])
    while around := next((path for path in paths if home().is_relative_to(top / path)), None):  # home is mounted as it is, see box.py
        source = paths.pop(around)
        if top / around != home():
            paths.update({f"{around}/{name}": source / name for name in os.listdir(source)})
    mine, theirs = Files(run).repo(), files.repo()
    if mine:
        for part in ("modules", "lfs", *(("worktrees",) if theirs[0] == theirs[1] else ())):  # what submodules, git-lfs and worktrees keep in the .git
            if os.path.isdir(theirs[1] / part):
                paths.setdefault(str(mine[1] / part), theirs[1] / part)
        if theirs[0] != theirs[1] and os.path.isdir(theirs[0] / "modules"):  # those of a worktree, which its submodules name by the whole path
            paths[str(theirs[0] / "modules")] = theirs[0] / "modules"
    for path, source in sorted(paths.items()):
        if path in above:
            lower = [above[path]["upper"], *above[path]["lower"]]
        elif source.is_dir() and not source.is_symlink():
            lower = [str(source)]
        else:
            target = run.path / "files" / path
            target.parent.mkdir(parents=True, exist_ok=True)
            if source.is_symlink() or os.access(source, os.R_OK):
                copy_live(source, target)
                copied += [path] if not os.path.isabs(path) else []
            elif source.exists():
                unread.append(path)
            continue
        base = run.path / "over" / str(len(out))
        out.append({"path": path, "lower": lower, "upper": str(base / "upper"), "work": str(base / "work")})
    run.update(ignored=copied, **({"unread": sorted(unread)} if unread else {}))
    return out
