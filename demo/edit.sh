#!/usr/bin/env bash
# Rebuilds both demo cuts from the raw takes. Needs ffmpeg (libx264, libwebp_anim) and the
# JetBrains Mono fonts. Nothing on screen is redrawn: every frame of terminal in the output is a
# frame of a real recording, only cropped, scaled and retimed.
#
#   1. record the race    demo/race/race.sh setup; demo/race/race.sh take 1920 1080 16 1
#                         keep the take whose numbers sit closest to the median, retimed to
#                         60 fps by retime.py. See demo/race/ for the details.
#   2. record the take    demo/take/run.sh   (vhs take.tape with events.py logging the wall clock of each
#                         step; the cut points below were read off that log and checked frame by frame).
#                         Retime the frames like the race and keep it as take/take2_1080.mp4.
#   3. edit               demo/edit.sh
#
# Cuts: wizard-x.mp4 (1920x1080, 60 fps, X) and demo/wizard.mp4 + demo/wizard.webp (1280x720, README).
# Both use the same race take and the same real-model take.
#
# The numbers on screen are the race controller's: ready times come from race_ctl.py, not from the
# video. The stopwatch counts video time from the first frame where the panes react to Enter and
# stops at the measured OpenCode time.
set -euo pipefail

HERE=$(dirname "$(readlink -f "$0")")
RAW=${RAW:-${TMPDIR:-/tmp}/wizard-demo}
RACE=${RACE:-$RAW/race/race_1080.mp4}
TAKE=${TAKE:-$RAW/take/take2_1080.mp4}
OUT_X=${OUT_X:-$HOME/wizard-demo-x/wizard-x.mp4}
OUT_MP4=${OUT_MP4:-$HERE/wizard.mp4}
OUT_WEBP=${OUT_WEBP:-$HERE/wizard.webp}
WORK=${WORK:-$RAW/edit/build}
FONT_DIR=${FONT_DIR:-$HOME/.local/share/fonts}
XB=$FONT_DIR/JetBrainsMono-ExtraBold.ttf
BD=$FONT_DIR/JetBrainsMono-Bold.ttf
MD=$FONT_DIR/JetBrainsMono-Medium.ttf
MP4_MAX=${MP4_MAX:-2000000}      # bytes, README mp4
WEBP_MAX=${WEBP_MAX:-5000000}    # bytes, README webp
MODEL_NAME=${MODEL_NAME:-composer-2.5}
KEEP_WORK=${KEEP_WORK:-0}

for f in "$RACE" "$TAKE" "$XB" "$BD" "$MD"; do [ -f "$f" ] || { echo "missing $f" >&2; exit 1; }; done
mkdir -p "$WORK" "$(dirname "$OUT_X")"

GREEN=0xb8c79a
STATC=0xe9e6df
WHITE=0xe9e6df
CAPCOL=0xf1eee6
MUTED=0xa8a49b
PLATE=0x11110f
BANDCOL=0x121210

aw() { awk "BEGIN{printf \"%.4f\", $*}"; }
ai() { awk "BEGIN{printf \"%d\", $*}"; }

# ================================================================ race take (race_1080.mp4)
# Video timestamps, read off the retimed 60 fps file frame by frame. The numbers shown are the
# controller's (times.txt), not these.
RC_ENTER=1.483
RC_T_WIZ=1.567; RC_T_PI=1.883; RC_T_CC=1.967; RC_T_OC=4.167
RC_MEAS=2.617                                   # OpenCode, seconds, stops the stopwatch
RC_MS_WIZ=32; RC_MS_CC=432
RC_N_WIZ="32 ms"; RC_N_CC="432 ms"; RC_N_PI="347 ms"; RC_N_OC="2.6 s"

# ================================================================ real-model take (take2_1080.mp4)
# Cut points, seconds into the take (events2.txt, then checked frame by frame).
# The kill command is typed into the bottom pane before the task is sent, and sits there armed.
# Enter is at 12.16; the model reads files and runs a first test command until the edit lands at 32.48,
# and that stretch is skipped. The frames are static from 32.7 to 34.5.
P_DONE=11.4           # task fully typed (one line), kill command armed below it
# the live work before the kill: "Fixing top ..." streams in at 31.1, the edit header at 32.4
LAND_FROM=32.40       # the edit header lands at 32.45, the kill Enter is at 32.48, "Killed" at 32.54, the card is whole by 32.6
LAND_TO=32.80         # 0.4 s of that, slowed to 0.3x so the card, the kill and "Killed" can be seen; the pane scrolls at about 34.6
R_TYPE=35.95          # cleared pane, wizard -c about to be typed
R_ENTER=36.45         # wizard -c typed, Enter at ~36.4; 36.5-37.2 is a header-only frame and is cut
R_RESTORED=37.26      # conversation drawn, "Fixing top ..." and the edit tally.py block from before the kill
G_TYPED=40.6; G_FAST=41.4; G_DONE=49.4                # "keep going" (Enter 41.23), working, turn done 49.41
T_START=52.85                 # pytest being typed (52.1 to 53.35), "5 passed" 53.5, bottom pane
SKIPPED="skipped 20 s: reading files"   # 12.16 Enter to 32.48 first edit

# phone crops: x y w h in source pixels, every one framed on whole lines (the TUI's lines are 29 px
# apart, centred on 17 + 29n). The crop is scaled to the canvas width, so the narrower it is the bigger it reads.
CROP_PROMPT="28 868 1322 126"     # the task and the armed kill command
CROP_KB="28 497 1100 522"         # the whole kill beat: "Fixing top ...", the edit card, the spinner, the input box and the
                                  # kill command, all in one crop (it never shows the red test block above)
CROP_TYPE="28 20 760 56"          # wizard -c typed at the top of the cleared pane
CROP_RESTORED="40 322 1020 265"   # "Fixing top ..." line, the restored edit header, diff lines 1-6
BOX_RESTORED="46 376 1008 209"    # the green box: the edit tally.py block, lines 1-6
CROP_KEEP="28 323 1540 695"       # the lower part of the transcript and the panes: new edits, Changes, 5 passed
CROP_TESTS="28 958 822 90"        # python -m pytest -q | tail -n 1, 5 passed in 0.01s

# camera for the speed-through, "zoom cx cy" in source pixels; zoom 1 shows the whole frame
FIT="1 960 540"
HOLD_CAM="1.12 960 520"

# ---------------------------------------------------------------- per-cut state
# begin_cut NAME W H BAND FPS
begin_cut() {
    CUT=$1 W=$2 H=$3 BAND=$4 FPS=$5
    BOT=0
    S=$(aw "$W/1920")                       # scale of every overlay size
    OUTDIR=$WORK/$CUT; rm -rf "$OUTDIR"; mkdir -p "$OUTDIR"
    : > "$OUTDIR/list.txt"
    T=0; NP=0; CAPS=(); CAPOPEN=""; SUBS=(); SUBOPEN=""
    LAYERS=(); BASEDT=""; FADEOUT=0; STRIP=""; INSET=""
}

# use_src FILE W H : the footage the next pieces are cut from; BOT is a strip reserved below it
use_src() {
    SRC=$1 SRCW=$2 SRCH=$3
    AH=$((H - BAND - BOT))
    KF=$(aw "$AH/$SRCH")
    PW=$(awk "BEGIN{p=int($W/$KF); if (p < $W/$KF) p++; if (p % 2) p++; print p}")
    PADX=$(( (PW - SRCW) / 2 ))
}

# camera: z0 x0 y0 z1 x1 y1 [ts te], source pixels, z=1 shows the whole frame, eased between ts and te
camfilter() {
    local z0=$1 x0=$2 y0=$3 z1=$4 x1=$5 y1=$6 ts=$7 te=$8
    local u="clip((t-$ts)/($te-$ts),0,1)"
    local e="($u*$u*(3-2*$u))"
    local Z="($z0+($z1-$z0)*$e)" X="($x0+($x1-$x0)*$e+$PADX)" Y="($y0+($y1-$y0)*$e)"
    local K="($KF*$Z)"
    # crop's iw/ih are the size the graph was configured with, not the per-frame size, so spell the sizes out
    local SW="(2*ceil($PW*$K/2))" SH="(2*ceil($SRCH*$K/2))"
    echo "scale=w='$SW':h='$SH':eval=frame:flags=bicubic,crop=$W:$AH:x='clip($X*$K-$W/2,0,$SW-$W)':y='clip($Y*$K-$AH/2,0,$SH-$AH)'"
}

# dt TEXT FONT SIZE COLOR X Y : a drawtext filter
dt() { local t=${1//:/\\:}; echo "drawtext=fontfile=$2:text='$t':fontsize=$3:fontcolor=$4:x=$5:y=$6"; }

# basedt FILTER : add a filter to the footage of the next piece (drawn under the layers)
basedt() { BASEDT+="${BASEDT:+,}$1"; }

# hl X Y W H T0 T1 : a green outline on the canvas (not the source), for a stretch of the next piece
hl() { basedt "drawbox=x=$1:y=$2:w=$3:h=$4:color=$GREEN:t=$(ai "(4*$S<3?3:4*$S)"):enable='between(t,$5,$6)'"; }

# hl_src SX SY SW SH "Z CX CY" T0 T1 : outline a source rectangle seen through a still camera
hl_src() {
    local r; r=$(awk -v sx="$1" -v sy="$2" -v sw="$3" -v sh="$4" -v z="${5%% *}" -v kf="$KF" -v pw="$PW" -v padx="$PADX" \
        -v srch="$SRCH" -v w="$W" -v ah="$AH" -v band="$BAND" -v cam="$5" 'BEGIN{
        split(cam, c, " "); k=kf*c[1]; swd=2*int((pw*k+1)/2+0.999); shd=2*int((srch*k)/2+0.999);
        x0=(c[2]+padx)*k-w/2; if (x0<0) x0=0; if (x0>swd-w) x0=swd-w;
        y0=c[3]*k-ah/2; if (y0<0) y0=0; if (y0>shd-ah) y0=shd-ah;
        printf "%d %d %d %d", (sx+padx)*k-x0, sy*k-y0+band, sw*k, sh*k }')
    local a=($r)
    basedt "drawbox=x=${a[0]}:y=${a[1]}:w=${a[2]}:h=${a[3]}:color=$GREEN:t=$(ai "(5*$S<3?3:5*$S)"):enable='between(t,$6,$7)'"
}

# hl_strip "SX SY SW SH" "CROP x y w h" T0 T1 : outline a source rectangle inside a crop shown as a strip
hl_strip() {
    local r; r=$(awk -v b="$1" -v c="$2" -v w="$W" -v ah="$AH" -v band="$BAND" 'BEGIN{
        split(b, q, " "); split(c, r, " "); sc=w/r[3]; top=(ah-r[4]*sc)/2;
        printf "%d %d %d %d", (q[1]-r[1])*sc, band+top+(q[2]-r[2])*sc, q[3]*sc, q[4]*sc }')
    local a=($r)
    basedt "drawbox=x=${a[0]}:y=${a[1]}:w=${a[2]}:h=${a[3]}:color=$GREEN:t=$(ai "(5*$S<3?3:5*$S)"):enable='between(t,$3,$4)'"
}

# layer X Y W H FADE_IN FADE_OUT T0 T1 FILTERS...  (T1=end means until the piece ends)
# An opaque plate with text on it, faded in and out. Consumed by the next piece.
layer() { LAYERS+=("$*"); }

# piece NAME FROM TO SPEED "z0 x0 y0 z1 x1 y1 [ts te]" [HOLD]
# With STRIP="x y w h" the camera is replaced by a straight crop of that rectangle, scaled to the width.
piece() {
    local name=$1 from=$2 to=$3 speed=$4 cam=$5 hold=${6:-0}
    NP=$((NP + 1))
    local out=$OUTDIR/$(printf %02d $NP)_$name.mp4
    local dur; dur=$(aw "($to-$from)/$speed+$hold")
    local c=($cam)
    local ts=${c[6]:-0} te=${c[7]:-$dur}
    local fc="[0:v]setpts=(PTS-STARTPTS)/$speed,fps=$FPS,format=yuv444p"
    # the freeze is made before the camera, so the camera can still move during it
    [ "$hold" != 0 ] && fc+=",tpad=stop_mode=clone:stop_duration=$hold"
    [ -n "$INSET" ] && fc+="[s0];[s0]split=2[sa][sb];[sa]null"
    if [ -n "$STRIP" ]; then
        local s=($STRIP) sc
        sc=$(aw "$W/${s[2]}")
        fc+=",crop=${s[2]}:${s[3]}:${s[0]}:${s[1]},scale=$W:-2:flags=bicubic,pad=$W:$AH:0:(oh-ih)/2:color=0x1a1a17"
    else
        fc+=",pad=$PW:$SRCH:$PADX:0:color=0x1a1a17,"
        fc+=$(camfilter "${c[0]}" "${c[1]}" "${c[2]}" "${c[3]}" "${c[4]}" "${c[5]}" "$ts" "$te")
    fi
    fc+=",pad=$W:$H:0:$BAND:color=$BANDCOL,drawbox=x=0:y=$((BAND - 2)):w=$W:h=2:color=0x2c2b26:t=fill"
    [ "$BOT" != 0 ] && fc+=",drawbox=x=0:y=$((H - BOT)):w=$W:h=2:color=0x2c2b26:t=fill"
    fc+=",format=rgba"
    [ -n "$BASEDT" ] && fc+=",$BASEDT"
    [ "$FADEOUT" != 0 ] && fc+=",fade=t=out:st=$(aw "$dur-$FADEOUT"):d=$FADEOUT:color=0x1a1a17"
    if [ -n "$INSET" ]; then
        # a magnified copy of a rectangle of the footage, laid over the frame for a moment
        local n=($INSET)   # sx sy sw sh scale x y t0 t1
        fc+="[bpre];[sb]crop=${n[2]}:${n[3]}:${n[0]}:${n[1]},scale=$(ai "${n[2]}*${n[4]}"):$(ai "${n[3]}*${n[4]}"):flags=bicubic,format=rgba"
        fc+=",drawbox=x=0:y=0:w=iw:h=ih:color=$GREEN:t=$(ai "(3*$S<2?2:3*$S)")[ins]"
        fc+=";[bpre][ins]overlay=x=${n[5]}:y=${n[6]}:format=auto:enable='between(t,${n[7]},${n[8]})'[b0]"
    else
        fc+="[b0]"
    fi
    local i=0 spec
    for spec in "${LAYERS[@]+"${LAYERS[@]}"}"; do
        local lx ly lw lh fi fo t0 t1 rest
        read -r lx ly lw lh fi fo t0 t1 rest <<< "$spec"
        [ "$t1" = end ] && t1=$dur
        local lf="color=c=0x00000000:s=${lw}x${lh}:r=$FPS:d=$dur,format=rgba,drawbox=x=0:y=0:w=$lw:h=$lh:color=$PLATE:t=fill:replace=1,$rest"
        [ "$fi" = 1 ] && lf+=",fade=t=in:st=$t0:d=0.12:alpha=1"
        [ "$fo" = 1 ] && lf+=",fade=t=out:st=$(aw "$t1-0.12"):d=0.12:alpha=1"
        fc+=";$lf[l$i];[b$i][l$i]overlay=x=$lx:y=$ly:format=auto:enable='between(t,$t0,$t1)'[b$((i + 1))]"
        i=$((i + 1))
    done
    fc+=";[b$i]format=yuv420p[o]"
    ffmpeg -v error -y -ss "$from" -t "$(aw "$to-$from")" -i "$SRC" -filter_complex "$fc" -map "[o]" \
        -c:v libx264 -preset veryfast -crf 11 -pix_fmt yuv420p -r "$FPS" -an "$out"
    echo "file '$out'" >> "$OUTDIR/list.txt"
    local nb; nb=$(ffprobe -v error -select_streams v:0 -count_packets -show_entries stream=nb_read_packets -of csv=p=0 "$out")
    T=$(aw "$T+$nb/$FPS")
    LAYERS=(); BASEDT=""; FADEOUT=0; STRIP=""; INSET=""
}

# cap "text" : starts at the current time and ends the previous one. cap_end closes without a new one.
cap() { cap_end; CAPOPEN="$T|${2:-0}|$1"; }   # cap "text" [px kept free on the right]
cap_end() {
    [ -z "$CAPOPEN" ] && return 0
    CAPS+=("${CAPOPEN%%|*}|$T|${CAPOPEN#*|}"); CAPOPEN=""   # start|end|reserve|text
}

# sub "text" : a smaller line on the right of the caption band, from the current time; sub_end closes it
sub() { sub_end; SUBOPEN="$T|$1"; }
sub_end() {
    [ -z "$SUBOPEN" ] && return 0
    SUBS+=("${SUBOPEN%%|*}|$T|${SUBOPEN#*|}"); SUBOPEN=""
}

# finish OUTFILE ENCODER_ARGS... : concat the pieces, burn the captions, encode
finish() {
    local out=$1; shift
    cap_end; sub_end
    ffmpeg -v error -y -f concat -safe 0 -i "$OUTDIR/list.txt" -c copy "$OUTDIR/master.mp4"
    local vf="" c a b txt al sz n sc sa sb stxt reserve capres
    for c in "${CAPS[@]}"; do
        a=${c%%|*}; c=${c#*|}; b=${c%%|*}; c=${c#*|}; capres=${c%%|*}; txt=${c#*|}; txt=${txt//:/\\:}
        awk -v a="$a" -v b="$b" -v t="$txt" 'BEGIN{ if (b-a < 1.2) { printf "caption too short (%.2fs): %s\n", b-a, t > "/dev/stderr"; exit 1 } }'
        # a caption that shares the band with a sub line leaves room for it
        reserve=$capres
        for sc in "${SUBS[@]+"${SUBS[@]}"}"; do
            sa=${sc%%|*}; sc=${sc#*|}; sb=${sc%%|*}; stxt=${sc#*|}
            if [ "$(awk "BEGIN{print ($sa < $b && $sb > $a) ? 1 : 0}")" = 1 ]; then reserve=$(awk "BEGIN{print 0.6*$SUBSIZE*${#stxt} + 60*$S}"); fi
        done
        # shrink a long caption to fit the width (monospace: 0.6 em a character)
        n=${#txt}
        sz=$(awk "BEGIN{m=int(($W-2*60*$S-$reserve)/(0.6*$n)); s=$CAPSIZE; if (m<s) s=m; print s}")
        if [ "$(awk "BEGIN{print ($a < 0.01) ? 1 : 0}")" = 1 ]; then al="clip(($b-t)/0.13,0,1)"; else al="min(clip((t-$a)/0.13,0,1),clip(($b-t)/0.13,0,1))"; fi
        # the caption that runs to the last frame does not fade out over a static terminal
        if [ "$(awk "BEGIN{print ($b >= $T - 0.01) ? 1 : 0}")" = 1 ]; then al="clip((t-$a)/0.13,0,1)"; [ "$(awk "BEGIN{print ($a < 0.01) ? 1 : 0}")" = 1 ] && al=1; fi
        vf+="${vf:+,}drawtext=fontfile=$CAPFONT:text='$txt':fontsize=$sz:fontcolor=$CAPCOL_USE:x=$(aw "60*$S"):y=($BAND-text_h)/2:alpha='$al':enable='between(t,$a,$b)'"
    done
    for sc in "${SUBS[@]+"${SUBS[@]}"}"; do
        sa=${sc%%|*}; sc=${sc#*|}; sb=${sc%%|*}; stxt=${sc#*|}; stxt=${stxt//:/\\:}
        awk -v a="$sa" -v b="$sb" -v t="$stxt" 'BEGIN{ if (b-a < 1.2) { printf "sub line too short (%.2fs): %s\n", b-a, t > "/dev/stderr"; exit 1 } }'
        al="min(clip((t-$sa)/0.13,0,1),clip(($sb-t)/0.13,0,1))"
        vf+=",drawtext=fontfile=$CAPFONT:text='$stxt':fontsize=$SUBSIZE:fontcolor=$GREEN:x=w-$(aw "60*$S")-text_w:y=($BAND-text_h)/2:alpha='$al':enable='between(t,$sa,$sb)'"
    done
    ffmpeg -v error -y -i "$OUTDIR/master.mp4" -vf "$vf" "$@" "$out"
    echo "$CUT: $(aw "$T")s -> $out"
}

# ---------------------------------------------------------------- shared shots
# race HOLD [POSTER] : four identical name cards from frame 0, numbers land on them, stopwatch, footnote,
# the Claude Code chip, the result line. With POSTER=1 it is the finished board instead (every number, the
# chip, the result line, the headline), a few frames of it held, for the opening thumbnail.
# The grid is cropped to source y 22..1000 so it fills the width under the caption band.
race() {
    local hold=$1 poster=${2:-0}
    local s0 e0; e0=$(aw "$RC_T_OC+0.15")
    if [ "$poster" = 1 ]; then s0=$(aw "$e0-0.1"); else s0=$(aw "$RC_ENTER-0.4"); fi
    BOT=$(ai "int(132*$S)")
    use_src "$RACE" 1920 1080
    local cy0=22 cy1=1000 z k cmy
    z=$(aw "1080/($cy1-$cy0)"); k=$(aw "$KF*$z"); cmy=$(aw "($cy0+$cy1)/2")
    local pw ph; pw=$(ai "int(620*$S)"); ph=$(ai "int(76*$S)")
    local rim; rim=$(ai "(3*$S<2?2:3*$S)")
    # rt SECONDS : when, in this piece, something that lands at that race time shows (0 on the poster)
    rt() { if [ "$poster" = 1 ]; then echo 0; else aw "$1-$s0"; fi; }
    local fadeflag=1; [ "$poster" = 1 ] && fadeflag=0
    # card NAME NUMBER COLOR SRCX SRCY T_LAND : the same card in every quadrant, the number lands on it
    card() {
        local name=$1 num=$2 col=$3 sx=$4 sy=$5 tt=$6
        local lx ly
        lx=$(ai "int($W/2+($sx-960)*$k-$pw/2)"); ly=$(ai "int($BAND+($sy-$cy0)*$k-$ph/2)")
        local fn; fn=$(ai "int(32*$S)")
        if [ "$poster" != 1 ]; then
            layer "$lx $ly $pw $ph 0 0 0 $tt drawbox=x=0:y=0:w=$(ai "int(8*$S)"):h=$ph:color=0x8a867d:t=fill:replace=1,$(dt "$name" "$MD" "$fn" "$WHITE" "$(ai "int(34*$S)")" "(h-text_h)/2"),$(dt "…" "$XB" "$(ai "int(52*$S)")" "0x8a867d" "w-text_w-$(ai "int(30*$S)")" "(h-text_h)/2")"
        fi
        local extra=""
        [ "$col" = "$GREEN" ] && extra=",drawbox=x=0:y=0:w=$pw:h=$ph:color=$GREEN:t=$rim"
        layer "$lx $ly $pw $ph $fadeflag 0 $tt end drawbox=x=0:y=0:w=$(ai "int(8*$S)"):h=$ph:color=$col:t=fill:replace=1$extra,$(dt "$name" "$MD" "$fn" "$col" "$(ai "int(34*$S)")" "(h-text_h)/2"),$(dt "$num" "$XB" "$(ai "int(52*$S)")" "$col" "w-text_w-$(ai "int(30*$S)")" "(h-text_h)/2")"
    }
    local tw tcc tpi toc
    tw=$(rt "$RC_T_WIZ"); tcc=$(rt "$RC_T_CC"); tpi=$(rt "$RC_T_PI"); toc=$(rt "$RC_T_OC")
    card wizard "$RC_N_WIZ" $GREEN 480 360 "$tw"
    card "Claude Code" "$RC_N_CC" $WHITE 1425 360 "$tcc"
    card pi "$RC_N_PI" $WHITE 480 780 "$tpi"
    card OpenCode "$RC_N_OC" $WHITE 1425 950 "$toc"
    # the method, in the strip under the grid, from the first number to the end
    local fs; fs=$(ai "int(44*$S)")
    layer "0 $((H - BOT)) $W $BOT $fadeflag 0 $tw end $(dt "warm start · same machine · same local stub model" "$MD" "$fs" 0xdedad0 "(w-text_w)/2" "$(ai "int(14*$S)")"),$(dt "time from Enter to input prompt, measured live" "$MD" "$fs" 0xdedad0 "(w-text_w)/2" "$(ai "int(14*$S+$fs*1.45)")")"
    # Claude Code's header says "Opus 5.5 · API Usage Billing" while the footnote says stub: say so next to it
    local cw ch cx cyy cf
    cf=$(ai "int(25*$S)"); cw=$(ai "int(39*0.6*$cf+26*$S)"); ch=$(ai "int(42*$S)")
    cx=$(ai "int($W/2+(1070-960)*$k)"); cyy=$(ai "int($BAND+(152-$cy0)*$k-$ch/2)")
    layer "$cx $cyy $cw $ch $fadeflag 0 $tcc end drawbox=x=0:y=0:w=$cw:h=$ch:color=$GREEN:t=$(ai "(2*$S<1?1:2*$S)"):replace=1,$(dt "default label · requests go to the stub" "$MD" "$cf" 0xe9e6df "(w-text_w)/2" "(h-text_h)/2")"
    # the result, once OpenCode has landed
    local ratio=$((RC_MS_CC / RC_MS_WIZ)) rw rh rx ry
    rw=$(ai "int(1640*$S)"); rh=$(ai "int(112*$S)"); rx=$(ai "int(($W-$rw)/2)"); ry=$(ai "int($BAND+(245-$cy0)*$k-$rh/2)")
    layer "$rx $ry $rw $rh $fadeflag 0 $toc end drawbox=x=0:y=0:w=$rw:h=$rh:color=$GREEN:t=$rim:replace=0,$(dt "${ratio}x faster to a prompt than Claude Code" "$XB" "$(ai "int(64*$S)")" 0xf6f4ee "(w-text_w)/2" "(h-text_h)/2")"
    if [ "$poster" = 1 ]; then
        basedt "drawtext=fontfile=$XB:text='2.6 s':fontsize=$(ai "int(80*$S)"):fontcolor=$CAPCOL_USE:x=w-$(ai "int(60*$S)")-text_w:y=($BAND-text_h)/2"
        piece poster "$s0" "$e0" 1 "$z 960 $cmy $z 960 $cmy" "$hold"
    else
        local v="round(min(max(t-0.4\\,0)\\,$RC_MEAS)*10)"
        basedt "drawtext=fontfile=$XB:text='%{eif\\:trunc($v/10)\\:d}.%{eif\\:mod($v\\,10)\\:d} s':fontsize=$(ai "int(80*$S)"):fontcolor=$CAPCOL_USE:x=w-$(ai "int(60*$S)")-text_w:y=($BAND-text_h)/2"
        # proof: when wizard lands, its own pane title ("wizard  ready 32 ms") magnified at about 3x
        INSET="28 22 250 26 $(aw "3.3*$S") $(ai "int($W/2+(30-960)*$k+10*$S)") $(ai "int($BAND+(125-$cy0)*$k)") $tw $(aw "$tw+0.8")"
        piece race "$s0" "$e0" 1 "$z 960 $cmy $z 960 $cmy" "$hold"
    fi
    BOT=0
}

# badge TEXT FADE_IN FADE_OUT [T1] : corner pill for sped-up stretches, near-white on solid dark, green rim
badge() {
    local t1=${4:-end} bw bh r by; bw=$(ai "int(250*$S)"); bh=$(ai "int(110*$S)"); r=$(ai "(4*$S<3?3:4*$S)"); by=${OVERY:-$(ai "int($BAND+26*$S)")}
    layer "$(ai "int($W-30*$S-$bw)") $by $bw $bh $2 $3 0 $t1 drawbox=x=0:y=0:w=$bw:h=$bh:color=$GREEN:t=$r:replace=1,$(dt "$1" "$XB" "$(ai "int(76*$S)")" 0xf6f4ee "(w-text_w)/2" "(h-text_h)/2")"
}

# a wide pill for a short label, in the corner under the caption band, near-white on dark with a green rim
pill() {
    local t1=${4:-end} bw bh r by; bw=$(ai "int(${#1}*0.6*44*$S+60*$S)"); bh=$(ai "int(84*$S)"); r=$(ai "(4*$S<3?3:4*$S)"); by=${OVERY:-$(ai "int($BAND+26*$S)")}
    layer "$(ai "int($W-30*$S-$bw)") $by $bw $bh $2 $3 0 $t1 drawbox=x=0:y=0:w=$bw:h=$bh:color=$GREEN:t=$r:replace=1,$(dt "$1" "$MD" "$(ai "int(44*$S)")" 0xf6f4ee "(w-text_w)/2" "(h-text_h)/2")"
}

# the real-model beats. Per cut: PROMPT_HOLD LIVE_FROM K_TO TYPE_HOLD REST_TO KEEP_FAST KEEP_BADGE DONE_END TESTS_TO TESTS_HOLD
take_part() {
    BOT=0
    use_src "$TAKE" 1920 1080

    cap "Real model: $MODEL_NAME. Real task."
    # the task, as typed, with the kill already armed in the pane below it
    # the terminal line alone is thin, so the prompt, exactly as typed, is also set big in the empty area above it
    STRIP=$CROP_PROMPT
    local qs qf qy1 qy2 qh
    qs=$(ai "int(56*$S)")
    qh=$(aw "$(set -- $CROP_PROMPT; echo "${4}*$W/${3}")")
    qy1=$(ai "int($BAND+($AH-$qh)/2/2-$qs*1.3)"); qy2=$(ai "$qy1+int($qs*1.35)")
    basedt "$(dt '› "the test fails. fix it, then add a --min-len N flag' "$CAPFONT" "$qs" "$CAPCOL_USE" '(w-text_w)/2' "$qy1")"
    basedt "$(dt 'and a --json flag, with a test for each"' "$CAPFONT" "$qs" "$CAPCOL_USE" '(w-text_w)/2' "$qy2")"
    piece prompt "$P_DONE" "$(aw "$P_DONE+0.05")" 1 "$FIT $FIT" "$PROMPT_HOLD"
    # the 20 s of reading files is skipped, the label says so; then the work, live, up to the kill
    # one crop holds the whole beat: "Fixing top ...", the edit card, the spinner, the input box, the kill command.
    # The labels sit on the right, in the rows the pane leaves empty.
    OVERY=$(ai "int(580*$S)")
    pill "$SKIPPED" 1 1
    STRIP=$CROP_KB
    piece live "$LIVE_FROM" "$LAND_FROM" 1 "$FIT $FIT"

    cap "kill -9, mid-turn."
    badge "0.3x" 1 1
    STRIP=$CROP_KB
    piece land "$LAND_FROM" "$LAND_TO" 0.3 "$FIT $FIT"
    STRIP=$CROP_KB
    piece kill "$LAND_TO" "$K_TO" 1 "$FIT $FIT"
    OVERY=""

    cap "wizard -c. Conversation back, mid-turn."
    STRIP=$CROP_TYPE
    piece type "$R_TYPE" "$R_ENTER" 1 "$FIT $FIT" "$TYPE_HOLD"
    # the restored conversation opens on "Fixing top ..." and the edit from before the kill, boxed
    hl_strip "$BOX_RESTORED" "$CROP_RESTORED" 0.1 99
    STRIP=$CROP_RESTORED
    piece restored "$R_RESTORED" "$REST_TO" 1 "$FIT $FIT"
    # one nudge, then the rest of the turn at speed, cropped below the old red test block
    sub "one nudge: keep going"
    STRIP=$CROP_KEEP
    badge "2x" 1 1
    piece keep "$G_TYPED" "$G_FAST" 2 "$FIT $FIT"
    badge "${KEEP_FAST}x" 1 1
    STRIP=$CROP_KEEP
    piece keepfast "$G_FAST" "$G_DONE" "$KEEP_FAST" "$FIT $FIT"
    STRIP=$CROP_KEEP
    piece done "$G_DONE" "$DONE_END" 1 "$FIT $FIT"
    sub_end

    cap "Tests pass."
    STRIP=$CROP_TESTS
    piece tests "$T_START" "$TESTS_TO" 1 "$FIT $FIT" "$TESTS_HOLD"
}

# ================================================================ cut 1: X, 1920x1080
build_x() {
    begin_cut x 1920 1080 108 60
    CAPSIZE=64 CAPFONT=$XB CAPCOL_USE=$CAPCOL SUBSIZE=44
    cap "wizard vs Claude Code, pi, OpenCode. Same Enter." "$(ai "330*$S")"
    race 1.7
    PROMPT_HOLD=1.7 LIVE_FROM=31.1 K_TO=34.5 TYPE_HOLD=0 REST_TO=38.9
    KEEP_FAST=5 DONE_END=49.9 TESTS_TO=54.1 TESTS_HOLD=0.6
    take_part
    cap_end
    # end card, about 3 s. Two lines each for the tagline and the stats: one line cannot hold them at 70+ px.
    local d=3.0 nb fs=190 cw cur
    cw=$(aw "$fs*0.6*6"); cur=$(ai "int(($W+$cw)/2+16)")
    local fc="color=c=0x1a1a17:s=${W}x${H}:r=60:d=$d,format=rgba"
    fc+=",drawtext=fontfile=$XB:text='wizard':fontsize=$fs:fontcolor=$GREEN:x=(w-text_w)/2:y=70:alpha='clip((t-0.1)/0.25,0,1)'"
    fc+=",drawbox=x=$cur:y=84:w=84:h=140:color=$GREEN:t=fill:replace=1:enable='gte(t,0.4)*lt(mod(t-0.4,1.0),0.62)'"
    fc+=",drawtext=fontfile=$XB:text='A coding agent for the terminal.':fontsize=76:fontcolor=$STATC:x=(w-text_w)/2:y=330:alpha='clip((t-0.4)/0.25,0,1)'"
    fc+=",drawtext=fontfile=$XB:text='One Rust binary.':fontsize=76:fontcolor=$STATC:x=(w-text_w)/2:y=425:alpha='clip((t-0.4)/0.25,0,1)'"
    fc+=",drawtext=fontfile=$XB:text='32 ms to a prompt':fontsize=76:fontcolor=$STATC:x=(w-text_w)/2:y=580:alpha='clip((t-0.7)/0.25,0,1)'"
    fc+=",drawtext=fontfile=$XB:text='resumes mid-turn after kill -9':fontsize=76:fontcolor=$STATC:x=(w-text_w)/2:y=675:alpha='clip((t-0.7)/0.25,0,1)'"
    fc+=",drawtext=fontfile=$XB:text='repo link in the post ↓':fontsize=60:fontcolor=$GREEN:x=(w-text_w)/2:y=860:alpha='clip((t-1.0)/0.25,0,1)',format=yuv420p[o]"
    NP=$((NP + 1)); local out=$OUTDIR/$(printf %02d $NP)_end.mp4
    ffmpeg -v error -y -filter_complex "$fc" -map "[o]" -c:v libx264 -preset veryfast -crf 11 -pix_fmt yuv420p -r 60 -an "$out"
    echo "file '$out'" >> "$OUTDIR/list.txt"
    nb=$(ffprobe -v error -select_streams v:0 -count_packets -show_entries stream=nb_read_packets -of csv=p=0 "$out")
    T=$(aw "$T+$nb/60")
    finish "$OUT_X" -c:v libx264 -profile:v high -preset slow -crf 18 -pix_fmt yuv420p -r 60 -movflags +faststart -an
}

# ================================================================ cut 2: README, 1280x720
build_readme() {
    begin_cut readme 1280 720 56 30
    CAPSIZE=34 CAPFONT=$BD CAPCOL_USE=0xd8d4cb SUBSIZE=24
    cap "wizard vs Claude Code, pi, OpenCode. Same Enter." "$(ai "330*$S")"
    race 1.9
    PROMPT_HOLD=1.5 LIVE_FROM=30.9 K_TO=34.3 TYPE_HOLD=0 REST_TO=38.5
    KEEP_FAST=6 DONE_END=49.8 TESTS_TO=54.1 TESTS_HOLD=0.9
    take_part
    cap_end
    # ends on the "Tests pass." shot; the loop goes straight back to frame 0 of the race
    finish "$WORK/readme_master.mp4" -c:v libx264 -preset slow -crf 14 -pix_fmt yuv420p -r 30 -an
    # mp4 under the size cap: raise the CRF until it fits
    local crf
    for crf in 24 26 28 30 32 34; do
        ffmpeg -v error -y -i "$WORK/readme_master.mp4" -c:v libx264 -profile:v high -preset veryslow -crf $crf -pix_fmt yuv420p -r 30 -movflags +faststart -an "$OUT_MP4"
        [ "$(stat -c %s "$OUT_MP4")" -le "$MP4_MAX" ] && break
    done
    echo "mp4 crf $crf: $(stat -c %s "$OUT_MP4") bytes"
    # webp under the size cap: lower the quality until it fits
    local q
    for q in 80 72 66 60 54 48 42 36; do
        ffmpeg -v error -y -i "$WORK/readme_master.mp4" -vf "fps=15" -c:v libwebp_anim -loop 0 -q:v $q -compression_level 6 -an "$OUT_WEBP"
        [ "$(stat -c %s "$OUT_WEBP")" -le "$WEBP_MAX" ] && break
    done
    echo "webp q $q: $(stat -c %s "$OUT_WEBP") bytes"
}

case "${1:-all}" in
    x) build_x;;
    readme) build_readme;;
    all) build_x; build_readme;;
    *) echo "usage: edit.sh [x|readme|all]" >&2; exit 2;;
esac
[ "$KEEP_WORK" = 1 ] || rm -rf "$WORK/x" "$WORK/readme" "$WORK/readme_master.mp4"
