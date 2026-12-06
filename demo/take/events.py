#!/usr/bin/env python3
"""Polls the take's tmux panes every 0.1s and logs first-seen wall-clock times, in order."""
import re, subprocess, sys, time
SOCK = ["tmux", "-L", "demo-take"]
def cap(t):
    r = subprocess.run(SOCK + ["capture-pane", "-p", "-t", t], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else None
STEPS = [
  ("typing wizard cmd",   0, r"demo@workstation ~/tally> wizard --provider"),
  ("wizard TUI up",       0, r"\? for shortcuts"),
  ("task typed",          0, r"› the test fails"),
  ("task Enter (busy)",   0, r"esc to interrupt|waiting for the model"),
  ("first tool call",     0, r"(?m)^\s+(listed|read) \S|● run|✕ run|● edit"),
  ("first edit",          0, r"● edit"),
  ("min-len edit seen",   0, r"(?m)^\s+\d+ \+ .*min.len"),
  ("kill typed",          1, r"kill -9 -\S+"),
  ("kill Enter / shell back", 0, r"Killed"),
  ("wizard -c typed",     0, r"wizard -c"),
  ("conversation restored", 0, r"(?m)ctx\s*$"),
  ("keep going typed",    0, r"› keep going"),
  ("turn done",           0, r"✦ \w+ for"),
  ("pytest typed",        1, r"pytest -q"),
  ("tests pass visible",  1, r"passed"),
  ("/ui codex chrome",    0, r"default · ~.tally"),
  ("/ui opencode chrome", 0, r"ctrl\+p commands"),
  ("/ui pi chrome",       0, r"composer-2\.5 •"),
  ("/ui claude chrome",   0, r"for shortcuts"),
  ("/ui grok chrome",     0, r"Shift\+Tab:mode"),
  ("/ui wizard chrome",   0, r"⎇ main\s+\S*\s*(ctx)?"),
]
# some steps need a stricter "after the previous look" guard; handled by ordering only
i = 0; t0 = None; out = open(sys.argv[1], "w")
while i < len(STEPS):
    time.sleep(0.1)
    name, pane, rx = STEPS[i]
    s = cap(f"take:0.{pane}")
    if s is None:
        continue
    if re.search(rx, s):
        now = time.time()
        out.write(f"{now:.2f}\t{name}\n"); out.flush()
        i += 1
