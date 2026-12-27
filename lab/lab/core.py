"""The harness as a pure function: a log of events in, what to do next out.

Nothing here reads a clock or the network, or a file after the import. That is what makes a run
replayable, a fork exact, and a port to another language checkable: the same
log must give the same bytes (`lab verify`).

The log only grows. An event that changes something already sent is a `rewrite`,
there is no other way to write one, and it carries what it costs in cache.
"""
import fnmatch
import hashlib
import json
from pathlib import Path

HERE = Path(__file__).parent
# What the model is told, and every key a harness may set. The type of a default is the type of its key. The release reads the
# same two files, so changing a word here changes it there.
DATA = json.loads((HERE / "default.json").read_text(encoding="utf-8"))
TOOLS = DATA["tools"]
DEFAULT = {"system": (HERE / "system.md").read_text(encoding="utf-8").rstrip("\n"), **{k: v["default"] for k, v in DATA["harness"].items()}}
SMALL = DATA["small"]    # characters: a result shorter than this is not worth dropping
NUDGES = DATA["nudges"]  # times an empty or cut-off reply is asked for again


# Optional Python experiments, not part of the released kernel or its default request.
EXPERIMENT = {"profile": "solo", "defer_agent": False, "memory": True, "adaptive": False, "rules": "", "references": {},
              "worker": "engineer", "depth": 3, "concurrency": 4, "agents": 12, "reserve_pct": 15, "max_tokens": 0,
              "review": "off", "goals": [], "repairs": 0}
AGENT = {"description": "Delegate on a private snapshot. Give task and optional acceptance shell check. Background returns an id. Wait or resume by id. Explicitly apply the chosen patch by id; review copies never merge.",
         "parameters": {"type": "object", "properties": {
             "action": {"type": "string", "enum": ["start", "list", "wait", "send", "resume", "apply", "stop"]},
             "task": {"type": "string"}, "id": {"type": "string"}, "check": {"type": "string"},
             "role": {"type": "string", "enum": ["engineer", "reviewer"]}, "background": {"type": "boolean"}}}}
KEYS = {**DEFAULT, **EXPERIMENT}


class BadHarness(ValueError):
    pass


def canonical(value) -> str:
    """One spelling per value: sorted keys, no spaces, UTF-8 left alone."""
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def sha(value) -> str:
    return hashlib.sha256(canonical(value).encode()).hexdigest()


def matching(models: dict, model: str) -> list:
    """What each pattern that matches says, the longest last and then the model's own name, which names itself whatever is in it:
    some have brackets."""
    return [{k: v for k, v in models[pattern].items() if k != "evidence"} for pattern in sorted(models, key=lambda p: (p == model, len(p), p))
            if pattern == model or fnmatch.fnmatchcase(model, pattern)]


def lower(spec: dict, model: str) -> dict:
    """Compile a spec for one model: the defaults, what `lab search` found for the model, the spec, and the spec's own `models`."""
    models = spec.get("models", {})
    if not isinstance(models, dict) or not all(isinstance(v, dict) for v in models.values()):
        raise BadHarness("`models` should be an object of objects, {PATTERN: {KEY: VALUE}}")
    layers = [*matching(DATA["models"], model), {k: v for k, v in spec.items() if k not in ("models", "space")}, *matching(models, model)]
    experimental = any("profile" in layer for layer in layers)
    defaults = KEYS if experimental else DEFAULT
    flat = dict(defaults)
    for layer in layers:
        for key, value in layer.items():
            if key not in defaults:
                raise BadHarness(f"unknown harness key '{key}' (have: {', '.join(DEFAULT)})")
            if type(value) is not type(defaults[key]):
                raise BadHarness(f"harness key '{key}' should be {type(defaults[key]).__name__}, not {type(value).__name__}")
            options = DATA["harness"].get(key, {}).get("options")
            if options and value not in options:
                raise BadHarness(f"harness key '{key}' should be one of {', '.join(o or 'nothing' for o in options)}, not '{value}'")
            least = DATA["harness"].get(key, {}).get("least")
            if least is not None and value < least:
                raise BadHarness(f"harness key '{key}' should be at least {least}, not {value}")
            flat[key] = value
    if experimental:
        from .audit import validate
        validate(flat)
        if flat["profile"] not in ("solo", "team"):
            raise BadHarness("unknown profile")
        if flat["worker"] not in ("minimal", "engineer", "adaptive"):
            raise BadHarness("expected minimal, engineer or adaptive worker")
        if min(flat[k] for k in ("depth", "agents", "max_tokens", "reserve_pct")) < 0 or flat["reserve_pct"] >= 100 or flat["concurrency"] < 1:
            raise BadHarness("invalid team limits")
        if not all(isinstance(v, str) for v in flat["references"].values()):
            raise BadHarness("references should map names to text")
    for tool in flat["tools"]:
        if not isinstance(tool, str) or tool not in TOOLS:
            raise BadHarness(f"unknown tool '{tool}' (have: {', '.join(TOOLS)})")
    return flat


def plain(harness: dict) -> dict:
    """The harness of a run without private mounts: it is not told of a /tmp of its own, or of copies it can't make."""
    system = harness["system"]
    for words in DATA["private"]:
        system = system.replace(words, "")
    return {**harness, "system": system}


def tools(harness: dict, protocol=2) -> list:
    out = []
    for name in harness["tools"]:
        tool = json.loads(canonical(AGENT if name == "agent" else TOOLS[name]))
        if name == "agent" and protocol == 1:  # exact replay of early team trials
            tool["parameters"]["properties"]["action"]["enum"].remove("send")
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


def can_delegate(h, head):
    return (h.get("profile") == "team" and head.get("private") and head.get("snapshots")
            and head.get("role") not in ("reviewer", "gate") and head.get("depth", 0) < h["depth"] and h["agents"] > 0)


class State:
    """What the log adds up to."""

    def __init__(self, harness: dict, head: dict, log: list):
        self.harness, self.head = harness, head
        prompt = harness["system"]
        self.edits, self.pins, self.visible = {}, set(), harness["tools"]
        self.originals = {}
        self.can_delegate = can_delegate(harness, head)
        if "profile" in harness:
            from .context import system
            prompt = system(harness, head)
            if self.can_delegate and not harness.get("defer_agent"):
                self.visible = [*self.visible, "agent"]
        system = prompt.replace("{meter}", DATA["metered"] if harness["meter"] else "").replace("{dir}", head["dir"])
        self.messages = [{"role": "system", "content": [{"type": "text", "text": system}]}]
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
        elif kind == "visibility" and self.harness.get("adaptive") and self.head.get("role") != "reviewer":
            self.visible = [t for t in self.visible if t != "edit"] + (["edit"] if e["edit"] else [])
        elif kind == "delegation" and self.can_delegate and self.harness.get("defer_agent"):
            self.visible = [t for t in self.visible if t != "agent"] + (["agent"] if e["on"] else [])
        elif kind == "pins":
            (self.pins.update if e["pin"] else self.pins.difference_update)(e["steps"])
        elif kind == "context":
            changes = {k: v for k, v in e["changes"].items() if k not in self.pins}
            self.edits = {k: v for k, v in {**self.edits, **changes}.items() if v is not None}
            for key, original in list(self.originals.items()):
                block, step = self.where[key]
                if changes.get(str(step), False) is None:
                    block["content"] = original
                    del self.originals[key]
        elif kind == "rewrite":
            for id, words in e["results"].items():
                if self.harness.get("memory"):
                    self.originals.setdefault(id, self.where[id][0]["content"])
                self.where[id][0]["content"] = words

    def request(self) -> dict:
        messages = self.messages
        if self.edits:
            from .context import projection
            messages = projection(messages, self.edits)
        return {"model": self.head["model"], "effort": self.harness["effort"], "tools": tools({**self.harness, "tools": self.visible}, self.head.get("agent_protocol", 1)), "messages": messages}

    def droppable(self, steps=None) -> dict:
        """Results that can be dropped, call id -> what to say instead. `steps` picks them, else all but the newest."""
        out = {}
        for id, (block, step) in self.where.items():
            old = step in steps if steps is not None else step <= self.step - self.harness["shrink_keep"]
            if old and str(step) not in self.pins and str(step) not in self.edits and len(block["content"]) > SMALL and not block["content"].startswith("[dropped"):
                out[id] = DATA["dropped"].replace("{size}", str(len(block["content"]))).replace("{step}", str(step))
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
                return {"do": "refuse", "calls": self.pending, "text": DATA["refused"]}
            return {"do": "exec", "calls": self.pending}
        last = self.messages[-1]
        if last["role"] == "assistant":
            nudge = DATA["cut"] if self.stop in ("length", "max_tokens") else DATA["empty"] if not text(last).strip() else ""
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
