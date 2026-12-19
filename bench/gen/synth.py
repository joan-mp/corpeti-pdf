#!/usr/bin/env python3
"""Synthetic stress PDFs, each aimed at a different subsystem.

usage: synth.py OUTDIR [case ...] [--seed N] [--scale F]

cases:
  revisions   100k incremental updates, each with its own xref stream (open time)
  broken      multi-GB file whose xref offsets are all wrong (repair scan)
  missing     multi-GB file with no xref and no trailer at all (repair scan)
  fonts       tens of thousands of distinct embedded fonts on one page
              (TrueType, CFF and Type 3): font loading and glyph caches
  blend       soft-mask and blend-mode stacks over images (compositing)
  images      thousands of small JPEG, JPX and JBIG2 images (codecs, caches)
  aes         AES-256 (R6) encrypted large streams (decryption throughput)
  meshes      long type 4/5/6/7 shading meshes

Everything is generated from random geometry (seeded), nothing is copied from
real documents. --scale shrinks or grows every case (1.0 = full size).
"""
import hashlib
import io
import math
import os
import random
import struct
import sys
import time
import zlib

import numpy as np
from PIL import Image


# ---------------------------------------------------------------- writer

class PDF:
    """Minimal streaming PDF writer: objects go to disk as they are made."""

    def __init__(self, path, version="1.7", crypt=None):
        self.f = open(path, "wb")
        self.off = {}
        self.n = 0
        self.crypt = crypt
        self.f.write(f"%PDF-{version}\n%\xe2\xe3\xcf\xd3\n".encode("latin1"))

    def alloc(self):
        self.n += 1
        return self.n

    def obj(self, num, body):
        if isinstance(body, str):
            body = body.encode("latin1")
        self.off[num] = self.f.tell()
        self.f.write(b"%d 0 obj\n" % num + body + b"\nendobj\n")

    def stream(self, num, d, data, compress=True, level=6):
        if isinstance(data, str):
            data = data.encode("latin1")
        if compress:
            data = zlib.compress(data, level)
            d = d + " /Filter /FlateDecode"
        if self.crypt:
            data = self.crypt.encrypt(data)
        self.off[num] = self.f.tell()
        self.f.write(b"%d 0 obj\n<< " % num + d.encode("latin1") + b" /Length %d >>\nstream\n" % len(data))
        self.f.write(data)
        self.f.write(b"\nendstream\nendobj\n")

    def close(self, root, extra_trailer="", xref=True, shift=0):
        size = self.n + 1
        if xref:
            x = self.f.tell()
            self.f.write(b"xref\n0 %d\n0000000000 65535 f \n" % size)
            for i in range(1, size):
                o = self.off.get(i)
                if o is None:
                    self.f.write(b"0000000000 00000 f \n")
                else:
                    self.f.write(b"%010d 00000 n \n" % (o + shift))
            self.f.write(f"trailer\n<< /Size {size} /Root {root} 0 R {extra_trailer} >>\nstartxref\n{x}\n%%EOF\n".encode("latin1"))
        sz = self.f.tell()
        self.f.close()
        return sz


def page_tree(p, pages, kids):
    p.obj(pages, f"<< /Type /Pages /Kids [{' '.join(f'{k} 0 R' for k in kids)}] /Count {len(kids)} >>")


def human(n):
    for u in ["B", "KB", "MB", "GB"]:
        if n < 1024:
            return f"{n:.1f} {u}"
        n /= 1024
    return f"{n:.1f} TB"


# ---------------------------------------------------- 1. revisions chain

def gen_revisions(out, rng, scale):
    n = max(10, int(100_000 * scale))
    p = PDF(out)
    cat, pages, page, cont = 1, 2, 3, 4
    p.n = 4
    p.obj(cat, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    page_tree(p, pages, [page])
    p.obj(page, f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 600 600] /Contents {cont} 0 R "
                f"/Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>")
    p.stream(cont, "", "BT /F1 24 Tf 50 300 Td (revision 0) Tj ET")
    # The base section is a classic table; every update after it is an
    # incremental section with an xref stream chained by /Prev.
    size = p.n + 1
    x = p.f.tell()
    p.f.write(b"xref\n0 %d\n0000000000 65535 f \n" % size)
    for i in range(1, size):
        p.f.write(b"%010d 00000 n \n" % p.off[i])
    p.f.write(f"trailer\n<< /Size {size} /Root {cat} 0 R >>\nstartxref\n{x}\n%%EOF\n".encode())
    prev = x
    shapes = []
    for k in range(1, n + 1):
        # Each revision rewrites the content (a growing random drawing would
        # be too big; keep the last few shapes) and adds a fresh object.
        shapes.append(f"{rng.random():.3f} {rng.random():.3f} {rng.random():.3f} rg "
                      f"{rng.uniform(0, 560):.1f} {rng.uniform(0, 560):.1f} {rng.uniform(5, 40):.1f} {rng.uniform(5, 40):.1f} re f")
        shapes = shapes[-200:]
        body = "\n".join(shapes) + f"\nBT /F1 24 Tf 50 300 Td (revision {k}) Tj ET"
        off_c = p.f.tell()
        data = zlib.compress(body.encode(), 6)
        p.f.write(b"%d %d obj\n<< /Length %d /Filter /FlateDecode >>\nstream\n" % (cont, 0, len(data)) + data + b"\nendstream\nendobj\n")
        newobj = size + k - 1
        off_n = p.f.tell()
        p.f.write(b"%d 0 obj\n<< /Revision %d >>\nendobj\n" % (newobj, k))
        xs = newobj + 1
        off_x = p.f.tell()
        rows = b"".join(struct.pack(">BIH", 1, o, 0) for o in (off_c, off_n, off_x))
        rows = zlib.compress(rows)
        p.f.write((f"{xs} 0 obj\n<< /Type /XRef /Size {xs + 1} /Root {cat} 0 R /Prev {prev} /W [1 4 2] "
                   f"/Index [{cont} 1 {newobj} 2] /Filter /FlateDecode /Length {len(rows)} >>\nstream\n").encode()
                  + rows + b"\nendstream\nendobj\n")
        p.f.write(f"startxref\n{off_x}\n%%EOF\n".encode())
        prev = off_x
        if k % 20000 == 0:
            print(f"    revision {k}", flush=True)
    sz = p.f.tell()
    p.f.close()
    return f"{n:,} incremental updates with xref streams, {human(sz)}"


# ------------------------------------------------ 2/3. broken / missing

def gen_big(out, rng, scale, mode):
    """Pages each with a 1 MiB raw RGB image and a small content stream."""
    pages_n = max(4, int(2048 * scale))
    p = PDF(out)
    cat, pages = p.alloc(), p.alloc()
    kids = []
    w, h = 512, 683  # ~1 MiB of RGB
    pool = [np.random.default_rng(rng.randrange(1 << 30)).integers(0, 256, size=w * h * 3, dtype=np.uint8).tobytes()
            for _ in range(16)]
    for i in range(pages_n):
        img, cont, page = p.alloc(), p.alloc(), p.alloc()
        base = bytearray(pool[i % len(pool)])
        # Make every image distinct (and the bytes "obj"/"endstream" can
        # appear inside binary data, as in real files).
        base[: 64] = os.urandom(64)
        if i % 7 == 0:
            j = rng.randrange(0, len(base) - 64)
            base[j:j + 24] = b"endstream\nendobj\n9 0 obj"
        p.stream(img, f"/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8",
                 bytes(base), compress=False)
        p.stream(cont, "", f"q 500 0 0 667 50 60 cm /Im Do Q BT /F1 18 Tf 50 30 Td (page {i + 1}) Tj ET")
        p.obj(page, f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 600 750] /Contents {cont} 0 R "
                    f"/Resources << /XObject << /Im {img} 0 R >> /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>")
        kids.append(page)
        if (i + 1) % 512 == 0:
            print(f"    page {i + 1}", flush=True)
    p.obj(cat, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    page_tree(p, pages, kids)
    if mode == "broken":
        sz = p.close(cat, shift=7)  # every offset points 7 bytes too far
        what = "xref present but every offset wrong"
    else:
        sz = p.close(cat, xref=False)
        what = "no xref, no trailer"
    return f"{pages_n} pages of 1 MiB images, {what}, {human(sz)}"


# ------------------------------------------------------------- 4. fonts

def rand_glyph(rng, n_contours=None):
    """Random closed polygons in a 1000-unit em: list of contours of (x, y)."""
    cs = []
    for _ in range(n_contours or rng.randint(1, 3)):
        cx, cy, r = rng.uniform(150, 850), rng.uniform(100, 700), rng.uniform(80, 300)
        k = rng.randint(3, 9)
        a0 = rng.uniform(0, 6.28)
        pts = []
        for j in range(k):
            a = a0 + j * 2 * math.pi / k
            rr = r * rng.uniform(0.4, 1.0)
            pts.append((int(cx + rr * math.cos(a)), int(cy + rr * math.sin(a))))
        cs.append(pts)
    return cs


def tt_font(glyphs):
    """Minimal TrueType: glyphs[0] is .notdef; cmap (1,0) and (3,0) map
    code c (and 0xF000 + c) to glyph c - 31 for c in 32..32+n-2."""
    def table_checksum(b):
        b = b + b"\0" * (-len(b) % 4)
        return sum(struct.unpack(f">{len(b) // 4}I", b)) & 0xFFFFFFFF

    glyf = bytearray()
    loca = [0]
    for g in glyphs:
        if not g:
            loca.append(len(glyf))
            continue
        xs = [x for c in g for x, _ in c]
        ys = [y for c in g for _, y in c]
        rec = struct.pack(">hhhhh", len(g), min(xs), min(ys), max(xs), max(ys))
        ends, n = [], 0
        for c in g:
            n += len(c)
            ends.append(n - 1)
        rec += struct.pack(f">{len(ends)}H", *ends) + struct.pack(">H", 0)
        pts = [pt for c in g for pt in c]
        rec += bytes([1] * len(pts))  # on-curve, 16-bit deltas
        px = py = 0
        dx, dy = b"", b""
        for x, y in pts:
            dx += struct.pack(">h", x - px)
            dy += struct.pack(">h", y - py)
            px, py = x, y
        rec += dx + dy
        glyf += rec + b"\0" * (-len(rec) % 4)
        loca.append(len(glyf))
    n = len(glyphs)
    head = struct.pack(">IIIIHHqqhhhhHHhhh", 0x00010000, 0x00010000, 0, 0x5F0F3CF5, 0, 1000, 0, 0,
                       0, -200, 1000, 1000, 0, 8, 2, 1, 0)
    hhea = struct.pack(">IhhhHhhhhhhhhhhhH", 0x00010000, 800, -200, 0, 1000, 0, 0, 1000, 1, 0, 0, 0, 0, 0, 0, 0, n)
    maxp = struct.pack(">IHHHHHHHHHHHHHH", 0x00010000, n, 64, 8, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0)
    hmtx = b"".join(struct.pack(">Hh", 1000, 0) for _ in range(n))
    loca_b = struct.pack(f">{len(loca)}I", *loca)
    # cmap: (1,0) format 0 and (3,0) format 4 over 0xF020..
    f0 = [0] * 256
    for c in range(32, 32 + n - 1):
        if c < 256:
            f0[c] = c - 31
    sub0 = struct.pack(">HHH", 0, 262, 0) + bytes(f0)
    start, end = 0xF020, 0xF020 + n - 2
    segs = [(start, end, (1 - start) & 0xFFFF), (0xFFFF, 0xFFFF, 1)]
    sc = len(segs)
    sub4 = struct.pack(">HHHHHHH", 4, 16 + 8 * sc, 0, sc * 2, 2, 0, 0)
    sub4 += b"".join(struct.pack(">H", e) for _, e, _ in segs) + b"\0\0"
    sub4 += b"".join(struct.pack(">H", s) for s, _, _ in segs)
    sub4 += b"".join(struct.pack(">H", d) for _, _, d in segs)
    sub4 += b"\0\0" * sc
    cmap = struct.pack(">HHHHIHHI", 0, 2, 1, 0, 20, 3, 0, 20 + len(sub0)) + sub0 + sub4
    post = struct.pack(">IIhhIIIII", 0x00030000, 0, -100, 50, 0, 0, 0, 0, 0)
    tables = {b"cmap": cmap, b"glyf": bytes(glyf), b"head": head, b"hhea": hhea, b"hmtx": hmtx,
              b"loca": loca_b, b"maxp": maxp, b"post": post}
    tags = sorted(tables)
    nt = len(tags)
    es = 1 << (nt.bit_length() - 1)
    out = struct.pack(">IHHHH", 0x00010000, nt, es * 16, es.bit_length() - 1, nt * 16 - es * 16)
    off = 12 + 16 * nt
    body = b""
    for t in tags:
        d = tables[t]
        out += t + struct.pack(">III", table_checksum(d), off + len(body), len(d))
        body += d + b"\0" * (-len(d) % 4)
    return out + body


def cff_num(v):
    v = int(v)
    if -107 <= v <= 107:
        return bytes([v + 139])
    if 108 <= v <= 1131:
        v -= 108
        return bytes([(v >> 8) + 247, v & 0xFF])
    if -1131 <= v <= -108:
        v = -v - 108
        return bytes([(v >> 8) + 251, v & 0xFF])
    return bytes([28]) + struct.pack(">h", v)


def cff_index(items):
    if not items:
        return struct.pack(">H", 0)
    offs = [1]
    for it in items:
        offs.append(offs[-1] + len(it))
    osz = 1 if offs[-1] < 256 else 2 if offs[-1] < 65536 else 4
    fmt = {1: ">B", 2: ">H", 4: ">I"}[osz]
    return struct.pack(">HB", len(items), osz) + b"".join(struct.pack(fmt, o) for o in offs) + b"".join(items)


def cff_font(name, glyphs):
    """Bare CFF with ISOAdobe charset and Standard encoding: code c -> gid c - 31."""
    cs = []
    for gi, g in enumerate(glyphs):
        s = b""
        first = True
        if not g:
            cs.append(cff_num(500) + b"\x0e")
            continue
        cx = cy = 0
        for c in g:
            x0, y0 = c[0]
            s += (cff_num(1000) if first else b"") + cff_num(x0 - cx) + cff_num(y0 - cy) + b"\x15"  # rmoveto
            first = False
            cx, cy = x0, y0
            args = b""
            for x, y in c[1:]:
                args += cff_num(x - cx) + cff_num(y - cy)
                cx, cy = x, y
            s += args + b"\x05"  # rlineto
        cs.append(s + b"\x0e")
    header = bytes([1, 0, 4, 4])
    name_idx = cff_index([name.encode()])
    string_idx = cff_index([])
    gsubr_idx = cff_index([])
    charstrings = cff_index(cs)
    private = cff_num(0) + bytes([21])  # nominalWidthX 0

    def top(cs_off, priv_off):
        return (bytes([29]) + struct.pack(">i", cs_off) + bytes([17])
                + bytes([29]) + struct.pack(">i", len(private)) + bytes([29]) + struct.pack(">i", priv_off) + bytes([18]))
    top_len = len(cff_index([top(0, 0)]))
    base = len(header) + len(name_idx) + top_len + len(string_idx) + len(gsubr_idx)
    top_idx = cff_index([top(base, base + len(charstrings))])
    assert len(top_idx) == top_len
    return header + name_idx + top_idx + string_idx + gsubr_idx + charstrings + private


def gen_fonts(out, rng, scale):
    nfonts = max(30, int(30_000 * scale))
    nglyph = 12  # .notdef + 11 drawable glyphs: codes 0x20..0x2B
    p = PDF(out)
    cat, pages, page, res = p.alloc(), p.alloc(), p.alloc(), p.alloc()
    cols = int(math.ceil(math.sqrt(nfonts)))
    W = cols * 40.0
    fonts = []
    ops = []
    for i in range(nfonts):
        kind = i % 3
        glyphs = [[]] + [rand_glyph(rng) for _ in range(nglyph - 1)]
        f = p.alloc()
        name = f"F{i}"
        widths = " ".join("1000" for _ in range(nglyph - 1))
        if kind == 0:
            ff, fd = p.alloc(), p.alloc()
            p.stream(ff, "", tt_font(glyphs))
            p.obj(fd, f"<< /Type /FontDescriptor /FontName /T{i} /Flags 4 /FontBBox [0 -200 1000 1000] "
                      f"/ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 {ff} 0 R >>")
            p.obj(f, f"<< /Type /Font /Subtype /TrueType /BaseFont /T{i} /FirstChar 33 /LastChar {32 + nglyph - 1} "
                     f"/Widths [{widths}] /FontDescriptor {fd} 0 R >>")
        elif kind == 1:
            ff, fd = p.alloc(), p.alloc()
            p.stream(ff, "/Subtype /Type1C", cff_font(f"C{i}", glyphs))
            p.obj(fd, f"<< /Type /FontDescriptor /FontName /C{i} /Flags 4 /FontBBox [0 -200 1000 1000] "
                      f"/ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 /FontFile3 {ff} 0 R >>")
            p.obj(f, f"<< /Type /Font /Subtype /Type1 /BaseFont /C{i} /FirstChar 33 /LastChar {32 + nglyph - 1} "
                     f"/Widths [{widths}] /FontDescriptor {fd} 0 R >>")
        else:
            procs = []
            names = []
            for gi, g in enumerate(glyphs[1:]):
                cp = p.alloc()
                path = " ".join(f"{c[0][0]} {c[0][1]} m " + " ".join(f"{x} {y} l" for x, y in c[1:]) + " h" for c in g)
                p.stream(cp, "", f"1000 0 0 -200 1000 1000 d1 {path} f")
                procs.append(f"/g{gi} {cp} 0 R")
                names.append(f"/g{gi}")
            p.obj(f, f"<< /Type /Font /Subtype /Type3 /FontBBox [0 -200 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] "
                     f"/CharProcs << {' '.join(procs)} >> /Encoding << /Type /Encoding /Differences [33 {' '.join(names)}] >> "
                     f"/FirstChar 33 /LastChar {32 + nglyph - 1} /Widths [{widths}] /Resources << >> >>")
        fonts.append(f"/{name} {f} 0 R")
        x, y = (i % cols) * 40 + 2, W - (i // cols + 1) * 40 + 10
        text = "".join(chr(33 + rng.randrange(nglyph - 1)) for _ in range(4))
        text = text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
        ops.append(f"{rng.random():.2f} {rng.random():.2f} {rng.random():.2f} rg BT /{name} 9 Tf {x} {y} Td ({text}) Tj ET")
        if (i + 1) % 10000 == 0:
            print(f"    font {i + 1}", flush=True)
    p.obj(res, f"<< /Font << {' '.join(fonts)} >> >>")
    cont = p.alloc()
    p.stream(cont, "", "\n".join(ops))
    p.obj(page, f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 {W} {W}] /Contents {cont} 0 R /Resources {res} 0 R >>")
    p.obj(cat, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    page_tree(p, pages, [page])
    sz = p.close(cat)
    return f"{nfonts:,} distinct embedded fonts (TrueType/CFF/Type 3) on one page, {human(sz)}"


# ------------------------------------------------------------- 5. blend

BLENDS = ["Normal", "Multiply", "Screen", "Overlay", "Darken", "Lighten", "ColorDodge", "ColorBurn",
          "HardLight", "SoftLight", "Difference", "Exclusion", "Hue", "Saturation", "Color", "Luminosity"]


def noise_image(rng, w, h, ch=3):
    g = np.random.default_rng(rng.randrange(1 << 30))
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    f = [g.uniform(0.002, 0.03) for _ in range(6)]
    chans = []
    for c in range(ch):
        v = (np.sin(x * f[c] + g.uniform(0, 6)) * np.cos(y * f[c + 3 if c < 3 else 0] + g.uniform(0, 6)) + 1) * 0.5
        v = v * 200 + g.integers(0, 55, size=(h, w))
        chans.append(np.clip(v, 0, 255).astype(np.uint8))
    return np.stack(chans, -1) if ch > 1 else chans[0]


def gen_blend(out, rng, scale):
    p = PDF(out)
    cat, pages = p.alloc(), p.alloc()
    kids = []
    npages = max(1, int(4 * scale))
    for pg in range(npages):
        page, res, cont = p.alloc(), p.alloc(), p.alloc()
        xobj, gs = [], []
        # Background photo-like image.
        bg = p.alloc()
        p.stream(bg, "/Type /XObject /Subtype /Image /Width 1600 /Height 1600 /ColorSpace /DeviceRGB /BitsPerComponent 8",
                 noise_image(rng, 1600, 1600).tobytes())
        xobj.append(f"/Bg {bg} 0 R")
        # Images with their own soft masks.
        nimg = 12
        for k in range(nimg):
            sm, im = p.alloc(), p.alloc()
            p.stream(sm, "/Type /XObject /Subtype /Image /Width 400 /Height 400 /ColorSpace /DeviceGray /BitsPerComponent 8",
                     noise_image(rng, 400, 400, 1).tobytes())
            p.stream(im, f"/Type /XObject /Subtype /Image /Width 400 /Height 400 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask {sm} 0 R",
                     noise_image(rng, 400, 400).tobytes())
            xobj.append(f"/I{k} {im} 0 R")
        # Luminosity mask groups and nested blend groups.
        depth = 10
        child = None
        for d in range(depth):
            mform = p.alloc()
            mk = rng.randrange(nimg)
            p.stream(mform, f"/Type /XObject /Subtype /Form /BBox [0 0 1000 1000] /Group << /S /Transparency /CS /DeviceRGB >> "
                            f"/Resources << /XObject << /M {xobj_ref(xobj, mk)} >> >>",
                     "q 1000 0 0 1000 0 0 cm /M Do Q")
            g = p.alloc()
            bm = BLENDS[(d + pg) % len(BLENDS)]
            p.obj(g, f"<< /Type /ExtGState /BM /{bm} /ca {0.55 + 0.04 * d:.2f} /CA 0.8 "
                     f"/SMask << /S /Luminosity /G {mform} 0 R /BC [0.3 0.3 0.3] >> >>")
            f = p.alloc()
            draws = []
            for k in range(6):
                s = rng.uniform(150, 450)
                draws.append(f"q /GB{k % len(BLENDS)} gs {s:.1f} 0 0 {s:.1f} {rng.uniform(0, 1000 - s):.1f} {rng.uniform(0, 1000 - s):.1f} cm /I{rng.randrange(nimg)} Do Q")
            inner = f"q 0.9 0 0 0.9 50 50 cm /C Do Q" if child else ""
            p.stream(f, f"/Type /XObject /Subtype /Form /BBox [0 0 1000 1000] /Group << /S /Transparency /I {'true' if d % 2 else 'false'} "
                        f"/K {'true' if d % 3 == 0 else 'false'} >> /Resources << /ExtGState << {' '.join(f'/GB{b} << /BM /{BLENDS[b]} /ca 0.7 >>' for b in range(len(BLENDS)))} /G {g} 0 R >> "
                        f"/XObject << {' '.join(xobj)}{f' /C {child} 0 R' if child else ''} >> >>",
                     "\n".join(draws) + f"\nq /G gs {inner} Q")
            child = f
        p.stream(cont, "", "q 1000 0 0 1000 0 0 cm /Bg Do Q q /C Do Q")
        p.obj(res, f"<< /XObject << {' '.join(xobj)} /C {child} 0 R >> >>")
        p.obj(page, f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 1000 1000] /Contents {cont} 0 R /Resources {res} 0 R "
                    f"/Group << /S /Transparency /CS /DeviceRGB >> >>")
        kids.append(page)
    p.obj(cat, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    page_tree(p, pages, kids)
    sz = p.close(cat)
    return f"{npages} pages: 10-deep groups, luminosity masks, all 16 blend modes, SMask images, {human(sz)}"


def xobj_ref(xobj, k):
    # "/I3 12 0 R" -> "12 0 R"
    return xobj[1 + k].split(" ", 1)[1]


# ------------------------------------------------------------ 6. images

QE = [(0x5601, 1, 1, 1), (0x3401, 2, 6, 0), (0x1801, 3, 9, 0), (0x0AC1, 4, 12, 0), (0x0521, 5, 29, 0), (0x0221, 38, 33, 0),
      (0x5601, 7, 6, 1), (0x5401, 8, 14, 0), (0x4801, 9, 14, 0), (0x3801, 10, 14, 0), (0x3001, 11, 17, 0), (0x2401, 12, 18, 0),
      (0x1C01, 13, 20, 0), (0x1601, 29, 21, 0), (0x5601, 15, 14, 1), (0x5401, 16, 14, 0), (0x5101, 17, 15, 0), (0x4801, 18, 16, 0),
      (0x3801, 19, 17, 0), (0x3401, 20, 18, 0), (0x3001, 21, 19, 0), (0x2801, 22, 19, 0), (0x2401, 23, 20, 0), (0x2201, 24, 21, 0),
      (0x1C01, 25, 22, 0), (0x1801, 26, 23, 0), (0x1601, 27, 24, 0), (0x1401, 28, 25, 0), (0x1201, 29, 26, 0), (0x1101, 30, 27, 0),
      (0x0AC1, 31, 28, 0), (0x09C1, 32, 29, 0), (0x08A1, 33, 30, 0), (0x0521, 34, 31, 0), (0x0441, 35, 32, 0), (0x02A1, 36, 33, 0),
      (0x0221, 37, 34, 0), (0x0141, 38, 35, 0), (0x0111, 39, 36, 0), (0x0085, 40, 37, 0), (0x0049, 41, 38, 0), (0x0025, 42, 39, 0),
      (0x0015, 43, 40, 0), (0x0009, 44, 41, 0), (0x0005, 45, 42, 0), (0x0001, 45, 43, 0), (0x5601, 46, 46, 0)]


class MQ:
    """MQ arithmetic encoder (ITU-T T.88 Annex E)."""

    def __init__(self, nctx):
        self.I = [0] * nctx
        self.M = [0] * nctx
        self.A, self.C, self.CT = 0x8000, 0, 12
        self.buf = bytearray([0])

    def byteout(self):
        b = self.buf
        if b[-1] == 0xFF:
            b.append((self.C >> 20) & 0xFF)
            self.C &= 0xFFFFF
            self.CT = 7
        elif self.C < 0x8000000:
            b.append((self.C >> 19) & 0xFF)
            self.C &= 0x7FFFF
            self.CT = 8
        else:
            b[-1] += 1
            if b[-1] == 0xFF:
                self.C &= 0x7FFFFFF
                b.append((self.C >> 20) & 0xFF)
                self.C &= 0xFFFFF
                self.CT = 7
            else:
                b.append((self.C >> 19) & 0xFF)
                self.C &= 0x7FFFF
                self.CT = 8

    def renorm(self):
        while True:
            self.A = (self.A << 1) & 0xFFFF
            self.C <<= 1
            self.CT -= 1
            if self.CT == 0:
                self.byteout()
            if self.A & 0x8000:
                break

    def encode(self, cx, d):
        i = self.I[cx]
        qe, nmps, nlps, sw = QE[i]
        if d == self.M[cx]:
            self.A -= qe
            if self.A & 0x8000 == 0:
                if self.A < qe:
                    self.A = qe
                else:
                    self.C += qe
                self.I[cx] = nmps
                self.renorm()
            else:
                self.C += qe
        else:
            self.A -= qe
            if self.A < qe:
                self.C += qe
            else:
                self.A = qe
            if sw:
                self.M[cx] = 1 - self.M[cx]
            self.I[cx] = nlps
            self.renorm()

    def flush(self):
        tempc = self.C + self.A
        self.C |= 0xFFFF
        if self.C >= tempc:
            self.C -= 0x8000
        self.C <<= self.CT
        self.byteout()
        self.C <<= self.CT
        self.byteout()
        if self.buf[-1] != 0xFF:
            self.buf.append(0xFF)
        self.buf.append(0xAC)
        return bytes(self.buf[1:])


def jbig2_generic(bits):
    """Embedded JBIG2 stream: page info + immediate generic region (template 0)."""
    h, w = bits.shape
    pad = np.zeros((h + 2, w + 8), np.int32)
    pad[2:, 4:w + 4] = bits
    def at(dx, dy):
        return pad[2 + dy:2 + dy + h, 4 + dx:4 + dx + w]
    ctx = (at(-1, 0) | at(-2, 0) << 1 | at(-3, 0) << 2 | at(-4, 0) << 3 | at(3, -1) << 4
           | at(2, -1) << 5 | at(1, -1) << 6 | at(0, -1) << 7 | at(-1, -1) << 8 | at(-2, -1) << 9
           | at(-3, -1) << 10 | at(2, -2) << 11 | at(1, -2) << 12 | at(0, -2) << 13 | at(-1, -2) << 14 | at(-2, -2) << 15)
    mq = MQ(1 << 16)
    for c, d in zip(ctx.ravel().tolist(), bits.ravel().tolist()):
        mq.encode(c, d)
    data = mq.flush()

    def seg(num, typ, payload):
        return struct.pack(">IBBBI", num, typ, 0, 1, len(payload)) + payload
    pageinfo = struct.pack(">IIIIBH", w, h, 0, 0, 0, 0)
    region = struct.pack(">IIIIB", w, h, 0, 0, 0) + bytes([0]) + struct.pack(">bbbbbbbb", 3, -1, -3, -1, 2, -2, -2, -2) + data
    # PDF 32000 7.4.7: embedded streams carry no end-of-page or end-of-file segments.
    return seg(0, 48, pageinfo) + seg(1, 38, region)


def gen_images(out, rng, scale):
    n_each = max(10, int(3000 * scale))
    p = PDF(out)
    cat, pages, page, res, cont = p.alloc(), p.alloc(), p.alloc(), p.alloc(), p.alloc()
    total = 3 * n_each
    cols = int(math.ceil(math.sqrt(total)))
    cell = 24.0
    W = cols * cell
    xobj, ops = [], []
    t0 = time.time()
    for i in range(total):
        kind = i % 3
        w, h = rng.randint(24, 72), rng.randint(24, 72)
        im = p.alloc()
        if kind == 0:
            arr = noise_image(rng, w, h)
            b = io.BytesIO()
            Image.fromarray(arr).save(b, "JPEG", quality=rng.randint(40, 90))
            p.stream(im, f"/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
                     b.getvalue(), compress=False)
        elif kind == 1:
            arr = noise_image(rng, w, h)
            b = io.BytesIO()
            Image.fromarray(arr).save(b, "JPEG2000", quality_mode="rates", quality_layers=[rng.choice([10, 20, 40])])
            p.stream(im, f"/Type /XObject /Subtype /Image /Width {w} /Height {h} /Filter /JPXDecode",
                     b.getvalue(), compress=False)
        else:
            g = np.random.default_rng(rng.randrange(1 << 30))
            y, x = np.mgrid[0:h, 0:w]
            bits = ((np.sin(x * g.uniform(0.1, 0.6)) + np.cos(y * g.uniform(0.1, 0.6)) + g.uniform(-0.5, 0.5, (h, w))) > 0.3).astype(np.int32)
            p.stream(im, f"/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
                     jbig2_generic(bits), compress=False)
        xobj.append(f"/X{i} {im} 0 R")
        cx, cy = (i % cols) * cell, W - (i // cols + 1) * cell
        ops.append(f"q {cell - 2:.0f} 0 0 {cell - 2:.0f} {cx + 1:.0f} {cy + 1:.0f} cm /X{i} Do Q")
        if (i + 1) % 3000 == 0:
            print(f"    image {i + 1} ({time.time() - t0:.0f} s)", flush=True)
    p.obj(res, f"<< /XObject << {' '.join(xobj)} >> >>")
    p.stream(cont, "", "\n".join(ops))
    p.obj(page, f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 {W} {W}] /Contents {cont} 0 R /Resources {res} 0 R >>")
    p.obj(cat, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    page_tree(p, pages, [page])
    sz = p.close(cat)
    return f"{n_each:,} each of JPEG, JPX and JBIG2 images on one page, {human(sz)}"


# --------------------------------------------------------------- 7. aes

def r6_hash(pw, salt, udata):
    from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
    k = hashlib.sha256(pw + salt + udata).digest()
    i = 0
    while True:
        k1 = (pw + k + udata) * 64
        enc = Cipher(algorithms.AES(k[:16]), modes.CBC(k[16:32])).encryptor()
        e = enc.update(k1) + enc.finalize()
        m = sum(e[:16]) % 3
        k = [hashlib.sha256, hashlib.sha384, hashlib.sha512][m](e).digest()
        i += 1
        if i >= 64 and e[-1] <= i - 32:
            break
    return k[:32]


class AES256:
    def __init__(self, user=b"", owner=b"owner-secret"):
        from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
        self.key = os.urandom(32)
        uvs, uks, ovs, oks = (os.urandom(8) for _ in range(4))
        self.U = r6_hash(user, uvs, b"") + uvs + uks
        e = Cipher(algorithms.AES(r6_hash(user, uks, b"")), modes.CBC(b"\0" * 16)).encryptor()
        self.UE = e.update(self.key) + e.finalize()
        self.O = r6_hash(owner, ovs, self.U) + ovs + oks
        e = Cipher(algorithms.AES(r6_hash(owner, oks, self.U)), modes.CBC(b"\0" * 16)).encryptor()
        self.OE = e.update(self.key) + e.finalize()
        P = -4
        perms = struct.pack("<i", P) + b"\xff\xff\xff\xff" + b"Tadb" + os.urandom(4)
        e = Cipher(algorithms.AES(self.key), modes.ECB()).encryptor()
        self.Perms = e.update(perms) + e.finalize()
        self.P = P

    def encrypt(self, data):
        from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
        from cryptography.hazmat.primitives import padding
        iv = os.urandom(16)
        pad = padding.PKCS7(128).padder()
        d = pad.update(data) + pad.finalize()
        e = Cipher(algorithms.AES(self.key), modes.CBC(iv)).encryptor()
        return iv + e.update(d) + e.finalize()

    def dict(self):
        hx = lambda b: "<" + b.hex() + ">"
        return (f"<< /Filter /Standard /V 5 /R 6 /Length 256 /CF << /StdCF << /AuthEvent /DocOpen /CFM /AESV3 /Length 32 >> >> "
                f"/StmF /StdCF /StrF /StdCF /O {hx(self.O)} /U {hx(self.U)} /OE {hx(self.OE)} /UE {hx(self.UE)} "
                f"/P {self.P} /Perms {hx(self.Perms)} >>")


def gen_aes(out, rng, scale):
    crypt = AES256()
    p = PDF(out, crypt=crypt)
    cat, pages = p.alloc(), p.alloc()
    kids = []
    npages = max(2, int(24 * scale))
    for i in range(npages):
        page, cont, img = p.alloc(), p.alloc(), p.alloc()
        # A large vector content stream and a large image per page.
        ops = []
        for _ in range(60_000):
            ops.append(f"{rng.random():.3f} {rng.random():.3f} {rng.random():.3f} rg {rng.uniform(0, 590):.2f} {rng.uniform(0, 790):.2f} m "
                       f"{rng.uniform(0, 600):.2f} {rng.uniform(0, 800):.2f} l {rng.uniform(0, 600):.2f} {rng.uniform(0, 800):.2f} l f")
        ops.append("q 300 0 0 300 150 250 cm /Im Do Q")
        p.stream(cont, "", "\n".join(ops))
        p.stream(img, "/Type /XObject /Subtype /Image /Width 2000 /Height 2000 /ColorSpace /DeviceRGB /BitsPerComponent 8",
                 noise_image(rng, 2000, 2000).tobytes())
        p.obj(page, f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 600 800] /Contents {cont} 0 R "
                    f"/Resources << /XObject << /Im {img} 0 R >> >> >>")
        kids.append(page)
    p.obj(cat, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    page_tree(p, pages, kids)
    enc = p.alloc()
    p.crypt = None
    p.obj(enc, crypt.dict())
    fid = os.urandom(16).hex()
    sz = p.close(cat, extra_trailer=f"/Encrypt {enc} 0 R /ID [<{fid}> <{fid}>]")
    return f"{npages} pages AES-256 (R6, empty user password), 60k-path content + 12 MB image per page, {human(sz)}"


# ------------------------------------------------------------ 8. meshes

def gen_meshes(out, rng, scale):
    g = np.random.default_rng(rng.randrange(1 << 30))
    p = PDF(out)
    cat, pages = p.alloc(), p.alloc()
    kids = []
    W = 1000.0

    def page_with(shading_num, label):
        page, cont = p.alloc(), p.alloc()
        p.stream(cont, "", "/Sh sh")
        p.obj(page, f"<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 {W} {W}] /Contents {cont} 0 R "
                    f"/Resources << /Shading << /Sh {shading_num} 0 R >> >> >>")
        kids.append(page)

    dec = f"/Decode [0 {W} 0 {W} 0 1 0 1 0 1]"
    # Type 4: free-form triangles as long strips (flag 0, then 1/2).
    ntri = max(1000, int(2_000_000 * scale))
    n = ntri + 2
    pts = g.uniform(0, 1, (n, 2))
    # A wandering strip: random walk with small steps.
    walk = np.cumsum(g.normal(0, 0.004, (n, 2)), 0)
    pts = (walk - walk.min(0)) / (walk.max(0) - walk.min(0) + 1e-9)
    xy = (pts * 0xFFFFFFFF).astype(">u4")
    col = (g.uniform(0, 1, (n, 3)) * 255).astype(np.uint8)
    flags = np.zeros(n, np.uint8)
    flags[3:] = g.integers(1, 3, n - 3)
    rec = np.zeros(n, dtype=[("f", "u1"), ("x", ">u4"), ("y", ">u4"), ("c", "u1", 3)])
    rec["f"], rec["x"], rec["y"], rec["c"] = flags, xy[:, 0], xy[:, 1], col
    s4 = p.alloc()
    p.stream(s4, f"/ShadingType 4 /ColorSpace /DeviceRGB /BitsPerCoordinate 32 /BitsPerComponent 8 /BitsPerFlag 8 {dec}", rec.tobytes())
    page_with(s4, "type4")
    # Type 5: lattice.
    side = max(10, int(1000 * math.sqrt(scale)))
    yy, xx = np.mgrid[0:side, 0:side].astype(np.float64) / (side - 1)
    xx = xx + g.normal(0, 0.15 / side, xx.shape)
    yy = yy + g.normal(0, 0.15 / side, yy.shape)
    rec5 = np.zeros(side * side, dtype=[("x", ">u4"), ("y", ">u4"), ("c", "u1", 3)])
    rec5["x"] = (np.clip(xx, 0, 1) * 0xFFFFFFFF).astype(">u4").ravel()
    rec5["y"] = (np.clip(yy, 0, 1) * 0xFFFFFFFF).astype(">u4").ravel()
    rec5["c"] = np.stack([(np.sin(xx * 17) + 1) * 127, (np.cos(yy * 13) + 1) * 127, (np.sin((xx + yy) * 9) + 1) * 127], -1).reshape(-1, 3).astype(np.uint8)
    s5 = p.alloc()
    p.stream(s5, f"/ShadingType 5 /ColorSpace /DeviceRGB /BitsPerCoordinate 32 /BitsPerComponent 8 /VerticesPerRow {side} {dec}", rec5.tobytes())
    page_with(s5, "type5")
    # Types 6 and 7: independent patches (flag 0) scattered over the page.
    npatch = max(100, int(150_000 * scale))
    for typ, npts in ((6, 12), (7, 16)):
        c0 = g.uniform(0, 1, (npatch, 1, 2))
        size = g.uniform(0.005, 0.05, (npatch, 1, 1))
        if npts == 12:
            # Boundary of a unit square with jitter, in Coons order.
            base = np.array([[0, 0], [0, 1 / 3], [0, 2 / 3], [0, 1], [1 / 3, 1], [2 / 3, 1], [1, 1], [1, 2 / 3], [1, 1 / 3], [1, 0], [2 / 3, 0], [1 / 3, 0]])
        else:
            base = np.array([[0, 0], [0, 1 / 3], [0, 2 / 3], [0, 1], [1 / 3, 1], [2 / 3, 1], [1, 1], [1, 2 / 3], [1, 1 / 3], [1, 0], [2 / 3, 0], [1 / 3, 0],
                             [1 / 3, 1 / 3], [1 / 3, 2 / 3], [2 / 3, 2 / 3], [2 / 3, 1 / 3]])
        pp = c0 + (base[None] - 0.5 + g.normal(0, 0.12, (npatch, npts, 2))) * size
        pp = np.clip(pp, 0, 1)
        rec6 = np.zeros(npatch, dtype=[("f", "u1"), ("p", ">u4", (npts, 2)), ("c", "u1", (4, 3))])
        rec6["p"] = (pp * 0xFFFFFFFF).astype(">u4")
        rec6["c"] = (g.uniform(0, 1, (npatch, 4, 3)) * 255).astype(np.uint8)
        s = p.alloc()
        p.stream(s, f"/ShadingType {typ} /ColorSpace /DeviceRGB /BitsPerCoordinate 32 /BitsPerComponent 8 /BitsPerFlag 8 {dec}", rec6.tobytes())
        page_with(s, f"type{typ}")
    p.obj(cat, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    page_tree(p, pages, kids)
    sz = p.close(cat)
    return f"type 4 ({ntri:,} triangles), type 5 ({side}x{side} lattice), types 6/7 ({npatch:,} patches each), {human(sz)}"


# -------------------------------------------------------------- driver

CASES = {
    "revisions": gen_revisions,
    "broken": lambda o, r, s: gen_big(o, r, s, "broken"),
    "missing": lambda o, r, s: gen_big(o, r, s, "missing"),
    "fonts": gen_fonts,
    "blend": gen_blend,
    "images": gen_images,
    "aes": gen_aes,
    "meshes": gen_meshes,
}


def main():
    args = sys.argv[1:]
    seed = random.randrange(1 << 30)
    scale = 1.0
    if "--seed" in args:
        i = args.index("--seed")
        seed = int(args[i + 1])
        del args[i:i + 2]
    if "--scale" in args:
        i = args.index("--scale")
        scale = float(args[i + 1])
        del args[i:i + 2]
    if not args or any(a.startswith("-") for a in args) or not set(args[1:]) <= set(CASES):
        print(__doc__)
        print("cases:", " ".join(CASES))
        sys.exit(0 if args in (["--help"], ["-h"]) else 1)
    outdir = args[0]
    names = args[1:] or list(CASES)
    os.makedirs(outdir, exist_ok=True)
    print(f"seed {seed}, scale {scale}")
    for name in names:
        rng = random.Random(f"{seed}-{name}")
        t = time.time()
        path = os.path.join(outdir, f"synth_{name}.pdf")
        print(f"  {name}...", flush=True)
        desc = CASES[name](path, rng, scale)
        print(f"  {name}: {desc} ({time.time() - t:.1f} s)", flush=True)


if __name__ == "__main__":
    main()
