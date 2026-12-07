#!/usr/bin/env bash
# Records the splash (the hat drawing in, a pointer sweeping across it, a click) from the installed wizard,
# in a headless cage with a foot terminal, and writes the clip edit.sh wants as $OUT (1280x720, 30 fps,
# first frame = first drawn frame of the TUI). Needs nix (cage, grim, wtype, pywayland, foot, ffmpeg) and
# JetBrains Mono. Everything it touches lives in WORK (use a tmpfs: the frames are about 1.4 GB), with HOME,
# the config and the project thrown away, so no session, path or account of the real user is on screen.
# WIZARD_REDUCED_MOTION and NO_MOTION must be unset; wizard needs a 22 row terminal, this one has 22 x 78.
set -euo pipefail
HERE=$(dirname "$(readlink -f "$0")")
WORK=${WORK:-/dev/shm/wizard-splash}
OUT=${OUT:-${TMPDIR:-/tmp}/wizard-demo/splash/splash.mp4}
FRAMES=${FRAMES:-158}              # length of the clip, 5.27 s
unset WIZARD_REDUCED_MOTION NO_MOTION
rm -rf "$WORK"; mkdir -p "$WORK/home/tally" "$WORK/wh" "$WORK/tmp" "$(dirname "$OUT")"
cp "$HERE/vp.py" "$HERE/rec.py" "$WORK/"
sed 's/^\[colors\]/[colors-dark]/' "$HERE/foot.ini" > "$WORK/foot.ini"
cp "$HERE/../take/config.toml" "$WORK/wh/config.toml"
cp -r "$HERE/../sample-project/." "$WORK/home/tally/"
(cd "$WORK/home/tally" && echo '# tally' > README.md && git init -q -b main && git add -A \
    && git -c user.name=Demo -c user.email=demo@example.com commit -qm initial)

pkgs=$(nix build --no-link --print-out-paths nixpkgs#cage nixpkgs#grim nixpkgs#wtype nixpkgs#foot \
    nixpkgs#python3Packages.pywayland nixpkgs#python3Packages.cffi nixpkgs#python3Packages.pycparser)
cursors=$(nix build --no-link --print-out-paths nixpkgs#adwaita-icon-theme | head -1)
PYTHONPATH=
for p in $(grep -E 'pywayland|cffi|pycparser' <<<"$pkgs"); do PYTHONPATH+="$p/lib/python3.13/site-packages:"; done
export PYTHONPATH PATH="$(sed 's|$|/bin|' <<<"$pkgs" | paste -sd:):$PATH"

# what foot runs: wait for the go file, then wizard with nothing of the real home
cat > "$WORK/app.sh" <<APP
#!/bin/bash
cd $WORK/home/tally
while [ ! -e $WORK/go ]; do sleep 0.01; done
exec env -i TMPDIR=$WORK/tmp XDG_CACHE_HOME=$WORK/home/.cache PATH=$HOME/.local/bin:/run/current-system/sw/bin \\
    HOME=$WORK/home USER=demo LOGNAME=demo WIZARD_HOME=$WORK/wh WIZARD_DEV_SKILLS=/nonexistent \\
    TERM=xterm-256color COLORTERM=truecolor LANG=C.UTF-8 wizard
APP
cat > "$WORK/up.sh" <<UP
#!/bin/bash
export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 WLR_HEADLESS_OUTPUTS=1
export XCURSOR_PATH=$cursors/share/icons XCURSOR_THEME=Adwaita XCURSOR_SIZE=28
unset WAYLAND_DISPLAY DISPLAY
exec cage -- foot -c $WORK/foot.ini -a demo $WORK/app.sh
UP
chmod +x "$WORK/app.sh" "$WORK/up.sh"

WORK=$WORK timeout 90 python3 "$WORK/rec.py" "$WORK/events.txt" 8 || true
pkill -x .cage-wrapped || true

# frames -> one constant 30 fps video in real time (each frame is held until the next one was grabbed)
python3 - "$WORK" <<'PY'
import os, sys
w = sys.argv[1]; fr = w + "/frames"
names = sorted(os.listdir(fr), key=lambda n: int(n.split(".")[0]))
ts = [int(n.split(".")[0]) / 1000 for n in names]
with open(w + "/list.txt", "w") as f:
    for i, n in enumerate(names):
        f.write(f"file '{fr}/{n}'\nduration {(ts[i + 1] - ts[i]) if i + 1 < len(names) else 0.033:.4f}\n")
    f.write(f"file '{fr}/{names[-1]}'\n")
PY
ffmpeg -v error -y -f concat -safe 0 -i "$WORK/list.txt" -fps_mode cfr -r 30 -c:v libx264 -qp 0 -preset ultrafast -pix_fmt yuv444p "$WORK/raw.mkv"
rm -rf "$WORK/frames"
# the first frame whose header row is not the empty terminal's
first=$(ffmpeg -v error -i "$WORK/raw.mkv" -vf "crop=500:48:0:0,signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-" -f null - 2>/dev/null \
    | awk -F= '/YAVG/{ n++; if (n == 1) base = $2; else if ($2 != base) { print n - 1; exit } }')
echo "first drawn frame: $first"
ffmpeg -v error -y -i "$WORK/raw.mkv" -vf "trim=start_frame=$first:end_frame=$((first + FRAMES)),setpts=PTS-STARTPTS,fps=30" \
    -c:v libx264 -qp 0 -preset veryslow -pix_fmt yuv444p -an "$OUT"
echo "wrote $OUT"
