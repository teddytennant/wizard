#!/usr/bin/env bash
# record.sh OUT.cast : one take of scenario.mjs against the release `wizard` on PATH.
# Linux with sudo (private mount namespace), Node 22, git, a signed-in `claude`.
# /home/demo is a throwaway home, so no real path, session or config is on screen.
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
out=$(realpath -m "${1:?usage: record.sh OUT.cast}")
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
[ -d "$here/node_modules" ] || npm --prefix "$here" install --no-audit --no-fund

# ufo as it was before https://github.com/unjs/ufo/pull/313, with only vitest installed
git clone -q https://github.com/unjs/ufo "$work/ufo"
cd "$work/ufo"
git checkout -q "$(node -p 'JSON.parse(require("fs").readFileSync(process.argv[1])).ts1.base' "$here/../../bench/holdout-cases.json")"
node -e '
const fs = require("fs"), p = JSON.parse(fs.readFileSync("package.json")), d = p.devDependencies
p.devDependencies = { vitest: d.vitest, typescript: d.typescript, "@types/node": d["@types/node"] }
p.scripts.test = "vitest run --reporter=agent"
fs.writeFileSync("package.json", JSON.stringify(p, null, 2))'
rm -rf .git pnpm-lock.yaml
npm install --no-audit --no-fund --legacy-peer-deps >/dev/null
rm -f package-lock.json
cp "$here/AGENTS.md" . && mkdir .claude && cp "$here/settings.json" .claude/
git init -q -b main && git add -A && git -c user.name=demo -c user.email=demo@example.com commit -qm 'ufo 1.6.2'

mkdir "$work/.wizard" && cp "$here/config.toml" "$work/.wizard/" && cp "$here/bashrc" "$work/.bashrc"
bin() { dirname "$(readlink -f "$(command -v "$1")")"; }
demo_path=$(bin wizard):$(bin node):$(bin git):$(dirname "$(command -v claude)"):$PATH
sudo mkdir -p /home/demo
sudo unshare -m bash -c 'mount --bind "$1" /home/demo; shift; exec setpriv --reuid="$1" --regid="$2" --init-groups env -i "${@:3}"' _ \
  "$work" "$(id -u)" "$(id -g)" PATH="$PATH" HOME="$HOME" DEMO_PATH="$demo_path" CLAUDE_CONFIG_DIR="${CLAUDE_CONFIG_DIR:-$HOME/.claude}" \
  "$(command -v node)" "$here/rec.mjs" "$here/scenario.mjs" "$out"
