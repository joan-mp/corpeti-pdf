#!/usr/bin/env python3
"""Mean absolute difference of our arena renders against pdf-arena's numpy references.
usage: arena_diff.py OUT_DIR REF_DIR"""
import os, sys
import numpy as np
from PIL import Image
out, ref = sys.argv[1], sys.argv[2]
for name in ['babel_p1', 'babel_p2', 'oraculo_p1', 'guiones_p1', 'ovillo_p1']:
    a, b = os.path.join(out, name + '.ppm'), os.path.join(ref, f'referencia_{name}.ppm')
    if not (os.path.exists(a) and os.path.exists(b)):
        print(f'{name:12} missing'); continue
    x = np.asarray(Image.open(a).convert('RGB'), np.int16); y = np.asarray(Image.open(b).convert('RGB'), np.int16)
    if x.shape != y.shape:
        print(f'{name:12} shape {x.shape} vs {y.shape}'); continue
    d = np.abs(x - y)
    print(f'{name:12} mean {d.mean():7.3f}  p99 {np.percentile(d, 99):5.0f}')
    Image.fromarray(np.concatenate([x, y], 1).astype(np.uint8)).save(os.path.join(out, name + '_vs_ref.png'))
