#!/bin/bash
# One attempt: record, then validate. Exit 0 = usable take.
set -u
cd "$(dirname "$(readlink -f "$0")")"
export TAKE_DIR=$PWD
rm -rf frames vhs.log events_raw.tsv
python3 events.py events_raw.tsv & EP=$!
timeout 900 nix shell nixpkgs#vhs nixpkgs#ttyd nixpkgs#ffmpeg -c vhs take.tape > vhs.log 2>&1
kill $EP 2>/dev/null
ok=1
grep -q 'recording failed' vhs.log && { echo VHS FAILED; ok=0; }
grep -q 'wizard drawn' events_raw.tsv || { echo missing final event; ok=0; }
grep -q '2 passed' events_raw.tsv || { echo no passing test; ok=0; }
grep -l -E "invalid arguments|missing field" wh/sessions/*.jsonl >/dev/null 2>&1 && { echo TOOL ERRORS; ok=0; }
grep 'tool call: ✕' events_raw.tsv | grep -v pytest >/dev/null && { echo 'red x on a non-test command'; ok=0; }
tmux -L demo-take kill-server 2>/dev/null
[ $ok = 1 ] && echo USABLE; exit $((1-ok))
