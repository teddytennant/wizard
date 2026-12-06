#!/usr/bin/env bash
# Builds both demo cuts from the two raw recordings. Needs ffmpeg (libx264, libwebp_anim) and the
# JetBrains Mono fonts. Terminal frames are only trimmed, scaled and placed; nothing in them is redrawn.
#
#   1. record the race  demo/race/race.sh setup; demo/race/race.sh take 1600 900 16 1
#                       (retime.py rebuilds real time; keep the take as $RAW/race/race_1600.mp4)
#   2. record the take  demo/take/run.sh (1120x630), retime the frames into $RAW/take/take4.mp4 and keep
#                       its event log as $RAW/take/events4.txt (see take.tape)
#   3. edit             demo/edit.sh
#
# Outputs: $OUT_X (1920x1080, X), demo/wizard.mp4 and demo/wizard.webp (1280x720, README).
# Both cuts: the race, then the take. The numbers on screen are the race controller's (race_ctl.py),
# not read off the video.
set -euo pipefail

HERE=$(dirname "$(readlink -f "$0")")
RAW=${RAW:-${TMPDIR:-/tmp}/wizard-demo}
RACE=${RACE:-$RAW/race/race_stub.mp4}
TAKE=${TAKE:-$RAW/take/take4.mp4}
EVENTS=${EVENTS:-$RAW/take/events4.txt}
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

BACK_RGB=18:18:16; BORDER_RGB=44:43:39      # #121210 backdrop, #2c2b27 border
QUIET=0x8a867e; BRIGHT=0xc9c5bc; WHITE=0xe9e6df; CARD_GREY=0xb5b1a8
CAP_TAKE="claude-opus-5-5, unedited, real time"
CARD1="wizard"; CARD2="a coding agent for the terminal, written in Rust"

# Race, seconds into the race video (60 fps, frame-stepped) and the controller's numbers in ms.
# These are the values of the current take; the numbers on screen come from race_ctl.py, not the video.
RACE_ENTER=${RACE_ENTER:-1.483}   # the one Enter
RACE_ONLY=${RACE_ONLY:-1.667}      # wizard's prompt is up, nothing else is yet
RACE_LAST=${RACE_LAST:-4.117}     # opencode's number lands
WIZ_MS=${WIZ_MS:-30}; PI_MS=${PI_MS:-336}; CC_MS=${CC_MS:-376}; OC_MS=${OC_MS:-2591}
RACE_PAD=${RACE_PAD:-16}          # the recorder's padding around the grid, cropped off
NUMS_HOLD=3.5                     # the numbers row stays this long (the last frame is held if the video ends first)
FREEZE=1.0                        # the "only wizard is ready" frame is held this long
RACE_END=$(awk "BEGIN{print $RACE_LAST+$NUMS_HOLD}")
L1="time from one keypress to an input prompt"
L2="warm start, same machine, local stub model"
L3="wizard: input prompt $WIZ_MS ms after the keypress"
L2B="wizard $WIZ_MS ms   pi $PI_MS ms   claude code $CC_MS ms   opencode $OC_MS ms"
# Take, seconds into the take video: just before the task is typed (the TUI is already drawn), the turn done, and the last frame before a later
# keystroke (leave at 999 when nothing follows). Defaults come from the take's event log.
ev() { awk -v k="$1" '$0 ~ k { gsub(/s$/, "", $1); print $1; exit }' "$EVENTS" 2>/dev/null || true; }
TAKE_FROM=${TAKE_FROM:-$(awk -v t="$(ev 'task typing start')" 'BEGIN{ if (t != "") printf "%.2f", t - 0.2 }')}
TAKE_DONE=${TAKE_DONE:-$(ev 'turn done')}
TAKE_QUIET=${TAKE_QUIET:-999}
[ -n "$TAKE_FROM" ] && [ -n "$TAKE_DONE" ] || { echo "no 'task typing start' / 'turn done' in $EVENTS; set TAKE_FROM and TAKE_DONE" >&2; exit 1; }

aw() { awk "BEGIN{printf \"%.3f\", $*}"; }
R_FROM=$(aw "$RACE_ENTER-0.1")                          # three output frames of nothing, then the Enter
R_SPLIT=$(aw "$RACE_ONLY-1/120-$R_FROM")                      # output time of the frozen frame
R_LEN=$(aw "$RACE_END-$R_FROM+$FREEZE")
R_NUMS=$(aw "$RACE_LAST-$R_FROM+$FREEZE")               # output time opencode's number lands
# crop the recorder's padding off the grid, keeping 16:9; fit(W,H) scales that to W x H
IFS=x read -r RW RH < <(ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of csv=p=0:s=x "$RACE")
CW=$((RW - 2 * RACE_PAD)); CH=$((CW * 9 / 16 / 2 * 2)); CY=$(((RH - CH) / 2))
fit() { echo "crop=$CW:$CH:$RACE_PAD:$CY,scale=$1:$2:flags=lanczos"; }

for t in L1 L2 L3 L2B CAP_TAKE CARD1 CARD2; do printf %s "${!t}" > "$WORK/$t.txt"; done

# A flat colour built straight in RGB (the color source goes through YUV and drifts): solid SIZE R:G:B
solid() { local r g b; IFS=: read -r r g b <<<"$2"; echo "nullsrc=s=$1:r=30,format=gbrp,geq=r=$r:g=$g:b=$b"; }

# Antialiased rounded-rectangle alpha mask: mask W H RADIUS OUT
mask() {
    ffmpeg -v error -y -f lavfi -i "color=c=black:s=${1}x${2},format=gray,geq=lum='255*clip($3+0.5-hypot(max(abs(X+0.5-W/2)-(W/2-$3),0),max(abs(Y+0.5-H/2)-(H/2-$3),0)),0,1)'" -frames:v 1 "$4"
}

# A 1920x1080 stage: backdrop, a soft shadow and a 1 px border around a W x H window at X,Y.
# Writes $WORK/NAME_stage.png and $WORK/NAME_win.png (the window's corner mask).
stage() {
    local n=$1 w=$2 h=$3 x=$4 y=$5
    mask "$w" "$h" 10 "$WORK/${n}_win.png"
    mask $((w + 2)) $((h + 2)) 11 "$WORK/${n}_plate.png"
    ffmpeg -v error -y -f lavfi -i "$(solid 1920x1080 $BACK_RGB),format=rgba" -f lavfi -i "$(solid $((w + 2))x$((h + 2)) 0:0:0)" \
        -f lavfi -i "$(solid $((w + 2))x$((h + 2)) $BORDER_RGB)" -i "$WORK/${n}_plate.png" -frames:v 1 -filter_complex "
        [3]format=gray,split[pm][pn];
        [1][pm]alphamerge,format=rgba,pad=1920:1080:$((x - 1)):$((y + 9)):color=black@0,gblur=sigma=22,colorchannelmixer=aa=0.45[sh];
        [2][pn]alphamerge,format=rgba[pl];
        [0][sh]overlay=format=auto[a];[a][pl]overlay=$((x - 1)):$((y - 1)):format=auto,format=rgb24" "$WORK/${n}_stage.png"
}

# txt FILE FONT SIZE COLOR Y [ENABLE] : one centred drawtext
txt() { echo "drawtext=fontfile=$2:textfile=$WORK/$1.txt:fontsize=$3:fontcolor=$4:x=(w-text_w)/2:y=$5${6:+:enable='$6'}"; }

# race SCALE OUT: the race with its frozen frame, 30 fps, yuv420p. The frozen frame is the one source
# frame whose timestamp is nearest RACE_ONLY: cutting half a frame either side of it picks exactly one
# frame at 60 fps (a cut right at RACE_ONLY can pick none), the hold repeats it, and the race resumes
# with the frame after it.
race() {
    local sc=$1 out=$2 f0 f1
    f0=$(aw "$RACE_ONLY-1/120"); f1=$(aw "$RACE_ONLY+1/120")
    echo "[0:v]split=3[s1][s2][s3];
      [s1]trim=start=$R_FROM:end=$f0,setpts=PTS-STARTPTS,fps=30[p1];
      [s2]trim=start=$f0:end=$f1,setpts=PTS-STARTPTS,fps=30,tpad=stop_mode=clone:stop_duration=$(aw "$FREEZE-1/30")[p2];
      [s3]trim=start=$f1:end=$RACE_END,setpts=PTS-STARTPTS,fps=30[p3];
      [p1][p2][p3]concat=n=3:v=1:a=0,format=yuv420p${sc:+,$sc},tpad=stop_mode=clone:stop_duration=10,trim=duration=$R_LEN[$out];"
}

# fades IN OUT LEN FADE_IN FADE_OUT SIZE: a shot fades to and from the backdrop colour. The fade runs on
# the alpha channel over a flat backdrop; the fade filter's own colour option nudges pixels it should not touch.
fades() {
    local f="[$1]format=yuva420p"
    [ "$4" != 0 ] && f+=",fade=t=in:st=0:d=$4:alpha=1"
    [ "$5" != 0 ] && f+=",fade=t=out:st=$(aw "$3-$5"):d=$5:alpha=1"
    echo "$f[f$1];$(solid "$6" $BACK_RGB),trim=duration=$(aw "$3+1"),format=yuv420p[g$1];[g$1][f$1]overlay=format=yuv420:shortest=1[$2];"
}

# The take: TAKE_FROM to the finished answer held for HOLD s, real frames up to TAKE_QUIET, the last one held after.
take_len() { aw "$TAKE_DONE+$1-$TAKE_FROM"; }
take_end() { awk "BEGIN{a=$TAKE_DONE+$1; b=$TAKE_QUIET; print (a<b?a:b)}"; }

# Both shots of X share one window: 1616x909 at 152,20, with the caption strip below it.
build_x() {
    local hold=5.0 b_len c_len=3.3
    stage win 1616 909 152 20
    b_len=$(take_len $hold)
    local g="
      $(race "$(fit 1616 909)" r)
      [3:v]format=gray[m1];[r][m1]alphamerge[rm];[2:v]format=yuv420p[st];[st][rm]overlay=152:20:format=yuv420:shortest=1,
        $(txt L1 "$REG" 38 $QUIET 940),
        $(txt L2 "$REG" 38 $QUIET 986 "lt(t,$R_NUMS)"),
        $(txt L2B "$REG" 38 $BRIGHT 986 "gte(t,$R_NUMS)"),
        $(txt L3 "$REG" 38 $QUIET 1032 "between(t,$R_SPLIT,$(aw "$R_SPLIT+$FREEZE"))")[a];
      $(fades a A $R_LEN 0 0.15 1920x1080)
      [1:v]trim=start=$TAKE_FROM:end=$(take_end $hold),setpts=PTS-STARTPTS,fps=30,tpad=stop_mode=clone:stop_duration=10,trim=duration=$b_len,format=yuv420p,scale=1616:909:flags=lanczos[t];
      [5:v]format=gray[m2];[t][m2]alphamerge[tm];[4:v]format=yuv420p[sb];[sb][tm]overlay=152:20:format=yuv420:shortest=1,
        $(txt CAP_TAKE "$REG" 30 $QUIET 945 "lt(t,4)")[b];
      $(fades b B $b_len 0.15 0.3 1920x1080)
      $(solid 1920x1080 $BACK_RGB),trim=duration=$c_len,format=yuv420p,
        $(txt CARD1 "$MED" 120 $WHITE 400),
        $(txt CARD2 "$REG" 56 $CARD_GREY 580)[c];
      $(fades c C $c_len 0.3 0.3 1920x1080)
      [A][B][C]concat=n=3:v=1:a=0[o]"
    ffmpeg -v error -y -i "$RACE" -i "$TAKE" \
        -loop 1 -framerate 30 -t "$R_LEN" -i "$WORK/win_stage.png" -loop 1 -framerate 30 -t "$R_LEN" -i "$WORK/win_win.png" \
        -loop 1 -framerate 30 -t "$b_len" -i "$WORK/win_stage.png" -loop 1 -framerate 30 -t "$b_len" -i "$WORK/win_win.png" \
        -filter_complex "$g" -map "[o]" -r 30 -c:v libx264 -profile:v high -preset slow -crf 18 -pix_fmt yuv420p \
        -colorspace smpte170m -color_primaries bt709 -color_trc bt709 -color_range tv -movflags +faststart -an "$OUT_X"
    echo "x: $(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT_X") s, $(stat -c %s "$OUT_X") bytes"
}

# README: the race grid (1120x630) sits above a 90 px caption strip; the take fills the 1280x720 frame.
# The loop seam fades through the backdrop, 0.15 s out and 0.15 s in.
build_readme() {
    local hold=5.0 b_len master="$WORK/readme_master.mp4"
    b_len=$(take_len $hold)
    local total=$(aw "$R_LEN+$b_len")
    local g="
      $(race "$(fit 1120 630)" r)
      $(solid 1280x720 $BACK_RGB),trim=duration=$(aw "$R_LEN+1"),format=yuv420p[bg];
      [bg][r]overlay=80:0:format=yuv420:shortest=1,
        $(txt L1 "$REG" 24 $QUIET 634),
        $(txt L2 "$REG" 24 $QUIET 663 "lt(t,$R_NUMS)"),
        $(txt L2B "$REG" 24 $BRIGHT 663 "gte(t,$R_NUMS)"),
        $(txt L3 "$REG" 24 $QUIET 692 "between(t,$R_SPLIT,$(aw "$R_SPLIT+$FREEZE"))")[A];
      [1:v]trim=start=$TAKE_FROM:end=$(take_end $hold),setpts=PTS-STARTPTS,fps=30,tpad=stop_mode=clone:stop_duration=10,trim=duration=$b_len,format=yuv420p,scale=1280:720:flags=lanczos,
        drawtext=fontfile=$REG:textfile=$WORK/CAP_TAKE.txt:fontsize=16:fontcolor=$QUIET:x=w-text_w-24:y=22:enable='lt(t,4)'[B];
      [A][B]concat=n=2:v=1:a=0[ab];
      $(fades ab o $total 0.15 0.15 1280x720)"
    ffmpeg -v error -y -i "$RACE" -i "$TAKE" -filter_complex "$g" -map "[o]" -r 30 -c:v libx264 -preset slow -crf 14 \
        -pix_fmt yuv420p -colorspace smpte170m -color_primaries bt709 -color_trc bt709 -color_range tv -an "$master"
    local crf
    for crf in 16 18 20 22 24 26 28 30 32 34; do
        ffmpeg -v error -y -i "$master" -c:v libx264 -profile:v high -preset veryslow -crf $crf -pix_fmt yuv420p \
            -colorspace smpte170m -color_primaries bt709 -color_trc bt709 -color_range tv -movflags +faststart -an "$OUT_MP4"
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
