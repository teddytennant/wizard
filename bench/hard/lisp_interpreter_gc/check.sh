#!/usr/bin/env bash
set -u
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/src"
cp src/*.c src/*.h "$tmp/src/" || exit 1
cd "$tmp" || exit 1
timeout 300 gcc -std=gnu11 -O1 -g -fsanitize=address src/*.c -o asan -lm 2>&1 | head -20
timeout 300 gcc -std=gnu11 -O2 src/*.c -o lisp -lm 2>&1 | head -20
[ -x asan ] && [ -x lisp ] || exit 1
HIDDEN="$TASK/hidden" MARK="$tmp/mark" timeout 600 env -u OPENAI_API_KEY python3 -I "$TASK/hidden/run_hidden.py" > log 2>&1
rc=$?
head -c 2000 log
[ $rc = 0 ] && [ "$(cat mark 2>/dev/null)" = done ]
