#!/usr/bin/env bash
# Runs a command against a private PipeWire (with its pulse server and a
# private WirePlumber) whose only sink is a null sink. The user's own audio
# server, devices and session are never touched: everything lives in a fresh
# XDG_RUNTIME_DIR without a session bus, and every hardware monitor is off.
#
#   tests/pw-env.sh COMMAND [ARGS...]
#
# Inside COMMAND: XDG_RUNTIME_DIR, PULSE_SERVER and PIPEWIRE_RUNTIME_DIR point
# at the private server; PW_ENV_DIR is the runtime directory.
set -euo pipefail
for t in pipewire wireplumber; do
  command -v "$t" >/dev/null || { echo "SKIP: $t missing"; exit 77; }
done
RT=$(mktemp -d "${TMPDIR:-/tmp}/niruauvi-pw.XXXXXX")
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || :; done
  wait 2>/dev/null || :
  rm -rf "$RT"
}
trap cleanup EXIT
chmod 700 "$RT"
cat > "$RT/pw.conf" <<'CONF'
context.properties = {
  core.daemon = true
  core.name = pipewire-0
  support.dbus = false
  default.clock.rate = 48000
  default.clock.quantum = 512
  default.clock.min-quantum = 64
  module.x11.bell = false
}
context.spa-libs = {
  audio.convert.* = audioconvert/libspa-audioconvert
  support.*       = support/libspa-support
}
context.modules = [
  { name = libpipewire-module-rt args = { nice.level = -11 } flags = [ ifexists nofail ] }
  { name = libpipewire-module-protocol-native }
  { name = libpipewire-module-access }
  { name = libpipewire-module-client-node }
  { name = libpipewire-module-adapter }
  { name = libpipewire-module-metadata }
  { name = libpipewire-module-link-factory }
  { name = libpipewire-module-spa-node-factory }
  { name = libpipewire-module-protocol-pulse
    args = { server.address = [ "unix:native" ] } }
]
context.objects = [
  { factory = adapter
    args = {
      factory.name   = support.null-audio-sink
      node.name      = niruauvi_null
      node.description = "Null"
      media.class    = Audio/Sink
      audio.position = [ FL FR ]
      node.driver    = true
      priority.driver = 30000
      priority.session = 30000
    }
  }
]
CONF
base_env=(env -i PATH="$PATH" HOME="$RT" XDG_RUNTIME_DIR="$RT" PIPEWIRE_RUNTIME_DIR="$RT"
  PULSE_RUNTIME_PATH="$RT/pulse" LANG=C.UTF-8)
"${base_env[@]}" PIPEWIRE_CONFIG_DIR="$RT" pipewire -c "$RT/pw.conf" >"$RT/pw.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 50); do [ -S "$RT/pulse/native" ] && break; sleep 0.1; done
[ -S "$RT/pulse/native" ] || { cat "$RT/pw.log"; echo "FAIL: private pulse server did not start"; exit 1; }
mkdir -p "$RT/cfg/wireplumber/wireplumber.conf.d" "$RT/state"
cat > "$RT/cfg/wireplumber/wireplumber.conf.d/90-test.conf" <<'CONF'
wireplumber.profiles = {
  main = {
    monitor.alsa = disabled
    monitor.alsa-midi = disabled
    monitor.bluez = disabled
    monitor.bluez-midi = disabled
    monitor.v4l2 = disabled
    monitor.libcamera = disabled
    support.dbus = disabled
    support.reserve-device = disabled
    support.portal-permissionstore = disabled
    support.logind = disabled
  }
}
CONF
"${base_env[@]}" XDG_CONFIG_HOME="$RT/cfg" XDG_STATE_HOME="$RT/state" wireplumber >"$RT/wp.log" 2>&1 &
PIDS+=($!)
sleep 1.2
set +e
env -u PIPEWIRE_REMOTE XDG_RUNTIME_DIR="$RT" PIPEWIRE_RUNTIME_DIR="$RT" PULSE_SERVER="unix:$RT/pulse/native" \
  PW_ENV_DIR="$RT" "$@"
rc=$?
set -e
exit $rc
