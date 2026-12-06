#!/usr/bin/env python3
import re, subprocess, sys, time
T = ["tmux", "-L", "demo-take"]
def cap():
    r = subprocess.run(T + ["capture-pane", "-p", "-t", "take:0.0"], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else None
EV = [
 ("shell visible",       r"~/tally> ", None),
 ("wizard typed",        r"~/tally> wizard\s*$|~/tally> wizard\n", "shell visible"),
 ("TUI drawn",           r"\? for shortcuts", "shell visible"),
 ("task typed",          r"› the test fails\. find out why and fix it", "TUI drawn"),
 ("task Enter (busy)",   r"esc to interrupt|waiting for the model", "task typed"),
 ("turn done",           r"✦ \w+ for", "task Enter (busy)"),
 ("/ui codex typed",     r"› /ui codex", "turn done"),
 ("/ui codex drawn",     r"composer-2\.5 default|claude-opus-5-5 default · ~/tally", "/ui codex typed"),
 ("/ui wizard typed",    r"› /ui wizard", "/ui codex drawn"),
 ("/ui wizard drawn",    r"claude-opus-5-5 · ⎇ main", "/ui wizard typed"),
]
TOOL = re.compile(r"(?m)^\s+(?:[●✕] )?(run|edit|write|overwrite|read|listed)\b[^\n]*")
done = {}; out = open(sys.argv[1], "w"); seen = set(); seen_res = set(); diff = False
def log(n, extra=""):
    t = time.time(); out.write(f"{t:.2f}\t{n}{extra}\n"); out.flush(); return t
while "/ui wizard drawn" not in done:
    time.sleep(0.05); s = cap()
    if s is None: continue
    for n, rx, req in EV:
        if n in done or (req and req not in done): continue
        if re.search(rx, s): done[n] = log(n)
    if "task Enter (busy)" in done and "turn done" not in done:
        for m in TOOL.finditer(s):
            k = m.group(0).strip()[:45]
            if k not in seen: seen.add(k); log("tool call", ": " + m.group(0).strip()[:90])
        if not diff and re.search(r"(?m)^\s+\d+ \+ ", s): diff = True; log("diff drawn")
        for m in re.finditer(r"(?m)^\s+(\d+ (?:failed|passed)[^\n]*)", s):
            k = m.group(1)[:40]
            if k not in seen_res: seen_res.add(k); log("test run result", ": " + m.group(1).strip()[:60])
