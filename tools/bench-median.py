# bench-median.py DIR...: the median of each number over several runs of
# tools/bench.sh (their report.json), as one Markdown table.
import json, re, statistics as st, sys
runs = [json.load(open(f"{d}/report.json")) for d in sys.argv[1:]]
num = re.compile(r"-?\d+(?:\.\d+)?")
print(f"Median of {len(runs)} runs.\n")
print("| | CAVA | NIRUAUVI service | NIRUAUVI window (service + window) |")
print("|---|---|---|---|")
for name in runs[0]:
    cells = []
    for col in range(3):
        texts = [r[name][col] for r in runs if name in r]
        parts = [num.findall(t) for t in texts]
        if not parts or not parts[0] or any(len(p) != len(parts[0]) for p in parts):
            cells.append(texts[0] if texts else "?")
            continue
        med = [st.median(float(p[i]) for p in parts) for i in range(len(parts[0]))]
        it = iter(med)
        cells.append(num.sub(lambda m: f"{next(it):g}" if "." not in m.group() else f"{next(it):.2f}", texts[0]))
    print(f"| {name} | " + " | ".join(cells) + " |")
