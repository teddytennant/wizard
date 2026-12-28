#!/bin/bash
# cwd is the working copy
set -u
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT
cp executor.c "$tmp/" || exit 1
cp "$TASK/hidden.c" "$TASK/sim.c" "$TASK/sim.h" "$TASK/leak.c" "$TASK/files/sync.h" "$TASK/files/executor.h" "$tmp/"
cd "$tmp" || exit 1
if grep -nE '\b(_Thread_local|__thread|thread_local)\b|pthread|<threads\.h>|\b(sleep|usleep|nanosleep)\s*\(' executor.c; then
    echo "executor.c must use only sync.h for threading"
    exit 1
fi
gcc -std=gnu11 -g -O1 -fsanitize=address -fno-omit-frame-pointer -w executor.c sim.c hidden.c leak.c \
    -Wl,--wrap=malloc,--wrap=calloc,--wrap=realloc,--wrap=free,--wrap=aligned_alloc -o t || exit 1
nonce=$RANDOM$RANDOM
ASAN_OPTIONS=detect_leaks=0:detect_stack_use_after_return=0 timeout 600 ./t "$nonce" >out 2>&1
rc=$?
grep -v "makecontext/swapcontext" out | head -60
[ $rc -eq 0 ] && grep -qx "PASS $nonce" out
