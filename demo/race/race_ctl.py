#!/usr/bin/env python3
"""Controller for the startup race (called by race.sh).

Holds ONE tmux control-mode client (no process spawn per poll, and it does not resize the window),
pre-types each agent's command, waits for the lead-in, then with synchronize-panes on sends a single
Enter (which tmux writes to all four ptys in the same server pass). t0 is taken right before that
write. It then polls `capture-pane -p` of each not-yet-ready pane every ~5 ms (a poll of all panes
costs well under 5 ms over the control pipe) and, the first time a pane's screen matches that agent's
"input prompt is ready" regex, records ms since t0 and sets the pane border title (select-pane -T).

usage: race_ctl.py SOCK OUT_JSON [--no-client] [--lead 1.5] [--tail 1.5] [--trace FILE]
"""
import json, os, re, subprocess, sys, time, argparse

ap = argparse.ArgumentParser()
ap.add_argument('sock'); ap.add_argument('out')
ap.add_argument('--no-client', action='store_true', help='do not wait for a visible (VHS) client')
ap.add_argument('--lead', type=float, default=1.5, help='seconds between pre-typed commands and Enter')
ap.add_argument('--tail', type=float, default=1.5, help='keep going this long after the last ready')
ap.add_argument('--poll', type=float, default=0.005)
ap.add_argument('--trace', default=None, help='dump every distinct screen seen, with ms, to this file')
ap.add_argument('--timeout', type=float, default=30)
args = ap.parse_args()

# agent order = pane order: top-left, top-right, bottom-left, bottom-right
AGENTS = [
    # name, typed command, ready regex (applied to capture-pane -p of that pane)
    ('wizard',      'wizard',   r'(?m)^› '),
    ('Claude Code', 'claude',   r'(?m)^❯'),
    ('pi',          'pi',       r'(?m)^~/tally \(main\)\s*$'),
    ('OpenCode',    'opencode', r'(?ms)Ask anything.*ctrl\+p commands'),
]
RX = [re.compile(a[2]) for a in AGENTS]
PROMPT = re.compile(r'~/tally> *(\S+)?')


def tmux(*a):
    return subprocess.run(['tmux', '-L', args.sock, *a], capture_output=True, text=True).stdout


panes = tmux('list-panes', '-t', 'race', '-F', '#{pane_id}').split()
assert len(panes) == 4, panes

ctl = subprocess.Popen(['tmux', '-L', args.sock, '-C', 'attach', '-f', 'ignore-size,no-output', '-t', 'race'],
                       stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
rd = os.fdopen(ctl.stdout.fileno(), 'rb', buffering=1 << 16, closefd=False)
wr = ctl.stdin


def send(cmd):
    wr.write((cmd + '\n').encode())


def reply():
    """read one %begin..%end block, return its text lines"""
    lines, inside = [], False
    while True:
        l = rd.readline()
        if not l:
            raise SystemExit('control client closed')
        l = l.decode('utf-8', 'replace').rstrip('\n')
        if l.startswith('%begin'):
            inside, lines = True, []
        elif inside and (l.startswith('%end') or l.startswith('%error')):
            return lines
        elif inside:
            lines.append(l)


def cmd(c):
    send(c); return reply()


def screen(p):
    send('capture-pane -p -t %s' % p)
    return '\n'.join(reply())


# the attach itself answers with an empty block
rd.readline()
cmd('display-message -p ok')

# border titles: ours, never the program's (allow-set-title is off as well)
cmd("set-window-option -t race pane-border-format '#[fg=#e9e6df,bold] #{pane_title} '")
for p, a in zip(panes, AGENTS):
    cmd("select-pane -t %s -T '%s'" % (p, a[0]))

if not args.no_client:
    # wait for the VHS terminal to attach (a non-control client)
    t_end = time.time() + 60
    while time.time() < t_end:
        if [c for c in tmux('list-clients', '-t', 'race', '-F', '#{client_control_mode}').split() if c == '0']:
            break
        time.sleep(0.05)
    else:
        raise SystemExit('no visible client attached')

# pre-type each command, then wait until all four show it after the prompt
for p, a in zip(panes, AGENTS):
    cmd("send-keys -t %s -l '%s'" % (p, a[1]))
t_end = time.time() + 10
while True:
    ok = all(PROMPT.search(screen(p)) and a[1] in screen(p) for p, a in zip(panes, AGENTS))
    if ok:
        break
    if time.time() > t_end:
        raise SystemExit('commands never appeared')
    time.sleep(0.02)
cmd('set-window-option -t race synchronize-panes on')
time.sleep(args.lead)

# ---- the race ----
t0 = time.perf_counter_ns()
wall0 = time.time_ns()
send('send-keys -t race:0.0 Enter')                       # one Enter, synchronized to all four panes
for p, a in zip(panes, AGENTS):
    send("select-pane -t %s -T '%s  starting…'" % (p, a[0]))
for _ in range(5):   # replies to the Enter and the four title changes
    reply()
ready = {}
seen = {p: None for p in panes}
trace = open(args.trace, 'w') if args.trace else None
next_tick = time.perf_counter()
polls = 0
t_stop = None
while True:
    now_ns = time.perf_counter_ns()
    el = (now_ns - t0) / 1e6
    if el > args.timeout * 1000:
        break
    if len(ready) == 4:
        if t_stop is None:
            t_stop = time.perf_counter() + args.tail
        if time.perf_counter() > t_stop:
            break
    for i, (p, a) in enumerate(zip(panes, AGENTS)):
        if a[0] in ready and not trace:
            continue
        s = screen(p)
        t = time.perf_counter_ns()
        if trace and s != seen[p]:
            seen[p] = s
            trace.write('===== %s @ %.1f ms\n%s\n' % (a[0], (t - t0) / 1e6, s))
        if a[0] not in ready and RX[i].search(s):
            ms = (t - t0) / 1e6
            ready[a[0]] = ms
            send("select-pane -t %s -T '%s  ready %d ms'" % (p, a[0], round(ms)))
            reply()
    polls += 1
    next_tick += args.poll
    d = next_tick - time.perf_counter()
    if d > 0:
        time.sleep(d)
    else:
        next_tick = time.perf_counter()

dur = (time.perf_counter_ns() - t0) / 1e6
res = {'ready_ms': ready, 'polls': polls, 'poll_ms_avg': dur / max(polls, 1), 'wall_t0_ns': wall0,
       'sync_enter': True}
json.dump(res, open(args.out, 'w'), indent=1)
print(json.dumps(res))
cmd('set-window-option -t race synchronize-panes off')
ctl.stdin.close()
try:
    ctl.wait(timeout=3)
except subprocess.TimeoutExpired:
    ctl.terminate()
