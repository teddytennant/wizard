"""Where replies come from: a provider Wizard is signed in to, a script (tests), or a recorded run."""
import json
import os
import queue
import shutil
import subprocess
import threading
import time

from . import core
from .store import LabError


class Refused(LabError):
    """The provider answered with an error that trying again will not fix. `kind` is the one `wizard sample` gives."""

    def __init__(self, message: str, kind=""):
        super().__init__(message)
        self.kind = kind


def binary() -> str:
    # `lab tui` puts itself where the interface looks for wizard, and says here where the real one is.
    found = os.environ.get("LAB_WIZARD") or os.environ.get("WIZARD_BIN") or shutil.which("wizard")
    if not found:
        raise Refused("no wizard on PATH to reach a model with (or set WIZARD_BIN)")
    return found


class Wizard:
    """`wizard sample`: one process, any provider, many conversations at once."""

    def __init__(self, provider="", on_retry=None):
        self.provider, self.on_retry = provider, on_retry
        self.waiting, self.guard, self.count = {}, threading.Lock(), 0
        self.proc = None

    def start(self):
        path = binary()
        try:
            self.proc = subprocess.Popen([path, "sample"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                         text=True, start_new_session=True)
        except OSError as error:
            raise Refused(f"can't start {path}: {error.strerror}") from None
        self.errors = []
        threading.Thread(target=lambda: self.errors.extend(self.proc.stderr), daemon=True).start()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.proc.stdout:
            try:
                message = json.loads(line)
            except ValueError:
                continue
            with self.guard:
                box = self.waiting.get(message.get("id"))
            if box:
                box.put(message)
        code = self.proc.wait()
        with self.guard:
            for box in self.waiting.values():
                box.put({"error": {"kind": "died", "message": f"`wizard sample` exited {code}: {''.join(self.errors)[-400:].strip()}"}})

    def send(self, message: dict):
        with self.guard:
            self.proc.stdin.write(json.dumps(message, ensure_ascii=False) + "\n")
            self.proc.stdin.flush()

    def sample(self, request: dict, on_text=None, stop: threading.Event = None) -> dict:
        with self.guard:
            if self.proc is None or self.proc.poll() is not None:
                self.start()
            self.count += 1
            id = f"q{self.count}"
            box = self.waiting[id] = queue.Queue()
        ask = {"id": id, "model": request["model"], "messages": request["messages"], "tools": request["tools"], "stream": bool(on_text)}
        if self.provider:
            ask["provider"] = self.provider
        if request["effort"]:
            ask["effort"] = request["effort"]
        try:
            self.send(ask)
            while True:
                try:
                    message = box.get(timeout=0.2)
                except queue.Empty:
                    if stop and stop.is_set():
                        self.send({"cancel": id})
                        raise KeyboardInterrupt
                    continue
                if "text" in message or "thinking" in message:
                    if on_text:
                        on_text(message)
                elif "retry" in message:
                    if self.on_retry:
                        self.on_retry(message["retry"])
                elif "error" in message:
                    raise Refused(f"{request['model']}: {message['error']['message']}", message["error"].get("kind", ""))
                elif "done" in message:
                    return message["done"]
        except BrokenPipeError:
            raise Refused(f"`wizard sample` died: {''.join(self.errors)[-400:].strip()}") from None
        finally:
            with self.guard:
                self.waiting.pop(id, None)

    def close(self):
        if self.proc and self.proc.poll() is None:
            self.proc.stdin.close()
            try:
                self.proc.wait(5)
            except subprocess.TimeoutExpired:
                self.proc.kill()


class Script:
    """Replies written in advance: strings are answers, dicts and tuples are bash commands. A function gets the request."""

    def __init__(self, replies):
        self.replies, self.asked, self.guard = replies, [], threading.Lock()

    def sample(self, request, on_text=None, stop=None):
        with self.guard:
            n = len(self.asked)
            self.asked.append(json.loads(core.canonical(request)))
            reply = self.replies(request) if callable(self.replies) else self.replies[n]
        commands = [reply] if isinstance(reply, dict) else reply if isinstance(reply, (list, tuple)) else []
        content = [] if commands else [{"type": "text", "text": reply}]
        for i, arguments in enumerate(commands):
            name = arguments.pop("tool", "bash") if isinstance(arguments, dict) else "bash"
            arguments = arguments if isinstance(arguments, dict) else {"command": arguments}
            content.append({"type": "tool_use", "id": f"c{n}.{i}.{len(request['messages'])}", "function": {"name": name, "arguments": arguments}})
        size = len(core.canonical(request["messages"])) // 4
        return {"message": {"role": "assistant", "content": content}, "stop": "tool_use" if commands else "end_turn", "model": request["model"],
                "usage": {"prompt": size, "cache_read": 0, "cache_write": 0, "output": 10, "reasoning": 0},
                "cost_usd": size / 1e6, "window": 200000, "secs": 0.0}

    def close(self):
        pass


def timed(source, request, on_text, stop) -> dict:
    start = time.monotonic()
    done = source.sample(request, on_text, stop)
    return {**done, "secs": round(time.monotonic() - start, 3)}
