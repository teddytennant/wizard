#!/usr/bin/env python3
"""A stand-in for `wizard sample`, whose model does what the last message with a script in it says.

Each line of a script is one reply: `$ CMD` runs a command (several with ` && $ ` between them are one reply with several
calls), `= TEXT` is an answer, `! TEXT` is a provider error (`! context` is a prompt too long), `~ SECS` waits first. It keeps no state, so a fork carries on
as the original would have.
"""
import json
import sys
import threading
import time

guard, cancelled = threading.Lock(), set()


def send(message):
    with guard:
        print(json.dumps(message), flush=True)


def text(message):
    return "".join(b.get("text", "") for b in message["content"])


def given(command):
    """A call's arguments: JSON as it is, and as a string when it is cut off, which is how `wizard sample` passes it on."""
    if command[:1] != "{":
        return {"command": command}
    try:
        return json.loads(command)
    except ValueError:
        return command


def answer(ask):
    messages, id = ask["messages"], ask["id"]
    at = max((i for i, m in enumerate(messages) if m["role"] == "user" and any(l[:2] in ("$ ", "= ", "! ", "~ ") for l in text(m).splitlines())), default=1)
    script = [l for l in text(messages[at]).splitlines() if l[:2] in ("$ ", "= ", "! ", "~ ")]
    n = sum(m["role"] == "assistant" for m in messages[at:])
    line = script[n] if n < len(script) else "= done"
    if line[:2] == "~ ":
        secs, _, line = line[2:].partition(" ")
        end = time.monotonic() + float(secs)
        while time.monotonic() < end:
            time.sleep(0.02)
            if id in cancelled:
                return
    if line == "! context" and "[dropped" in json.dumps(messages):  # it fits now
        line = "= it fits"
    if line[:2] == "! ":
        return send({"id": id, "error": {"kind": "context" if line[2:] == "context" else "auth", "message": line[2:]}})
    content = []
    if line[:2] == "= ":
        content.append({"type": "text", "text": line[2:]})
    else:
        for i, command in enumerate(line[2:].split(" && $ ")):
            tool = "agent" if command.startswith("@") else "bash"
            if tool == "agent":
                command = command[1:]
            content.append({"type": "tool_use", "id": f"c{len(messages)}.{i}", "function": {"name": tool, "arguments": given(command)}})
    if ask.get("stream"):
        send({"id": id, "text": "..."})
    size = len(json.dumps(messages)) // 4
    send({"id": id, "done": {"message": {"role": "assistant", "content": content}, "stop": "tool_use" if line[:2] == "$ " else "end_turn", "model": ask["model"],
                             "usage": {"prompt": size, "cache_read": size // 2, "cache_write": 0, "output": 20, "reasoning": 0}, "cost_usd": 0.01, "window": 200000, "secs": 0.0}})


assert sys.argv[1] == "sample"
for line in sys.stdin:
    ask = json.loads(line)
    if "cancel" in ask:
        cancelled.add(ask["cancel"])
    else:
        threading.Thread(target=answer, args=(ask,), daemon=True).start()
