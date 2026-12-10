# bench-styles.py OUT [OUT ...] [--fps N]: the report of tools/bench-styles.sh,
# the median over the runs given. Per candidate and style:
#   cpu       % of one core of the window process while music plays
#   frame     time per picture: drawing plus the put to the X server
#             (mean / p95, ms)
#   jitter    how far the interval between pictures is from 1/FPS
#             (p95 / p99, ms)
#   jerk      |second difference| of every bar's height between pictures
#             (mean / p95, in heights, x1000)
#   wakeups/s while playing and in silence, CPU in silence
import os, re, sys, statistics as st

args = [a for a in sys.argv[1:]]
fps = 60.0
if "--fps" in args:
    i = args.index("--fps")
    fps = float(args[i + 1])
    del args[i : i + 2]
outs = args
period = 1e9 / fps


def pct(v, q):
    v = sorted(v)
    return v[min(len(v) - 1, int(q * len(v)))] if v else float("nan")


def frames(path):
    rows = []
    for line in open(path):
        p = line.split()
        if len(p) < 5:
            continue
        rows.append((int(p[0]), p[2] == "1", int(p[4]), [float(x) for x in p[5:]]))
    return rows


def puts(path):
    us = []
    for line in open(path):
        m = re.search(r"trace\|frame\|.*\|total_us\|(\d+)", line)
        if m:
            us.append(int(m.group(1)))
    return us


def one(out, name, style):
    rows = frames(f"{out}/{name}-{style}.frames")
    # Skip the first two seconds (start-up), keep the pictures with sound.
    if not rows:
        return None
    t0 = rows[0][0]
    live = [r for r in rows if r[0] - t0 > 2e9 and not r[1]]
    t = [r[0] for r in live]
    iv = [b - a for a, b in zip(t, t[1:]) if b - a < 4 * period]
    dev = [abs(x - period) / 1e6 for x in iv]
    jerk = []
    for a, b, c in zip(live, live[1:], live[2:]):
        if c[0] - a[0] > 4 * period:
            continue
        for x, y, z in zip(a[3], b[3], c[3]):
            jerk.append(abs(z - 2 * y + x))
    put = puts(f"{out}/{name}-{style}.x11")
    draw = [r[2] for r in rows]
    n = min(len(put), len(draw))
    tot = [(draw[i] + put[i]) / 1000 for i in range(n)][int(2 * fps) :]
    return {
        "frame_mean": st.mean(tot) if tot else float("nan"),
        "frame_p95": pct(tot, 0.95),
        "jit95": pct(dev, 0.95),
        "jit99": pct(dev, 0.99),
        "jerk_mean": 1000 * st.mean(jerk) if jerk else float("nan"),
        "jerk_p95": 1000 * pct(jerk, 0.95),
        "pics": len(rows) / max(1e-9, (rows[-1][0] - rows[0][0]) / 1e9),
    }


def stats(out):
    s = {}
    for line in open(f"{out}/stats.txt"):
        p = line.split()
        if len(p) > 1 and "=" in p[1]:
            s[p[0]] = {k: float(v) for k, v in (kv.split("=") for kv in p[1:])}
    return s


names, styles = [], []
for f in sorted(os.listdir(outs[0])):
    m = re.match(r"(.+)-(bars|mirror|scope|radial|noir)\.frames$", f)
    if m:
        if m.group(1) not in names:
            names.append(m.group(1))
        if m.group(2) not in styles:
            styles.append(m.group(2))
order = ["bars", "mirror", "scope", "radial", "noir"]
styles.sort(key=order.index)
S = [stats(o) for o in outs]


def med(vals):
    vals = [v for v in vals if v == v]
    return st.median(vals) if vals else float("nan")


print(f"Median of {len(outs)} run(s), {fps:.0f} fps\n")
print(
    "| style | candidate | CPU playing (%) | frame mean / p95 (ms) | jitter p95 / p99 (ms) "
    "| jerk mean / p95 (x1000) | wake-ups/s playing / silent | CPU silent (%) |"
)
print("|---|---|---|---|---|---|---|---|")
for s in styles:
    for n in names:
        R = [one(o, n, s) for o in outs]
        R = [r for r in R if r]
        g = lambda k: med([r[k] for r in R])
        c = lambda k, tag: med([x.get(tag, {}).get(k, float("nan")) for x in S])
        print(
            f"| {s} | {n} | {c('cpu', f'{n}-{s}'):.1f} | {g('frame_mean'):.2f} / {g('frame_p95'):.2f} "
            f"| {g('jit95'):.2f} / {g('jit99'):.2f} | {g('jerk_mean'):.2f} / {g('jerk_p95'):.2f} "
            f"| {c('wakeups', f'{n}-{s}'):.0f} / {c('wakeups', f'{n}-{s}-quiet'):.1f} "
            f"| {c('cpu', f'{n}-{s}-quiet'):.2f} |"
        )
