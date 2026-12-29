# Changelog

## Unreleased

- The terminal picture (kitty graphics, in NIRUTERM and kitty) is as sharp
  as the window: it has the terminal's own pixel size, up to about full HD
  (1920x1080 pixels; a larger terminal gets a full HD picture of the same
  shape that the terminal enlarges), with lines as thick on screen as in the
  window. It was half the cell resolution and at most 640x400.
- It runs at the configured frame rate (`fps`, 60 by default); it was held
  to 30.
- Like the window it keeps the picture between frames: only what moved is
  drawn and copied into the frame, and nothing is sent while nothing moves.
- The frames go through four files in the runtime folder
  (`$XDG_RUNTIME_DIR`, memory) written over in place (the terminal reads
  them with `t=f`) instead of a new file in /dev/shm per frame, and the
  files are removed when NIRUAUVI ends. Before, the frames the terminal had
  not read yet were left behind in /dev/shm.
- It fills the whole terminal in NIRUTERM (with the NIRUTERM release after
  0.7.1, which stretches a picture to the columns and rows it is given, as
  kitty does), also right after a resize.

## 0.3.0 (2026-12-12)

Nirufont via NIRUKIT 0.11.0; old fonts remain the fallback. The text is
drawn in Nirufont Mono (NIRUKIT's font pattern: Nirufont Mono,
JetBrainsMono Nerd Font, JetBrains Mono, DejaVu Sans Mono) when Nirufont
is installed; without it the app looks as before. A `font_path` the user
set still wins.

## 0.2.0 (2026-12-10)

- Smoother window, the same motion as NIRUKIT 0.9.0: frames are kept with
  their capture time (duplicates dropped), each picture shows the analysis a
  short steady delay ago (the recent largest lag plus 3 ms), blended between
  frames, followed by a glide (blur across bands, adaptive settle, 12 ms
  attack, gravity). Colour tiers blend. Jerk is about four times lower in
  every style.
- An even repaint clock: an absolute timerfd with microsecond precision
  while anything moves, none at all when the picture stands still. Silence
  still costs no wake-ups and no drawing.
- `smoothing = "calm" | "balanced" | "direct"` in the config file and
  `--smoothing` on the command line (calm by default).
- Much cheaper drawing: the picture is kept between frames and only what
  changed is redrawn and put on screen; faster lines, discs and rings, the
  Noir veil from a colour table. At full HD and 60 pictures per second the
  window uses a fraction of the CPU it used (see docs/BENCHMARKS.md).
- Bars and Noir: the floor reflection is a fixed fade from the floor down,
  cut at a third of the bar (or line) height with a soft end, and Noir's veil
  gradient runs from the top of the picture to the floor. Both now change only
  near the parts that move, so a moving bar or line redraws a few rows instead
  of its whole column.
- The changed rectangles are joined with a bounded waste per join, so far
  less is copied to the X server.
- `--size WxH` for the window.
- niruauvi-core: new `glide` module (Smoothing, History, Glide, Delay) and
  `Client::try_next` for consumers that keep every frame. Nothing removed.
- `tools/bench-styles.sh` and `tools/bench-styles.py`: the window style by
  style at full HD, several builds side by side.

## 0.1.0 (2026-12-10)

- First release. NIRUAUVI, the NIRUX audio visualiser, and its shared
  service: one capture of the default sink's monitor (PulseAudio simple API
  on PipeWire's pulse server, loaded at run time) serves every consumer over
  a Unix socket in `$XDG_RUNTIME_DIR/niruauvi/`. The first consumer starts
  it; it leaves three seconds after the last one.
- Analysis: two FFT sizes (4096 for the bass, 1024 above 400 Hz), log
  frequency bands, auto sensitivity with a noise floor, RMS and peak levels
  per channel, a scope picture that stands still on a steady tone.
- Silence costs nothing: one silent frame, then no frames and no wake-ups in
  the consumers; the capture reads 100 ms (after 3 s) and 250 ms (after
  30 s) fragments until sound returns.
- Styles: bars, stereo mirror, scope, radial and Noir (one calm line for the
  lock screen), in NIRUX theme colours, in an X11 window (CPU drawn, shared
  memory) or a terminal (kitty graphics where the terminal answers for
  them, as NIRUTERM and kitty do; text in eighths, halves and braille
  otherwise).
- `niruauvi levels [--json]`, `niruauvi daemon`, docs/PROTOCOL.md.
