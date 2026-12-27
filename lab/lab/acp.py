"""Runs behind the Agent Client Protocol, so an editor or Wizard's own interface can drive them.

A session is a run. What is done in the interface can be shown, forked and bisected from a shell afterwards, and a run started
in a shell can be opened in the interface. Copies a run makes of itself are reported as its subagents.
"""
import json
import os
import re
import shutil
import sys
import threading
import time
import traceback
from datetime import datetime, timezone
from pathlib import Path

from . import core
from .model import Wizard
from .run import Driver, create
from .store import LabError, Run, home, runs

STOPS = {"stopped": "cancelled", "out of steps": "max_turn_requests", "out of context": "max_tokens"}


class RpcError(Exception):
    pass


class Session:
    """A run and its driver, which stays between turns so that what the run left in the background does too."""

    def __init__(self, server, run: Run):
        self.server, self.run, self.driver = server, run, None
        self.streamed, self.started, self.prompting = False, set(), False
        self.turn = threading.Lock()

    def open(self) -> Driver:
        if self.driver and self.driver.stop.is_set():
            self.close()  # a cancel ends the box
        if not self.driver:
            self.driver = Driver(self.run, self.server.source, self.heard, session=True).__enter__()
        return self.driver

    def close(self):
        driver, self.driver = self.driver, None
        if driver:
            driver.__exit__()

    def update(self, what: str, replay=False, **fields):
        params = {"sessionId": self.run.id, "update": {"sessionUpdate": what, **fields}}
        if replay:
            params["_meta"] = {"isReplay": True}
        self.server.send({"method": "session/update", "params": params})

    def say(self, kind: str, text: str, replay=False):
        self.update(kind, replay, content={"type": "text", "text": text})

    def heard(self, event: dict, replay=False):
        """Report one event of the run."""
        kind = event["kind"]
        if kind == "part":
            self.streamed |= "text" in event
            self.say("agent_message_chunk" if "text" in event else "agent_thought_chunk", event.get("text") or event.get("thinking") or "")
        elif kind == "user" and not self.prompting:
            self.say("user_message_chunk", event["text"], replay)
        elif kind == "note" and not replay:
            self.say("agent_thought_chunk", f"\n[told: {event['text']}]\n")
        elif kind == "reply":
            for block in event["message"]["content"]:
                if block["type"] == "text" and block["text"] and not self.streamed:
                    self.say("agent_message_chunk", block["text"], replay)
                elif block["type"] == "tool_use" and replay:
                    self.begin(block["id"], block["function"]["name"], block["function"]["arguments"], True)
            self.streamed = False
            if event["window"]:
                self.update("usage_update", used=event["usage"]["prompt"] + event["usage"]["output"], size=event["window"],
                            cost={"amount": round(self.driver.usd, 4) if self.driver else 0, "currency": "USD"})
        elif kind == "start":
            self.begin(event["id"], event["name"], event["arguments"])
        elif kind == "result" and event["id"] in self.started:
            text = re.sub(r"\n\n\[step \d+, [^\n]*\]$", "", event["text"])  # the interface shows its own meter
            self.finished(event["id"], text, event["exit"], replay)

    def finished(self, id: str, text: str, code, replay=False):
        self.started.discard(id)
        self.update("tool_call_update", replay, toolCallId=id, status="completed" if code == 0 else "failed", content=[{"type": "content", "content": {"type": "text", "text": text}}])

    def begin(self, id: str, name: str, args, replay=False):
        self.started.add(id)
        args = args if isinstance(args, dict) else {}
        self.update("tool_call", replay, toolCallId=id, title=f"{name}: {args.get('command') or args.get('path', '')}", status="in_progress",
                    kind="execute" if name == "bash" else "edit", rawInput=args)

    def prompt(self, words: str, shell: bool) -> dict:
        driver = self.open()
        over = threading.Event()
        threading.Thread(target=self.watch_copies, args=(over, time.time()), daemon=True).start()
        try:
            self.prompting = True
            if shell:
                output = driver.tool_bash({"command": words}, f"user-{len(driver.log)}")[0]
                driver.hear(f"I ran `{words}`:\n{output}")
                driver.ended("done")
                self.prompting = False
                self.say("agent_message_chunk", output)
                return {"stopReason": "end_turn"}
            driver.say(words)
            self.prompting = False
            status = driver.drive()
            for id in sorted(self.started):  # cut off with the turn, and answered in the log only when it goes on
                self.finished(id, "Interrupted.", None)
        except LabError:
            self.close()  # the next prompt gets a new box
            raise
        finally:
            self.prompting = False
            over.set()
        if status != "done" and status not in STOPS:
            raise RpcError(self.run.info()["error"] or status)
        return {"stopReason": STOPS.get(status, "end_turn")}

    def watch_copies(self, over: threading.Event, since: float):
        """While a turn runs, say what the copies this run made are doing."""
        shown = None
        while True:
            last = over.wait(1)
            rows = []
            for run in runs(after=int(self.run.id[1:])):
                if run.head.get("parent") == self.run.id and run.head["created"] >= int(since):
                    log, info = run.log(), run.info()
                    call = next((c for e in reversed(log) if e["kind"] == "reply" for c in core.calls(e["message"])), None)
                    ended = None if info["status"] == "running" else int((run.path / "log.jsonl").stat().st_mtime)
                    rows.append({"name": run.id, "started": run.head["created"], "ended": ended, "activity": str(args.get("command", "")) if call and isinstance(args := call["function"]["arguments"], dict) else "",
                                 "background": False, "failed": info["status"] if info["status"] in ("died", "model error") else "check failed" if info["passed"] is False else None})
            if rows != shown and (rows or shown):
                self.server.send({"method": "_wizard/subagents", "params": {"sessionId": self.run.id, "subagents": rows}})
                shown = rows
            if last:
                return


class Missing(Exception):
    pass


class Params(dict):
    def __missing__(self, key):
        raise Missing(key)


class Server:
    def __init__(self, model: str, provider: str, spec: dict, out):
        self.model, self.provider, self.spec, self.out = model, provider, spec, out
        self.source, self.sessions, self.guard = Wizard(provider), {}, threading.Lock()

    def send(self, message: dict):
        with self.guard:
            self.out.write(json.dumps({"jsonrpc": "2.0", **message}, ensure_ascii=False) + "\n")
            self.out.flush()

    def session(self, params: dict) -> Session:
        if params.get("sessionId") not in self.sessions:
            raise RpcError(f"no open session {params.get('sessionId')}")
        return self.sessions[params["sessionId"]]

    def options(self, model: str) -> dict:
        return {"configOptions": [{"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": model,
                                   "options": [{"value": m, "name": m} for m in dict.fromkeys([model, self.model])]}]}

    def initialize(self, params: dict) -> dict:
        return {"protocolVersion": 1, "agentInfo": {"name": "wizard-lab", "version": "lab"},
                "agentCapabilities": {"loadSession": True, "sessionCapabilities": {"list": {}}, "promptCapabilities": {}}}

    def new(self, params: dict) -> dict:
        run = create("", params["cwd"], self.model, self.spec, self.provider)
        self.sessions[run.id] = Session(self, run)
        return {"sessionId": run.id, **self.options(run.head["model"])}

    def load(self, params: dict) -> dict:
        run = Run(params["sessionId"])
        if run.running() and run.id not in self.sessions:
            raise LabError(f"{run.id} is running somewhere else")
        session = self.sessions.setdefault(run.id, Session(self, run))
        for event in run.log():
            session.heard(event, replay=True)
        return self.options(run.head["model"])

    def list(self, params: dict) -> dict:
        out = []
        for run in reversed(runs()):
            info = run.info()
            if info["task"] and not info["parent"] and params.get("cwd") in (None, info["dir"]):
                at = datetime.fromtimestamp((run.path / "log.jsonl").stat().st_mtime, timezone.utc)
                out.append({"sessionId": run.id, "cwd": info["dir"], "title": info["task"].splitlines()[0][:100], "updatedAt": at.isoformat()})
        return {"sessions": out}

    def configure(self, params: dict) -> dict:
        run = self.session(params).run
        if params.get("configId") != "model" or params.get("value") == run.head["model"]:
            return self.options(run.head["model"])
        if run.log():
            raise LabError(f"{run.id} keeps the model it began with. Start a new session, or `lab fork {run.id} --model {params['value']}`")
        self.model = params["value"]
        session = self.sessions.pop(run.id)
        session.close()
        harness = core.lower(self.spec, self.model)
        run.update(model=self.model, harness=core.sha(harness)[:12])
        run.harness = harness
        run.save_harness()
        self.sessions[run.id] = Session(self, run)
        return self.options(self.model)

    def prompt(self, params: dict) -> dict:
        session = self.session(params)
        if not isinstance(params["prompt"], list) or not all(isinstance(block, dict) for block in params["prompt"]):
            raise Missing("prompt to be a list of objects")
        parts = [b.get("text") or b.get("uri", "") for b in params["prompt"]]
        if not all(isinstance(part, str) for part in parts):
            raise Missing("every text in the prompt to be text")
        words = "\n".join(parts).strip()
        if not words:
            raise RpcError("the message is empty")
        if not session.turn.acquire(blocking=False):
            raise RpcError("a turn is running")
        try:
            return session.prompt(words, bool(((params.get("_meta") or {}).get("wizard") or {}).get("shell")))
        finally:
            session.turn.release()

    def cancel(self, params: dict):
        driver = self.session(params).driver
        if driver and self.session(params).turn.locked():
            driver.cancel()

    def steer(self, params: dict):
        self.session(params).run.leave({"kind": "user", "text": params["text"]})

    CALLS = {"initialize": initialize, "session/new": new, "session/load": load, "session/list": list, "session/set_config_option": configure,
             "session/prompt": prompt, "session/cancel": cancel, "_wizard/steer": steer}

    def answer(self, message: dict):
        id, call = message.get("id"), self.CALLS.get(message.get("method"))
        try:
            if call:
                given = message.get("params") or {}
                if not isinstance(given, dict):
                    raise Missing("params to be an object")
                if wrong := next((key for key in ("sessionId", "cwd", "text", "configId", "value") if not isinstance(given.get(key, ""), str)), None):
                    raise Missing(f"{wrong} to be text")
                reply = {"result": call(self, Params(given))}
            else:
                reply = {"error": {"code": -32601, "message": f"no method {message.get('method')}"}}
        except (LabError, RpcError, core.BadHarness) as error:
            reply = {"error": {"code": -32000, "message": str(error)}}
        except Missing as error:
            reply = {"error": {"code": -32602, "message": f"{message.get('method')} needs {error}"}}
        except Exception as error:  # a client must get an answer to every request
            traceback.print_exc()
            reply = {"error": {"code": -32603, "message": f"{message.get('method')} failed: {error!r}"}}
        if id is not None:
            self.send({"id": id, **reply})

    def close(self):
        for session in self.sessions.values():
            if session.driver and session.turn.locked():
                session.driver.cancel()
            with session.turn:
                session.close()
            if not session.run.log():
                shutil.rmtree(session.run.path)  # opened and never used
        self.source.close()


def main(args, server_class=Server) -> int:
    from .cli import model_of, settings, spec_file
    os.environ.pop("WIZARD_PARENT_PID", None)  # names our parent, and `wizard sample` would leave on finding it isn't its own
    out = sys.stdout
    sys.stdout = sys.stderr  # nothing but the protocol may reach the client
    server = server_class(model_of(args), args.provider or "", {**(spec_file(args.harness) if args.harness else {}), **settings(args.set)}, out)
    try:
        for line in sys.stdin:
            try:
                message = json.loads(line)
            except ValueError:
                server.send({"id": None, "error": {"code": -32700, "message": "not JSON"}})
                continue
            if not isinstance(message, dict) or not isinstance(message.get("method", ""), str):
                server.send({"id": None, "error": {"code": -32600, "message": "not a request"}})
            elif message.get("method") == "session/prompt":  # the only call that takes long
                threading.Thread(target=server.answer, args=(message,), daemon=True).start()
            else:
                server.answer(message)
    except KeyboardInterrupt:
        pass
    server.close()
    return 0


def tui(args) -> int:
    """Wizard's interface, with this as the agent behind it."""
    from .model import binary
    from .run import shim
    wizard = binary()
    beside = Path(wizard).resolve().with_name("wizard-tui")
    interface = str(beside) if beside.exists() else shutil.which("wizard-tui")
    if not interface:
        raise LabError("no wizard-tui beside wizard or on PATH")
    shim()
    os.environ.update(LAB_WIZARD=wizard, WIZARD_BIN=str(home() / "bin" / "lab"), WIZARD_TUI_RESUME="wizard lab tui")
    from .cli import model_of
    os.environ["LAB_MODEL"] = model_of(args)
    os.execv(interface, [interface, *([f"--resume={args.id}"] if args.id else [])])
