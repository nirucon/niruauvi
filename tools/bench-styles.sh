#!/usr/bin/env bash
# The window's drawing cost and motion, style by style, at full HD: every
# candidate binary runs at the same time (one private Xvfb each, one private
# PipeWire for all, see tests/pw-env.sh), so all of them see the same music
# from the same service.
#
#   tools/bench-styles.sh OUT_DIR NAME=BINARY [NAME=BINARY ...]
#
# Environment: SIZE (1920x1080), FPS (60), STYLES ("bars mirror scope radial
# noir"), MUSIC (seconds, 14), QUIET (seconds, 12), DISPLAY_BASE (850, the
# first of the private displays), SHOT_AT (seconds into the music for the
# screenshots, 6). Run it inside tests/pw-env.sh. Per candidate and style:
# OUT_DIR/NAME-STYLE.frames (NIRUAUVI_FRAMES), .x11 (NIRUAUVI_TRACE: the
# put of every picture), .png (a screenshot), stats.txt (CPU, wake-ups).
# Report: python3 tools/bench-styles.py OUT_DIR
set -euo pipefail
OUT=$(readlink -f "$1"); shift
SIZE=${SIZE:-1920x1080}; FPS=${FPS:-60}; MUSIC=${MUSIC:-14}; QUIET=${QUIET:-12}
STYLES=${STYLES:-bars mirror scope radial noir}; BASE=${DISPLAY_BASE:-850}; SHOT_AT=${SHOT_AT:-6}
here=$(dirname "$(readlink -f "$0")")
mkdir -p "$OUT"
: > "$OUT/stats.txt"
names=(); bins=(); xvs=()
for c in "$@"; do names+=("${c%%=*}"); bins+=("$(readlink -f "${c#*=}")"); done
export XDG_STATE_HOME=$PW_ENV_DIR/state XDG_CONFIG_HOME=$PW_ENV_DIR/cfg
export NIRUAUVI_BIN=${bins[0]}
cleanup() { for p in "${xvs[@]}"; do kill "$p" 2>/dev/null || :; done; }
trap cleanup EXIT
for i in "${!names[@]}"; do
  Xvfb ":$((BASE + i))" -screen 0 "${SIZE}x24" -nolisten tcp >/dev/null 2>&1 &
  xvs+=($!)
done
sleep 1
run() { # style phase seconds
  local s=$1 ph=$2 secs=$3 pids=() samplers=()
  "${bins[0]}" bench play "$ph" "$secs" "$OUT/$ph-$s.onsets" &
  local play=$!
  for i in "${!names[@]}"; do
    local n=${names[$i]} tag="${names[$i]}-$s"
    [ "$ph" = music ] || tag="${names[$i]}-$s-quiet"
    NIRUAUVI_FRAMES="$OUT/$tag.frames" NIRUAUVI_TRACE=1 DISPLAY=":$((BASE + i))" \
      "${bins[$i]}" --window --size "$SIZE" --fps "$FPS" --style "$s" 2>"$OUT/$tag.x11" &
    pids+=($!)
  done
  sleep 2
  for i in "${!names[@]}"; do
    local tag="${names[$i]}-$s"
    [ "$ph" = music ] || tag="${names[$i]}-$s-quiet"
    python3 -I "$here/procstat.py" "${pids[$i]}" $((secs - 4)) "$tag" >> "$OUT/stats.txt" &
    samplers+=($!)
  done
  if [ "$ph" = music ]; then
    sleep $((SHOT_AT - 2))
    for i in "${!names[@]}"; do
      DISPLAY=":$((BASE + i))" xwd -root -silent | convert xwd:- "$OUT/${names[$i]}-$s.png" &
    done
    wait "${samplers[@]}"
  else
    wait "${samplers[@]}"
  fi
  wait $play || :
  for p in "${pids[@]}"; do kill "$p" 2>/dev/null || :; done
  for p in "${pids[@]}"; do wait "$p" 2>/dev/null || :; done
  sleep 4 # the service lingers 3 s: every phase starts cold
}
for s in $STYLES; do
  run "$s" music "$MUSIC"
  run "$s" silence "$QUIET"
done
echo "done: python3 tools/bench-styles.py $OUT"
