"""Write tests/fixtures/kernel.jsonl, the cases `cargo test` runs src/agent/kernel.rs against.

    python3 lab/tests/kernel_fixture.py

Run it after changing core.py, default.json or system.md. A line is a case as `lab verify` sends it, with a hash where the
whole harness or action would be.
"""
import json
import sys
from pathlib import Path

ROOT = Path(__file__).parents[2]
sys.path.insert(0, str(ROOT / "lab"))

from lab import core, verify  # noqa: E402

USAGE = {"prompt": 900, "output": 100}


def reply(stop: str, *content) -> dict:
    return {"kind": "reply", "stop": stop, "usage": USAGE, "message": {"role": "assistant", "content": list(content)}}


def call(id: str, arguments) -> dict:
    return {"type": "tool_use", "id": id, "function": {"name": "bash", "arguments": arguments}}


def result(id: str, text: str) -> dict:
    return {"kind": "result", "id": id, "text": text}


def chosen():
    """What made-up logs seldom or never reach."""
    said = {"type": "text", "text": "done"}
    yield "spellings", {}, [
        {"kind": "user", "text": "\x00\x08\x0c\x1f\x7f\u2028é🙂\"\\"},
        reply("tool_use", call("a", [1e-7, 1e16, 1e15, -0.0, 5e-324, 2.0**-25, 1.0, 10**40, -(2**70)])),
    ]
    yield "blank replies", {"finish": "Sure?"}, [
        {"kind": "user", "text": "x"},
        reply("end_turn", {"type": "text", "text": "\x1c\x1f\x85\xa0\u3000"}),
        {"kind": "note", "why": "nudge", "text": "n"},
        reply("end_turn", {"type": "text", "text": "\u200b"}),
        {"kind": "note", "why": "finish", "text": "Sure?"},
        reply("max_tokens", said),
    ]
    yield "shrink, forget, one id twice", {"shrink_at": 100, "shrink_keep": 1, "tools": ["edit", "bash"], "timeout": 10**30}, [
        {"kind": "user", "text": "x"},
        reply("tool_use", call("a", {}), call("b", {})),
        result("b", "é" * 5000),
        result("a", "y" * 401),
        reply("tool_use", call("a", {})),
        result("a", "z" * 3000),
        reply("tool_use", call("c", {})),
        result("c", "ok"),
        {"kind": "rewrite", "results": {"b": "gone"}},
    ]
    patterns = ["[", "[]", "[!]", "[]a]*", "[!a-c]*", "[z-a]*", "[z-a!x]*", "[a-c-e]*", "[-a]*", "[a-]*", "a]*", "?[\\]b", "*-*-?"]
    for model in ["[", "a]b", "c-x-e", "q\\b", "!", "-"]:
        yield f"patterns on {model}", {"models": {p: {"system": p, "evidence": {}} for p in patterns}}, []
        for pattern in patterns:
            yield f"{pattern} on {model}", {"models": {pattern: {"system": pattern}}}, []


def cases():
    for name, spec, log in chosen():
        model = name.rsplit(" on ", 1)[1] if " on " in name else "m"
        yield name, {"spec": spec, "model": model, "dir": "/work", "log": log}
    # Made-up logs, the short ones, until each kind of action has been seen.
    wanted, seen = 30, set()
    for name, case in made_up():
        kinds = {a["do"] for a in verify.actions(core.lower(case["spec"], case["model"]), case)}
        if len(json.dumps(case)) < 9000 and (wanted > 0 or kinds - seen):
            wanted, seen = wanted - 1, seen | kinds
            yield name, case
    assert seen == {"exec", "refuse", "note", "rewrite", "sample", "end"}, seen


def made_up():
    """verify.py's logs alone, without the recorded runs and the specs that have none."""
    recorded, verify.runs = verify.runs, lambda: []
    try:
        yield from (case for case in verify.cases([], 3000, 0) if case[0].startswith("made up"))
    finally:
        verify.runs = recorded


def main():
    lines = []
    for name, case in cases():
        harness = core.lower(case["spec"], case["model"])
        hashes = {"name": name, **case, "harness": core.sha(harness), "next": [core.sha(a) for a in verify.actions(harness, case)]}
        lines.append(json.dumps(hashes) + "\n")
    for spec in verify.BAD:
        lines.append(json.dumps({"name": json.dumps(spec), "spec": spec, "model": "m", "refused": True}) + "\n")
    out = ROOT / "tests/fixtures/kernel.jsonl"
    out.write_text("".join(lines))
    print(f"{len(lines)} cases, {out.stat().st_size} bytes in {out}")


if __name__ == "__main__":
    main()
