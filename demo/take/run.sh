#!/bin/bash
# One attempt: record, then validate. Exit 0 = usable take.
set -u
cd "$(dirname "$(readlink -f "$0")")"
export TAKE_DIR=$PWD
# pytest for the sample project comes from the real user site-packages
export EXTRA_PYTHONPATH=${EXTRA_PYTHONPATH:-$(ls -d $HOME/.local/lib/python3*/site-packages 2>/dev/null | head -1)}
rm -rf frames vhs.log events_raw.tsv
python3 events.py events_raw.tsv & EP=$!
timeout 900 nix shell nixpkgs#vhs nixpkgs#ttyd nixpkgs#ffmpeg -c vhs take.tape > vhs.log 2>&1
kill $EP 2>/dev/null
ok=1
grep -q 'recording failed' vhs.log && { echo VHS FAILED; ok=0; }
grep -q 'turn done' events_raw.tsv || { echo missing final event; ok=0; }
grep -q '2 passed' events_raw.tsv || { echo no passing test; ok=0; }
grep -l -E "invalid arguments|missing field" wh/sessions/*.jsonl >/dev/null 2>&1 && { echo TOOL ERRORS; ok=0; }
# a red x is fine only on the run that shows the failing test; any other failed command rejects the take
python3 - events_raw.tsv <<'PY' || { echo 'red x on a non-test command'; ok=0; }
import sys
rows=[l.rstrip('\n').split('\t',1) for l in open(sys.argv[1])]
fail=[float(t) for t,e in rows if e.startswith('test run result') and 'failed' in e]
bad=[e for t,e in rows if e.startswith('tool call: \u2715') and not any(abs(float(t)-f)<0.5 for f in fail)]
sys.exit(1 if bad else 0)
PY
tmux -L demo-take kill-server 2>/dev/null
[ $ok = 1 ] && echo USABLE; exit $((1-ok))
