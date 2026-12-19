#!/usr/bin/env python3
"""How far each case is from using the whole processor.

usage: parallel.py [NAME...]

Columns: seconds pinned to one fast core, and on all; the same without what a
blank page of that size costs; the speedup; instructions on all cores over
those on one (extra work); instructions per cycle on one core. The clocks of
all cores add up to 7.9 times one fast core here: more is only possible with
both threads of a core.
"""
import os, subprocess, sys, tempfile, time

BENCH = os.path.expanduser('~/projects/corpeti-bench/')
BIN = 'target/release/corpeti'
OUT = tempfile.mkdtemp()

def blank(size):
    p = f'{OUT}/blank.pdf'
    objs = [b'<</Type/Catalog/Pages 2 0 R>>', b'<</Type/Pages/Kids[3 0 R]/Count 1>>', b'<</Type/Page/Parent 2 0 R/MediaBox[0 0 600 600]>>']
    d, at = b'%PDF-1.4\n', []
    for i, o in enumerate(objs):
        at.append(len(d)); d += b'%d 0 obj%s endobj\n' % (i + 1, o)
    x = len(d)
    d += b'xref\n0 4\n0000000000 65535 f \n' + b''.join(b'%010d 00000 n \n' % a for a in at) + b'trailer<</Size 4/Root 1 0 R>>\nstartxref\n%d\n%%%%EOF' % x
    open(p, 'wb').write(d)
    return p, 1, size

def run(case, cpus, runs):
    f, page, size = case
    best = None
    for _ in range(runs):
        t = time.perf_counter()
        r = subprocess.run(['taskset', '-c', cpus, 'perf', 'stat', '-x,', '-e', 'cycles:u,instructions:u', BIN, 'render', f, str(page), f'{OUT}/x.ppm', str(size)],
                           env=dict(os.environ, LC_ALL='C'), capture_output=True, text=True)
        t = time.perf_counter() - t
        n = [float(l.split(',')[0]) for l in r.stderr.splitlines() if ':u' in l and l[0].isdigit()]
        if best is None or t < best[0]:
            best = (t, *n)
    return best

cases = {'blank1000': blank(1000), 'blank2000': blank(2000)}
for n, p in (('abismo', 1), ('malla', 1), ('infinito', 1), ('guiones', 1), ('ovillo', 1), ('babel', 1), ('babel:2', 2), ('gigapixel', 1), ('oraculo', 1), ('fractal', 1), ('firmamento', 1), ('enigma', 1), ('cebolla', 1)):
    cases[n] = (f'{BENCH}arena-out/singularidad_{n.split(":")[0]}.pdf', p, 1000)
for n in sorted(os.listdir(BENCH + 'maps')):
    if os.path.isdir(f'{BENCH}maps/{n}'):
        cases[n] = (f'{BENCH}maps/{n}/{n}.pdf', 1, 2000)

fixed = {}
every = f'0-{os.cpu_count() - 1}'
print(f"{'case':21}{'1 core':>8}{'all':>8}{'net 1':>8}{'net all':>8}{'speedup':>8}{'work':>6}{'ipc':>6}")
for n, c in cases.items():
    if sys.argv[1:] and n not in sys.argv[1:] and not n.startswith('blank'):
        continue
    one, many = run(c, '0', 2), run(c, every, 5)
    if n.startswith('blank'):
        fixed[c[2]] = (one[0], many[0])
    f = fixed[c[2]]
    a, b = max(one[0] - f[0], 1e-4), max(many[0] - f[1], 1e-4)
    print(f'{n:21}{one[0]:8.3f}{many[0]:8.3f}{a:8.3f}{b:8.3f}{a / b:8.1f}{many[2] / one[2]:6.2f}{one[2] / one[1]:6.2f}', flush=True)
