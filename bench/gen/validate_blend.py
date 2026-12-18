#!/usr/bin/env python3
"""Ground-truth check for transparency: blend modes, group isolation,
knockout and luminosity soft masks, against the formulas of PDF 32000-1
section 11.3-11.6, on flat-colour pages sampled away from edges.

usage: validate_blend.py <corpeti-binary> <workdir>
"""
import math
import os
import subprocess
import sys

import numpy as np
from PIL import Image

sys.path.insert(0, os.path.dirname(__file__))
from synth import PDF, page_tree  # noqa: E402

BLENDS = ["Normal", "Multiply", "Screen", "Overlay", "Darken", "Lighten", "ColorDodge", "ColorBurn", "HardLight",
          "SoftLight", "Difference", "Exclusion", "Hue", "Saturation", "Color", "Luminosity"]


def sep(mode, b, s):
    if mode == "Normal":
        return s
    if mode == "Multiply":
        return b * s
    if mode == "Screen":
        return b + s - b * s
    if mode == "Overlay":
        return sep("HardLight", s, b)
    if mode == "Darken":
        return min(b, s)
    if mode == "Lighten":
        return max(b, s)
    if mode == "ColorDodge":
        return 0.0 if b == 0 else (1.0 if s >= 1 else min(1.0, b / (1 - s)))
    if mode == "ColorBurn":
        return 1.0 if b == 1 else (0.0 if s <= 0 else 1 - min(1.0, (1 - b) / s))
    if mode == "HardLight":
        return b * 2 * s if s <= 0.5 else sep("Screen", b, 2 * s - 1)
    if mode == "SoftLight":
        if s <= 0.5:
            return b - (1 - 2 * s) * b * (1 - b)
        d = ((16 * b - 12) * b + 4) * b if b <= 0.25 else math.sqrt(b)
        return b + (2 * s - 1) * (d - b)
    if mode == "Difference":
        return abs(b - s)
    if mode == "Exclusion":
        return b + s - 2 * b * s
    raise ValueError(mode)


def lum(c):
    return 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]


def clip_color(c):
    l, n, x = lum(c), min(c), max(c)
    if n < 0:
        c = [l + (v - l) * l / (l - n) for v in c]
    if x > 1:
        c = [l + (v - l) * (1 - l) / (x - l) for v in c]
    return c


def set_lum(c, l):
    d = l - lum(c)
    return clip_color([v + d for v in c])


def sat(c):
    return max(c) - min(c)


def set_sat(c, s):
    idx = sorted(range(3), key=lambda i: c[i])
    mn, md, mx = idx
    out = [0.0] * 3
    if c[mx] > c[mn]:
        out[md] = (c[md] - c[mn]) * s / (c[mx] - c[mn])
        out[mx] = s
    return out


def blend(mode, b, s):
    if mode == "Hue":
        return set_lum(set_sat(s, sat(b)), lum(b))
    if mode == "Saturation":
        return set_lum(set_sat(b, sat(s)), lum(b))
    if mode == "Color":
        return set_lum(s, lum(b))
    if mode == "Luminosity":
        return set_lum(b, lum(s))
    return [sep(mode, x, y) for x, y in zip(b, s)]


def over(b, s, a, mode="Normal"):
    """Source with alpha a over an opaque backdrop."""
    m = blend(mode, b, s)
    return [(1 - a) * x + a * y for x, y in zip(b, m)]


def rg(c):
    return " ".join(f"{v:.4f}" for v in c) + " rg"


WHITE = [1.0, 1.0, 1.0]
PAIRS = [([0.2, 0.5, 0.8], [0.9, 0.3, 0.6]), ([0.7, 0.1, 0.4], [0.2, 0.8, 0.45])]


def build(path):
    """Returns per page a list of (name, (x, y) in points from top-left, expected rgb)."""
    p = PDF(path)
    cat, pages = p.alloc(), p.alloc()
    kids, checks = [], []

    def page(content, res, chk):
        pg, c, r = p.alloc(), p.alloc(), p.alloc()
        p.obj(r, res)
        p.stream(c, "", content)
        p.obj(pg, f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 100 100] /Contents {c} 0 R /Resources {r} 0 R >>")
        kids.append(pg)
        checks.append(chk)

    # 1. Blend modes, two colour pairs (top/bottom), alpha 1 (left) and 0.6 (right... drawn over right half).
    for mode in BLENDS:
        g1, g2 = p.alloc(), p.alloc()
        p.obj(g1, f"<< /Type /ExtGState /BM /{mode} /ca 1 >>")
        p.obj(g2, f"<< /Type /ExtGState /BM /{mode} /ca 0.6 >>")
        (b1, s1), (b2, s2) = PAIRS
        content = (f"{rg(b1)} 0 50 100 50 re f {rg(b2)} 0 0 100 50 re f\n"
                   f"q /A gs {rg(s1)} 0 50 50 50 re f {rg(s2)} 0 0 50 50 re f Q\n"
                   f"q /B gs {rg(s1)} 50 50 50 50 re f {rg(s2)} 50 0 50 50 re f Q")
        page(content, f"<< /ExtGState << /A {g1} 0 R /B {g2} 0 R >> >>", [
            (f"{mode} a=1 pair1", (25, 25), over(b1, s1, 1.0, mode)),
            (f"{mode} a=1 pair2", (25, 75), over(b2, s2, 1.0, mode)),
            (f"{mode} a=.6 pair1", (75, 25), over(b1, s1, 0.6, mode)),
            (f"{mode} a=.6 pair2", (75, 75), over(b2, s2, 0.6, mode)),
        ])

    # 2. Isolated vs non-isolated group. Page backdrop BG; inside the group, A
    # (Normal) on the left half, then B with Multiply over the whole square.
    BG, A, B = [0.3, 0.6, 0.9], [0.9, 0.9, 0.2], [0.5, 0.7, 0.6]
    for iso in (False, True):
        f, gm = p.alloc(), p.alloc()
        p.obj(gm, "<< /Type /ExtGState /BM /Multiply >>")
        p.stream(f, f"/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /I {'true' if iso else 'false'} >> "
                    f"/Resources << /ExtGState << /M {gm} 0 R >> >>",
                 f"{rg(A)} 0 0 50 100 re f /M gs {rg(B)} 0 0 100 100 re f")
        right = blend("Multiply", BG, B) if not iso else B
        page(f"{rg(BG)} 0 0 100 100 re f /F Do", f"<< /XObject << /F {f} 0 R >> >>", [
            (f"{'isolated' if iso else 'non-isolated'} A*B", (25, 50), blend("Multiply", A, B)),
            (f"{'isolated' if iso else 'non-isolated'} B only", (75, 50), right),
        ])

    # 3. Knockout vs not: isolated group, A then B at ca 0.5, overlapping in the middle.
    for ko in (False, True):
        f, gh = p.alloc(), p.alloc()
        p.obj(gh, "<< /Type /ExtGState /ca 0.5 >>")
        p.stream(f, f"/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /I true /K {'true' if ko else 'false'} >> "
                    f"/Resources << /ExtGState << /H {gh} 0 R >> >>",
                 f"/H gs {rg(A)} 0 0 70 100 re f {rg(B)} 30 0 70 100 re f")
        if ko:
            mid = over(WHITE, B, 0.5)
        else:
            # Group: A at .5, then B at .5 over it: alpha .75, colour (B*.5 + A*.25)/.75
            ag = 0.75
            cg = [(0.5 * bb + 0.25 * aa) / ag for aa, bb in zip(A, B)]
            mid = over(WHITE, cg, ag)
        page(f"/F Do", f"<< /XObject << /F {f} 0 R >> >>", [
            (f"{'knockout' if ko else 'non-knockout'} A only", (15, 50), over(WHITE, A, 0.5)),
            (f"{'knockout' if ko else 'non-knockout'} overlap", (50, 50), mid),
            (f"{'knockout' if ko else 'non-knockout'} B only", (85, 50), over(WHITE, B, 0.5)),
        ])

    # 4. Luminosity soft mask: mask group paints grey 0.25 on the left half;
    # the right half shows the backdrop colour BC.
    for bc in (0.0, 1.0, 0.6):
        mf, g = p.alloc(), p.alloc()
        p.stream(mf, "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /CS /DeviceRGB >>",
                 "0.25 0.25 0.25 rg 0 0 50 100 re f")
        p.obj(g, f"<< /Type /ExtGState /SMask << /S /Luminosity /G {mf} 0 R /BC [{bc} {bc} {bc}] >> >>")
        red = [0.9, 0.1, 0.1]
        page(f"q /S gs {rg(red)} 0 0 100 100 re f Q", f"<< /ExtGState << /S {g} 0 R >> >>", [
            (f"smask BC={bc} grey .25", (25, 50), over(WHITE, red, 0.25)),
            (f"smask BC={bc} backdrop", (75, 50), over(WHITE, red, bc)),
        ])

    p.obj(cat, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    page_tree(p, pages, kids)
    p.close(cat)
    return checks


def sample(img, xy):
    x, y = xy
    return img[y - 3:y + 4, x - 3:x + 4].reshape(-1, 3).mean(0)


def main():
    corpeti, work = sys.argv[1], sys.argv[2]
    os.makedirs(work, exist_ok=True)
    pdf = os.path.join(work, "blend.pdf")
    checks = build(pdf)
    engines = {}
    for i in range(len(checks)):
        pg = i + 1
        c = os.path.join(work, f"c{pg}.ppm")
        subprocess.run([corpeti, "render", pdf, str(pg), c, "100"], capture_output=True)
        pp = os.path.join(work, f"p{pg}")
        subprocess.run(["pdftoppm", "-r", "72", "-f", str(pg), "-l", str(pg), "-singlefile", pdf, pp], capture_output=True)
        g = os.path.join(work, f"g{pg}.ppm")
        subprocess.run(["gs", "-q", "-dNOPAUSE", "-dBATCH", "-sDEVICE=ppmraw", "-r72", f"-dFirstPage={pg}", f"-dLastPage={pg}",
                        f"-sOutputFile={g}", pdf], capture_output=True)
        for eng, path in (("corpeti", c), ("poppler", pp + ".ppm"), ("gs", g)):
            try:
                engines.setdefault(eng, {})[pg] = np.asarray(Image.open(path).convert("RGB")).astype(float)
            except Exception:
                pass
    names = list(engines)
    print(f"{'check':34}{'expected':>16}" + "".join(f"{n:>10}" for n in names))
    worst = {n: 0.0 for n in names}
    fails = {n: 0 for n in names}
    for i, chk in enumerate(checks):
        for name, xy, exp in chk:
            e = np.array(exp) * 255
            row = f"{name:34}{' '.join(f'{v:4.0f}' for v in e):>16}"
            for n in names:
                img = engines[n].get(i + 1)
                if img is None:
                    row += f"{'ERR':>10}"
                    fails[n] += 1
                    continue
                err = float(np.abs(sample(img, xy) - e).max())
                worst[n] = max(worst[n], err)
                fails[n] += err > 3
                row += f"{err:10.1f}{'*' if err > 3 else ' '}"[:-1] + ("*" if err > 3 else " ")
            print(row)
    print("\nmax channel error (0-255) / checks off by more than 3:")
    for n in names:
        print(f"  {n:8} {worst[n]:6.1f}  {fails[n]}")


if __name__ == "__main__":
    main()
