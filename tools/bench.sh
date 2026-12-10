#!/usr/bin/env bash
# NIRUAUVI against CAVA, in a private PipeWire (tests/pw-env.sh) and a
# private Xvfb. Each candidate runs alone through the same test signals:
#   music   20 s of drums, a pad and pink noise: frame pacing, CPU, RSS,
#           wake-ups while playing
#   bursts  12 s of 0.3 s tones with quiet noise between: latency
#   cold    two tones after six seconds of silence: latency from silence
#   silence 20 s of nothing: wake-ups when silent
#
#   tools/bench.sh NIRUAUVI_BINARY OUT_DIR [FPS] [XVFB_DISPLAY]
# Run it inside tests/pw-env.sh. Results: OUT_DIR/*.log, OUT_DIR/report.txt
set -euo pipefail
B=$(readlink -f "$1"); OUT=$(readlink -f "$2"); FPS=${3:-60}; XD=${4:-:761}
mkdir -p "$OUT"
export NIRUAUVI_BIN=$B XDG_STATE_HOME=$PW_ENV_DIR/state
command -v cava >/dev/null || { echo "SKIP: cava missing"; exit 77; }
cat > "$OUT/cava.conf" <<CONF
[general]
bars = 64
framerate = $FPS
autosens = 1
sleep_timer = 2
[input]
method = pulse
source = auto
[output]
method = raw
raw_target = /dev/stdout
data_format = binary
bit_format = 16bit
channels = stereo
CONF
here=$(dirname "$(readlink -f "$0")")
# proc PID SECONDS NAME: CPU %, context switches per second (all threads),
# RSS and PSS at the end.
sample() {
  python3 -I "$here/procstat.py" "$@"
}
phase() { # candidate pattern seconds
  local cand=$1 pat=$2 secs=$3 pid bg=()
  "$B" bench play "$pat" "$secs" "$OUT/$cand-$pat.onsets" &
  local play=$!
  case $cand in
    cava)
      cava -p "$OUT/cava.conf" 2>/dev/null | "$B" bench cava 64 "$secs" "$OUT/$cand-$pat.frames" &
      bg+=($!); sleep 0.5; pid=$(pgrep -n -x cava) ;;
    auvi)
      "$B" bench listen "$secs" "$OUT/$cand-$pat.frames" "$FPS" 64 &
      bg+=($!); sleep 0.5; pid=$(pgrep -n -f "niruauvi daemon") ;;
    window)
      NIRUAUVI_FRAMES="$OUT/$cand-$pat.frames" DISPLAY=$XD "$B" --window --fps "$FPS" --style bars &
      sleep 0.5; pid=$!
      sample "$(pgrep -n -f 'niruauvi daemon')" $((secs - 2)) "daemon-$pat" >> "$OUT/stats.txt" &
      bg+=($!) ;;
  esac
  sample "$pid" $((secs - 2)) "$cand-$pat" >> "$OUT/stats.txt"
  wait $play
  [ "$cand" = window ] && kill "$pid" 2>/dev/null
  pkill -x cava 2>/dev/null || :
  for p in "${bg[@]}"; do wait "$p" 2>/dev/null || :; done
  sleep 4  # the service lingers 3 s; every phase starts cold
}
: > "$OUT/stats.txt"
Xvfb "$XD" -screen 0 1280x720x24 -nolisten tcp >/dev/null 2>&1 &
XV=$!
sleep 1
for cand in cava auvi window; do
  phase $cand music 22
  phase $cand bursts 14
  phase $cand cold 22
  phase $cand silence 22
done
kill $XV 2>/dev/null || :
python3 -I "$here/bench.py" "$OUT" "$FPS" | tee "$OUT/report.txt"
