# NIRUAUVI against CAVA

Measured on othala (Intel Xeon W-1250, PipeWire 1.4.2) on 2026-12-10 with
`tools/bench.sh`, in a private PipeWire with one null sink and a private
Xvfb, at 60 frames per second, 64 bands, stereo. The median of three runs.

| | CAVA | NIRUAUVI service | NIRUAUVI window (service + window) |
|---|---|---|---|
| frame interval deviation p50 / p95 / p99 (ms) | 0.18 / 0.39 / 0.46 | 0.06 / 0.27 / 0.39 | 0.15 / 1.34 / 3.15 |
| longest frame interval (ms) | 17.10 | 17.10 | 20.80 |
| audio to output latency, bursts: median / max (ms) | 70.20 / 81.20 (n=13) | 7.60 / 26.70 (n=14) | 56.40 / 59.60 (n=14) |
| audio to output latency, cold: median / max (ms) | n/a | 35.50 / 45.60 (n=3) | 36.00 / 47.20 (n=3) |
| CPU while playing (% of one core) | 5.30 | 2.70 | 2.70 + 25.45 |
| wake-ups/s while playing | 238.70 | 186.60 | 187.40 + 217.60 |
| wake-ups/s in silence | 182.10 | 25.90 | 26.50 + 0.00 |
| CPU in silence (%) | 1.65 | 0.40 | 0.35 + 0.00 |
| RSS (kB) | 12744 | 6476 | 6332.00 + 6732.00 |
| PSS (kB) | 6093 | 2003 | 1941.00 + 3316.00 |

## What was measured

- **CAVA**: `cava` with a raw 16-bit output on stdout, read by
  `niruauvi bench cava`; frame times are when its frames arrive.
- **NIRUAUVI service**: the `niruauvi daemon` with one consumer
  (`niruauvi bench listen`); frame times are when frames arrive.
- **NIRUAUVI window**: the X11 window (bars, 900x420, CPU rendered) and the
  service it uses; frame times are when pictures are put on screen.
  CAVA's own column does not include drawing (its terminal emulator is not
  counted), so this column is not a like-for-like comparison of drawing cost.
- **Frame interval deviation**: how far each interval between frames is from
  1/60 s. Lower is smoother.
- **Latency**: from the moment a tone burst leaves the player (write time plus
  the stream latency PulseAudio reports) to the first frame or picture that
  shows it. "Cold" starts from silence, when the service reads large
  fragments to save wake-ups.
- **CPU and wake-ups**: from /proc, per process, over the phase (music,
  bursts, silence). The service needs no wake-ups at all without a consumer;
  "in silence" here means a consumer is connected and nothing plays.

## Reading the table

- The service is smoother than CAVA (p95 0.27 against 0.39 ms, p99 0.39
  against 0.46 ms), reacts about 60 ms sooner, uses half the CPU and memory,
  wakes less while playing and about seven times less in silence.
- NIRULOCK and NIRUSCREENSAVER (through NIRUKIT 0.8.0) and NIRUAMP use the
  service's frames in place of CAVA's and draw them themselves, so the service
  column is the one that compares with CAVA for them.
- The window's own drawing costs CPU (a full CPU-rendered picture 60 times a
  second) and its p99 depends on the X server; in silence it draws nothing.

## Repeating it

```
tests/pw-env.sh tools/bench.sh target/release/niruauvi /tmp/bench 60 :761
python3 tools/bench-median.py /tmp/bench-1 /tmp/bench-2 /tmp/bench-3
```

## The window, style by style (0.2.0)

Measured on othala on 2026-12-10 with `tools/bench-styles.sh`: 0.1.0 and
0.2.0 running at the same time on the same music, each in its own private
Xvfb at 1920x1080, 60 pictures per second, 64 bands, one private PipeWire
with a null sink. 14 s of music, then 12 s of silence. The median of three
runs (the bars rows come from three runs of their own after a last change
to the reflection).

| style | build | CPU playing (%) | frame mean / p95 (ms) | jitter p95 / p99 (ms) | jerk mean / p95 (x1000) | wake-ups/s playing / silent | CPU silent (%) |
|---|---|---|---|---|---|---|---|
| bars | 0.1.0 | 65.5 | 12.13 / 23.13 | 13.57 / 15.79 | 10.66 / 60.00 | 627 / 0 | 0.00 |
| bars | 0.2.0 | 8.8 | 1.55 / 2.72 | 1.40 / 1.87 | 3.10 / 11.60 | 137 / 0 | 0.00 |
| mirror | 0.1.0 | 61.7 | 11.81 / 20.15 | 10.15 / 11.66 | 10.12 / 59.90 | 624 / 0 | 0.00 |
| mirror | 0.2.0 | 8.0 | 1.43 / 2.42 | 0.92 / 1.18 | 3.17 / 12.20 | 132 / 0 | 0.00 |
| scope | 0.1.0 | 61.6 | 11.43 / 24.05 | 15.10 / 17.37 | 10.44 / 57.30 | 617 / 0 | 0.00 |
| scope | 0.2.0 | 37.7 | 7.13 / 15.09 | 8.68 / 12.54 | 2.81 / 10.40 | 477 / 0 | 0.00 |
| radial | 0.1.0 | 75.5 | 13.67 / 24.73 | 14.24 / 19.74 | 9.87 / 52.60 | 634 / 0 | 0.00 |
| radial | 0.2.0 | 32.5 | 5.80 / 11.31 | 7.01 / 9.01 | 2.72 / 9.70 | 310 / 0 | 0.00 |
| noir | 0.1.0 | 70.0 | 12.79 / 24.73 | 15.70 / 20.20 | 3.34 / 18.80 | 632 / 0 | 0.00 |
| noir | 0.2.0 | 9.0 | 1.55 / 2.95 | 1.89 / 2.65 | 1.26 / 4.20 | 142 / 0 | 0.00 |

- **CPU**: the window process only (the service is the same in both), in % of
  one core while music plays and in silence.
- **Frame**: the time from the start of a picture to the end of its put on
  the X server (drawing plus the shared memory put).
- **Jitter**: how far each interval between pictures on screen is from 1/60 s.
- **Jerk**: the mean and p95 of the absolute second difference of every bar's
  height between pictures (heights from 0 to 1, times 1000). Lower is calmer
  motion.
- **Wake-ups**: context switches of all the window's threads per second.

Reading it:

- Every style moves three to four times more calmly (jerk) and is smoother
  on screen (jitter). Silence costs nothing in either build.
- Bars, mirror and Noir stay under 10 % of a core at full HD. They redraw only
  the rows that move: the bar and Noir reflections are a fixed fade from the
  floor with a soft end, and Noir's veil gradient is fixed to the picture, so
  a moving bar or line changes a few rows, not its whole column.
- Scope and radial still cost about a third of a core. Every picture changes
  most of what they show: the scope's afterglow fades over the whole lit area
  (about a million pixels at full HD) and the radial circle breathes with the
  bass, which moves every spoke. Halving that would mean a shorter afterglow,
  a radial picture that no longer breathes or spokes coloured by radius,
  which would change how they look.
- CPU time is measured at the clock the processor runs at. With a light load
  at 60 pictures per second the cores of the test machine stay near their
  lowest clock (800 MHz against 4.4 GHz), so the same work takes about five
  times longer than in `bench replay`. A busier machine shows lower numbers.

Repeating it:

```
tests/pw-env.sh tools/bench-styles.sh /tmp/styles-1 base=OLD_BINARY new=target/release/niruauvi
python3 tools/bench-styles.py /tmp/styles-1 /tmp/styles-2 /tmp/styles-3
target/release/niruauvi bench replay /tmp/styles-1/new-bars.frames radial
NIRUAUVI_PACE_US=16000 target/release/niruauvi bench replay /tmp/styles-1/new-bars.frames radial
```

`bench replay` draws a recorded trace through the kept picture without a
display and prints the drawing time and the damage per picture. With
`NIRUAUVI_PACE_US` it waits between pictures as the window does, copies the
damage out as the put does and prints its own CPU use.
