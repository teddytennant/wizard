#!/usr/bin/env bash
# Check the tasks themselves: a task's check has to fail on the files as given and pass once reference/apply.sh has run.
#   bench/prove.sh bench/hard/*/
set -u
bad=0
for task in "$@"; do
    task=$(cd "$task" && pwd) || exit 2
    [ -f "$task/reference/apply.sh" ] || { echo "$(basename "$task")  has no reference"; bad=1; continue; }
    work=$(mktemp -d)
    cp -a "$task/files/." "$work/"
    given=pass solved=fail start=$SECONDS
    (cd "$work" && TASK=$task bash "$task/check.sh") >"$work.log" 2>&1 || given=fail
    middle=$SECONDS
    (cd "$work" && TASK=$task sh "$task/reference/apply.sh" "$work" && TASK=$task bash "$task/check.sh") >>"$work.log" 2>&1 && solved=pass
    echo "$(basename "$task")  as given: $given in $((middle - start))s, solved: $solved in $((SECONDS - middle))s"
    if [ "$given" = pass ] || [ "$solved" = fail ]; then
        bad=1
        tail -5 "$work.log"
    fi
    rm -rf "$work" "$work.log"
done
exit $bad
