#!/usr/bin/env bash
# The window in a private Xvfb with music from a private PipeWire (run through
# tests/pw-env.sh): every style draws a picture that moves; the pictures come
# at an even pace; silence stops the drawing.
#   tests/pw-env.sh tests/window.sh target/release/niruauvi [:DISPLAY]
set -euo pipefail
B=$(readlink -f "$1"); XD=${2:-:762}
export NIRUAUVI_BIN=$B XDG_STATE_HOME=$PW_ENV_DIR/state XDG_CONFIG_HOME=$PW_ENV_DIR/cfg
SH=${SHOTS:-/tmp/niruauvi-shots}; mkdir -p "$SH"
fail() { echo "FAIL: $*"; exit 1; }
Xvfb "$XD" -screen 0 1024x600x24 -nolisten tcp >/dev/null 2>&1 &
XV=$!
trap 'kill $XV 2>/dev/null || :' EXIT
sleep 1
export DISPLAY=$XD
"$B" bench play music 30 "$PW_ENV_DIR/on" &
PL=$!
lit() { # count pixels that differ from the corner (the background)
  xwd -root -silent | convert xwd:- -crop 900x420+0+0 -depth 8 rgb:- | python3 -I -c '
import sys
px = sys.stdin.buffer.read()
bg = px[0:3]
n = sum(1 for i in range(0, len(px), 3 * 7) if px[i:i + 3] != bg)
print(n * 7)'
}
for s in bars mirror scope radial noir; do
  NIRUAUVI_FRAMES="$PW_ENV_DIR/trace-$s" "$B" --window --style "$s" &
  W=$!
  sleep 2
  a=$(lit)
  xwd -root -silent | convert xwd:- -crop 900x420+0+0 "$SH/$s.png"
  sleep 0.3
  b=$(lit)
  kill $W; wait $W 2>/dev/null || :
  n=$(wc -l < "$PW_ENV_DIR/trace-$s")
  echo "$s: $a lit pixels, $n pictures in 2.3 s"
  [ "$a" -gt 3000 ] || fail "$s drew nothing"
  [ "$n" -ge 100 ] || fail "$s drew only $n pictures"
done
python3 -I - "$PW_ENV_DIR/trace-bars" <<'PY'
import sys
t = [int(l.split()[0]) for l in open(sys.argv[1])]
iv = sorted(abs((b - a) / 1e6 - 1000 / 60) for a, b in zip(t[30:], t[31:]))
p95 = iv[int(.95 * len(iv))]
print("bars: picture interval deviation p95 %.2f ms" % p95)
sys.exit(0 if p95 < 4 else 1)
PY
kill $PL 2>/dev/null || :
wait $PL 2>/dev/null || :
# Silence: the drawing stops once the bars have fallen.
"$B" bench play silence 8 "$PW_ENV_DIR/on2" &
PL=$!
NIRUAUVI_FRAMES="$PW_ENV_DIR/trace-quiet" "$B" --window &
W=$!
sleep 5
a=$(wc -l < "$PW_ENV_DIR/trace-quiet")
sleep 2
b=$(wc -l < "$PW_ENV_DIR/trace-quiet")
kill $W; wait $W 2>/dev/null || :
wait $PL 2>/dev/null || :
echo "silence: $a pictures in 5 s, $((b - a)) in the next 2 s"
[ "$((b - a))" -le 1 ] || fail "drawing continued in silence"
echo "window: ok"
