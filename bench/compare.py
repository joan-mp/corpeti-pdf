#!/usr/bin/env python3
"""Render pages with corpeti and pdftoppm and report mean absolute difference.

usage: compare.py OUTDIR PDF[:PAGES] ...   (PAGES like 1,3,5 ; default 1)
"""
import os, subprocess, sys, time
import numpy as np
from PIL import Image

EXE = os.environ.get('CORPETI') or os.path.join(os.path.dirname(__file__), '..', 'target', 'release', 'corpeti')

def read_ppm(p):
    return np.asarray(Image.open(p).convert('RGB'), dtype=np.int16)

def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    rows = []
    for spec in sys.argv[2:]:
        path, _, pages = spec.partition(':')
        pages = [int(x) for x in pages.split(',')] if pages else [1]
        base = os.path.splitext(os.path.basename(path))[0]
        for pg in pages:
            ours = os.path.join(out, f'{base}_p{pg}.ppm')
            t = time.time()
            r = subprocess.run([EXE, 'render', path, str(pg), ours, '1000'], capture_output=True, text=True, timeout=300)
            ours_t = time.time() - t
            if r.returncode != 0 or not os.path.exists(ours):
                rows.append((base, pg, None, ours_t, 0, (r.stderr or '').strip().splitlines()[-1:] ))
                continue
            a = read_ppm(ours)
            h, w = a.shape[:2]
            ref = os.path.join(out, f'{base}_p{pg}_ref')
            t = time.time()
            subprocess.run(['pdftoppm', '-f', str(pg), '-l', str(pg), '-singlefile', '-cropbox', '-scale-to', str(max(w, h)),
                            path, ref], capture_output=True, timeout=300)
            ref_t = time.time() - t
            if not os.path.exists(ref + '.ppm'):
                rows.append((base, pg, None, ours_t, ref_t, ['no ref']))
                continue
            b = read_ppm(ref + '.ppm')
            if abs(a.shape[0] - b.shape[0]) <= 1 and abs(a.shape[1] - b.shape[1]) <= 1:
                hh, ww = min(a.shape[0], b.shape[0]), min(a.shape[1], b.shape[1])
                a, b = a[:hh, :ww], b[:hh, :ww]
            if a.shape != b.shape:
                rows.append((base, pg, None, ours_t, ref_t, [f'shape {a.shape} vs {b.shape}']))
                continue
            d = np.abs(a - b).mean()
            Image.fromarray(np.concatenate([a, b], 1).astype(np.uint8)).save(os.path.join(out, f'{base}_p{pg}_cmp.png'))
            rows.append((base, pg, d, ours_t, ref_t, []))
    for base, pg, d, ot, rt, err in rows:
        ds = f'{d:7.3f}' if d is not None else '   FAIL'
        print(f'{ds}  ours {ot*1e3:8.1f} ms  poppler {rt*1e3:8.1f} ms  {base} p{pg} {" ".join(err)}')

main()
