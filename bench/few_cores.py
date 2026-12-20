#!/usr/bin/env python3
"""Pages drawn with one core and with two must come to an end, and look as they
do with all. With few threads, one that waits for work only it could do hangs.

usage: few_cores.py BINARY [FILE...]      all maps and the corpus if none given
"""
import glob, os, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor

BENCH = os.path.expanduser('~/projects/corpeti-bench/')
BIN, W = os.path.realpath(sys.argv[1]), tempfile.mkdtemp()
files = sys.argv[2:] or sorted(glob.glob(BENCH + 'maps/*/*.pdf') + glob.glob(BENCH + 'corpus/**/*.pdf', recursive=True))
cpus = os.cpu_count()

def draw(f, cores, name):
    out = f'{W}/{name}.ppm'
    try:
        subprocess.run(['taskset', '-c', cores, BIN, 'render', f, '1', out, '1000'], capture_output=True, timeout=90)
    except subprocess.TimeoutExpired:
        return 'HANGS'
    if not os.path.exists(out):
        return None
    d = open(out, 'rb').read()
    os.remove(out)
    return d

def one(x):
    i, f = x
    c = i % (cpus - 1)
    got = {k: draw(f, v, f'{i}{k}') for k, v in (('all', f'0-{cpus - 1}'), ('one', f'{c}'), ('two', f'{c}-{c + 1}'))}
    return [f'{k} {"HANGS" if got[k] == "HANGS" else "differs"}: {f}' for k in ('all', 'one', 'two') if got[k] == 'HANGS' or got[k] != got['all']]

with ThreadPoolExecutor(cpus // 2) as e:
    bad = [l for r in e.map(one, enumerate(files)) for l in r]
print(*bad, sep='\n')
print(f'few cores: {len(files)} files, {len(bad)} wrong')
sys.exit(bool(bad))
