"""Check another implementation of the core against this one.

The other side is a command that reads one JSON object a line, {spec, model, dir, log}, and answers each with one line:
{"harness": the spec compiled for the model, "next": [the action before any event, after one event, after two, ...]}. Every
action has to come out as the same bytes. Recorded runs show it on real logs; made-up ones reach what those did not.
"""
import json
import math
import random
import shlex
import struct
import subprocess
import sys

from . import core
from .store import LabError, Run, runs

WORDS = ["ok", "", " ", "\n", "line one\nline two\n", "é", "日本語", "🙂", "\u2028", "\x00\x1b[31m", '"quoted" \\ back', "</script>", "x" * 401, "y" * 5000,
         "[dropped", "1e-7", "\u007f\u0080"]
NUMBERS = [0, 1, -1, 1.0, 0.1, 1e-7, 1.5e-5, 0.0001, 123456789.125, 1e16, 1e22, 2**53, 2**63, -0.0, 5e-324, 1.7976931348623157e308]


LETTERS = "abcdefgh 01\\\"\n\t\r\b\f/\x01\x1f\x7f\x80é\u2028\ud7ff\ue000\uffff日🙂"


def words(rng) -> str:
    if rng.random() < 0.2:  # what is special at any place, for code that looks at many bytes at once
        plain = rng.choice([0, 5, 50])
        return "".join(rng.choices("x" * plain + LETTERS, k=rng.randrange(200)))
    return "".join(rng.choices(WORDS, k=rng.randrange(4)))


def number(rng):
    kind = rng.randrange(5)
    if kind == 0:
        return rng.choice(NUMBERS)
    if kind == 1:
        return rng.randrange(-10**6, 10**6) / rng.choice([1, 7, 1000])
    if kind == 2:
        return round(rng.uniform(-10, 10) * 10 ** rng.randrange(-8, 20), rng.randrange(12))
    if kind == 3:
        return rng.randrange(-10 ** rng.randrange(1, 40), 10 ** rng.randrange(1, 40))
    any = struct.unpack("d", rng.randbytes(8))[0]
    return any if math.isfinite(any) else 0


def value(rng, depth=0):
    kind = rng.randrange(7 if depth < 3 else 5)
    if kind < 2:
        return words(rng)
    if kind < 4:
        return number(rng)
    if kind == 4:
        return rng.choice([True, False, None])
    if kind == 5:
        return [value(rng, depth + 1) for _ in range(rng.randrange(4))]
    many = depth == 0 and rng.random() < 0.05  # so that a few are big and most are quick
    return {words(rng) + str(i): value(rng, 3 if many else depth + 1) for i in range(rng.randrange(60 if many else 4))}


def made_up_spec(rng) -> dict:
    def some():
        out = {}
        for key, choices in {"system": ["", "in {dir} at {dir}", "{meter}{dir}{meter}{{dir}meter}", words(rng)], "tools": [["bash"], ["edit", "bash"], []], "effort": ["", "high"],
                             "timeout": [1, 600], "max_timeout": [7], "output": [1000], "meter": [True, False], "finish": ["", "Sure?", words(rng)],
                             "shrink_at": [0, 1, 3000], "shrink_keep": [1, 2, 6], "steps": [0, 1, 5]}.items():
            if rng.random() < (0.6 if key.startswith("shrink") else 0.3):
                out[key] = rng.choice(choices)
        return out
    patterns = ["*", "claude-*", "claude-sonnet-5-6", "*sonnet*", "gpt-?", "[a-c]*", "[!a-c]*", "c[l]aude*", "claude-opus-5[1m]", "claude-sonnet-5-[56]*", "", "claude-opus-*", "[", "[]a]*", "a]*"]
    return {**some(), "space": {"meter": [True]}, "models": {p: {**some(), "evidence": {"p": 0.01}} for p in rng.sample(patterns, rng.randrange(5))}}


BAD = [{"models": 5}, {"models": None}, {"models": {"nobody-*": 5}}, {"models": {"nobody": [], "*": {}}}, {"models": {"*": {"meter": 1}}}, {"nope": 1}, {"timeout": "1"},
       {"timeout": 0}, {"timeout": 1.0}, {"timeout": True}, {"meter": 0}, {"system": None}, {"tools": {}}, {"tools": ["fly"]}, {"tools": [5]}, {"tools": "bash"}, {"effort": "ultra"}, {"effort": 1}]


def made_up_log(rng, harness: dict, head: dict) -> list:
    """A log this core could have written, followed only as far as it allows."""
    log, state, ids = [], core.State(harness, head, []), 0

    def add(event):
        log.append(event)
        state.add(event)
    add({"kind": "user", "text": words(rng)})
    for _ in range(rng.randrange(1, 40)):
        if state.pending:
            call = rng.choice(state.pending)
            add({"kind": "result", "id": call["id"], "text": rng.choice([words(rng), "x" * 400, "x" * 401, "y" * 3000]), "exit": rng.choice([0, 1, None]), "secs": 0.1})
            continue
        todo = state.next()
        if todo["do"] == "note" and rng.random() < 0.8:
            add({"kind": "note", "why": todo["why"], "text": todo["text"]})
        elif todo["do"] == "rewrite" and rng.random() < 0.8:
            add(todo["event"])
        elif rng.random() < 0.1:
            add({"kind": "user", "text": words(rng)})
        elif state.where and rng.random() < 0.15:
            add(state.rewrite(state.droppable(set(rng.choices(range(state.step + 1), k=3))), "forget"))
        elif rng.random() < 0.1:
            add(rng.choice([{"kind": "spent", "usd": 0.1}, {"kind": "end", "status": "stopped"}, {"kind": "check", "command": "x", "exit": 1, "text": "", "secs": 0.1}]))
        else:
            add({"kind": "sample", "step": state.step + 1, "sha": "", "snap": None, "at": 0.5})
            content = [{"type": "text", "text": words(rng)}] if rng.random() < 0.7 else []
            if rng.random() < 0.3:
                content.insert(0, {"type": "thinking", "thinking": words(rng), "signature": "s"})
            for _ in range(rng.choice([0, 0, 1, 1, 2, 3])):
                ids += 1
                content.append({"type": "tool_use", "id": f"c{ids}", "function": {"name": rng.choice(["bash", "edit", "nope"]), "arguments": value(rng)}})
            add({"kind": "reply", "message": {"role": "assistant", "content": content}, "stop": rng.choice(["end_turn", "tool_use", "length", "max_tokens", ""]),
                 "model": "m", "usage": {"prompt": rng.randrange(20000), "cache_read": 0, "cache_write": 0, "output": rng.randrange(2000), "reasoning": 0},
                 "usd": rng.choice([None, 0.01]), "window": 200000, "secs": 1.5})
    return log


def cases(ids: list, fuzz: int, seed: int):
    for run in [Run(id) for id in ids] or runs():
        if "profile" in run.harness:
            if ids:
                raise LabError(f"{run.id} uses a Python-only profile; use lab replay instead")
            continue
        yield run.id, {"spec": run.harness, "model": run.head["model"], "dir": run.head["dir"], "log": run.log()}
    for spec in BAD if fuzz else ():
        yield f"the bad spec {json.dumps(spec)}", {"spec": spec, "model": "m", "dir": "/work", "log": []}
    for n in range(fuzz):
        rng = random.Random(seed * 1_000_003 + n)
        spec, model = made_up_spec(rng), rng.choice(["claude-sonnet-5-6", "gpt-6", "x", "[", "a]b"])
        head = {"model": model, "dir": rng.choice(["/work/{dir}", "/work", '/a "b"\\c/{model}', "/tab\there\nand there", "/é ✓/\x01\u2028", "/" + words(rng)])}
        yield f"made up {n} (--seed {seed})", {"spec": spec, **head, "log": made_up_log(rng, core.lower(spec, model), head)}


def actions(harness: dict, case: dict):
    state = core.State(harness, case, [])
    yield state.next()
    for event in case["log"]:
        state.add(event)
        yield state.next()


def compare(name: str, case: dict, answer: dict) -> int:
    """How many actions agree. Raises with the first that does not."""
    try:
        harness = core.lower(case["spec"], case["model"])
    except core.BadHarness as error:
        if "error" not in answer:
            raise LabError(f"{name}: the harness differs, it is refused here ({error}) and not there") from None
        return 0
    if "error" in answer:
        raise LabError(f"{name}: the other core said: {answer['error']}")
    if core.canonical(harness) != core.canonical(answer["harness"]):
        raise LabError(f"{name}: compiled harness differs\n  here  {core.canonical(harness)[:2000]}\n  there {core.canonical(answer['harness'])[:2000]}")
    n = -1
    for n, action in enumerate(actions(harness, case)):
        want, got = core.canonical(action), answer["next"][n] if n < len(answer["next"]) else "nothing"
        if want != got:
            at = next((i for i, (x, y) in enumerate(zip(want, got)) if x != y), min(len(want), len(got)))
            raise LabError(f"{name}: after event {n} the next action differs at character {at}\n  here  {want[max(at - 80, 0):at + 120]!r}\n  there {got[max(at - 80, 0):at + 120]!r}")
    if len(answer["next"]) > n + 1:
        raise LabError(f"{name}: the other core gives {len(answer['next']) - n - 1} actions after the last")
    return n + 1


def serve(more=lambda case: {}):
    """This core as the other side: what an implementation has to do, and a check of the checker."""
    for line in sys.stdin:
        case = json.loads(line)
        try:
            harness = core.lower(case["spec"], case["model"])
        except core.BadHarness as error:
            print(json.dumps({"error": str(error)}), flush=True)
            continue
        print(json.dumps({"harness": harness, "next": [core.canonical(a) for a in actions(harness, case)], **more(case)}), flush=True)


def main(args, also=lambda *_: None) -> int:
    """`also` compares what else an answer has."""
    proc = subprocess.Popen(shlex.split(args.core), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    total = count = 0
    try:
        for name, case in cases(args.ids, args.fuzz, args.seed):
            try:
                proc.stdin.write(json.dumps(case, ensure_ascii=count % 2 == 1) + "\n")
                proc.stdin.flush()
                line = proc.stdout.readline()
            except BrokenPipeError:
                line = ""
            if not line:
                raise LabError(f"`{args.core}` died on {name}")
            answer = json.loads(line)
            total += compare(name, case, answer)
            also(name, case, answer)
            count += 1
    finally:
        proc.stdin.close()
        proc.wait()
    print(f"{count} logs, {total} actions, every one the same")
    return 0


if __name__ == "__main__":
    serve()
