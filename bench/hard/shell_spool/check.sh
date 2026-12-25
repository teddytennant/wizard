#!/bin/bash
# cwd is the working copy
set -u
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT
cp spool "$tmp/spool" || exit 1
chmod +x "$tmp/spool"
head -1 "$tmp/spool" | grep -q '^#!.*bash' || { echo "spool must stay a bash script"; exit 1; }
# Where a command can stand: `for node in ...` is fine.
if grep -nE '(^|[;&|(`{!]|\b(then|do|else|if|elif|while|until|exec|env|xargs|command|nohup)[[:space:]])[[:space:]]*([^[:space:]=]*/)?(python3?|perl|ruby|node)([[:space:]]|$)' <(sed 's/^[[:space:]]*#.*//' "$tmp/spool"); then
    echo "spool may use only bash, coreutils, util-linux and text tools"
    exit 1
fi
cp "$TASK/hidden.py" "$tmp/_hidden.py"
nonce=$RANDOM$RANDOM
(cd "$tmp" && TMPDIR="$tmp" timeout 900 python3 -B _hidden.py "$tmp/spool" "$nonce" >out 2>&1)
tail -c 5000 "$tmp/out"
grep -qx "PASS $nonce" "$tmp/out"
