#!/usr/bin/env python3
"""What a pixel costs for each kind of paint: nanoseconds on one core, from
pages that cover themselves 20 times. Nothing that one core does alone should
take much more than 1 ns; what does has probably not become a vector.
usage: pixels.py BINARY [BINARY...]"""
import os, random, re, statistics as st, subprocess, sys, tempfile

N, SIZE = 20, 2000
MODES = ["Normal", "Multiply", "Screen", "Overlay", "Darken", "Lighten", "ColorDodge", "ColorBurn", "HardLight",
         "SoftLight", "Difference", "Exclusion", "Hue", "Saturation", "Color", "Luminosity"]


def pdf(path, content, noise):
    fn = "/Function<</FunctionType 2/Domain[0 1]/C0[1 0 0]/C1[0 0 1]/N 1>>"
    image = "/Type/XObject/Subtype/Image/Width 500/Height 500/ColorSpace/DeviceRGB/BitsPerComponent 8"
    form = "/Type/XObject/Subtype/Form/BBox[0 0 1000 1000]/Group<</S/Transparency/CS/DeviceRGB>>/Resources<</Shading<</R 8 0 R>>>>"
    objs = ["<</Type/Catalog/Pages 2 0 R>>", "<</Type/Pages/Kids[3 0 R]/Count 1>>",
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 1000 1000]/Contents 4 0 R/Resources<</XObject<</I 5 0 R/F 6 0 R>>/ExtGState<<"
            + "".join(f"/{m} <</BM/{m}/ca .9>>" for m in MODES)
            + "/Mask <</SMask<</S/Luminosity/G 6 0 R>>>>>>/Shading<</S 7 0 R/R 8 0 R>>>>>>",
            (f"<</Length {len(content)}>>", content), (f"<<{image}/Length {len(noise)}>>", noise),
            (f"<<{form}/Length 5>>", b"/R sh"),
            f"<</ShadingType 2/ColorSpace/DeviceRGB/Coords[0 0 1000 1000]{fn}>>",
            f"<</ShadingType 3/ColorSpace/DeviceRGB/Coords[500 500 0 500 500 800]{fn}>>"]
    out, at = b"%PDF-1.7\n", []
    for i, o in enumerate(objs):
        at.append(len(out))
        body = o.encode() if isinstance(o, str) else o[0].encode() + b"stream\n" + o[1] + b"\nendstream"
        out += b"%d 0 obj\n" % (i + 1) + body + b"\nendobj\n"
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1) + b"".join(b"%010d 00000 n \n" % a for a in at)
    out += b"trailer<</Size %d/Root 1 0 R>>\nstartxref\n%d\n%%%%EOF" % (len(objs) + 1, xref)
    open(path, "wb").write(out)


full = "0 0 1000 1000 re f "
cases = {"nothing": " ", "solid": ".2 .5 .8 rg " + full, "image": "q 1000 0 0 1000 0 0 cm /I Do Q ",
         "image, turned": "q 900 90 -90 900 90 0 cm /I Do Q ", "axial": "/S sh ", "radial": "/R sh ",
         "soft mask": "/Mask gs .2 .5 .8 rg " + full, "group": "/Normal gs /F Do "}
cases |= {m: f"/{m} gs .2 .5 .8 rg {full}" for m in MODES}
noise = random.Random(1).randbytes(500 * 500 * 3)
env = dict(os.environ, RAYON_NUM_THREADS="1")
base = {}
with tempfile.TemporaryDirectory() as d:
    for name, content in cases.items():
        pdf(d + "/u.pdf", (content * (1 if name == "nothing" else N)).encode(), noise)
        row = []
        for b in sys.argv[1:]:
            run = lambda: subprocess.run(["taskset", "-c", "0", b, "render", d + "/u.pdf", "1", d + "/u.ppm", str(SIZE)],
                                         capture_output=True, text=True, env=env).stderr
            t = st.median(float(re.search(r"in ([\d.]+) ms", run()).group(1)) for _ in range(5))
            row.append((t - base.setdefault(b, t)) * 1e6 / (N * SIZE * SIZE))
        print(f"{name:14}" + "".join(f"{v:8.2f}" for v in row), flush=True)
