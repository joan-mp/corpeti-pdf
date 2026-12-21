#!/usr/bin/env python3
"""
PDF-Bench: Non-biased, multi-dimensional PDF reader benchmark.

Implements the methodology in bench/BENCHMARK_PROPOSAL.md across all locally
compiled PDF readers:
  - Track A (24 real-world PDFs across 10 document domains)
  - Track B (12 freshly generated parametric synthetic PDFs, seed 20261221,
             including raw PDF + pycairo multi-producer diversity)
  - Track C (33 ISO conformance PDFs + 24 hostile/fuzz PDFs)

Uses a Multi-Reference Consensus Arbiter (Poppler pdftoppm + Ghostscript gs)
with interval error [min(Pop, GS), max(Pop, GS)] so engine-specific hinting or
anti-aliasing differences never bias visual fidelity scores.

Executes readers in interleaved round-robin order with kernel rusage telemetry
(os.wait4) for wall-clock ms, CPU-seconds (user + sys), and Peak RSS (MB).
"""

import glob
import json
import math
import os
import random
import signal
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

import cairo
import numpy as np
from PIL import Image

REPO_ROOT = Path(__file__).resolve().parent.parent
BENCH_ROOT = Path.home() / "projects" / "corpeti-bench"
MAPS_DIR = BENCH_ROOT / "maps"
CORPUS_DIR = BENCH_ROOT / "corpus" / "pdfjs" / "test" / "pdfs"
ARENA_DIR = BENCH_ROOT / "arena-v2"
BIN_DIR = ARENA_DIR / "lectores" / "bin"

SCRATCH_DIR = Path(
    "/home/joan/.gemini/antigravity-cli/brain/1a167ab3-f3cc-4c49-a6a3-5043b4fd8797/scratch/pdf_bench"
)
SYNTH_DIR = SCRATCH_DIR / "synth"
REFS_DIR = SCRATCH_DIR / "refs"
RESULTS_PATH = REPO_ROOT / "bench" / "pdf_bench_results.json"

SEED = 20261221
SIDE = 1000
ROUNDS_AB = 3
TIMEOUT_AB = 12.0
TIMEOUT_CONF = 12.0
TIMEOUT_HOSTILE = 10.0
MAX_HOSTILE_RSS_MB = 2048.0

READERS = [
    ("corpeti", "Corpeti", [str(REPO_ROOT / "target" / "release" / "corpeti"), "arena"]),
    ("boquitapdf", "BoquitaPDF 2.0", [str(BIN_DIR / "boquitapdf")]),
    ("pdfinitivo", "PDFinitivo 0.1.4", [str(BIN_DIR / "pdfinitivo")]),
    ("centollo", "Centollo 0.2.0", [str(BIN_DIR / "centollo")]),
    ("galgo", "Galgo 0.1.0", [str(BIN_DIR / "galgo")]),
    ("anacleto", "Anacleto 0.1.0", [str(BIN_DIR / "anacleto")]),
]


# ---------------------------------------------------------------------------
# Track A: 24 Curated Real-World Existing PDFs across 10 domains
# ---------------------------------------------------------------------------
def build_track_a():
    items = [
        # A1. Scientific & Academic (LaTeX / PDF 2.0 Math)
        ("A1_tracemonkey_p1", "A1:Scientific", CORPUS_DIR / "tracemonkey.pdf", 1),
        ("A1_tracemonkey_p7", "A1:Scientific", CORPUS_DIR / "tracemonkey.pdf", 7),
        ("A1_latex_pdf20", "A1:Scientific", CORPUS_DIR / "bug1937438_mml_from_latex.pdf", 1),
        # A2. Cartography, GIS & CAD Plans
        ("A2_geology_michie", "A2:GIS/CAD", MAPS_DIR / "geology_michie" / "geology_michie.pdf", 1),
        ("A2_park_valley_forge", "A2:GIS/CAD", MAPS_DIR / "park_valley_forge" / "park_valley_forge.pdf", 1),
        ("A2_plan_mislata", "A2:GIS/CAD", MAPS_DIR / "plan_mislata" / "plan_mislata.pdf", 1),
        ("A2_topo_manhattan", "A2:GIS/CAD", MAPS_DIR / "topo_manhattan" / "topo_manhattan.pdf", 1),
        ("A2_cad_floorplan", "A2:GIS/CAD", CORPUS_DIR / "22060_A1_01_Plans.pdf", 1),
        # A3. Scanned & Archival Codecs (JPEG / JPX / JBIG2 / CCITT)
        ("A3_scan_ankara", "A3:Archival/Codecs", MAPS_DIR / "scan_ankara_1924" / "scan_ankara_1924.pdf", 1),
        ("A3_acrobat_scan", "A3:Archival/Codecs", CORPUS_DIR / "issue5567.pdf", 1),
        ("A3_jpx_smask", "A3:Archival/Codecs", CORPUS_DIR / "jpx_smaskindata.pdf", 1),
        ("A3_jbig2", "A3:Archival/Codecs", CORPUS_DIR / "jbig2_symbol_offset.pdf", 1),
        ("A3_ccitt_g4", "A3:Archival/Codecs", CORPUS_DIR / "ccitt_EndOfBlock_false.pdf", 1),
        # A4. Print Production: CMYK, Blend Modes & Shadings
        ("A4_cmyk_jpeg", "A4:Print/Color", CORPUS_DIR / "cmykjpeg.pdf", 1),
        ("A4_blendmodes", "A4:Print/Color", CORPUS_DIR / "blendmode.pdf", 1),
        ("A4_cmyk_shading", "A4:Print/Color", CORPUS_DIR / "function_based_shading_cmyk.pdf", 1),
        # A5. Long Book Random Page Access (352 pp)
        ("A5_freeculture_p180", "A5:LongBook", CORPUS_DIR / "freeculture.pdf", 180),
        # A6. Multilingual (Arabic & CJK)
        ("A6_arabic_cid", "A6:Multilingual", CORPUS_DIR / "ArabicCIDTrueType.pdf", 1),
        ("A6_cjk_rksj", "A6:Multilingual", CORPUS_DIR / "90ms_rksj_h_sample.pdf", 1),
        # A7. Forms & Desktop Publishing (LiveCycle / Scribus)
        ("A7_gov_form", "A7:Forms/DTP", CORPUS_DIR / "xfa_filled_imm1344e.pdf", 1),
        ("A7_scribus_dtp", "A7:Forms/DTP", CORPUS_DIR / "issue3188.pdf", 1),
        # A8. PDF 2.0 Brotli Prototype
        ("A8_pdf20_brotli", "A8:PDF2.0", CORPUS_DIR / "Brotli-Prototype-FileA.pdf", 1),
        # A9. Real-World Broken / Fuzzed
        ("A9_pdfbox_fuzzed", "A9:BrokenReal", CORPUS_DIR / "PDFBOX-3148-2-fuzzed.pdf", 1),
        # A10. Browser/Skia & Cairo Exports
        ("A10_skia_export", "A10:Web/Office", CORPUS_DIR / "issue12841_reduced.pdf", 1),
    ]
    missing = [it[0] for it in items if not it[2].exists()]
    if missing:
        raise FileNotFoundError(f"Missing Track A files: {missing}")
    return items


# ---------------------------------------------------------------------------
# Minimal clean PDF writer for Track B Parametric Synthetic Suite
# ---------------------------------------------------------------------------
class PdfBuilder:
    def __init__(self, version="1.6"):
        self.version = version
        self.objs = []  # 1-based object bodies (bytes)

    def add(self, body: bytes) -> int:
        self.objs.append(body)
        return len(self.objs)

    def add_stream(self, dict_extra: str, raw: bytes, compress: bool = True) -> int:
        if compress:
            data = zlib.compress(raw, level=6)
            filt = "/Filter /FlateDecode "
        else:
            data = raw
            filt = ""
        header = f"<< {filt}/Length {len(data)} {dict_extra}>>\nstream\n".encode("ascii")
        return self.add(header + data + b"\nendstream")

    def build(self, root_id: int) -> bytes:
        out = bytearray()
        out.extend(f"%PDF-{self.version}\n%\xe2\xe3\xcf\xd3\n".encode("latin1"))
        offsets = [0]
        for idx, body in enumerate(self.objs, start=1):
            offsets.append(len(out))
            out.extend(f"{idx} 0 obj\n".encode("ascii"))
            out.extend(body)
            out.extend(b"\nendobj\n")
        xref_pos = len(out)
        out.extend(f"xref\n0 {len(self.objs) + 1}\n".encode("ascii"))
        out.extend(b"0000000000 65535 f \n")
        for off in offsets[1:]:
            out.extend(f"{off:010d} 00000 n \n".encode("ascii"))
        out.extend(
            f"trailer\n<< /Size {len(self.objs) + 1} /Root {root_id} 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n".encode(
                "ascii"
            )
        )
        return bytes(out)


def write_single_page_pdf(path: Path, content: bytes, resources: str = "", w: int = 600, h: int = 600,
                          extra_objs=None, version="1.6", compress=True):
    pb = PdfBuilder(version=version)
    # 1: Catalog, 2: Pages, 3: Page, 4: Contents
    pb.add(b"<< /Type /Catalog /Pages 2 0 R >>")
    pb.add(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
    pb.add(
        f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents 4 0 R /Resources << {resources} >> >>".encode(
            "ascii"
        )
    )
    pb.add_stream("", content, compress=compress)
    if extra_objs:
        for obj in extra_objs:
            pb.add(obj)
    path.write_bytes(pb.build(1))


def generate_track_b():
    SYNTH_DIR.mkdir(parents=True, exist_ok=True)
    rng = random.Random(SEED)
    items = []

    # B1: Flate + PNG Up Predictor 1600x1600 RGB image
    p = SYNTH_DIR / "B01_flate_predictor.pdf"
    if not p.exists():
        iw, ih = 1600, 1600
        xs = np.linspace(0, 1, iw, dtype=np.float32)
        ys = np.linspace(0, 1, ih, dtype=np.float32)
        xx, yy = np.meshgrid(xs, ys)
        r = np.clip((127.5 + 115.0 * np.sin(xx * 18.0 + yy * 7.0)), 0, 255).astype(np.uint8)
        g = np.clip((127.5 + 115.0 * np.cos(yy * 21.0 - xx * 5.0)), 0, 255).astype(np.uint8)
        b = np.clip((127.5 + 115.0 * np.sin((xx + yy) * 14.0)), 0, 255).astype(np.uint8)
        rgb = np.stack([r, g, b], axis=2).reshape(ih, iw * 3)
        # PNG Up filter (filter byte 2 per scanline)
        up = np.empty((ih, iw * 3 + 1), dtype=np.uint8)
        up[:, 0] = 2
        up[0, 1:] = rgb[0]
        up[1:, 1:] = (rgb[1:].astype(np.int16) - rgb[:-1].astype(np.int16)) & 0xFF
        raw = up.tobytes()
        pb = PdfBuilder("1.5")
        pb.add(b"<< /Type /Catalog /Pages 2 0 R >>")
        pb.add(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        pb.add(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>")
        pb.add_stream("", b"q 560 0 0 560 20 20 cm /Im1 Do Q\n")
        pb.add_stream(
            f"/Type /XObject /Subtype /Image /Width {iw} /Height {ih} /ColorSpace /DeviceRGB /BitsPerComponent 8 "
            f"/DecodeParms << /Predictor 12 /Colors 3 /BitsPerComponent 8 /Columns {iw} >> ",
            raw,
            compress=True,
        )
        p.write_bytes(pb.build(1))
    items.append(("B01_flate_predictor", "B:StreamDecode", p, 1))

    # B2: Balanced 20,000-page tree, render page 13,579
    p = SYNTH_DIR / "B02_pagetree_20k.pdf"
    if not p.exists():
        n_pages = 20000
        target_page = 13579  # 1-based
        pb = PdfBuilder("1.5")
        # Obj 1: Catalog, Obj 2: Shared blank content, Obj 3: Target content, Obj 4: Font
        pb.add(b"PLACEHOLDER_CATALOG")
        c_blank = pb.add_stream("", b"0.96 0.96 0.98 rg 0 0 600 600 re f\n")
        c_target = pb.add_stream(
            "",
            b"0.97 0.98 1.0 rg 0 0 600 600 re f\n"
            b"0.12 0.34 0.65 rg 60 360 480 180 re f\n"
            b"0.85 0.32 0.18 rg 120 120 360 190 re f\n"
            b"1 1 1 rg BT /F1 32 Tf 90 440 Td (Page 13579 / 20000) Tj ET\n"
            b"0.95 0.95 0.95 rg BT /F1 20 Tf 150 200 Td (Lazy Tree Random Access) Tj ET\n",
        )
        font_id = pb.add(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
        # Build bottom-up tree with fanout 20
        page_ids = []
        # Reserve tree node IDs cleanly: create leaf pages referencing placeholder parent, patch later
        leaf_groups = []
        for g in range(0, n_pages, 20):
            group = []
            for idx in range(g, min(g + 20, n_pages)):
                cid = c_target if (idx + 1) == target_page else c_blank
                pid = pb.add(
                    f"<< /Type /Page /Parent {{P}} 0 R /MediaBox [0 0 600 600] /Contents {cid} 0 R /Resources << /Font << /F1 {font_id} 0 R >> >> >>".encode(
                        "ascii"
                    )
                )
                group.append((pid, 1))
            leaf_groups.append(group)

        level = leaf_groups
        while len(level) > 1:
            next_nodes = []
            for grp in level:
                cnt = sum(c for _, c in grp)
                kids = " ".join(f"{oid} 0 R" for oid, _ in grp)
                nid = pb.add(
                    f"<< /Type /Pages /Parent {{P}} 0 R /Kids [{kids}] /Count {cnt} >>".encode("ascii")
                )
                for oid, _ in grp:
                    pb.objs[oid - 1] = pb.objs[oid - 1].replace(b"{P}", str(nid).encode("ascii"))
                next_nodes.append((nid, cnt))
            level = [next_nodes[i : i + 20] for i in range(0, len(next_nodes), 20)]

        root_kids = " ".join(f"{oid} 0 R" for oid, _ in level[0])
        root_pages = pb.add(f"<< /Type /Pages /Kids [{root_kids}] /Count {n_pages} >>".encode("ascii"))
        for oid, _ in level[0]:
            pb.objs[oid - 1] = pb.objs[oid - 1].replace(b"{P}", str(root_pages).encode("ascii"))
        pb.objs[0] = f"<< /Type /Catalog /Pages {root_pages} 0 R >>".encode("ascii")
        p.write_bytes(pb.build(1))
    items.append(("B02_pagetree_20k", "B:PageTree", p, 13579))

    # B3: Content Lexing & Graphics State Churn (120k ops)
    p = SYNTH_DIR / "B03_ops_state.pdf"
    if not p.exists():
        cmds = ["0.98 0.98 0.99 rg 0 0 600 600 re f"]
        for i in range(20000):
            x = rng.uniform(10, 560)
            y = rng.uniform(10, 560)
            w = rng.uniform(4, 28)
            h = rng.uniform(4, 28)
            r, g, b = rng.uniform(0.05, 0.95), rng.uniform(0.05, 0.95), rng.uniform(0.05, 0.95)
            cmds.append(f"q {r:.2f} {g:.2f} {b:.2f} rg {x:.1f} {y:.1f} {w:.1f} {h:.1f} re f Q")
        write_single_page_pdf(p, ("\n".join(cmds) + "\n").encode("ascii"))
    items.append(("B03_ops_state", "B:ContentOps", p, 1))

    # B4: Vector Paths & Self-Intersecting Cubics (20k cubics + EO/NZ fills)
    p = SYNTH_DIR / "B04_paths_curves.pdf"
    if not p.exists():
        cmds = ["1 1 1 rg 0 0 600 600 re f"]
        for i in range(4000):
            cx = rng.uniform(30, 570)
            cy = rng.uniform(30, 570)
            rad = rng.uniform(8, 45)
            r, g, b = rng.uniform(0.05, 0.9), rng.uniform(0.05, 0.9), rng.uniform(0.05, 0.9)
            op = "f*" if (i % 2 == 0) else "f"
            pts = []
            for k in range(5):
                a = k * 2.0 * math.pi / 5.0 + rng.uniform(-0.2, 0.2)
                pts.append((cx + rad * math.cos(a), cy + rad * math.sin(a)))
            parts = [f"{r:.2f} {g:.2f} {b:.2f} rg {pts[0][0]:.1f} {pts[0][1]:.1f} m"]
            for k in range(5):
                p1 = pts[k]
                p2 = pts[(k + 2) % 5]
                c1x = 0.5 * (p1[0] + p2[0]) + rng.uniform(-rad * 0.5, rad * 0.5)
                c1y = 0.5 * (p1[1] + p2[1]) + rng.uniform(-rad * 0.5, rad * 0.5)
                c2x = cx + rng.uniform(-rad * 0.4, rad * 0.4)
                c2y = cy + rng.uniform(-rad * 0.4, rad * 0.4)
                parts.append(f"{c1x:.1f} {c1y:.1f} {c2x:.1f} {c2y:.1f} {p2[0]:.1f} {p2[1]:.1f} c")
            parts.append(f"h {op}")
            cmds.append(" ".join(parts))
        write_single_page_pdf(p, ("\n".join(cmds) + "\n").encode("ascii"))
    items.append(("B04_paths_curves", "B:VectorFill", p, 1))

    # B5: Stroking, Joins, Caps & Dashes (18k stroked segments)
    p = SYNTH_DIR / "B05_strokes_dashes.pdf"
    if not p.exists():
        cmds = ["0.99 0.99 0.98 rg 0 0 600 600 re f"]
        dash_specs = ["[] 0 d", "[6 3] 0 d", "[10 4 2 4] 2 d", "[3 3] 1 d"]
        for i in range(3000):
            lw = rng.choice([0.5, 1.2, 2.5, 4.0])
            lj = i % 3
            lc = (i // 3) % 3
            ds = dash_specs[i % len(dash_specs)]
            r, g, b = rng.uniform(0.05, 0.85), rng.uniform(0.05, 0.85), rng.uniform(0.05, 0.85)
            x, y = rng.uniform(20, 580), rng.uniform(20, 580)
            seg = [f"{r:.2f} {g:.2f} {b:.2f} RG {lw} w {lj} j {lc} J {ds} {x:.1f} {y:.1f} m"]
            for _ in range(6):
                x = max(10, min(590, x + rng.uniform(-45, 45)))
                y = max(10, min(590, y + rng.uniform(-45, 45)))
                seg.append(f"{x:.1f} {y:.1f} l")
            seg.append("S")
            cmds.append(" ".join(seg))
        write_single_page_pdf(p, ("\n".join(cmds) + "\n").encode("ascii"))
    items.append(("B05_strokes_dashes", "B:Stroking", p, 1))

    # B6: Clips, Transparency Groups & Blend Modes
    p = SYNTH_DIR / "B06_clip_trans.pdf"
    if not p.exists():
        pb = PdfBuilder("1.6")
        pb.add(b"<< /Type /Catalog /Pages 2 0 R >>")
        pb.add(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        pb.add(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R "
            b"/Group << /S /Transparency /CS /DeviceRGB /I true >> "
            b"/Resources << /ExtGState << /GS1 5 0 R /GS2 6 0 R /GS3 7 0 R /GS4 8 0 R >> /XObject << /FM1 9 0 R >> >> >>"
        )
        cmds = ["0.96 0.96 0.97 rg 0 0 600 600 re f"]
        # Draw checkerboard base
        for gy in range(0, 600, 40):
            for gx in range(0, 600, 40):
                if ((gx // 40) + (gy // 40)) % 2 == 0:
                    cmds.append(f"0.86 0.88 0.92 rg {gx} {gy} 40 40 re f")
        # 24 nested/clipped translucent layers with different blend modes
        gs_names = ["/GS1", "/GS2", "/GS3", "/GS4"]
        for i in range(48):
            cx = 60 + (i % 8) * 68
            cy = 75 + (i // 8) * 86
            r1 = 52
            k = 0.5523 * r1
            # Circle clip path
            cmds.append("q")
            cmds.append(
                f"{cx+r1:.1f} {cy:.1f} m "
                f"{cx+r1:.1f} {cy+k:.1f} {cx+k:.1f} {cy+r1:.1f} {cx:.1f} {cy+r1:.1f} c "
                f"{cx-k:.1f} {cy+r1:.1f} {cx-r1:.1f} {cy+k:.1f} {cx-r1:.1f} {cy:.1f} c "
                f"{cx-r1:.1f} {cy-k:.1f} {cx-k:.1f} {cy-r1:.1f} {cx:.1f} {cy-r1:.1f} c "
                f"{cx+k:.1f} {cy-r1:.1f} {cx+r1:.1f} {cy-k:.1f} {cx+r1:.1f} {cy:.1f} c W n"
            )
            cmds.append(f"{gs_names[i % 4]} gs")
            cmds.append(f"1 0 0 1 {cx-45:.1f} {cy-45:.1f} cm /FM1 Do")
            cmds.append("Q")
        pb.add_stream("", ("\n".join(cmds) + "\n").encode("ascii"))
        pb.add(b"<< /Type /ExtGState /ca 0.65 /CA 0.65 /BM /Multiply >>")
        pb.add(b"<< /Type /ExtGState /ca 0.72 /CA 0.72 /BM /Screen >>")
        pb.add(b"<< /Type /ExtGState /ca 0.60 /CA 0.60 /BM /Overlay >>")
        pb.add(b"<< /Type /ExtGState /ca 0.55 /CA 0.55 /BM /Normal >>")
        form_ops = (
            b"0.92 0.25 0.20 rg 5 5 55 55 re f\n"
            b"0.18 0.62 0.88 rg 25 25 60 60 re f\n"
            b"0.95 0.76 0.12 rg 40 10 45 70 re f\n"
        )
        pb.add_stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 90 90] /Group << /S /Transparency /CS /DeviceRGB /I true >> ",
            form_ops,
        )
        p.write_bytes(pb.build(1))
    items.append(("B06_clip_trans", "B:ClipTrans", p, 1))

    # B7: 100 Rotated/Skewed Images + Large Downsampled Raster
    p = SYNTH_DIR / "B07_images_rot.pdf"
    if not p.exists():
        pb = PdfBuilder("1.5")
        pb.add(b"<< /Type /Catalog /Pages 2 0 R >>")
        pb.add(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        pb.add(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R "
            b"/Resources << /XObject << /Big 5 0 R /Tile 6 0 R >> >> >>"
        )
        cmds = ["q 580 0 0 580 10 10 cm /Big Do Q"]
        for i in range(100):
            cx = rng.uniform(40, 560)
            cy = rng.uniform(40, 560)
            sc = rng.uniform(28, 72)
            ang = rng.uniform(0, 2 * math.pi)
            c, s = sc * math.cos(ang), sc * math.sin(ang)
            cmds.append(f"q {c:.2f} {s:.2f} {-s:.2f} {c:.2f} {cx:.1f} {cy:.1f} cm /Tile Do Q")
        pb.add_stream("", ("\n".join(cmds) + "\n").encode("ascii"))
        # Big 1024x1024 gradient+rings
        bw, bh = 1024, 1024
        xs = np.linspace(-1, 1, bw, dtype=np.float32)
        xx, yy = np.meshgrid(xs, xs)
        rr = np.sqrt(xx * xx + yy * yy)
        big = np.stack(
            [
                np.clip(210 - 90 * rr, 40, 240),
                np.clip(225 - 60 * np.abs(xx), 40, 240),
                np.clip(240 - 80 * np.abs(yy), 40, 245),
            ],
            axis=2,
        ).astype(np.uint8)
        pb.add_stream(
            f"/Type /XObject /Subtype /Image /Width {bw} /Height {bh} /ColorSpace /DeviceRGB /BitsPerComponent 8 ",
            big.tobytes(),
        )
        # Small 128x128 detailed tile
        tw = 128
        tx = np.linspace(0, 1, tw, dtype=np.float32)
        txx, tyy = np.meshgrid(tx, tx)
        tile = np.stack(
            [
                (127 + 120 * np.sin(txx * 16)).astype(np.uint8),
                (127 + 120 * np.cos(tyy * 16)).astype(np.uint8),
                (127 + 120 * np.sin((txx - tyy) * 12)).astype(np.uint8),
            ],
            axis=2,
        )
        pb.add_stream(
            f"/Type /XObject /Subtype /Image /Width {tw} /Height {tw} /ColorSpace /DeviceRGB /BitsPerComponent 8 ",
            tile.tobytes(),
        )
        p.write_bytes(pb.build(1))
    items.append(("B07_images_rot", "B:Images", p, 1))

    # B8: Rotated Tiling Patterns
    p = SYNTH_DIR / "B08_tiling_pattern.pdf"
    if not p.exists():
        pb = PdfBuilder("1.5")
        pb.add(b"<< /Type /Catalog /Pages 2 0 R >>")
        pb.add(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        pb.add(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R "
            b"/Resources << /Pattern << /P1 5 0 R /P2 6 0 R >> >> >>"
        )
        cmds = [
            "0.98 0.98 0.98 rg 0 0 600 600 re f",
            "/Pattern cs /P1 scn 20 20 560 560 re f",
            "/Pattern cs /P2 scn",
        ]
        for i in range(16):
            x = 40 + (i % 4) * 135
            y = 40 + (i // 4) * 135
            cmds.append(f"{x} {y} 110 110 re f")
        pb.add_stream("", ("\n".join(cmds) + "\n").encode("ascii"))
        pat1 = (
            b"0.18 0.42 0.72 rg 0 0 12 12 re f\n"
            b"0.90 0.94 0.98 rg 12 0 12 12 re f\n"
            b"0.90 0.94 0.98 rg 0 12 12 12 re f\n"
            b"0.25 0.56 0.80 rg 12 12 12 12 re f\n"
            b"0.85 0.30 0.22 RG 1.5 w 0 0 m 24 24 l S\n"
        )
        pb.add_stream(
            "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 24 24] "
            "/XStep 24 /YStep 24 /Matrix [0.866 0.5 -0.5 0.866 0 0] /Resources << >> ",
            pat1,
        )
        pat2 = (
            b"0.95 0.82 0.25 rg 2 2 14 14 re f\n"
            b"0.16 0.60 0.38 RG 2 w 0 9 m 18 9 l 9 0 m 9 18 l S\n"
        )
        pb.add_stream(
            "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 18 18] "
            "/XStep 18 /YStep 18 /Matrix [0.707 -0.707 0.707 0.707 0 0] /Resources << >> ",
            pat2,
        )
        p.write_bytes(pb.build(1))
    items.append(("B08_tiling_pattern", "B:Patterns", p, 1))

    # B9: Type-4 Gouraud Triangle Mesh (1,200 triangles) + Axial + Radial Shadings
    p = SYNTH_DIR / "B09_mesh_shading.pdf"
    if not p.exists():
        pb = PdfBuilder("1.5")
        pb.add(b"<< /Type /Catalog /Pages 2 0 R >>")
        pb.add(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        pb.add(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R "
            b"/Resources << /Shading << /ShMesh 5 0 R /ShAx 6 0 R /ShRad 7 0 R >> >> >>"
        )
        content = (
            b"q 20 20 560 360 re W n /ShMesh sh Q\n"
            b"q 20 400 270 180 re W n /ShAx sh Q\n"
            b"q 310 400 270 180 re W n /ShRad sh Q\n"
        )
        pb.add_stream("", content)
        # Build 25x24 grid = 1,200 triangles in Type 4 Free-Form Gouraud mesh
        # BitsPerCoordinate 16, BitsPerComponent 8, BitsPerFlag 8
        gx_n, gy_n = 25, 24
        mesh_bytes = bytearray()

        def vtx(ix, iy):
            u = ix / gx_n
            v = iy / gy_n
            px = int(round(u * 65535))
            py = int(round(v * 65535))
            cr = int(round(127.5 + 120 * math.sin(u * 6.0 + v * 3.0)))
            cg = int(round(127.5 + 120 * math.cos(v * 7.0 - u * 2.0)))
            cb = int(round(127.5 + 120 * math.sin((u - v) * 5.0)))
            return struct.pack(">BHHBBB", 0, px, py, cr, cg, cb)

        for iy in range(gy_n):
            for ix in range(gx_n):
                mesh_bytes.extend(vtx(ix, iy))
                mesh_bytes.extend(vtx(ix + 1, iy))
                mesh_bytes.extend(vtx(ix + 1, iy + 1))
                mesh_bytes.extend(vtx(ix, iy))
                mesh_bytes.extend(vtx(ix + 1, iy + 1))
                mesh_bytes.extend(vtx(ix, iy + 1))
        pb.add_stream(
            "/ShadingType 4 /ColorSpace /DeviceRGB /BitsPerCoordinate 16 /BitsPerComponent 8 "
            "/BitsPerFlag 8 /Decode [20 580 20 380 0 1 0 1 0 1] ",
            bytes(mesh_bytes),
        )
        # Axial shading (obj 6) & Radial shading (obj 7) using exponential function (obj 8)
        pb.add(
            b"<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [20 400 290 580] "
            b"/Extend [true true] /Function 8 0 R >>"
        )
        pb.add(
            b"<< /ShadingType 3 /ColorSpace /DeviceRGB /Coords [445 490 10 445 490 135] "
            b"/Extend [true true] /Function 8 0 R >>"
        )
        pb.add(b"<< /FunctionType 2 /Domain [0 1] /C0 [0.10 0.25 0.75] /C1 [0.95 0.55 0.12] /N 1.0 >>")
        p.write_bytes(pb.build(1))
    items.append(("B09_mesh_shading", "B:Shading", p, 1))

    # B10: Type-1 Function-Based Shading with Type-4 PostScript function (~25 ops/px)
    p = SYNTH_DIR / "B10_ps_func.pdf"
    if not p.exists():
        pb = PdfBuilder("1.5")
        pb.add(b"<< /Type /Catalog /Pages 2 0 R >>")
        pb.add(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        pb.add(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R "
            b"/Resources << /Shading << /ShPS 5 0 R >> >> >>"
        )
        pb.add_stream("", b"q 20 20 560 560 re W n /ShPS sh Q\n")
        pb.add(
            b"<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 1 0 1] "
            b"/Matrix [560 0 0 560 20 20] /Function 6 0 R >>"
        )
        ps_code = (
            b"{ 2 copy 720 mul sin exch 540 mul cos add 0.25 mul 0.5 add "
            b"3 1 roll 2 copy add 900 mul sin 0.5 mul 0.5 add "
            b"3 1 roll sub 1080 mul cos 0.5 mul 0.5 add }"
        )
        pb.add_stream("/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1] ", ps_code, compress=False)
        p.write_bytes(pb.build(1))
    items.append(("B10_ps_func", "B:PSFunc", p, 1))

    # B11: Dense Multi-Font Typography (4,000 glyphs, rotated & scaled)
    p = SYNTH_DIR / "B11_typography.pdf"
    if not p.exists():
        pb = PdfBuilder("1.5")
        pb.add(b"<< /Type /Catalog /Pages 2 0 R >>")
        pb.add(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        pb.add(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R "
            b"/Resources << /Font << /F1 5 0 R /F2 6 0 R /F3 7 0 R /F4 8 0 R >> >> >>"
        )
        words = [
            "Typography", "Benchmarks", "Performance", "Rasterizer", "Vector", "Subpixel",
            "AntiAlias", "Throughput", "Memory", "Deterministic", "ISO32000", "Graphics",
        ]
        cmds = ["0.99 0.99 0.98 rg 0 0 600 600 re f", "BT"]
        fonts = ["/F1", "/F2", "/F3", "/F4"]
        y = 578.0
        for row in range(68):
            f = fonts[row % 4]
            sz = 7.5 + (row % 4) * 1.2
            r, g, b = (0.1, 0.1, 0.15) if row % 5 else (0.12, 0.35, 0.68)
            line = " ".join(rng.choice(words) for _ in range(7))
            cmds.append(f"{r:.2f} {g:.2f} {b:.2f} rg {f} {sz:.1f} Tf 1 0 0 1 20 {y:.1f} Tm ({line}) Tj")
            y -= 8.2
        # Add 12 rotated callout labels
        for i in range(12):
            ang = rng.uniform(-0.35, 0.35)
            c, s = math.cos(ang), math.sin(ang)
            x = rng.uniform(50, 420)
            yy = rng.uniform(60, 540)
            cmds.append(f"0.78 0.18 0.15 rg /F2 14 Tf {c:.3f} {s:.3f} {-s:.3f} {c:.3f} {x:.1f} {yy:.1f} Tm (PDF-Bench #{i+1}) Tj")
        cmds.append("ET")
        pb.add_stream("", ("\n".join(cmds) + "\n").encode("ascii"))
        pb.add(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
        pb.add(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>")
        pb.add(b"<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>")
        pb.add(b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>")
        p.write_bytes(pb.build(1))
    items.append(("B11_typography", "B:Typography", p, 1))

    # B12: Multi-Producer Diversity — Generated with pycairo (Cairo PDFSurface)
    p = SYNTH_DIR / "B12_cairo_mixed.pdf"
    if not p.exists():
        surf = cairo.PDFSurface(str(p), 600, 600)
        ctx = cairo.Context(surf)
        # Background gradient
        pat = cairo.LinearGradient(0, 0, 600, 600)
        pat.add_color_stop_rgb(0.0, 0.97, 0.98, 1.0)
        pat.add_color_stop_rgb(1.0, 0.91, 0.94, 0.98)
        ctx.set_source(pat)
        ctx.rectangle(0, 0, 600, 600)
        ctx.fill()
        # Grid & plot curves
        ctx.set_source_rgba(0.75, 0.80, 0.88, 0.6)
        ctx.set_line_width(0.8)
        for g in range(40, 580, 40):
            ctx.move_to(g, 60)
            ctx.line_to(g, 540)
            ctx.move_to(40, g)
            ctx.line_to(560, g)
        ctx.stroke()
        # Overlapping translucent radial circles
        colors = [(0.15, 0.45, 0.82), (0.85, 0.28, 0.22), (0.16, 0.65, 0.42), (0.90, 0.62, 0.12)]
        for i in range(18):
            cx = 90 + (i % 6) * 84
            cy = 140 + (i // 6) * 145
            rad = 48
            rg = cairo.RadialGradient(cx - 12, cy - 12, 4, cx, cy, rad)
            cr, cg, cb = colors[i % 4]
            rg.add_color_stop_rgba(0.0, min(1.0, cr + 0.25), min(1.0, cg + 0.25), min(1.0, cb + 0.25), 0.85)
            rg.add_color_stop_rgba(1.0, cr, cg, cb, 0.35)
            ctx.set_source(rg)
            ctx.arc(cx, cy, rad, 0, 2 * math.pi)
            ctx.fill()
        # Crisp Bezier wave curves
        for k in range(5):
            ctx.set_source_rgba(*colors[k % 4], 0.9)
            ctx.set_line_width(2.2)
            ctx.move_to(40, 300 + (k - 2) * 35)
            for x in range(60, 565, 20):
                y = 300 + (k - 2) * 35 + 65 * math.sin(x * 0.02 + k * 0.9) * math.cos(x * 0.007)
                ctx.line_to(x, y)
            ctx.stroke()
        # Embedded Cairo/FreeType text
        ctx.select_font_face("Sans", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_BOLD)
        ctx.set_font_size(22)
        ctx.set_source_rgb(0.10, 0.14, 0.24)
        ctx.move_to(42, 46)
        ctx.show_text("PDF-Bench Multi-Producer Cairo Output")
        ctx.select_font_face("Sans", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
        ctx.set_font_size(12)
        ctx.set_source_rgb(0.28, 0.34, 0.44)
        ctx.move_to(42, 576)
        ctx.show_text("Gradients, alpha compositing, smooth curves, and subsetted TrueType glyphs")
        surf.show_page()
        surf.finish()
    items.append(("B12_cairo_mixed", "B:CairoProducer", p, 1))

    return items


def build_track_c():
    conf_pdfs = sorted((ARENA_DIR / "out" / "conforme").glob("*.pdf"))
    host_pdfs = sorted((ARENA_DIR / "out" / "hostil").glob("*.pdf"))
    conf = [(f"C_{p.stem}", "C:Conformance", p, 1) for p in conf_pdfs]
    host = [(f"H_{p.stem}", "C:Hostile", p, 1) for p in host_pdfs]
    return conf, host


# ---------------------------------------------------------------------------
# Multi-Reference Consensus Arbiter (Poppler + Ghostscript)
# ---------------------------------------------------------------------------
def box_downsample_2x(arr: np.ndarray) -> np.ndarray:
    h, w, _ = arr.shape
    nh, nw = max(1, h // 2), max(1, w // 2)
    return np.asarray(
        Image.fromarray(arr.astype(np.uint8)).resize((nw, nh), Image.Resampling.BOX),
        dtype=np.float32,
    )


def build_reference(case_id: str, pdf: Path, page: int):
    REFS_DIR.mkdir(parents=True, exist_ok=True)
    meta_path = REFS_DIR / f"{case_id}.npz"
    if meta_path.exists():
        d = np.load(meta_path)
        has_ref = bool(d["has_ref"])
        if not has_ref:
            return None
        return {
            "w": int(d["w"]),
            "h": int(d["h"]),
            "lo": d["lo"],
            "hi": d["hi"],
            "energy": float(d["energy"]),
            "n_refs": int(d["n_refs"]),
        }

    with tempfile.TemporaryDirectory() as td:
        pop_im = None
        gs_im = None
        w = h = 0
        # 1. Poppler pdftoppm
        try:
            r = subprocess.run(
                ["pdftoppm", "-f", str(page), "-l", str(page), "-scale-to", str(SIDE), str(pdf), os.path.join(td, "pop")],
                capture_output=True,
                timeout=20,
            )
            ppms = sorted(glob.glob(os.path.join(td, "pop*.ppm")))
            if r.returncode == 0 and ppms:
                im = Image.open(ppms[0]).convert("RGB")
                w, h = im.size
                pop_im = np.asarray(im, dtype=np.float32)
        except Exception:
            pop_im = None

        # 2. Ghostscript matched to exact dimensions
        try:
            gs_out = os.path.join(td, "gs.ppm")
            if w > 0 and h > 0:
                gs_cmd = [
                    "gs", "-q", "-dNOPAUSE", "-dBATCH", "-dSAFER",
                    "-sDEVICE=ppmraw", f"-dFirstPage={page}", f"-dLastPage={page}",
                    f"-g{w}x{h}", "-dPDFFitPage", "-dUseCropBox",
                    "-dTextAlphaBits=4", "-dGraphicsAlphaBits=4",
                    f"-sOutputFile={gs_out}", str(pdf),
                ]
            else:
                gs_cmd = [
                    "gs", "-q", "-dNOPAUSE", "-dBATCH", "-dSAFER",
                    "-sDEVICE=ppmraw", f"-dFirstPage={page}", f"-dLastPage={page}",
                    "-r120", "-dUseCropBox", "-dTextAlphaBits=4", "-dGraphicsAlphaBits=4",
                    f"-sOutputFile={gs_out}", str(pdf),
                ]
            r = subprocess.run(gs_cmd, capture_output=True, timeout=25)
            if r.returncode == 0 and os.path.exists(gs_out) and os.path.getsize(gs_out) > 20:
                im = Image.open(gs_out).convert("RGB")
                if w == 0:
                    # Scale so max side == SIDE
                    mw, mh = im.size
                    sc = SIDE / max(mw, mh)
                    w, h = max(1, int(round(mw * sc))), max(1, int(round(mh * sc)))
                    im = im.resize((w, h), Image.Resampling.BILINEAR)
                elif im.size != (w, h):
                    im = im.resize((w, h), Image.Resampling.BILINEAR)
                gs_im = np.asarray(im, dtype=np.float32)
        except Exception:
            gs_im = None

    if pop_im is None and gs_im is None:
        np.savez_compressed(meta_path, has_ref=np.array(False))
        return None

    if pop_im is not None and gs_im is not None:
        p2, g2 = box_downsample_2x(pop_im), box_downsample_2x(gs_im)
        lo = np.minimum(p2, g2)
        hi = np.maximum(p2, g2)
        ref_mid = 0.5 * (p2 + g2)
        n_refs = 2
    else:
        only = pop_im if pop_im is not None else gs_im
        o2 = box_downsample_2x(only)
        # Give +/- 4/255 AA tolerance when only 1 reference succeeded
        lo = np.clip(o2 - 4.0, 0.0, 255.0)
        hi = np.clip(o2 + 4.0, 0.0, 255.0)
        ref_mid = o2
        n_refs = 1

    border = np.concatenate([ref_mid[0], ref_mid[-1], ref_mid[:, 0], ref_mid[:, -1]], axis=0)
    bg = np.median(border, axis=0)
    energy = float(np.abs(ref_mid - bg).mean())
    np.savez_compressed(
        meta_path,
        has_ref=np.array(True),
        w=np.array(w),
        h=np.array(h),
        lo=lo.astype(np.float32),
        hi=hi.astype(np.float32),
        energy=np.array(energy, dtype=np.float32),
        n_refs=np.array(n_refs),
    )
    return {"w": w, "h": h, "lo": lo, "hi": hi, "energy": energy, "n_refs": n_refs}


# ---------------------------------------------------------------------------
# Subprocess runner with exact kernel rusage via os.wait4
# ---------------------------------------------------------------------------
def run_reader_once(cmd_prefix, pdf: Path, page: int, timeout_s: float, need_ppm: bool):
    with tempfile.TemporaryDirectory() as td:
        pref = os.path.join(td, "out")
        tfile = os.path.join(td, "rusage.txt")
        full_cmd = [
            "/usr/bin/time", "-f", "%U %S %M %x", "-o", tfile,
        ] + list(cmd_prefix) + [str(pdf), str(SIDE), pref, str(page)]
        t0 = time.perf_counter()
        proc = subprocess.Popen(
            full_cmd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        timed_out = False
        try:
            proc.wait(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            timed_out = True
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait()
        wall_ms = (time.perf_counter() - t0) * 1000.0

        cpu_s = 0.0
        rss_mb = 0.0
        rc = proc.returncode if not timed_out else -9
        crashed = False

        if not timed_out and os.path.exists(tfile):
            lines = [ln.strip() for ln in Path(tfile).read_text().splitlines() if ln.strip()]
            # If /usr/bin/time recorded "Command terminated by signal N", that's line 0 and stats are last line
            for ln in lines:
                if "terminated by signal" in ln.lower():
                    crashed = True
            if lines:
                parts = lines[-1].split()
                if len(parts) >= 4:
                    try:
                        cpu_s = float(parts[0]) + float(parts[1])
                        rss_mb = float(parts[2]) / 1024.0
                        rc = int(parts[3])
                    except ValueError:
                        pass
        if not timed_out and (rc < 0 or rc >= 128):
            crashed = True

        ppm_arr = None
        ppm_size = None
        if need_ppm and not timed_out and not crashed and rc == 0:
            ppms = sorted(glob.glob(pref + "*.ppm"))
            if ppms and os.path.getsize(ppms[0]) > 20:
                try:
                    im = Image.open(ppms[0]).convert("RGB")
                    ppm_size = im.size
                    ppm_arr = np.asarray(im, dtype=np.float32)
                except Exception:
                    ppm_arr = None

        return {
            "wall_ms": wall_ms,
            "cpu_s": cpu_s,
            "rss_mb": rss_mb,
            "rc": rc,
            "timed_out": timed_out,
            "crashed": crashed,
            "ppm_size": ppm_size,
            "ppm_arr": ppm_arr,
        }


def score_image(ppm_arr, ppm_size, ref):
    if ppm_arr is None or ppm_size is None:
        return False, 0.0
    rw, rh = ppm_size
    if rw < 4 or rh < 4:
        return False, 0.0
    # Check if image is completely flat/blank
    std = float(ppm_arr.std())
    if ref is None:
        # No reference (e.g., PDF 2.0 Brotli): valid if non-blank
        return (std > 1.0), None

    energy = ref["energy"]
    if energy > 1.0 and std < 0.5:
        # Completely blank output on a page with real content
        return False, 0.0

    w, h = ref["w"], ref["h"]
    aspect_ref = w / max(h, 1)
    aspect_r = rw / max(rh, 1)
    aspect_ratio = min(aspect_ref, aspect_r) / max(aspect_ref, aspect_r)

    im = Image.fromarray(ppm_arr.astype(np.uint8))
    if (rw, rh) != (w, h):
        im = im.resize((w, h), Image.Resampling.BILINEAR)
    r2 = box_downsample_2x(np.asarray(im, dtype=np.float32))
    lo, hi = ref["lo"], ref["hi"]
    ierr = float((np.maximum(0.0, lo - r2) + np.maximum(0.0, r2 - hi)).mean())
    full_acc = math.exp(-ierr / 15.0)
    if energy > 1.0:
        ink_acc = max(0.0, 1.0 - ierr / energy)
        fid = 100.0 * (0.5 * full_acc + 0.5 * ink_acc)
    else:
        fid = 100.0 * full_acc
    if aspect_ratio < 0.95:
        fid *= aspect_ratio
    return True, fid


def geomean(vals):
    if not vals:
        return 0.0
    return math.exp(sum(math.log(max(v, 1e-9)) for v in vals) / len(vals))


def main():
    print("=== PDF-Bench: Building corpus & multi-reference consensus ===")
    track_a = build_track_a()
    track_b = generate_track_b()
    track_c_conf, track_c_host = build_track_c()
    print(f"Track A: {len(track_a)} real-world pages | Track B: {len(track_b)} synthetic pages")
    print(f"Track C: {len(track_c_conf)} conformance + {len(track_c_host)} hostile PDFs")

    # Build consensus references for Track A, B, and C-conformance
    refs = {}
    all_visual = track_a + track_b + track_c_conf
    t_ref0 = time.perf_counter()
    for cid, dom, pdf, pg in all_visual:
        refs[cid] = build_reference(cid, pdf, pg)
    n_two = sum(1 for r in refs.values() if r and r["n_refs"] == 2)
    n_one = sum(1 for r in refs.values() if r and r["n_refs"] == 1)
    n_none = sum(1 for r in refs.values() if r is None)
    print(f"References ready in {time.perf_counter()-t_ref0:.1f}s (2-ref consensus: {n_two}, 1-ref: {n_one}, none/PDF2.0: {n_none})")

    # Store per-case per-reader measurements
    ab_cases = track_a + track_b
    ab_data = {cid: {} for cid, _, _, _ in ab_cases}

    print(f"\n=== Running Track A + B ({len(ab_cases)} cases x {len(READERS)} readers x {ROUNDS_AB} interleaved rounds) ===")
    t_ab0 = time.perf_counter()
    for idx, (cid, dom, pdf, pg) in enumerate(ab_cases):
        rot = idx % len(READERS)
        order = READERS[rot:] + READERS[:rot]
        per_reader_runs = {rid: [] for rid, _, _ in READERS}
        per_reader_img = {}
        for rnd in range(ROUNDS_AB):
            for rid, rname, cmd in order:
                need_ppm = (rnd == 0)
                res = run_reader_once(cmd, pdf, pg, TIMEOUT_AB, need_ppm=need_ppm)
                if need_ppm:
                    valid, fid = score_image(res["ppm_arr"], res["ppm_size"], refs[cid])
                    per_reader_img[rid] = (valid, fid)
                per_reader_runs[rid].append({
                    "wall_ms": res["wall_ms"],
                    "cpu_s": res["cpu_s"],
                    "rss_mb": res["rss_mb"],
                    "rc": res["rc"],
                    "timed_out": res["timed_out"],
                    "crashed": res["crashed"],
                })
        # Aggregate median of rounds
        row_summary = []
        for rid, rname, _ in READERS:
            runs = per_reader_runs[rid]
            valid, fid = per_reader_img[rid]
            # If any round timed out or crashed, check majority
            ok_runs = [x for x in runs if x["rc"] == 0 and not x["timed_out"] and not x["crashed"]]
            valid = valid and (len(ok_runs) >= 2)
            walls = sorted(x["wall_ms"] for x in runs)
            cpus = sorted(x["cpu_s"] for x in runs)
            rsss = sorted(x["rss_mb"] for x in runs)
            med_w = walls[len(walls) // 2]
            med_c = cpus[len(cpus) // 2]
            med_r = rsss[len(rsss) // 2]
            ab_data[cid][rid] = {
                "valid": valid,
                "fid": fid,
                "wall_ms": round(med_w, 2),
                "cpu_s": round(med_c, 4),
                "rss_mb": round(med_r, 2),
                "rc": runs[0]["rc"],
                "timed_out": any(x["timed_out"] for x in runs),
                "crashed": any(x["crashed"] for x in runs),
            }
            tag = f"{med_w:6.1f}ms" if valid else ("  TOUT  " if ab_data[cid][rid]["timed_out"] else "  FAIL  ")
            row_summary.append(f"{rid[:4]}:{tag}")
        print(f"  [{idx+1:2d}/{len(ab_cases)}] {cid:22s} | " + " ".join(row_summary), flush=True)
    print(f"Track A + B completed in {time.perf_counter()-t_ab0:.1f}s")

    # Track C1: Conformance (33 PDFs, 1 interleaved pass)
    print(f"\n=== Running Track C1: Conformance ({len(track_c_conf)} PDFs x {len(READERS)} readers) ===")
    conf_data = {cid: {} for cid, _, _, _ in track_c_conf}
    for idx, (cid, dom, pdf, pg) in enumerate(track_c_conf):
        rot = idx % len(READERS)
        order = READERS[rot:] + READERS[:rot]
        for rid, _, cmd in order:
            res = run_reader_once(cmd, pdf, pg, TIMEOUT_CONF, need_ppm=True)
            valid, fid = score_image(res["ppm_arr"], res["ppm_size"], refs[cid])
            conf_data[cid][rid] = {
                "valid": valid,
                "fid": fid if fid is not None else 0.0,
                "wall_ms": round(res["wall_ms"], 2),
                "rc": res["rc"],
            }

    # Track C2: Hostile Resilience (24 PDFs, 1 interleaved pass)
    print(f"\n=== Running Track C2: Hostile Resilience ({len(track_c_host)} PDFs x {len(READERS)} readers) ===")
    host_data = {cid: {} for cid, _, _, _ in track_c_host}
    for idx, (cid, dom, pdf, pg) in enumerate(track_c_host):
        rot = idx % len(READERS)
        order = READERS[rot:] + READERS[:rot]
        for rid, _, cmd in order:
            res = run_reader_once(cmd, pdf, pg, TIMEOUT_HOSTILE, need_ppm=False)
            survived = (not res["timed_out"]) and (not res["crashed"]) and (res["rss_mb"] <= MAX_HOSTILE_RSS_MB)
            host_data[cid][rid] = {
                "survived": survived,
                "wall_ms": round(res["wall_ms"], 2),
                "rss_mb": round(res["rss_mb"], 2),
                "rc": res["rc"],
                "timed_out": res["timed_out"],
                "crashed": res["crashed"],
            }

    # -----------------------------------------------------------------------
    # Compute the 6 Orthogonal Dimension Scores (0 - 100)
    # -----------------------------------------------------------------------
    a_ids = [cid for cid, _, _, _ in track_a]
    b_ids = [cid for cid, _, _, _ in track_b]
    ab_ids = a_ids + b_ids
    c_ids = [cid for cid, _, _, _ in track_c_conf]
    h_ids = [cid for cid, _, _, _ in track_c_host]

    # Apply fidelity-gated validity so 0%-fidelity/corrupt renders cannot win Speed/CPU/RSS
    # Gate: on any case where at least one reader achieves >= 30% fidelity, a valid render
    # must achieve >= min(50.0, 0.70 * max_fid_on_case).
    for cid in ab_ids:
        fids = [ab_data[cid][rid]["fid"] for rid, _, _ in READERS if ab_data[cid][rid]["fid"] is not None]
        max_fid = max(fids) if fids else 0.0
        gate = min(50.0, 0.70 * max_fid) if max_fid >= 30.0 else 0.0
        for rid, _, _ in READERS:
            d = ab_data[cid][rid]
            if d["valid"] and d["fid"] is not None and d["fid"] < gate:
                d["valid"] = False
                d["rejected_low_fid"] = True

    # Precompute best valid per case for normalized speed, CPU, RSS
    best_wall = {}
    best_cpu = {}
    best_rss = {}
    for cid in ab_ids:
        valids = [ab_data[cid][rid] for rid, _, _ in READERS if ab_data[cid][rid]["valid"]]
        if valids:
            best_wall[cid] = min(max(v["wall_ms"], 1.0) for v in valids)
            best_cpu[cid] = min(max(v["cpu_s"], 0.01) for v in valids)
            best_rss[cid] = min(max(v["rss_mb"], 4.0) for v in valids)
        else:
            best_wall[cid] = 1.0
            best_cpu[cid] = 0.01
            best_rss[cid] = 4.0

    PENALTY_FLOOR = 0.05  # 20x slowdown / resource penalty cap for failed/blank/timeout

    dim_names = [
        ("real_speed", "Real-World Speed"),
        ("synth_speed", "Synthetic Speed"),
        ("compute_eff", "Compute Efficiency"),
        ("memory_eff", "Memory Efficiency"),
        ("fidelity", "Visual Fidelity"),
        ("compat_resil", "Compat & Resilience"),
    ]

    summary = {}
    for rid, rname, _ in READERS:
        # D1: Real-World Speed
        r_ratios = []
        for cid in a_ids:
            d = ab_data[cid][rid]
            if d["valid"]:
                r_ratios.append(max(PENALTY_FLOOR, min(1.0, best_wall[cid] / max(d["wall_ms"], 1.0))))
            else:
                r_ratios.append(PENALTY_FLOOR)
        d1 = 100.0 * geomean(r_ratios)

        # D2: Synthetic Speed
        s_ratios = []
        for cid in b_ids:
            d = ab_data[cid][rid]
            if d["valid"]:
                s_ratios.append(max(PENALTY_FLOOR, min(1.0, best_wall[cid] / max(d["wall_ms"], 1.0))))
            else:
                s_ratios.append(PENALTY_FLOOR)
        d2 = 100.0 * geomean(s_ratios)

        # D3: Compute Efficiency (CPU-seconds)
        c_ratios = []
        for cid in ab_ids:
            d = ab_data[cid][rid]
            if d["valid"]:
                c_ratios.append(max(PENALTY_FLOOR, min(1.0, best_cpu[cid] / max(d["cpu_s"], 0.01))))
            else:
                c_ratios.append(PENALTY_FLOOR)
        d3 = 100.0 * geomean(c_ratios)

        # D4: Memory Efficiency (Peak RSS)
        m_ratios = []
        for cid in ab_ids:
            d = ab_data[cid][rid]
            if d["valid"]:
                m_ratios.append(max(PENALTY_FLOOR, min(1.0, best_rss[cid] / max(d["rss_mb"], 4.0))))
            else:
                m_ratios.append(PENALTY_FLOOR)
        d4 = 100.0 * geomean(m_ratios)

        # D5: Visual Fidelity (40% Track A + 30% Track B + 30% Conformance)
        a_fids = [ab_data[cid][rid]["fid"] for cid in a_ids if ab_data[cid][rid]["fid"] is not None]
        b_fids = [ab_data[cid][rid]["fid"] for cid in b_ids if ab_data[cid][rid]["fid"] is not None]
        c_fids = [conf_data[cid][rid]["fid"] for cid in c_ids]
        fid_a = sum(a_fids) / len(a_fids) if a_fids else 0.0
        fid_b = sum(b_fids) / len(b_fids) if b_fids else 0.0
        fid_c = sum(c_fids) / len(c_fids) if c_fids else 0.0
        d5 = 0.40 * fid_a + 0.30 * fid_b + 0.30 * fid_c

        # D6: Compatibility & Resilience (50% Track A+B valid rate + 50% Hostile survival)
        ab_valid = sum(1 for cid in ab_ids if ab_data[cid][rid]["valid"])
        host_ok = sum(1 for cid in h_ids if host_data[cid][rid]["survived"])
        d6 = 50.0 * (ab_valid / len(ab_ids)) + 50.0 * (host_ok / len(h_ids))

        dims = {
            "real_speed": round(d1, 2),
            "synth_speed": round(d2, 2),
            "compute_eff": round(d3, 2),
            "memory_eff": round(d4, 2),
            "fidelity": round(d5, 2),
            "compat_resil": round(d6, 2),
        }
        best_k = max(dims, key=dims.get)
        worst_k = min(dims, key=dims.get)
        mean_all = sum(dims.values()) / len(dims)
        gmean_all = geomean(list(dims.values()))

        # Auxiliary raw aggregates for transparency
        valid_a_walls = [ab_data[cid][rid]["wall_ms"] for cid in a_ids if ab_data[cid][rid]["valid"]]
        valid_b_walls = [ab_data[cid][rid]["wall_ms"] for cid in b_ids if ab_data[cid][rid]["valid"]]
        valid_rss = [ab_data[cid][rid]["rss_mb"] for cid in ab_ids if ab_data[cid][rid]["valid"]]

        summary[rid] = {
            "name": rname,
            "dims": dims,
            "best_dim": best_k,
            "best_label": dict(dim_names)[best_k],
            "best_score": dims[best_k],
            "worst_dim": worst_k,
            "worst_label": dict(dim_names)[worst_k],
            "worst_score": dims[worst_k],
            "overall_mean": round(mean_all, 2),
            "overall_geomean": round(gmean_all, 2),
            "ab_valid": ab_valid,
            "ab_total": len(ab_ids),
            "a_valid": sum(1 for cid in a_ids if ab_data[cid][rid]["valid"]),
            "b_valid": sum(1 for cid in b_ids if ab_data[cid][rid]["valid"]),
            "hostile_ok": host_ok,
            "hostile_total": len(h_ids),
            "fid_a": round(fid_a, 2),
            "fid_b": round(fid_b, 2),
            "fid_c": round(fid_c, 2),
            "median_rss_mb": round(sorted(valid_rss)[len(valid_rss) // 2], 1) if valid_rss else 0.0,
            "max_rss_mb": round(max(valid_rss), 1) if valid_rss else 0.0,
            "gmean_a_ms": round(geomean(valid_a_walls), 1) if valid_a_walls else 0.0,
            "gmean_b_ms": round(geomean(valid_b_walls), 1) if valid_b_walls else 0.0,
        }

    # Print clean summary table
    print("\n" + "=" * 116)
    print("PDF-Bench RESULTS — All Locally Compiled PDF Readers (AMD Ryzen AI 9 365, Linux x86-64, LADO=1000)")
    print("=" * 116)
    hdr = f"{'Reader':<17} {'RealSpd':>7} {'SynSpd':>7} {'CPU-Eff':>7} {'Mem-Eff':>7} {'Fidel':>7} {'Compat':>7} | {'Mean':>6} {'Best':>14} {'Worst':>16}"
    print(hdr)
    print("-" * 116)
    ranked = sorted(summary.values(), key=lambda x: x["overall_mean"], reverse=True)
    short_lbl = {
        "real_speed": "RealSpd",
        "synth_speed": "SynSpd",
        "compute_eff": "CPU-Eff",
        "memory_eff": "Mem-Eff",
        "fidelity": "Fidel",
        "compat_resil": "Compat",
    }
    for r in ranked:
        d = r["dims"]
        b_str = f"{r['best_score']:5.1f}({short_lbl[r['best_dim']]})"
        w_str = f"{r['worst_score']:5.1f}({short_lbl[r['worst_dim']]})"
        print(
            f"{r['name']:<17} {d['real_speed']:7.1f} {d['synth_speed']:7.1f} {d['compute_eff']:7.1f} "
            f"{d['memory_eff']:7.1f} {d['fidelity']:7.1f} {d['compat_resil']:7.1f} | "
            f"{r['overall_mean']:6.1f} {b_str:>14} {w_str:>16}"
        )
    print("-" * 116)
    for r in ranked:
        print(
            f"  {r['name']:<17} Valid A+B: {r['a_valid']:2d}/24 + {r['b_valid']:2d}/12 = {r['ab_valid']:2d}/36 | "
            f"Hostile: {r['hostile_ok']:2d}/24 | Fid(A/B/C): {r['fid_a']:4.1f}/{r['fid_b']:4.1f}/{r['fid_c']:4.1f} | "
            f"Med/Max RSS: {r['median_rss_mb']:5.1f}/{r['max_rss_mb']:6.1f} MB"
        )

    out_payload = {
        "meta": {
            "seed": SEED,
            "side": SIDE,
            "rounds_ab": ROUNDS_AB,
            "track_a_count": len(track_a),
            "track_b_count": len(track_b),
            "track_c_conf_count": len(track_c_conf),
            "track_c_hostile_count": len(track_c_host),
            "dim_names": dim_names,
            "host": "AMD Ryzen AI 9 365 (20T), Linux x86-64",
        },
        "summary": summary,
        "track_a_cases": [{"id": cid, "domain": dom, "file": pdf.name, "page": pg} for cid, dom, pdf, pg in track_a],
        "track_b_cases": [{"id": cid, "domain": dom, "file": pdf.name, "page": pg} for cid, dom, pdf, pg in track_b],
        "ab_data": ab_data,
        "conf_data": conf_data,
        "host_data": host_data,
    }
    RESULTS_PATH.write_text(json.dumps(out_payload, indent=2))
    print(f"\nSaved full results to {RESULTS_PATH}")


if __name__ == "__main__":
    main()
