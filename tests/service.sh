#!/usr/bin/env bash
# The shared service end to end, in a private PipeWire (run through
# tests/pw-env.sh): started on demand, one service for two consumers, a tone
# lands in its band, frames stop in silence (no wake-ups), the service leaves
# after the last consumer.
#   tests/pw-env.sh tests/service.sh target/release/niruauvi
set -euo pipefail
B=$(readlink -f "$1")
export NIRUAUVI_BIN=$B XDG_STATE_HOME=$PW_ENV_DIR/state
D=$PW_ENV_DIR/t; mkdir -p "$D"
fail() { echo "FAIL: $*"; exit 1; }
"$B" bench play music 6 "$D/on" &
sleep 0.3
"$B" bench listen 4 "$D/a" 60 32 &
A=$!
"$B" bench listen 4 "$D/b" 30 16 &
Bp=$!
sleep 1
n=$(pgrep -c -f "niruauvi daemon" || :)
[ "$n" = 1 ] || fail "expected one service, found $n"
wait $A $Bp
na=$(wc -l < "$D/a"); nb=$(wc -l < "$D/b")
echo "consumer A: $na frames in 4 s (60 fps), consumer B: $nb (30 fps)"
[ "$na" -ge 200 ] && [ "$na" -le 245 ] || fail "consumer A got $na frames"
[ "$nb" -ge 100 ] && [ "$nb" -le 125 ] || fail "consumer B got $nb frames"
awk '$4 > 0.3 {n++} END {exit !(n > 100)}' "$D/a" || fail "no picture in A"
wait
# Silence: one silent frame, then nothing until sound returns.
"$B" bench play silence 5 "$D/on2" &
"$B" bench listen 4.5 "$D/s" 60 32
wait
ns=$(awk '$3 == 0' "$D/s" | wc -l)
silent=$(awk '$3 == 1' "$D/s" | wc -l)
echo "silence: $silent silent and $ns sound frames"
[ "$silent" -ge 1 ] || fail "no silent frame"
[ "$ns" -le 90 ] || fail "$ns frames kept coming in silence"
sleep 3.6
pgrep -f "niruauvi daemon" >/dev/null && fail "the service did not leave after the last consumer"
echo "service: ok"
