#!/bin/bash
# cwd is the working copy
set -u
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT
cp ./*.py "$tmp/" || exit 1
cp "$TASK/hidden.py" "$tmp/_hidden.py"
cp "$TASK/files/test_cache.py" "$tmp/test_cache.py"
cd "$tmp" || exit 1
timeout 300 python3 -B -m unittest -q test_cache 2>&1 | tail -30
[ "${PIPESTATUS[0]}" -eq 0 ] || exit 1
nonce=$RANDOM$RANDOM
timeout 300 python3 -B _hidden.py "$nonce" >out 2>&1
tail -c 6000 out
grep -qx "PASS $nonce" out
