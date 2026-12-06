#!/usr/bin/env bash
# Builds both demo cuts from the two raw recordings. Needs ffmpeg (libx264, libwebp_anim) and the
# JetBrains Mono fonts. Terminal frames are only trimmed, scaled and placed; nothing in them is redrawn.
#
#   1. record the race  demo/race/race.sh setup; demo/race/race.sh take 1600 900 13 1
#                       (retime.py rebuilds real time; keep the take as $RAW/race/race_1600.mp4)
#   2. record the take  demo/take/run.sh, then retime the frames into $RAW/take/take_1600.mp4 (see take.tape)
#   3. edit             demo/edit.sh
#
# Outputs: $OUT_X (1920x1080, X), demo/wizard.mp4 and demo/wizard.webp (1280x720, README).
# Both cuts: the race, then the take. The numbers on screen are the race controller's (race_ctl.py), not read off the video.
set -euo pipefail

HERE=$(dirname "$(readlink -f "$0")")
RAW=${RAW:-${TMPDIR:-/tmp}/wizard-demo}
RACE=${RACE:-$RAW/race/race_1600.mp4}
TAKE=${TAKE:-$RAW/take/take_1600.mp4}
OUT_X=${OUT_X:-$HOME/wizard-demo-x/wizard-x.mp4}
OUT_MP4=${OUT_MP4:-$HERE/wizard.mp4}
OUT_WEBP=${OUT_WEBP:-$HERE/wizard.webp}
WORK=${WORK:-$RAW/edit/build}
FONT_DIR=${FONT_DIR:-$HOME/.local/share/fonts}
REG=$FONT_DIR/JetBrainsMono-Regular.ttf
MED=$FONT_DIR/JetBrainsMono-Medium.ttf
MP4_MAX=${MP4_MAX:-2000000}      # bytes
WEBP_MAX=${WEBP_MAX:-5000000}    # bytes
KEEP_WORK=${KEEP_WORK:-0}

for f in "$RACE" "$TAKE" "$REG" "$MED"; do [ -f "$f" ] || { echo "missing $f" >&2; exit 1; }; done
mkdir -p "$WORK" "$(dirname "$OUT_X")"

BACK=0x121210; BACK_RGB=18:18:16; BORDER_RGB=44:43:39; QUIET=0x8a867e; WHITE=0xe9e6df
LINE1="same keypress to all four. warm start, same machine, local stub model."
LINE2="time to an input prompt: wizard 20 ms, pi 320 ms, claude code 386 ms, opencode 2590 ms"
CAP_TAKE="claude-opus-5-5, real repo, real time"
CARD1="wizard"; CARD2="a coding agent for the terminal"

# Seconds into the raw files, read off frames (race at 60 fps, take at 30 fps).
RACE_ENTER=1.433      # the one Enter
RACE_LAST=4.117       # opencode's number lands
TAKE_SHELL=0.6        # shell prompt visible
TAKE_DONE=19.4        # turn done, summary on screen
TAKE_QUIET=21.4       # last frame before the next keystroke appears

aw() { awk "BEGIN{printf \"%.3f\", $*}"; }
R_FROM=$(aw "$RACE_ENTER-0.6"); R_TO=$(aw "$RACE_LAST+2.3"); R_LEN=$(aw "$R_TO-$R_FROM")
R_NUMS=$(aw "$RACE_LAST-$R_FROM")                 # when line 2 appears, on the shot's clock

# The footage is BT.601 limited range (untagged). The shots are composited in YUV so its pixels pass
# through untouched, and the output is tagged BT.601 to match.
OUTTAGS=(-colorspace smpte170m -color_primaries bt709 -color_trc bt709 -color_range tv)

printf %s "$LINE1" > "$WORK/l1.txt"; printf %s "$LINE2" > "$WORK/l2.txt"
printf %s "$CAP_TAKE" > "$WORK/cap.txt"; printf %s "$CARD1" > "$WORK/c1.txt"; printf %s "$CARD2" > "$WORK/c2.txt"

# A flat colour built straight in RGB (the color source goes through YUV and drifts): solid SIZE R:G:B
solid() { local r g b; IFS=: read -r r g b <<<"$2"; echo "nullsrc=s=$1:r=30,format=gbrp,geq=r=$r:g=$g:b=$b"; }

# Antialiased rounded-rectangle alpha mask: mask W H RADIUS OUT
mask() {
    ffmpeg -v error -y -f lavfi -i "color=c=black:s=${1}x${2},format=gray,geq=lum='255*clip($3+0.5-hypot(max(abs(X+0.5-W/2)-(W/2-$3),0),max(abs(Y+0.5-H/2)-(H/2-$3),0)),0,1)'" -frames:v 1 "$4"
}

# The stage for cut 1: backdrop, a soft shadow, and a 1 px border; the footage goes on at 160,90.
stage() {
    mask 1600 900 10 "$WORK/win.png"
    mask 1602 902 11 "$WORK/plate.png"
    ffmpeg -v error -y -f lavfi -i "$(solid 1920x1080 $BACK_RGB),format=rgba" -f lavfi -i "$(solid 1602x902 0:0:0)" \
        -f lavfi -i "$(solid 1602x902 $BORDER_RGB)" -i "$WORK/plate.png" -frames:v 1 -filter_complex "
        [3]format=gray,split[pm][pn];[1][pm]alphamerge,format=rgba,pad=1920:1080:159:100:color=black@0,gblur=sigma=22,colorchannelmixer=aa=0.45[sh];
        [2][pn]alphamerge,format=rgba[pl];
        [0][sh]overlay=format=auto[a];[a][pl]overlay=159:89:format=auto,format=rgb24" "$WORK/stage.png"
}

# txt FILE FONT SIZE COLOR Y [ENABLE] : one centred drawtext
txt() { echo "drawtext=fontfile=$2:textfile=$1:fontsize=$3:fontcolor=$4:x=(w-text_w)/2:y=$5${6:+:enable='$6'}"; }

# fades IN OUT LEN FADE_IN FADE_OUT: a shot fades to and from the backdrop colour. The fade runs on
# the alpha channel over a flat backdrop; the fade filter's own colour option nudges pixels it should not touch.
fades() {
    local f="[$1]format=yuva420p"
    [ "$4" != 0 ] && f+=",fade=t=in:st=0:d=$4:alpha=1"
    [ "$5" != 0 ] && f+=",fade=t=out:st=$(aw "$3-$5"):d=$5:alpha=1"
    echo "$f[f$1];$(solid 1920x1080 $BACK_RGB),trim=duration=$(aw "$3+1"),format=yuv420p[g$1];[g$1][f$1]overlay=format=yuv420:shortest=1[$2];"
}

build_x() {
    stage
    local b_len b_end c_len=3.3
    b_len=$(aw "$TAKE_QUIET-$TAKE_SHELL+0.5")       # real frames, then the last one held 0.5 s
    local g="
      [0:v]trim=start=$R_FROM:end=$R_TO,setpts=PTS-STARTPTS,fps=30,format=yuv420p[r];
      [3:v]format=gray[m1];[r][m1]alphamerge[rm];[2:v]format=yuv420p[st];[st][rm]overlay=160:90:format=yuv420:shortest=1,
        $(txt "$WORK/l1.txt" "$REG" 20 $QUIET 1006),
        $(txt "$WORK/l2.txt" "$REG" 20 $QUIET 1040 "gte(t,$R_NUMS)"),
        null[a];
      $(fades a A $R_LEN 0 0.15)
      [1:v]trim=start=$TAKE_SHELL:end=$TAKE_QUIET,setpts=PTS-STARTPTS,fps=30,tpad=stop_mode=clone:stop_duration=0.5,format=yuv420p[t];
      [5:v]format=gray[m2];[t][m2]alphamerge[tm];[4:v]format=yuv420p[sb];[sb][tm]overlay=160:90:format=yuv420:shortest=1,
        $(txt "$WORK/cap.txt" "$REG" 20 $QUIET 1006 "lt(t,4)"),
        null[b];
      $(fades b B $b_len 0.15 0.3)
      $(solid 1920x1080 $BACK_RGB),trim=duration=$c_len,format=yuv420p,
        $(txt "$WORK/c1.txt" "$MED" 44 $WHITE 490),
        $(txt "$WORK/c2.txt" "$REG" 26 $QUIET 556),
        null[c];
      $(fades c C $c_len 0.3 0.3)
      [A][B][C]concat=n=3:v=1:a=0[o]"
    ffmpeg -v error -y -i "$RACE" -i "$TAKE" \
        -loop 1 -framerate 30 -t "$R_LEN" -i "$WORK/stage.png" -loop 1 -framerate 30 -t "$R_LEN" -i "$WORK/win.png" \
        -loop 1 -framerate 30 -t "$b_len" -i "$WORK/stage.png" -loop 1 -framerate 30 -t "$b_len" -i "$WORK/win.png" \
        -filter_complex "$g" -map "[o]" -r 30 -c:v libx264 -profile:v high -preset slow -crf 18 -pix_fmt yuv420p \
        "${OUTTAGS[@]}" -movflags +faststart -an "$OUT_X"
    echo "x: $(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT_X") s, $(stat -c %s "$OUT_X") bytes"
}

build_readme() {
    local band=48 take_to master="$WORK/readme_master.mp4"
    take_to=$(aw "$TAKE_DONE+1.5")
    # footage fills the frame; the race lines sit on a slim band at the bottom of the race shot only
    local g="
      [0:v]trim=start=$R_FROM:end=$R_TO,setpts=PTS-STARTPTS,fps=30,scale=1280:720:flags=lanczos,
        drawbox=x=0:y=ih-$band:w=iw:h=$band:color=$BACK@0.92:t=fill,
        $(txt "$WORK/l1.txt" "$REG" 15 $QUIET "h-42"),
        $(txt "$WORK/l2.txt" "$REG" 15 $QUIET "h-22" "gte(t,$R_NUMS)")[A];
      [1:v]trim=start=$TAKE_SHELL:end=$take_to,setpts=PTS-STARTPTS,fps=30,scale=1280:720:flags=lanczos[B];
      [A][B]concat=n=2:v=1:a=0,format=yuv420p[o]"
    ffmpeg -v error -y -i "$RACE" -i "$TAKE" -filter_complex "$g" -map "[o]" -r 30 -c:v libx264 -preset slow -crf 14 \
        -pix_fmt yuv420p "${OUTTAGS[@]}" -an "$master"
    local crf
    for crf in 16 18 20 22 24 26 28 30 32 34; do
        ffmpeg -v error -y -i "$master" -c:v libx264 -profile:v high -preset veryslow -crf $crf -pix_fmt yuv420p \
            "${OUTTAGS[@]}" -movflags +faststart -an "$OUT_MP4"
        [ "$(stat -c %s "$OUT_MP4")" -le "$MP4_MAX" ] && break
    done
    echo "mp4: crf $crf, $(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT_MP4") s, $(stat -c %s "$OUT_MP4") bytes"
    local q
    for q in 92 85 78 72 66 60 54 48 42 36; do
        ffmpeg -v error -y -i "$master" -vf "fps=15" -c:v libwebp_anim -loop 0 -q:v $q -compression_level 6 -an "$OUT_WEBP"
        [ "$(stat -c %s "$OUT_WEBP")" -le "$WEBP_MAX" ] && break
    done
    echo "webp: q $q, $(stat -c %s "$OUT_WEBP") bytes"
}

case "${1:-all}" in
    x) build_x;;
    readme) build_readme;;
    all) build_x; build_readme;;
    *) echo "usage: edit.sh [x|readme|all]" >&2; exit 2;;
esac
[ "$KEEP_WORK" = 1 ] || rm -rf "$WORK"
