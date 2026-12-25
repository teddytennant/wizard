#!/usr/bin/env bash
set -eu
work=$PWD
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/w/sealog"
(cd "$work" && find sealog -name '*.py' -exec cp --parents {} "$tmp/w/" \;)
cp "$TASK/hidden.py" "$tmp/hidden.py"
cd "$tmp/w"
export MARKER="$tmp/marker" PYTHONDONTWRITEBYTECODE=1
timeout 900 python3 "$tmp/hidden.py"
test "$(cat "$MARKER")" = ok
