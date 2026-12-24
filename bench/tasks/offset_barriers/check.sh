#!/usr/bin/env bash
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for f in offsets.py checkpoints.py; do
  [ -f "$f" ] && [ ! -L "$f" ] || { echo "missing $f" >&2; exit 1; }
  cp "$f" "$tmp/$f"
done
cp "$TASK/hidden_test.py" "$tmp/_hidden_test.py"
cd "$tmp"
timeout 50 python3 -E -s _hidden_test.py
[ -f _passed ]
