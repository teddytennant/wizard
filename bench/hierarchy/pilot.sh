#!/usr/bin/env bash
# From the repo root. Optional competitors use their installed configurations.
set -eu
here=bench/hierarchy
arms=()
for profile in ${PROFILES:-baseline solo team}; do
    arms+=(--harness "$here/$profile.json")
done
if [[ ${EXTERNAL:-0} == 1 ]]; then
    arms+=(--harness 'freehand=cmd:freehand -p "$(cat)" --model "$MODEL" --effort low --json'
          --harness 'pi-stack=cmd:pi --no-session --model "$MODEL" --thinking low -p "$(cat)"')
fi
PYTHONPATH=lab python3 -m lab bench --json --provider "${PROVIDER:-chatgpt}" --tasks "${TASKS:-$here/tasks}" \
    "${arms[@]}" -j "${JOBS:-1}" -n "${REPEATS:-1}" --max-time "${LIMIT:-120s}" --max-usd .45 --budget "${BUDGET:-1.50}" "$@"
