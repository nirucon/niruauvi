# NIRUAUVI

The audio visualiser of the NIRUX desktop: what the computer plays, as bars,
a stereo mirror, a scope, a radial burst or one calm Noir line. In a window
(drawn on the CPU, no GPU needed) or in a terminal. Written in Rust.

It is also a service. One capture of the sound serves every visualiser of the
suite at once: NIRUAUVI's own window, NIRUAMP's spectrum and stereo meters,
the lock screen and the screensaver. The first one that wants pictures starts
the service; it leaves three seconds after the last one is gone.

## Use

```
niruauvi                 a window from the desktop, the terminal picture in a terminal
niruauvi --window        always a window
niruauvi --terminal      always the terminal
niruauvi --style noir    bars, mirror, scope, radial or noir
niruauvi levels --json   the left and right levels, once a second
```

| Key | Does |
|---|---|
| `1` to `5`, `s`, `Tab` | pick the style (it is remembered) |
| `c` | peak caps on or off |
| `f`, `F11` | full screen |
| `?`, `F1` | every key |
| `Esc`, `q` | quit |

The colours follow the NIRUX theme and change with it while the window is
open. Settings live in `~/.config/niruauvi/config.toml`; see
[config.example.toml](config.example.toml).

## Styles

- **Bars**: rounded bars with a gradient in the theme's accent, peak caps that
  hold and fall, and a reflection on the floor.
- **Stereo mirror**: the bass in the middle, the left channel to the left and
  the right channel to the right, growing up and down from a centre line.
- **Scope**: the waveform of both channels with a phosphor afterglow. It
  starts on a rising zero crossing, so a steady tone stands still.
- **Radial**: bars around a circle that breathes with the bass; left channel
  on the left half, right on the right.
- **Noir**: one calm line over the spectrum with a soft veil below it. Slow
  motion, quiet colours: made for the lock screen.

In a terminal that shows kitty graphics (NIRUTERM, kitty) the same pictures
are drawn. Elsewhere the text picture uses eighths of a cell for the bars,
halves for the mirror and braille dots for the scope and the Noir line, in
24-bit colour, writing only the cells that changed inside synchronized
updates.

## How it works

- **Capture**: the default sink's monitor through the PulseAudio simple API
  (PipeWire's pulse server on NIRUX), 48 kHz stereo float. libpulse-simple is
  loaded when the service starts, so NIRUAUVI runs and says what is missing
  on a machine without it.
- **Analysis**: a 4096-point FFT for the bands under 400 Hz (fine bass) and a
  1024-point FFT above (quick drums), Hann windows over the newest samples,
  log-spaced bands whose power is density times width (pink noise is flat),
  a gentle treble tilt, and auto sensitivity: a high percentile of the bands
  is tracked (fast up, slow down, frozen in silence) and placed at 78 % of the
  height with 42 dB below it and a soft knee above. Quiet and loud recordings
  look alike. RMS and peak levels per channel come with every frame.
- **Motion** (in each consumer, from the real time step): a 25 ms attack,
  gravity falls, peak caps that hold and fall, VU ballistics for the meters.
  The Noir style moves slower.
- **Pacing**: the service sends each consumer its frames on absolute
  CLOCK_MONOTONIC deadlines (a timerfd), and the window draws when a frame
  arrives. The pictures come at an even pace without a timer in the window.
- **Silence**: after a second of silence the service sends one silent frame
  and then nothing; the consumers let their bars fall and sleep. The capture
  reads 100 ms fragments after three seconds of silence and 250 ms after
  thirty, so a quiet desktop costs a few wake-ups per second in the service
  and none in the consumers. Without consumers there is no capture at all.

The frame protocol is in [docs/PROTOCOL.md](docs/PROTOCOL.md). Rust programs
use the `niruauvi-core` crate of this repository (without its default
features they need neither an FFT nor libpulse).

## Compared with CAVA

[docs/BENCHMARKS.md](docs/BENCHMARKS.md) has the measurements: frame pacing,
latency, CPU, memory and wake-ups against CAVA, in a private PipeWire with the
same test signals. `tools/bench.sh` repeats them.

## Install

NIRUX installs NIRUAUVI with `nirux update` (it is an extra; NIRUAMP brings
it). By hand: `cargo build --release` and copy `target/release/niruauvi` to a
folder on `PATH` (or `~/.local/bin`, where consumers also look). It needs
libpulse-simple at run time (Debian `libpulse0`, Arch `libpulse`, Void
`libpulseaudio`) and a pulse server (PipeWire's or PulseAudio).

## Tests

```
cargo test --workspace
sh tests/cli-smoke.sh target/release/niruauvi
tests/pw-env.sh tests/service.sh target/release/niruauvi
tests/pw-env.sh tests/window.sh target/release/niruauvi :762
tests/pw-env.sh tools/bench.sh target/release/niruauvi /tmp/bench 60 :761
```

`tests/pw-env.sh` runs a command against a private PipeWire with a null sink
and a private WirePlumber with every device monitor off: the tests never
touch the user's own sound.

## Licence

MIT, see [LICENSE](LICENSE).
