# bench.py OUT FPS: the report of tools/bench.sh.
import os, sys, statistics as st
out, fps = sys.argv[1], float(sys.argv[2])
period = 1e9 / fps
def frames(path):
    rows = []
    for line in open(path):
        p = line.split()
        if len(p) >= 2:
            # arrival (window: picture) time, capture time, silent, tallest bar
            rows.append((int(p[0]), int(p[1]), float(p[3]) if len(p) > 3 else None))
    return rows
def pct(v, q):
    v = sorted(v)
    return v[min(len(v) - 1, int(q * len(v)))] if v else float("nan")
def jitter(rows):
    t = [r[0] for r in rows]
    iv = [b - a for a, b in zip(t, t[1:])]
    # Skip the first second (start-up).
    iv = iv[int(fps):]
    dev = [abs(x - period) / 1e6 for x in iv]
    return pct(dev, .5), pct(dev, .95), pct(dev, .99), len(iv), (max(iv) / 1e6 if iv else 0)
def latency(cand, pat):
    onsets = [int(x) for x in open(f"{out}/{cand}-{pat}.onsets") if x.strip()]
    rows = frames(f"{out}/{cand}-{pat}.frames")
    lat = []
    for o in onsets:
        seg = [r for r in rows if o - 50e6 <= r[0] <= o + 300e6]
        before = [r[2] for r in rows if o - 400e6 <= r[0] < o]
        on = [r[2] for r in rows if o + 150e6 <= r[0] <= o + 290e6]
        if not on:
            continue
        # From silence there may be no frame before the tone at all.
        lo, hi = (st.median(before) if before else 0.0), st.median(on)
        if hi - lo < 0.1:
            continue
        thr = lo + 0.5 * (hi - lo)
        first = next((r[0] for r in seg if r[0] >= o and r[2] >= thr), None)
        if first is not None:
            lat.append((first - o) / 1e6)
    return lat
stats = {}
for line in open(f"{out}/stats.txt"):
    p = line.split()
    stats[p[0]] = dict(kv.split("=") for kv in p[1:])
print(f"NIRUAUVI vs CAVA at {fps:.0f} fps (64 bands, stereo)\n")
print("| | CAVA | NIRUAUVI service | NIRUAUVI window (service + window) |")
print("|---|---|---|---|")
J = {c: jitter(frames(f"{out}/{c}-music.frames")) for c in ("cava", "auvi", "window")}
metrics = {}
def row(name, f):
    vals = [f(c) for c in ("cava", "auvi", "window")]
    metrics[name] = vals
    print(f"| {name} | " + " | ".join(vals) + " |")
row("frame interval deviation p50 / p95 / p99 (ms)", lambda c: "%.2f / %.2f / %.2f" % J[c][:3])
row("longest frame interval (ms)", lambda c: "%.1f" % J[c][4])
for pat in ("bursts", "cold"):
    L = {c: latency(c, pat) for c in ("cava", "auvi", "window")}
    row(f"audio to output latency, {pat}: median / max (ms)",
        lambda c: ("%.1f / %.1f (n=%d)" % (st.median(L[c]), max(L[c]), len(L[c]))) if L.get(c) else "n/a")
def s(c, pat, k):
    d = stats.get(f"{c}-{pat}", {})
    return d.get(k, "?")
def both(c, pat, k):
    if c != "window":
        return s(c, pat, k)
    a, b = stats.get(f"window-{pat}", {}), stats.get(f"daemon-{pat}", {})
    try:
        return "%.2f + %.2f" % (float(b[k]), float(a[k]))
    except (KeyError, ValueError):
        return "?"
row("CPU while playing (% of one core)", lambda c: both(c, "music", "cpu"))
row("wake-ups/s while playing", lambda c: both(c, "music", "wakeups"))
row("wake-ups/s in silence", lambda c: both(c, "silence", "wakeups"))
row("CPU in silence (%)", lambda c: both(c, "silence", "cpu"))
row("RSS (kB)", lambda c: both(c, "music", "rss"))
row("PSS (kB)", lambda c: both(c, "music", "pss"))

import json
json.dump(metrics, open(f"{out}/report.json", "w"), indent=1)
