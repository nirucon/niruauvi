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
niruauvi --smoothing balanced   calm (the default), balanced or direct
niruauvi --size 1280x540        the window's size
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
are drawn, filling the whole terminal at the configured frame rate (60 by
default). The picture has the terminal's own pixels up to about full HD; a
larger window (a 3440x1440 screen) gets a full HD picture that the terminal
enlarges smoothly. Only what moved is drawn, and a resized terminal is filled
again at once. NIRUTERM needs the release after 0.7.1 for this (older ones
draw the picture small in the corner). Elsewhere the text picture uses eighths of a cell for the bars,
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
- **Motion** (in the window, the same as NIRUKIT 0.9.0): every frame is kept
  with its capture time, and duplicates are dropped. A picture shows the
  analysis as it was a short, steady delay ago (the recent largest lag plus
  3 ms), blended between the two frames around that moment, so uneven frame
  arrival never shows. A glide follows it: a light blur across bands, a 12 ms
  attack, an adaptive settle (small movements settle slowly, large ones at
  once) and gravity falls, then peak caps that hold and fall and colours
  blended smoothly between tiers. The Noir style moves slower.
- **Smoothing**: `smoothing = "calm"` (the default) settles small movements
  slowly while beats still rise at once; `balanced` shows more of the music's
  detail; `direct` is almost the analysis as it is, with the least delay and
  the most motion. Set it in the config file or with `--smoothing`.
- **Pacing**: the service sends each consumer its frames on absolute
  CLOCK_MONOTONIC deadlines (a timerfd). The window draws on its own even
  clock (an absolute timerfd, microsecond precision) while anything moves,
  and stops it as soon as the picture stands still.
- **Drawing**: the window keeps its picture between frames and redraws only
  what changed (per bar, per column group or per cell of a grid), then puts
  only those rectangles on screen. A full HD window costs a fraction of what
  a full repaint would; see [docs/BENCHMARKS.md](docs/BENCHMARKS.md).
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
