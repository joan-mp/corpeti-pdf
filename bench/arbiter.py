#!/usr/bin/env python3
"""Third opinion on the pages bench/corpus.py reports as different.

Renders them with Ghostscript as well and lists those where poppler and
Ghostscript agree with each other more than with us.

usage: arbiter.py DIR WORK [--sheet OUT.png] [--all]
"""
import argparse, concurrent.futures as cf, os, subprocess
import numpy as np
from PIL import Image, ImageDraw

def load(p, size=None):
    im = Image.open(p).convert('RGB')
    return im.resize(size) if size and im.size != size else im

def bad(a, b):
    f = lambda im: np.asarray(im.resize((max(1, im.width // 4), max(1, im.height // 4)), Image.BOX), dtype=float)
    return float((np.abs(f(a) - f(b)).max(2) > 40).mean() * 100)

def one(a, name):
    pdf, w = f'{a.dir}/{name.replace("__", "/")}.pdf', f'{a.work}/{name}'
    gs = w + '_gs.ppm'
    if not os.path.exists(gs):
        size = Image.open(w + '_ref.ppm').size
        try:
            subprocess.run(['gs', '-q', '-dSAFER', '-dBATCH', '-dNOPAUSE', '-dFirstPage=1', '-dLastPage=1', '-sDEVICE=ppmraw', '-dUseCropBox', '-dPDFFitPage',
                            f'-g{size[0]}x{size[1]}', '-dTextAlphaBits=4', '-dGraphicsAlphaBits=4', f'-sOutputFile={gs}', pdf], capture_output=True, timeout=30)
        except subprocess.TimeoutExpired:
            pass
    if not os.path.exists(gs):
        return None
    r = load(w + '_ref.ppm')
    o, g = load(w + '.ppm', r.size), load(gs, r.size)
    return name, bad(o, r), bad(o, g), bad(r, g)

def main():
    p = argparse.ArgumentParser()
    p.add_argument('dir'); p.add_argument('work'); p.add_argument('--sheet'); p.add_argument('--all', action='store_true')
    a = p.parse_args()
    names = [l.split()[4] for l in open(a.work + '/report.txt') if l.startswith('DIFF')]
    with cf.ThreadPoolExecutor(10) as ex:
        rows = [r for r in ex.map(lambda n: one(a, n), names) if r]
    # How much worse we are than the two are between themselves.
    rows.sort(key=lambda r: r[3] - min(r[1], r[2]))
    alone = [r for r in rows if a.all or r[3] < 0.6 * min(r[1], r[2])]
    print(len(rows), 'compared;', len(alone), 'where the other two agree against us')
    for n, op, og, pg in alone:
        print(f'{n}: poppler {op:.1f} gs {og:.1f}, between them {pg:.1f}')
    if a.sheet:
        cols, cw, ch = 5, 370, 190
        for page in range(0, len(alone), 30):
            part = alone[page:page + 30]
            im = Image.new('RGB', (cols * cw, (len(part) + cols - 1) // cols * ch), (90, 90, 120))
            d = ImageDraw.Draw(im)
            for i, r in enumerate(part):
                x, y = i % cols * cw, i // cols * ch
                for k, s in enumerate(('.ppm', '_ref.ppm', '_gs.ppm')):
                    t = load(a.work + '/' + r[0] + s); t.thumbnail((120, 174)); im.paste(t, (x + k * 122, y + 14))
                d.text((x + 2, y + 1), r[0][:55], fill=(255, 255, 0))
            im.save(a.sheet.replace('.png', f'{page // 30}.png'))

main()
