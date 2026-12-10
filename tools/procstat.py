# procstat.py PID SECONDS NAME: CPU %, wake-ups (context switches of all
# threads) per second, RSS and PSS (kB) of one process over SECONDS.
import os, sys, time
pid, secs, name = int(sys.argv[1]), float(sys.argv[2]), sys.argv[3]
hz = os.sysconf("SC_CLK_TCK")
def cpu():
    f = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
    return int(f[11]) + int(f[12])
def switches():
    n = 0
    for t in os.listdir(f"/proc/{pid}/task"):
        try:
            for line in open(f"/proc/{pid}/task/{t}/status"):
                if "ctxt_switches" in line:
                    n += int(line.split()[1])
        except OSError:
            pass
    return n
def mem():
    rss = pss = 0
    for line in open(f"/proc/{pid}/status"):
        if line.startswith("VmRSS"):
            rss = int(line.split()[1])
    try:
        for line in open(f"/proc/{pid}/smaps_rollup"):
            if line.startswith("Pss:"):
                pss = int(line.split()[1])
    except OSError:
        pass
    return rss, pss
try:
    c0, s0, t0 = cpu(), switches(), time.monotonic()
    time.sleep(secs)
    c1, s1, t1 = cpu(), switches(), time.monotonic()
    rss, pss = mem()
    dt = t1 - t0
    print(f"{name} cpu={100.0 * (c1 - c0) / hz / dt:.2f} wakeups={(s1 - s0) / dt:.1f} rss={rss} pss={pss}")
except (OSError, IndexError) as e:
    print(f"{name} error={e}")
