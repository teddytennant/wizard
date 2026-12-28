#!/usr/bin/env bash
# Legacy startup race and tally demo. Keep its outputs separate from the README video.
# Builds both demo cuts from the two raw recordings. Needs ffmpeg (libx264, libwebp_anim) and the
# JetBrains Mono fonts. Terminal frames are only trimmed, scaled and placed; nothing in them is redrawn.
#
#   1. record the race  assets/demo/race/race.sh setup; assets/demo/race/race.sh take 1600 900 16 1
#                       (retime.py rebuilds real time; keep the take as $RAW/race/race_stub.mp4)
#   2. record the take  assets/demo/take/run.sh (1120x630), retime the frames into $RAW/take/take4.mp4 and keep
#                       its event log as $RAW/take/events4.txt (see take.tape)
#   3. record the splash  OUT=$RAW/splash/splash.mp4 assets/demo/splash/record.sh (1280x720: a headless cage with
#                       a foot terminal and a real virtual pointer; no frame is redrawn)
#   4. edit             assets/demo/edit.sh
#
# Outputs: $OUT_X (1920x1080, X), $RAW/tally.mp4 and $RAW/tally.webp (1280x720).
# Both cuts: the race, then the splash (the hat drawing in, the pointer sweeping across it, a click), then
# the take. The numbers on screen are the race controller's (race_ctl.py), not read off the video.
#
# The raw race and take recordings are gone, so the splash was added to the finished cut instead:
#   edit.sh splice      PREV_MP4=<finished wizard.mp4> PREV_X=<finished wizard-x.mp4>
# cuts both finished videos where the race ends (R_LEN) and puts the splash window in the same stage there.
# `all` builds the same thing from the raw race and take, when they exist.
set -euo pipefail

RAW=${RAW:-${TMPDIR:-/tmp}/wizard-demo}
RACE=${RACE:-$RAW/race/race_stub.mp4}
TAKE=${TAKE:-$RAW/take/take4.mp4}
EVENTS=${EVENTS:-$RAW/take/events4.txt}
SPLASH=${SPLASH:-$RAW/splash/splash.mp4}   # 1280x720, 30 fps, first frame = first drawn frame of the TUI
OUT_X=${OUT_X:-$HOME/wizard-demo-x/wizard-x.mp4}
OUT_MP4=${OUT_MP4:-$RAW/tally.mp4}
OUT_WEBP=${OUT_WEBP:-$RAW/tally.webp}
WORK=${WORK:-$RAW/edit/build}
FONT_DIR=${FONT_DIR:-$HOME/.local/share/fonts}
REG=$FONT_DIR/JetBrainsMono-Regular.ttf
MED=$FONT_DIR/JetBrainsMono-Medium.ttf
MP4_MAX=${MP4_MAX:-2000000}      # bytes
WEBP_MAX=${WEBP_MAX:-5000000}    # bytes
KEEP_WORK=${KEEP_WORK:-0}

MODE=${1:-all}
need="$REG $MED $SPLASH"; [ "$MODE" = splice ] || need="$need $RACE $TAKE"
for f in $need; do [ -f "$f" ] || { echo "missing $f" >&2; exit 1; }; done
mkdir -p "$WORK" "$(dirname "$OUT_X")"

BACK_RGB=18:18:16; BORDER_RGB=44:43:39      # #121210 backdrop, #2c2b27 border
QUIET=0x8a867e; BRIGHT=0xc9c5bc; WHITE=0xe9e6df; CARD_GREY=0xb5b1a8
CAP_TAKE="claude-opus-5-5, unedited, real time"
CARD1="wizard"; CARD2="a coding agent for the terminal, written in Rust"

# Race, seconds into the race video (60 fps, frame-stepped) and the controller's numbers in ms.
# These are the values of the current take; the numbers on screen come from race_ctl.py, not the video.
RACE_ENTER=${RACE_ENTER:-1.483}   # the one Enter
RACE_LAST=${RACE_LAST:-4.117}     # opencode's number lands
WIZ_MS=${WIZ_MS:-30}; PI_MS=${PI_MS:-336}; CC_MS=${CC_MS:-376}; OC_MS=${OC_MS:-2591}
RACE_PAD=${RACE_PAD:-16}          # the recorder's padding around the grid, cropped off
NUMS_HOLD=3.5                     # the numbers row stays this long (the last frame is held if the video ends first)
RACE_END=$(awk "BEGIN{print $RACE_LAST+$NUMS_HOLD}")
L1="time from one keypress to an input prompt"
L2="warm start, same machine, local stub model"
L2B="wizard $WIZ_MS ms   pi $PI_MS ms   claude code $CC_MS ms   opencode $OC_MS ms"
# Take, seconds into the take video: just before the task is typed (the TUI is already drawn), the turn done, and the last frame before a later
# keystroke (leave at 999 when nothing follows). Defaults come from the take's event log.
ev() { awk -v k="$1" '$0 ~ k { gsub(/s$/, "", $1); print $1; exit }' "$EVENTS" 2>/dev/null || true; }
TAKE_FROM=${TAKE_FROM:-$(awk -v t="$(ev 'task typing start')" 'BEGIN{ if (t != "") printf "%.2f", t - 0.2 }')}
TAKE_DONE=${TAKE_DONE:-$(ev 'turn done')}
TAKE_QUIET=${TAKE_QUIET:-999}
[ "$MODE" = splice ] || { [ -n "$TAKE_FROM" ] && [ -n "$TAKE_DONE" ]; } || { echo "no 'task typing start' / 'turn done' in $EVENTS; set TAKE_FROM and TAKE_DONE" >&2; exit 1; }

aw() { awk "BEGIN{printf \"%.3f\", $*}"; }
LEAD=1.2                                                # the typed, not-yet-started panes show this long before the Enter
R_FROM=$(aw "$RACE_ENTER-$LEAD")
R_LEN=$(aw "$RACE_END-$R_FROM")
R_NUMS=$(aw "$RACE_LAST-$R_FROM")               # output time opencode's number lands
S_LEN=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$SPLASH" | awk '{printf "%.3f", $1}')
# crop the recorder's padding off the grid, keeping 16:9; fit(W,H) scales that to W x H
[ "$MODE" = splice ] && RW=1600 RH=900 || IFS=x read -r RW RH < <(ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of csv=p=0:s=x "$RACE")
CW=$((RW - 2 * RACE_PAD)); CH=$((CW * 9 / 16 / 2 * 2)); CY=$(((RH - CH) / 2))
fit() { echo "crop=$CW:$CH:$RACE_PAD:$CY,scale=$1:$2:flags=lanczos"; }

for t in L1 L2 L2B CAP_TAKE CARD1 CARD2; do printf %s "${!t}" > "$WORK/$t.txt"; done

# A flat colour built straight in RGB (the color source goes through YUV and drifts): solid SIZE R:G:B
solid() { local r g b; IFS=: read -r r g b <<<"$2"; echo "nullsrc=s=$1:r=30,format=gbrp,geq=r=$r:g=$g:b=$b"; }

# Antialiased rounded-rectangle alpha mask: mask W H RADIUS OUT
mask() {
    ffmpeg -v error -y -f lavfi -i "color=c=black:s=${1}x${2},format=gray,geq=lum='255*clip($3+0.5-hypot(max(abs(X+0.5-W/2)-(W/2-$3),0),max(abs(Y+0.5-H/2)-(H/2-$3),0)),0,1)'" -frames:v 1 "$4"
}

# A stage (1920x1080 unless CW x CH is given): backdrop, a soft shadow and a 1 px border around a W x H window at X,Y.
# Writes $WORK/NAME_stage.png and $WORK/NAME_win.png (the window's corner mask).
stage() {
    local n=$1 w=$2 h=$3 x=$4 y=$5 cw=${6:-1920} ch=${7:-1080}
    mask "$w" "$h" 10 "$WORK/${n}_win.png"
    mask $((w + 2)) $((h + 2)) 11 "$WORK/${n}_plate.png"
    ffmpeg -v error -y -f lavfi -i "$(solid ${cw}x$ch $BACK_RGB),format=rgba" -f lavfi -i "$(solid $((w + 2))x$((h + 2)) 0:0:0)" \
        -f lavfi -i "$(solid $((w + 2))x$((h + 2)) $BORDER_RGB)" -i "$WORK/${n}_plate.png" -frames:v 1 -filter_complex "
        [3]format=gray,split[pm][pn];
        [1][pm]alphamerge,format=rgba,pad=$cw:$ch:$((x - 1)):$((y + 9)):color=black@0,gblur=sigma=22,colorchannelmixer=aa=0.45[sh];
        [2][pn]alphamerge,format=rgba[pl];
        [0][sh]overlay=format=auto[a];[a][pl]overlay=$((x - 1)):$((y - 1)):format=auto,format=rgb24" "$WORK/${n}_stage.png"
}

# txt FILE FONT SIZE COLOR Y [ENABLE] : one centred drawtext
txt() { echo "drawtext=fontfile=$2:textfile=$WORK/$1.txt:fontsize=$3:fontcolor=$4:x=(w-text_w)/2:y=$5${6:+:enable='$6'}"; }

# race SCALE OUT: the race from just before the Enter, in real time, 30 fps, yuv420p; the last frame is
# held when the video ends before RACE_END.
race() {
    echo "[0:v]trim=start=$R_FROM:end=$RACE_END,setpts=PTS-STARTPTS,fps=30,format=yuv420p${1:+,$1},tpad=stop_mode=clone:stop_duration=10,trim=duration=$R_LEN[$2];"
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

# The splash in X's window: splash_x CLIP STAGE WIN LABEL scales the recording to the 1424x801 window, puts it
# on the stage with the same mask as the other shots, and fades it to and from the backdrop like they do.
splash_x() {
    echo "[$1:v]fps=30,scale=1424:801:flags=lanczos,format=yuv420p[sc$4];
      [$3:v]format=gray[ms$4];[sc$4][ms$4]alphamerge[sm$4];[$2:v]format=yuv420p[ss$4];[ss$4][sm$4]overlay=248:52:format=yuv420:shortest=1[x$4];
      $(fades x$4 $4 $S_LEN 0.15 0.15 1920x1080)"
}

# Splice (RACE and TAKE are gone): cut the finished videos where the race ends and put the splash there.
# R_LEN * 30 is the first frame of the take. X: A fades out, S fades in and out, B fades in, as before.
splice() {
    local n0; n0=$(awk "BEGIN{printf \"%d\", $R_LEN*30+0.5}")
    local prev_x=${PREV_X:?set PREV_X to the finished X cut} prev_mp4=${PREV_MP4:?set PREV_MP4 to the finished README cut}
    local master="$WORK/readme_master.mp4"
    stage win 1424 801 248 52
    local g="
      [0:v]split[p][q];[p]trim=end_frame=$n0,setpts=PTS-STARTPTS[A];[q]trim=start_frame=$n0,setpts=PTS-STARTPTS[B];
      $(splash_x 1 2 3 S)
      [A][S][B]concat=n=3:v=1:a=0[o]"
    ffmpeg -v error -y -i "$prev_x" -i "$SPLASH" -loop 1 -framerate 30 -t "$S_LEN" -i "$WORK/win_stage.png" -loop 1 -framerate 30 -t "$S_LEN" -i "$WORK/win_win.png" \
        -filter_complex "$g" -map "[o]" -r 30 -c:v libx264 -profile:v high -preset slow -crf 18 -pix_fmt yuv420p \
        -colorspace smpte170m -color_primaries bt709 -color_trc bt709 -color_range tv -movflags +faststart -an "$WORK/x.mp4"
    cp "$WORK/x.mp4" "$OUT_X"
    echo "x: $(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT_X") s, $(stat -c %s "$OUT_X") bytes"
    stage rwin 1048 590 116 28 1280 720
    g="
      [0:v]split[p][q];[p]trim=end_frame=$n0,setpts=PTS-STARTPTS[A];[q]trim=start_frame=$n0,setpts=PTS-STARTPTS[B];
      [1:v]fps=30,scale=1048:590:flags=lanczos,format=yuv420p[sc];
      [3:v]format=gray[m];[sc][m]alphamerge[sm];[2:v]format=yuv420p[st];[st][sm]overlay=116:28:format=yuv420:shortest=1[S];
      [A][S][B]concat=n=3:v=1:a=0[o]"
    ffmpeg -v error -y -i "$prev_mp4" -i "$SPLASH" -loop 1 -framerate 30 -t "$S_LEN" -i "$WORK/rwin_stage.png" -loop 1 -framerate 30 -t "$S_LEN" -i "$WORK/rwin_win.png" \
        -filter_complex "$g" -map "[o]" -r 30 -c:v libx264 -qp 0 \
        -pix_fmt yuv420p -colorspace smpte170m -color_primaries bt709 -color_trc bt709 -color_range tv -an "$master"
    finish_readme "$master"
}

# Both shots of X share one window, 1424x801 at 248,52, with three caption lines under it that end
# 90 px above the bottom edge. Lines 1 and 2 stay for the whole race; line 3 is empty until opencode lands.
build_x() {
    local hold=5.0 b_len c_len=3.3
    stage win 1424 801 248 52
    b_len=$(take_len $hold)
    local g="
      $(race "$(fit 1424 801)" r)
      [3:v]format=gray[m1];[r][m1]alphamerge[rm];[2:v]format=yuv420p[st];[st][rm]overlay=248:52:format=yuv420:shortest=1,
        $(txt L1 "$REG" 34 $QUIET 869),
        $(txt L2 "$REG" 34 $QUIET 911),
        $(txt L2B "$REG" 34 $BRIGHT 953 "gte(t,$R_NUMS)")[a];
      $(fades a A $R_LEN 0 0.15 1920x1080)
      $(splash_x 6 7 8 S)
      [1:v]trim=start=$TAKE_FROM:end=$(take_end $hold),setpts=PTS-STARTPTS,fps=30,tpad=stop_mode=clone:stop_duration=10,trim=duration=$b_len,format=yuv420p,scale=1424:801:flags=lanczos[t];
      [5:v]format=gray[m2];[t][m2]alphamerge[tm];[4:v]format=yuv420p[sb];[sb][tm]overlay=248:52:format=yuv420:shortest=1,
        $(txt CAP_TAKE "$REG" 28 $QUIET 869 "lt(t,4)")[b];
      $(fades b B $b_len 0.15 0.3 1920x1080)
      $(solid 1920x1080 $BACK_RGB),trim=duration=$c_len,format=yuv420p,
        $(txt CARD1 "$MED" 120 $WHITE 400),
        $(txt CARD2 "$REG" 56 $CARD_GREY 580)[c];
      $(fades c C $c_len 0.3 0.3 1920x1080)
      [A][S][B][C]concat=n=4:v=1:a=0[o]"
    ffmpeg -v error -y -i "$RACE" -i "$TAKE" \
        -loop 1 -framerate 30 -t "$R_LEN" -i "$WORK/win_stage.png" -loop 1 -framerate 30 -t "$R_LEN" -i "$WORK/win_win.png" \
        -loop 1 -framerate 30 -t "$b_len" -i "$WORK/win_stage.png" -loop 1 -framerate 30 -t "$b_len" -i "$WORK/win_win.png" \
        -i "$SPLASH" -loop 1 -framerate 30 -t "$S_LEN" -i "$WORK/win_stage.png" -loop 1 -framerate 30 -t "$S_LEN" -i "$WORK/win_win.png" \
        -filter_complex "$g" -map "[o]" -r 30 -c:v libx264 -profile:v high -preset slow -crf 18 -pix_fmt yuv420p \
        -colorspace smpte170m -color_primaries bt709 -color_trc bt709 -color_range tv -movflags +faststart -an "$OUT_X"
    echo "x: $(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT_X") s, $(stat -c %s "$OUT_X") bytes"
}

# README: race and take share a 1048x590 window at 116,28 with a border, three caption lines under it.
# The video starts on the before-state frame with no fade, and its last 0.5 s crossfades into that same
# frame, so the loop has no flash and no cut.
build_readme() {
    local hold=5.0 b_len master="$WORK/readme_master.mp4"
    b_len=$(take_len $hold)
    local total=$(aw "$R_LEN+$S_LEN+$b_len")
    stage rwin 1048 590 116 28 1280 720
    local g="
      $(race "$(fit 1048 590)" r)
      [4:v]fps=30,scale=1048:590:flags=lanczos,format=yuv420p[s];
      [1:v]trim=start=$TAKE_FROM:end=$(take_end $hold),setpts=PTS-STARTPTS,fps=30,tpad=stop_mode=clone:stop_duration=10,trim=duration=$b_len,format=yuv420p,scale=1048:590:flags=lanczos[t];
      [r][s][t]concat=n=3:v=1:a=0[rt];
      [3:v]format=gray[m];[rt][m]alphamerge[rm];[2:v]format=yuv420p[st];
      [st][rm]overlay=116:28:format=yuv420:shortest=1,
        $(txt L1 "$REG" 22 $QUIET 630 "lt(t,$R_LEN)"),
        $(txt L2 "$REG" 22 $QUIET 657 "lt(t,$R_LEN)"),
        $(txt L2B "$REG" 22 $BRIGHT 684 "between(t,$R_NUMS,$R_LEN)"),
        $(txt CAP_TAKE "$REG" 22 $QUIET 630 "between(t,$(aw "$R_LEN+$S_LEN"),$(aw "$R_LEN+$S_LEN+4"))"),
        split[f1][f2];
      [f2]trim=end_frame=1,setpts=PTS-STARTPTS,loop=loop=-1:size=1:start=0,setpts=N/30/TB,trim=duration=$(aw "$total+1")[first];
      [f1][first]blend=shortest=1:all_expr='A*(1-min(max((T-$(aw "$total-0.5"))/0.5,0),1))+B*min(max((T-$(aw "$total-0.5"))/0.5,0),1)'[o]"
    ffmpeg -v error -y -i "$RACE" -i "$TAKE" -loop 1 -framerate 30 -t "$total" -i "$WORK/rwin_stage.png" -loop 1 -framerate 30 -t "$total" -i "$WORK/rwin_win.png" -i "$SPLASH" \
        -filter_complex "$g" -map "[o]" -r 30 -c:v libx264 -qp 0 \
        -pix_fmt yuv420p -colorspace smpte170m -color_primaries bt709 -color_trc bt709 -color_range tv -an "$master"
    finish_readme "$master"
}

# The README encodes: mp4 under MP4_MAX (the lowest crf that fits) and a lossless animated webp.
finish_readme() {
    local master=$1 crf
    for crf in 16 18 20 22 24 26 28 30 32 34; do
        ffmpeg -v error -y -i "$master" -c:v libx264 -profile:v high -preset veryslow -crf $crf -pix_fmt yuv420p \
            -colorspace smpte170m -color_primaries bt709 -color_trc bt709 -color_range tv -movflags +faststart -an "$OUT_MP4"
        [ "$(stat -c %s "$OUT_MP4")" -le "$MP4_MAX" ] && break
    done
    echo "mp4: crf $crf, $(ffprobe -v error -show_entries format=duration -of csv=p=0 "$OUT_MP4") s, $(stat -c %s "$OUT_MP4") bytes"
    # lossless, so flat areas stay flat: a lossy animated webp blends neighbouring frames into the background
    ffmpeg -v error -y -i "$master" -vf "fps=15" -c:v libwebp_anim -loop 0 -lossless 1 -compression_level 6 -an "$OUT_WEBP"
    echo "webp: lossless, $(stat -c %s "$OUT_WEBP") bytes"
    [ "$(stat -c %s "$OUT_WEBP")" -le "$WEBP_MAX" ] || echo "webp over $WEBP_MAX bytes" >&2
}

case "${1:-all}" in
    x) build_x;;
    readme) build_readme;;
    all) build_x; build_readme;;
    splice) splice;;
    *) echo "usage: edit.sh [x|readme|all|splice]" >&2; exit 2;;
esac
[ "$KEEP_WORK" = 1 ] || rm -rf "$WORK"
