#!/usr/bin/env bash
# build.sh : take.cast -> ../wizard.mp4, ../wizard.webp and ../poster.png. Needs Node 22 and ffmpeg.
# Fonts: put JetBrainsMono-{Regular,Medium,Bold,Italic}.ttf in fonts/. Chromium: CHROME=/path, or npx playwright-core install chromium.
set -euo pipefail
cd "$(dirname "$0")"
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
for f in Regular Medium Bold Italic; do [ -f "fonts/JetBrainsMono-$f.ttf" ] || { echo "missing fonts/JetBrainsMono-$f.ttf" >&2; exit 1; }; done
[ -d node_modules ] || npm install --no-audit --no-fund
node frames.mjs take.cast take.json
node render.mjs "$PWD/film.mjs" "$work/f"
ffmpeg -v error -y -framerate 60 -i "$work/f/%05d.png" -c:v libx264 -preset slow -crf 16 -pix_fmt yuv420p \
  -vf scale=out_color_matrix=bt709:out_range=tv -colorspace bt709 -color_primaries bt709 -color_trc bt709 -movflags +faststart ../wizard.mp4
ffmpeg -v error -y -i ../wizard.mp4 -vf "fps=20,scale=1280:-1:flags=lanczos,mpdecimate=hi=1:lo=1:frac=1" -fps_mode vfr \
  -c:v libwebp_anim -lossless 0 -q:v 72 -compression_level 5 -loop 0 ../wizard.webp
ffmpeg -v error -y -ss "${POSTER:-7}" -i ../wizard.mp4 -frames:v 1 -vf scale=1280:-1:flags=lanczos ../poster.png
