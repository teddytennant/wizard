"""The harness as a pure function: a log of events in, what to do next out.

Nothing here reads a clock, a file or the network. That is what makes a run
replayable, a fork exact, and a port to another language checkable: the same
log must give the same bytes (`lab verify`).

The log only grows. An event that changes something already sent is a `rewrite`,
there is no other way to write one, and it carries what it costs in cache.
"""
import fnmatch
import hashlib
import json

SYSTEM = """\
You are a coding agent working in {dir}. You have a shell and nothing else is decided for you: how to approach the task, \
which programs to use, what to check. Do the whole task, as well and as cheaply as you can.

Each command runs in a fresh shell that starts in {dir}. Set `timeout` to what the command needs; it is killed after that. \
Start servers and long jobs with `&` and they keep running between commands. Long output is cut in the middle, with the path \
of the full text. /tmp is private to you and goes away afterwards, except for paths there that you were told about. After each step you see how much context, money and time you \
have used.

`lab` is on your PATH. `lab try -n 3 --check CMD` runs three copies of you from this moment, each on its own copy of the \
files, and keeps the result of one that passes CMD. It is worth it when you are unsure which way to go and can test the \
outcome. `lab forget STEP...` drops old output you no longer need.

When the task is done, reply without calling a tool. Say what you changed and how you checked it."""

TOOLS = {
    "bash": {
        "description": "Run a bash command. Returns stdout and stderr together, then the exit code if it is not 0.",
        "parameters": {
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "timeout": {"type": "integer", "description": "Seconds before it is killed. Default {timeout}, at most {max_timeout}."},
            },
            "required": ["command"],
        },
    },
    "edit": {
        "description": "Replace one exact piece of text in a file. `old` must appear exactly once. An empty `old` creates the file.",
        "parameters": {
            "type": "object",
            "properties": {"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"}},
            "required": ["path", "old", "new"],
        },
    },
}

# Every key a harness may set, with its default. The type of the default is the type of the key.
DEFAULT = {
    "system": SYSTEM,
    "tools": ["bash"],
    "effort": "",         # reasoning effort, "" for the model's own default
    "timeout": 120,       # seconds a command gets when the model does not say
    "max_timeout": 3600,
    "output": 16000,      # characters of one result the model sees
    "meter": True,        # context, cost and time after each step
    "finish": "",         # said once when the model first stops, "" to take its word
    "shrink_at": 0,       # prompt tokens at which old results are dropped, 0 for never
    "shrink_keep": 6,     # newest steps whose results are never dropped
    "steps": 0,           # model calls per message, 0 for no limit
}
SMALL = 400       # characters: a result shorter than this is not worth dropping
NUDGES = 2        # times an empty or cut-off reply is asked for again
CUT = "Your reply was cut off at the output limit. Go on from where it stopped, in smaller pieces."
EMPTY = "Your reply was empty. Go on with the task, or say that it is done."


class BadHarness(ValueError):
    pass


def canonical(value) -> str:
    """One spelling per value: sorted keys, no spaces, UTF-8 left alone."""
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def sha(value) -> str:
    return hashlib.sha256(canonical(value).encode()).hexdigest()


def lower(spec: dict, model: str) -> dict:
    """Compile a spec for one model: its defaults, then every `models` pattern that matches, longest last."""
    layers = [{k: v for k, v in spec.items() if k not in ("models", "space")}]
    models = spec.get("models", {})
    for pattern in sorted(models, key=lambda p: (len(p), p)):
        if fnmatch.fnmatchcase(model, pattern):
            layers.append({k: v for k, v in models[pattern].items() if k != "evidence"})
    flat = dict(DEFAULT)
    for layer in layers:
        for key, value in layer.items():
            if key not in DEFAULT:
                raise BadHarness(f"unknown harness key '{key}' (have: {', '.join(DEFAULT)})")
            if type(value) is not type(DEFAULT[key]):
                raise BadHarness(f"harness key '{key}' should be {type(DEFAULT[key]).__name__}, not {type(value).__name__}")
            flat[key] = value
    for tool in flat["tools"]:
        if tool not in TOOLS:
            raise BadHarness(f"unknown tool '{tool}' (have: {', '.join(TOOLS)})")
    return flat


def tools(harness: dict) -> list:
    out = []
    for name in harness["tools"]:
        tool = json.loads(canonical(TOOLS[name]))
        for prop in tool["parameters"]["properties"].values():
            if "description" in prop:
                prop["description"] = (prop["description"].replace("{timeout}", str(harness["timeout"]))
                                       .replace("{max_timeout}", str(harness["max_timeout"])))
        out.append({"name": name, **tool})
    return out


def text(message: dict) -> str:
    return "".join(b["text"] for b in message["content"] if b["type"] == "text")


def calls(message: dict) -> list:
    return [b for b in message["content"] if b["type"] == "tool_use"]


def said(words: str) -> dict:
    return {"role": "user", "content": [{"type": "text", "text": words}]}


class State:
    """What the log adds up to."""

    def __init__(self, harness: dict, head: dict, log: list):
        self.harness, self.head = harness, head
        self.messages = [{"role": "system", "content": [{"type": "text", "text": harness["system"].replace("{dir}", head["dir"])}]}]
        self.step = 0          # model calls so far; the reply to call n is step n
        self.turn = 0          # model calls since the user last spoke
        self.pending = []      # calls of the last reply with no result yet
        self.stop = ""         # why the last reply ended
        self.finished = False  # the `finish` text was said this turn
        self.nudges = 0
        self.tokens = 0        # size of the last prompt and its reply
        self.where = {}        # call id -> (result block, step)
        for event in log:
            self.add(event)

    def add(self, e: dict):
        kind = e["kind"]
        if kind == "user":
            self.messages.append(said(e["text"]))
            self.turn, self.finished, self.nudges = 0, False, 0
        elif kind == "note":
            self.messages.append(said(e["text"]))
            if e["why"] == "finish":
                self.finished = True
            else:
                self.nudges += 1
        elif kind == "reply":
            self.step += 1
            self.turn += 1
            self.stop = e["stop"]
            self.tokens = e["usage"]["prompt"] + e["usage"]["output"]
            self.messages.append(e["message"])
            self.pending = calls(e["message"])
        elif kind == "result":
            call = next(c for c in self.pending if c["id"] == e["id"])
            self.pending = [c for c in self.pending if c is not call]
            block = {"type": "tool_result", "tool_use_id": e["id"], "name": call["function"]["name"], "content": e["text"]}
            if self.messages[-1]["role"] != "tool":
                self.messages.append({"role": "tool", "content": []})
            self.messages[-1]["content"].append(block)
            self.where[e["id"]] = (block, self.step)
        elif kind == "rewrite":
            for id, words in e["results"].items():
                self.where[id][0]["content"] = words

    def request(self) -> dict:
        return {"model": self.head["model"], "effort": self.harness["effort"], "tools": tools(self.harness), "messages": self.messages}

    def droppable(self, steps=None) -> dict:
        """Results that can be dropped, call id -> what to say instead. `steps` picks them, else all but the newest."""
        out = {}
        for id, (block, step) in self.where.items():
            old = step in steps if steps is not None else step <= self.step - self.harness["shrink_keep"]
            if old and len(block["content"]) > SMALL and not block["content"].startswith("[dropped"):
                out[id] = f"[dropped to save context: {len(block['content'])} characters of output from step {step}. The command did run.]"
        return out

    def rewrite(self, results: dict, why: str) -> dict:
        """The event that replaces `results`, with the tokens the next request can no longer read from cache."""
        size, before, saved = 0, None, 0
        for message in self.messages:
            for block in message["content"]:
                if block.get("tool_use_id") in results:
                    before = size if before is None else before
                    saved += len(block["content"]) - len(results[block["tool_use_id"]])
                size += len(canonical(block))
        per = self.tokens / max(size, 1)
        return {"kind": "rewrite", "why": why, "results": results,
                "saved": int(saved * per), "uncached": int((size - (before or 0) - saved) * per)}

    def next(self) -> dict:
        """What to do now: exec, note, rewrite, sample or end."""
        h = self.harness
        if self.pending:
            if self.stop in ("length", "max_tokens"):
                return {"do": "refuse", "calls": self.pending, "text": "Not run: your reply was cut off at the output limit, so this call may be incomplete."}
            return {"do": "exec", "calls": self.pending}
        last = self.messages[-1]
        if last["role"] == "assistant":
            nudge = CUT if self.stop in ("length", "max_tokens") else EMPTY if not text(last).strip() else ""
            if nudge and self.nudges < NUDGES:
                return {"do": "note", "why": "nudge", "text": nudge}
            if h["finish"] and not self.finished:
                return {"do": "note", "why": "finish", "text": h["finish"]}
            return {"do": "end", "status": "done" if not nudge else "gave up"}
        if h["steps"] and self.turn >= h["steps"]:
            return {"do": "end", "status": "out of steps"}
        if h["shrink_at"] and self.tokens >= h["shrink_at"]:
            results = self.droppable()
            event = self.rewrite(results, "shrink")
            # Dropping a little saves nothing: the cache behind it is lost either way.
            if event["saved"] * 4 >= self.tokens:
                return {"do": "rewrite", "event": event}
        return {"do": "sample", "request": self.request()}
