#!/usr/bin/env python3
"""Ground-truth check for the image codecs used by synth.py's images case.

Writes one image per page at native size (page in points == image in
pixels), renders each page at 72 dpi with corpeti and poppler, and compares
both against the generator's own pixels (JBIG2) or PIL's decode of the same
bytes (JPEG, JPX). Engines are judged against the truth, not each other.

usage: validate_images.py <corpeti-binary> <workdir> [n-per-codec]
"""
import io
import os
import random
import subprocess
import sys

import numpy as np
from PIL import Image

sys.path.insert(0, os.path.dirname(__file__))
from synth import PDF, jbig2_generic, noise_image, page_tree  # noqa: E402


def build(path, n, seed=7):
    rng = random.Random(seed)
    p = PDF(path)
    cat, pages = p.alloc(), p.alloc()
    kids, truth = [], []
    for i in range(3 * n):
        kind = i % 3
        w, h = rng.randint(24, 72), rng.randint(24, 72)
        im, page, cont, res = p.alloc(), p.alloc(), p.alloc(), p.alloc()
        if kind == 0:
            arr = noise_image(rng, w, h)
            b = io.BytesIO()
            Image.fromarray(arr).save(b, "JPEG", quality=rng.randint(40, 90))
            data = b.getvalue()
            p.stream(im, f"/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode", data, compress=False)
            truth.append(("jpeg", np.asarray(Image.open(io.BytesIO(data)).convert("RGB"))))
        elif kind == 1:
            arr = noise_image(rng, w, h)
            b = io.BytesIO()
            Image.fromarray(arr).save(b, "JPEG2000", quality_mode="rates", quality_layers=[rng.choice([10, 20, 40])])
            data = b.getvalue()
            p.stream(im, f"/Type /XObject /Subtype /Image /Width {w} /Height {h} /Filter /JPXDecode", data, compress=False)
            truth.append(("jpx", np.asarray(Image.open(io.BytesIO(data)).convert("RGB"))))
        else:
            g = np.random.default_rng(rng.randrange(1 << 30))
            y, x = np.mgrid[0:h, 0:w]
            bits = ((np.sin(x * g.uniform(0.1, 0.6)) + np.cos(y * g.uniform(0.1, 0.6)) + g.uniform(-0.5, 0.5, (h, w))) > 0.3).astype(np.int32)
            p.stream(im, f"/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode", jbig2_generic(bits), compress=False)
            # JBIG2: 1 = black.
            g8 = np.where(bits == 1, 0, 255).astype(np.uint8)
            truth.append(("jbig2", np.stack([g8] * 3, -1)))
        p.obj(res, f"<< /XObject << /I {im} 0 R >> >>")
        p.stream(cont, "", f"q {w} 0 0 {h} 0 0 cm /I Do Q")
        p.obj(page, f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 {w} {h}] /Contents {cont} 0 R /Resources {res} 0 R >>")
        kids.append(page)
    p.obj(cat, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    page_tree(p, pages, kids)
    p.close(cat)
    return truth


def load(path):
    try:
        return np.asarray(Image.open(path).convert("RGB")).astype(np.int32)
    except Exception:
        return None


def main():
    corpeti, work = sys.argv[1], sys.argv[2]
    n = int(sys.argv[3]) if len(sys.argv) > 3 else 20
    os.makedirs(work, exist_ok=True)
    pdf = os.path.join(work, "codecs.pdf")
    truth = build(pdf, n)
    stats = {}
    for i, (kind, t) in enumerate(truth):
        pg = i + 1
        h, w = t.shape[:2]
        co = os.path.join(work, f"c{pg}.ppm")
        subprocess.run([corpeti, "render", pdf, str(pg), co, str(max(w, h))], capture_output=True)
        pp = os.path.join(work, f"p{pg}")
        subprocess.run(["pdftoppm", "-r", "72", "-f", str(pg), "-l", str(pg), "-singlefile", pdf, pp], capture_output=True)
        for eng, path in (("corpeti", co), ("poppler", pp + ".ppm")):
            img = load(path)
            key = (kind, eng)
            if img is None or img.shape != t.shape:
                stats.setdefault(key, []).append(None)
                continue
            stats.setdefault(key, []).append(float(np.abs(img - t.astype(np.int32)).mean()))
    print(f"{'codec':8}{'engine':10}{'pages':>6}{'failed':>8}{'mean diff':>11}{'max':>8}")
    for (kind, eng), v in sorted(stats.items()):
        ok = [x for x in v if x is not None]
        mean = sum(ok) / len(ok) if ok else float("nan")
        mx = max(ok) if ok else float("nan")
        print(f"{kind:8}{eng:10}{len(v):6}{len(v) - len(ok):8}{mean:11.3f}{mx:8.2f}")


if __name__ == "__main__":
    main()
