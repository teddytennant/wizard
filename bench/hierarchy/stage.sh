#!/usr/bin/env bash
# Make a private, fixed copy. Doesn't modify PATH or the installed Wizard.
set -eu
umask 077
cd "$(dirname "$0")/../.."
root=${1:?pass a new absolute installation directory}
sample=${2:?pass an absolute path to a Wizard with sample}
[[ $root == /* && $sample == /* && -x $sample ]]
mkdir -m700 "$root"
mkdir "$root/bin" "$root/lab"
cp lab/lab/*.{py,md,json} "$root/lab/"
cp bench/hierarchy/deferred.json "$HOME/.wizard/hooks.toml" "$root/"
sha256sum "$HOME/.wizard/config.toml" | cut -c1-64 > "$root/config.sha256"
cp "$sample" "$root/sample"
"$root/sample" sample </dev/null >/dev/null
git rev-parse HEAD > "$root/revision"
cat > "$root/bin/wizard" <<'PY'
#!/usr/bin/env -S python3 -I
import sys
from pathlib import Path
path = Path(__file__).resolve()
sys.path.insert(0, str(path.parent.parent))
from lab.daily import entry
sys.exit(entry(Path(sys.argv[0]).name == 'bridge'))
PY
chmod 700 "$root/bin/wizard"
ln -s bin/wizard "$root/bridge"
ln -s wizard "$root/bin/wizard-daily"
printf 'if test -x %q/bin/wizard\n    fish_add_path --global --move %q/bin\nend\n' "$root" "$root" > "$root/path.fish"
