#!/usr/bin/env python3
"""Run the synthetic stress PDFs through corpeti, poppler and Ghostscript.

usage: synth_run.py SYNTH_DIR OUT_DIR [case ...] [--side PX] [--timeout S]

For every synth_<case>.pdf: page 1 (meshes: all four pages) is rendered at
SIDE px on the long side by each engine; wall time and peak RSS come from
/usr/bin/time. Mean absolute differences are reported pairwise, and a
side-by-side PNG (corpeti | poppler | gs) is saved per page.
"""
import os
import subprocess
import sys
import time

import numpy as np
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
EXE = os.path.join(HERE, "..", "target", "release", "corpeti")
PAGES = {"meshes": [1, 2, 3, 4]}


def timed(cmd, timeout):
    t = time.time()
    try:
        r = subprocess.run(["/usr/bin/time", "-f", "%M"] + cmd, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return None, time.time() - t, 0, "timeout"
    rss = 0
    lines = r.stderr.strip().splitlines()
    if lines and lines[-1].strip().isdigit():
        rss = int(lines[-1])
        lines = lines[:-1]
    err = "" if r.returncode == 0 else (lines[-1] if lines else f"exit {r.returncode}")
    return r, time.time() - t, rss, err


def load(path):
    try:
        return np.asarray(Image.open(path).convert("RGB"), dtype=np.int16)
    except Exception:
        return None


def diff(a, b):
    if a is None or b is None:
        return None
    h, w = min(a.shape[0], b.shape[0]), min(a.shape[1], b.shape[1])
    if abs(a.shape[0] - b.shape[0]) > 2 or abs(a.shape[1] - b.shape[1]) > 2:
        return None
    return float(np.abs(a[:h, :w] - b[:h, :w]).mean())


def main():
    args = sys.argv[1:]
    side, timeout = 1000, 300
    if "--side" in args:
        i = args.index("--side"); side = int(args[i + 1]); del args[i:i + 2]
    if "--timeout" in args:
        i = args.index("--timeout"); timeout = int(args[i + 1]); del args[i:i + 2]
    src, out = args[0], args[1]
    os.makedirs(out, exist_ok=True)
    cases = args[2:] or sorted(f[6:-4] for f in os.listdir(src) if f.startswith("synth_") and f.endswith(".pdf"))
    print(f"{'case':<14}{'pg':>3}  {'corpeti':>18}  {'poppler':>18}  {'gs':>18}   diff c-p   c-g   p-g")
    for case in cases:
        pdf = os.path.join(src, f"synth_{case}.pdf")
        for pg in PAGES.get(case, [1]):
            base = os.path.join(out, f"{case}_p{pg}")
            res = {}
            r, t, rss, err = timed([EXE, "render", pdf, str(pg), base + "_c.ppm", str(side)], timeout)
            res["c"] = (t, rss, err, base + "_c.ppm")
            r, t, rss, err = timed(["pdftoppm", "-f", str(pg), "-l", str(pg), "-singlefile", "-cropbox", "-scale-to", str(side), pdf, base + "_p"], timeout)
            res["p"] = (t, rss, err, base + "_p.ppm")
            # gs: resolution chosen from the page size reported by corpeti's info is not
            # available here; use pdftoppm's output size to pick a matching DPI.
            pimg = load(base + "_p.ppm")
            dpi = 72.0
            if pimg is not None:
                try:
                    info = subprocess.run(["pdfinfo", "-f", str(pg), "-l", str(pg), pdf], capture_output=True, text=True, timeout=60).stdout
                    for line in info.splitlines():
                        if line.startswith(f"Page    {pg} size:") or (line.startswith("Page size:") and pg == 1):
                            parts = line.split(":")[1].split()
                            wpt, hpt = float(parts[0]), float(parts[2])
                            dpi = side * 72.0 / max(wpt, hpt)
                except Exception:
                    pass
            r, t, rss, err = timed(["gs", "-q", "-dNOPAUSE", "-dBATCH", "-dSAFER", "-sDEVICE=ppmraw", f"-r{dpi:.4f}",
                                    f"-dFirstPage={pg}", f"-dLastPage={pg}", "-dTextAlphaBits=4", "-dGraphicsAlphaBits=4",
                                    f"-sOutputFile={base}_g.ppm", pdf], timeout)
            res["g"] = (t, rss, err, base + "_g.ppm")
            imgs = {k: (load(v[3]) if not v[2] else None) for k, v in res.items()}

            def cell(k):
                t, rss, err, _ = res[k]
                if err:
                    return f"{'ERR ' + err[:13]:>18}"
                return f"{t:6.2f}s {rss / 1024:7.0f}MB"
            fmt = lambda d: f"{d:6.2f}" if d is not None else "     -"
            print(f"{case:<14}{pg:>3}  {cell('c')}  {cell('p')}  {cell('g')}   {fmt(diff(imgs['c'], imgs['p']))} {fmt(diff(imgs['c'], imgs['g']))} {fmt(diff(imgs['p'], imgs['g']))}", flush=True)
            # Side-by-side.
            tiles = [Image.fromarray(v.astype(np.uint8)) if v is not None else Image.new("RGB", (side, side), (255, 0, 255)) for v in imgs.values()]
            th = 400
            tiles = [t.resize((max(1, t.width * th // max(t.height, 1)), th)) for t in tiles]
            sbs = Image.new("RGB", (sum(t.width for t in tiles), th), "white")
            x = 0
            for t in tiles:
                sbs.paste(t, (x, 0)); x += t.width
            sbs.save(base + "_cmp.png")


if __name__ == "__main__":
    main()
