#!/usr/bin/env python3
"""Where each file's time goes: wall, CPU, cores in use, cycles, instructions per cycle.

usage: limits.py [--bin B] [--runs N] [--side PX] FILE[:PAGE]..."""
import argparse, os, re, statistics as st, subprocess, tempfile
a = argparse.ArgumentParser()
a.add_argument("files", nargs="+"); a.add_argument("--bin", default="target/release/corpeti")
a.add_argument("--runs", type=int, default=3); a.add_argument("--side", default="1000")
a = a.parse_args()
EV = "task-clock,cycles:u,instructions:u,cycles:k,page-faults"
print(f"{'':28} {'wall ms':>8} {'cpu ms':>8} {'cores':>5} {'Mcyc u':>8} {'Mcyc k':>7} {'IPC':>5} {'GHz':>5} {'faults':>7}")
for f in a.files:
    path, _, page = f.partition(":")
    rows = []
    with tempfile.TemporaryDirectory() as d:
        for _ in range(a.runs):
            r = subprocess.run(["perf", "stat", "-x", ";", "-e", EV, "-o", d + "/s", a.bin, "render", path, page or "1", d + "/o.ppm", a.side],
                               capture_output=True, text=True, timeout=60, env=dict(os.environ, LC_ALL="C"))
            m = re.search(r"in ([\d.]+) ms", r.stdout + r.stderr)
            v = {}
            for l in open(d + "/s"):
                p = l.split(";")
                if len(p) > 3:
                    v[p[2]] = float(p[0]) if p[0][:1].isdigit() else 0.0
            k = {n.split(":")[0] + (":k" if n.endswith(":k") else ""): x for n, x in v.items()}
            rows.append([float(m[1]) if m else float("nan"), k["task-clock"], k["cycles"], k["instructions"], k["cycles:k"], k["page-faults"]])
    w, c, cy, i, ck, pf = (st.median(x) for x in zip(*rows))
    print(f"{os.path.basename(path)[:-4] + (':' + page if page else ''):28} {w:8.1f} {c:8.1f} {c / w:5.1f} {cy / 1e6:8.0f} {ck / 1e6:7.0f} {i / max(cy, 1):5.2f} {(cy + ck) / c / 1e6:5.2f} {pf:7.0f}", flush=True)
