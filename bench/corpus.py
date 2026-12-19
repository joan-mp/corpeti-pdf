#!/usr/bin/env python3
"""Render page 1 of every PDF under a folder with corpeti and poppler.

Reports crashes, hangs, pages only one engine can draw, and pages that look
different. Differences are measured after shrinking 4x4, which hides
anti-aliasing and hinting but keeps missing or misplaced content.

usage: corpus.py DIR [--bin BINARY] [--work DIR] [--jobs N] [--only SUBSTRING]
References are kept in the work folder (default: DIR/../out) between runs.
"""
import argparse, collections, concurrent.futures as cf, glob, os, resource, subprocess, time
import numpy as np
from PIL import Image

SIDE, TIMEOUT, MEM = 600, 20, 12 << 30

def limits():
    resource.setrlimit(resource.RLIMIT_AS, (MEM, MEM))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))

def run(cmd, env=None):
    t = time.time()
    try:
        r = subprocess.run(cmd, capture_output=True, timeout=TIMEOUT, env=env, preexec_fn=limits)
        return r.returncode, r.stderr.decode('latin1').strip(), time.time() - t
    except subprocess.TimeoutExpired:
        return 'timeout', '', time.time() - t

def load(p):
    return np.asarray(Image.open(p).convert('RGB'), dtype=np.float32)

def small(a):
    h, w = a.shape[0] // 4 * 4, a.shape[1] // 4 * 4
    return a[:h, :w].reshape(h // 4, 4, w // 4, 4, 3).mean((1, 3))

def one(a, path):
    name = os.path.relpath(path, a.dir)[:-4].replace('/', '__')
    ours, ref = f'{a.work}/{name}.ppm', f'{a.work}/{name}_ref'
    if os.path.exists(ours):
        os.remove(ours)
    rc, err, t = run([a.bin, 'render', path, '1', ours, str(SIDE)], dict(os.environ, RAYON_NUM_THREADS='2'))
    if not os.path.exists(ref + '.ppm') and not os.path.exists(ref + '.none'):
        run(['pdftoppm', '-f', '1', '-l', '1', '-singlefile', '-cropbox', '-scale-to', str(SIDE), path, ref])
        if not os.path.exists(ref + '.ppm'):
            open(ref + '.none', 'w').close()
    theirs = os.path.exists(ref + '.ppm')
    if rc == 'timeout':
        return 'HANG', 0, t, name, ''
    if rc != 0 and (rc < 0 or 'panicked' in err):
        return 'CRASH', 0, t, name, ' '.join(err.split())[-160:]
    if rc != 0 or not os.path.exists(ours):
        return ('ONLY-POPPLER' if theirs else 'both-fail'), 0, t, name, ' '.join(err.split())[-120:]
    if not theirs:
        return 'only-ours', 0, t, name, ''
    x, y = load(ours), load(ref + '.ppm')
    if abs(x.shape[0] - y.shape[0]) > 2 or abs(x.shape[1] - y.shape[1]) > 2:
        return 'SIZE', 0, t, name, f'{x.shape[1]}x{x.shape[0]} vs {y.shape[1]}x{y.shape[0]}'
    h, w = min(x.shape[0], y.shape[0]), min(x.shape[1], y.shape[1])
    if h < 4 or w < 4:
        return 'ok', 0, t, name, ''
    d = np.abs(small(x[:h, :w]) - small(y[:h, :w])).max(2)
    bad = float((d > 40).mean() * 100)
    return ('DIFF' if bad > 1 else 'ok'), bad, t, name, f'mean {d.mean():.2f}'

def main():
    p = argparse.ArgumentParser()
    p.add_argument('dir')
    p.add_argument('--bin', default='target/fast/corpeti')
    p.add_argument('--work')
    p.add_argument('--jobs', type=int, default=8)
    p.add_argument('--only', default='')
    a = p.parse_args()
    a.bin, a.dir = os.path.abspath(a.bin), os.path.abspath(a.dir)
    a.work = os.path.abspath(a.work or os.path.join(a.dir, '..', 'out'))
    os.makedirs(a.work, exist_ok=True)
    files = sorted(f for f in glob.glob(a.dir + '/**/*.pdf', recursive=True) if a.only in f)
    with cf.ThreadPoolExecutor(a.jobs) as ex:
        rows = list(ex.map(lambda f: one(a, f), files))
    order = ['CRASH', 'HANG', 'ONLY-POPPLER', 'SIZE', 'DIFF', 'only-ours', 'both-fail', 'ok']
    rows.sort(key=lambda r: (order.index(r[0]), -r[1]))
    with open(a.work + '/report.txt', 'w') as f:
        for k, bad, t, name, note in rows:
            f.write(f'{k:13} {bad:6.2f}%  {t*1e3:7.0f} ms  {name}  {note}\n')
    count = collections.Counter(r[0] for r in rows)
    print(len(rows), 'files:', ', '.join(f'{k} {count[k]}' for k in order if count[k]))
    ts = sorted(r[2] for r in rows)
    print(f'our time per file: median {ts[len(ts)//2]*1e3:.0f} ms, 99% {ts[len(ts)*99//100]*1e3:.0f} ms, worst {ts[-1]*1e3:.0f} ms')
    print('full list in', a.work + '/report.txt')

main()
