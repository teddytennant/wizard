#!/usr/bin/env bash
set -u
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/sheet"
cp sheet/*.py "$tmp/sheet/" || exit 1
cp "$TASK/hidden.py" "$tmp/zz_hidden.py"
cd "$tmp" || exit 1
SHEET_MARK="$tmp/mark" PYTHONHASHSEED=0 PYTHONDONTWRITEBYTECODE=1 timeout 600 python3 zz_hidden.py > "$tmp/log" 2>&1
rc=$?
head -c 3000 "$tmp/log"
[ $rc = 0 ] && [ "$(cat "$tmp/mark" 2>/dev/null)" = done ]
