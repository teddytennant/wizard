#!/usr/bin/env bash
set -u
[ -f report.py ] || { echo "no report.py"; exit 1; }
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
mkdir "$d/sol" "$d/tmp"
cp -- ./*.py "$d/sol/"
timeout 600 python3 -B "$TASK/hidden.py" "$TASK" "$d/sol/report.py" "$d/tmp" "$d/passed" || exit 1
[ -f "$d/passed" ]
