#!/usr/bin/env python3
"""Polls the take's tmux panes every 50 ms; logs first-seen wall-clock times of named events."""
import re, subprocess, sys, time
T = ["tmux", "-L", "demo-take"]
def cap(p):
    r = subprocess.run(T + ["capture-pane", "-p", "-t", f"take:0.{p}"], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else None
TOOL = r"(?m)^\s+(?:[●✕] )?(?:run|edit|write|overwrite|read|listed|ran)\b.*"
# name, pane, regex, requires
EV = [
 ("typing wizard cmd",      0, r"~/tally> wizard --provider", None),
 ("wizard TUI up",          0, r"\? for shortcuts", None),
 ("task typed",             0, r"› the test fails", None),
 ("kill cmd armed",         1, r"kill -9 -\$WIZARD_PID", None),
 ("task Enter (busy)",      0, r"esc to interrupt|waiting for the model", "task typed"),
 ("first tool call",        0, TOOL, "task Enter (busy)"),
 ("first edit drawn",       0, r"(?m)^\s+● (edit|write|overwrite)\s", "task Enter (busy)"),
 ("kill Enter",             1, r"kill -9 -\$WIZARD_PID\s*\n\S*demo@workstation[^\n]*\n", "first edit drawn"),
 ("shell back (Killed)",    0, r"Killed", "first edit drawn"),
 ("wizard -c typed",        0, r"~/tally> wizard -c", "shell back (Killed)"),
 ("restore drawn",          0, r"(?m)ctx\s*$", "wizard -c typed"),
 ("keep going Enter",       0, r"esc to interrupt", "restore drawn"),
 ("turn done",              0, r"✦ \w+ for", "keep going Enter"),
 ("pytest typed",           1, r"pytest -q \| tail", "turn done"),
 ("tests pass visible",     1, r"(?m)^\d+ passed", "pytest typed"),
 ("opencode drawn",         0, r"Modified Files", "tests pass visible"),
 ("codex drawn",            0, r"composer-2\.5 default · ~/tally", "opencode drawn"),
 ("claude drawn",           0, r"genie mode on", "codex drawn"),
 ("wizard look back",       0, r"⎇ main", "claude drawn"),
]
done = {}; out = open(sys.argv[1], "w")
def log(n, extra=""):
    t = time.time(); done[n] = t; out.write(f"{t:.2f}\t{n}{extra}\n"); out.flush()
base_tools = None; seen_tools = set(); blank_since = None; blank_logged = False; prekill = False
while "wizard look back" not in done:
    time.sleep(0.05)
    s0 = cap(0); s1 = cap(1)
    if s0 is None or s1 is None: continue
    sc = {0: s0, 1: s1}
    for n, p, rx, req in EV:
        if n in done or (req and req not in done): continue
        if re.search(rx, sc[p]): log(n)
    if "kill Enter" not in done and "shell back (Killed)" not in done and re.search(r"(?m)^\s+\d+ passed", s0) and "first edit drawn" in done and not prekill:
        prekill = True; log("WARN tests passed before kill")
    # blank window between `wizard -c` Enter and the restore
    if "wizard -c typed" in done and "restore drawn" not in done:
        blank = not s0.strip()
        if blank and blank_since is None: blank_since = time.time(); log("top pane blank start")
        if not blank and blank_since is not None and not blank_logged:
            blank_logged = True; log("top pane blank end", f" ({time.time()-blank_since:.2f}s blank)")
    # tool calls after resume
    if "keep going Enter" in done and "turn done" not in done:
        for m in re.finditer(TOOL, s0):
            k = m.group(0).strip()[:70]
            if k not in seen_tools:
                seen_tools.add(k)
                if base_tools is not None and k not in base_tools: log("tool call after resume", f": {k}")
        if base_tools is None: base_tools = set(seen_tools)
    elif "restore drawn" in done and "keep going Enter" not in done:
        for m in re.finditer(TOOL, s0): seen_tools.add(m.group(0).strip()[:70])
