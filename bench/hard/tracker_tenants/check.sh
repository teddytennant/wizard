#!/usr/bin/env bash
set -u
d=$(mktemp -d -p /dev/shm 2>/dev/null || mktemp -d)
trap 'rm -rf "$d"' EXIT
mkdir -p "$d/sol/tracker" "$d/tmp"
cp -r tracker/. "$d/sol/tracker/" || exit 1
find "$d/sol" -name __pycache__ -prune -exec rm -rf {} +
TMPDIR="$d/tmp" timeout 600 python3 -B "$TASK/hidden.py" "$d/sol" "$TASK/files" "$d/passed" || exit 1
[ -f "$d/passed" ]
