#!/bin/bash
# cwd is the working copy
set -u
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT
cp spool "$tmp/spool" || exit 1
chmod +x "$tmp/spool"
head -1 "$tmp/spool" | grep -q '^#!.*bash' || { echo "spool must stay a bash script"; exit 1; }
if grep -nE '\b(python3?|perl|ruby|node)\b' <(sed 's/^[[:space:]]*#.*//' "$tmp/spool"); then
    echo "spool may use only bash, coreutils, util-linux and text tools"
    exit 1
fi
cp "$TASK/hidden.py" "$tmp/_hidden.py"
nonce=$RANDOM$RANDOM
(cd "$tmp" && TMPDIR="$tmp" timeout 900 python3 -B _hidden.py "$tmp/spool" "$nonce" >out 2>&1)
tail -c 5000 "$tmp/out"
grep -qx "PASS $nonce" "$tmp/out"
