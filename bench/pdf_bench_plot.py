#!/usr/bin/env python3
"""
Generate a crisp, publication-quality single-page vector PDF plot from
bench/pdf_bench_results.json using pycairo (cairo.PDFSurface).

Output: bench/pdf_bench_plot.pdf (Landscape A4, 842 x 595 pt, 1 page).
Main plot: 2-Axis Scatter (X = Best Dimension Score vs Y = Worst Dimension Score),
bubble size = Overall Mean Score, diagonal balance frontier, elite zone,
plus a compact 6-dimension heatmap breakdown on the right.
"""

import json
import math
from pathlib import Path

import cairo

REPO_ROOT = Path(__file__).resolve().parent.parent
RESULTS_PATH = REPO_ROOT / "bench" / "pdf_bench_results.json"
OUT_PDF = REPO_ROOT / "bench" / "pdf_bench_plot.pdf"

# Landscape A4 in PostScript points
W, H = 842.0, 595.0

PALETTE = {
    "corpeti": (0.145, 0.388, 0.922),     # Royal Blue #2563EB
    "boquitapdf": (0.051, 0.580, 0.533),  # Teal #0D9488
    "pdfinitivo": (0.851, 0.467, 0.024),  # Amber #D97706
    "centollo": (0.486, 0.227, 0.929),    # Violet #7C3AED
    "galgo": (0.882, 0.114, 0.282),       # Rose #E11D48
    "anacleto": (0.392, 0.455, 0.545),    # Slate #64748B
}

SHORT_DIM = {
    "real_speed": "RealSpd",
    "synth_speed": "SynSpd",
    "compute_eff": "CPU-Eff",
    "memory_eff": "Mem-Eff",
    "fidelity": "Fidelity",
    "compat_resil": "Compat",
}

DIM_ORDER = [
    ("real_speed", "Real"),
    ("synth_speed", "Synth"),
    ("compute_eff", "CPU"),
    ("memory_eff", "Mem"),
    ("fidelity", "Fid"),
    ("compat_resil", "Cmp"),
]


def rounded_rect(ctx, x, y, w, h, r):
    r = min(r, w / 2.0, h / 2.0)
    ctx.new_sub_path()
    ctx.arc(x + w - r, y + r, r, -math.pi / 2, 0)
    ctx.arc(x + w - r, y + h - r, r, 0, math.pi / 2)
    ctx.arc(x + r, y + h - r, r, math.pi / 2, math.pi)
    ctx.arc(x + r, y + r, r, math.pi, 3 * math.pi / 2)
    ctx.close_path()


def draw_text(ctx, text, x, y, size=10.0, bold=False, color=(0.06, 0.09, 0.16), align="left", family="Sans"):
    weight = cairo.FONT_WEIGHT_BOLD if bold else cairo.FONT_WEIGHT_NORMAL
    ctx.select_font_face(family, cairo.FONT_SLANT_NORMAL, weight)
    ctx.set_font_size(size)
    ext = ctx.text_extents(text)
    if align == "center":
        tx = x - (ext.width / 2.0 + ext.x_bearing)
    elif align == "right":
        tx = x - (ext.width + ext.x_bearing)
    else:
        tx = x
    if len(color) == 3:
        ctx.set_source_rgb(*color)
    else:
        ctx.set_source_rgba(*color)
    ctx.move_to(tx, y)
    ctx.show_text(text)
    return ext.width


def heat_color(score):
    """Map 0..100 score to a clean pastel-to-rich tile fill and legible ink color."""
    s = max(0.0, min(100.0, score))
    if s >= 85.0:
        t = (s - 85.0) / 15.0
        bg = (0.14 - 0.04 * t, 0.56 + 0.08 * t, 0.42 + 0.10 * t)
        fg = (1.0, 1.0, 1.0)
    elif s >= 65.0:
        t = (s - 65.0) / 20.0
        bg = (0.86 - 0.56 * t, 0.94 - 0.16 * t, 0.88 - 0.24 * t)
        fg = (0.08, 0.26, 0.18)
    elif s >= 40.0:
        t = (s - 40.0) / 25.0
        bg = (0.99 - 0.05 * t, 0.91 + 0.05 * t, 0.72 + 0.10 * t)
        fg = (0.42, 0.24, 0.03)
    else:
        t = s / 40.0
        bg = (0.98, 0.80 + 0.10 * t, 0.82 + 0.08 * t)
        fg = (0.55, 0.09, 0.16)
    return bg, fg


def place_labels(points, px0, py0, pw, ph):
    """
    Deterministic grid-search label placement inside plot bounds [px0, px0+pw] x [py0, py0+ph]
    strictly avoiding all bubbles (with halos), previously placed label boxes,
    and leader-line crossings.
    """
    placed = []
    placed_segs = []

    def rects_overlap(a, b, pad=3.5):
        return not (
            a[0] + a[2] + pad <= b[0]
            or b[0] + b[2] + pad <= a[0]
            or a[1] + a[3] + pad <= b[1]
            or b[1] + b[3] + pad <= a[1]
        )

    def box_hits_circle(bx, by, bw, bh, cx, cy, r):
        nx = max(bx, min(cx, bx + bw))
        ny = max(by, min(cy, by + bh))
        return math.hypot(nx - cx, ny - cy) < (r + 5.5)

    def seg_crosses_rect(x1, y1, x2, y2, rect):
        rx, ry, rw, rh = rect
        for i in range(1, 10):
            t = i / 10.0
            px = x1 + (x2 - x1) * t
            py = y1 + (y2 - y1) * t
            if rx - 2 <= px <= rx + rw + 2 and ry - 2 <= py <= ry + rh + 2:
                return True
        return False

    def segs_intersect(a, b, c, d):
        def ccw(p1, p2, p3):
            return (p3[1] - p1[1]) * (p2[0] - p1[0]) > (p2[1] - p1[1]) * (p3[0] - p1[0])
        return (ccw(a, c, d) != ccw(b, c, d)) and (ccw(a, b, c) != ccw(a, b, d))

    results = {}
    # Place from lowest Y (bottom-most) upward or highest Y downward — bottom-up keeps Galgo anchored right next to its bubble!
    ordered = sorted(points, key=lambda p: (p["wy"], p["bx"]))
    for pt in ordered:
        bw, bh = pt["box_w"], pt["box_h"]
        cx, cy = pt["cx"], pt["cy"]
        best_cand = None
        best_pen = 1e12
        xs = [px0 + 6.0 + i * 7.0 for i in range(int((pw - bw - 12.0) / 7.0) + 1)]
        ys = [py0 + 6.0 + j * 5.0 for j in range(int((ph - bh - 12.0) / 5.0) + 1)]
        for bx in xs:
            for by in ys:
                cand = (bx, by, bw, bh)
                pen = 0.0
                for other in points:
                    if box_hits_circle(bx, by, bw, bh, other["cx"], other["cy"], other["rad"] + 3.5):
                        pen += 1e7
                for pr in placed:
                    if rects_overlap(cand, pr, pad=4.0):
                        pen += 1e7
                # Avoid upper-left "Worst > Best" text & upper-right "ELITE & BALANCED" badge
                if bx < px0 + pw * 0.48 and by < py0 + ph * 0.36:
                    pen += 5000.0
                if bx + bw > px0 + pw * 0.70 and by < py0 + ph * 0.36:
                    pen += 5000.0
                # Anchor leader line cleanly from nearest box edge
                lx = max(bx, min(cx, bx + bw))
                ly = max(by, min(cy, by + bh))
                for pr in placed:
                    if seg_crosses_rect(cx, cy, lx, ly, pr):
                        pen += 5e5
                for sx1, sy1, sx2, sy2 in placed_segs:
                    if segs_intersect((cx, cy), (lx, ly), (sx1, sy1), (sx2, sy2)):
                        pen += 2e5
                # Keep leader line short and close to bubble's Y
                dist = math.hypot(lx - cx, ly - cy)
                pen += dist * 1.8 + abs((by + bh / 2.0) - cy) * 0.7
                if pen < best_pen:
                    best_pen = pen
                    best_cand = cand
        bx, by, bw, bh = best_cand
        lx = max(bx, min(cx, bx + bw))
        ly = max(by, min(cy, by + bh))
        placed.append(best_cand)
        placed_segs.append((cx, cy, lx, ly))
        results[pt["rid"]] = best_cand
    return results


def render_pdf(data):
    summary = data["summary"]
    ranked = sorted(summary.items(), key=lambda kv: kv[1]["overall_mean"], reverse=True)

    surf = cairo.PDFSurface(str(OUT_PDF), W, H)
    ctx = cairo.Context(surf)

    # 1. Clean warm off-white page background
    ctx.set_source_rgb(0.984, 0.988, 0.996)
    ctx.rectangle(0, 0, W, H)
    ctx.fill()

    # Subtle top accent bar
    ctx.set_source_rgb(0.145, 0.388, 0.922)
    ctx.rectangle(0, 0, W, 4.5)
    ctx.fill()

    # 2. Header
    draw_text(ctx, "PDF-Bench: Multi-Dimensional Benchmark of Local PDF Readers", 32, 34, size=16.5, bold=True, color=(0.059, 0.090, 0.165))
    draw_text(
        ctx,
        "Best vs. Worst Dimension Score (0–100) across 24 Real-World PDFs, 12 Parametric Synthetic Tests, 33 ISO Conformance & 24 Hostile Files",
        32, 51, size=8.7, bold=False, color=(0.33, 0.39, 0.49),
    )

    # Hardware pill badge top-right
    pill_w, pill_h = 206, 26
    pill_x, pill_y = W - 32 - pill_w, 20
    rounded_rect(ctx, pill_x, pill_y, pill_w, pill_h, 6)
    ctx.set_source_rgb(0.925, 0.945, 0.988)
    ctx.fill_preserve()
    ctx.set_source_rgb(0.76, 0.83, 0.96)
    ctx.set_line_width(0.8)
    ctx.stroke()
    draw_text(ctx, "AMD Ryzen AI 9 365 · Linux x86-64", pill_x + pill_w / 2, pill_y + 11.5, size=7.6, bold=True, color=(0.12, 0.25, 0.58), align="center")
    draw_text(ctx, "Multi-Ref Consensus (Poppler + GS) · Interleaved", pill_x + pill_w / 2, pill_y + 21.0, size=6.7, bold=False, color=(0.28, 0.38, 0.56), align="center")

    # Header divider
    ctx.set_source_rgb(0.87, 0.90, 0.94)
    ctx.set_line_width(0.8)
    ctx.move_to(32, 62)
    ctx.line_to(W - 32, 62)
    ctx.stroke()

    # -----------------------------------------------------------------------
    # 3. Main Left Card: 2-Axis Scatter Plot (Best Dimension vs Worst Dimension)
    # -----------------------------------------------------------------------
    card_x, card_y, card_w, card_h = 32, 74, 480, 452
    rounded_rect(ctx, card_x, card_y, card_w, card_h, 8)
    ctx.set_source_rgb(1.0, 1.0, 1.0)
    ctx.fill_preserve()
    ctx.set_source_rgb(0.88, 0.91, 0.95)
    ctx.set_line_width(0.9)
    ctx.stroke()

    draw_text(ctx, "Balance vs. Peak Capability (Best vs. Worst Dimension)", card_x + 16, card_y + 22, size=10.8, bold=True, color=(0.08, 0.12, 0.22))
    draw_text(ctx, "Bubble size & value = Overall 6-Dim Mean (higher & closer to diagonal = stronger all-rounder)", card_x + 16, card_y + 35, size=7.4, color=(0.40, 0.46, 0.56))

    # Plot coordinate box (square aspect ratio so y=x is a clean 45-degree diagonal!)
    plot_size = 348.0
    px0 = card_x + 56.0
    py0 = card_y + 49.0
    px1 = px0 + plot_size
    py1 = py0 + plot_size

    # Use data-aware lower bound cleanly rounded to 0 (full 0..100 scale is honest & intuitive!)
    ax_min, ax_max = 0.0, 105.0

    def map_x(v):
        return px0 + (v - ax_min) / (ax_max - ax_min) * plot_size

    def map_y(v):
        return py1 - (v - ax_min) / (ax_max - ax_min) * plot_size

    # Clip inside plot area for shading
    ctx.save()
    ctx.rectangle(px0, py0, plot_size, plot_size)
    ctx.clip()

    # Subtle shaded "Impossible zone (Worst > Best)" upper-left triangle
    ctx.set_source_rgba(0.94, 0.95, 0.97, 0.72)
    ctx.move_to(px0, py0)
    ctx.line_to(px1, py0)
    ctx.line_to(px0, py1)
    ctx.close_path()
    ctx.fill()

    # Subtle diagonal hatching in upper-left triangle
    ctx.set_source_rgba(0.84, 0.87, 0.92, 0.55)
    ctx.set_line_width(0.6)
    for k in range(-400, 400, 14):
        ctx.move_to(px0 + k, py0)
        ctx.line_to(px0, py0 + k)
    ctx.stroke()

    # Soft "Elite & Balanced" zone: Best >= 80, Worst >= 70, below diagonal
    ex0, ex1 = map_x(80.0), map_x(105.0)
    ey_bot = map_y(70.0)
    ctx.set_source_rgba(0.145, 0.388, 0.922, 0.075)
    ctx.move_to(ex0, ey_bot)
    ctx.line_to(ex1, ey_bot)
    ctx.line_to(ex1, map_y(105.0))
    ctx.line_to(map_x(80.0), map_y(80.0))
    ctx.close_path()
    ctx.fill()

    # Grid lines at 0, 20, 40, 60, 80, 100
    for tick in [0, 20, 40, 60, 80, 100]:
        gx = map_x(tick)
        gy = map_y(tick)
        ctx.set_source_rgba(0.85, 0.88, 0.93, 0.85)
        ctx.set_line_width(0.65)
        ctx.move_to(gx, py0)
        ctx.line_to(gx, py1)
        ctx.move_to(px0, gy)
        ctx.line_to(px1, gy)
        ctx.stroke()

    # Diagonal y = x line ("Perfectly Balanced")
    ctx.set_source_rgba(0.28, 0.38, 0.56, 0.72)
    ctx.set_line_width(1.1)
    ctx.set_dash([5.0, 3.5])
    ctx.move_to(map_x(0), map_y(0))
    ctx.line_to(map_x(105), map_y(105))
    ctx.stroke()
    ctx.set_dash([])

    # Rotated label along diagonal
    ctx.save()
    ctx.translate(map_x(30), map_y(33))
    ctx.rotate(-math.pi / 4.0)
    draw_text(ctx, "Perfectly Balanced (Worst = Best)", 0, -4, size=7.6, bold=True, color=(0.35, 0.44, 0.60), align="center")
    ctx.restore()

    # Subtle label in Elite zone
    draw_text(ctx, "ELITE &", map_x(94.5), map_y(77.0), size=6.8, bold=True, color=(0.145, 0.388, 0.922, 0.65), align="center")
    draw_text(ctx, "BALANCED", map_x(94.5), map_y(73.2), size=6.8, bold=True, color=(0.145, 0.388, 0.922, 0.65), align="center")

    # Subtle label in impossible triangle
    draw_text(ctx, "Worst > Best", map_x(23), map_y(84), size=7.5, bold=True, color=(0.56, 0.61, 0.70), align="center")
    draw_text(ctx, "(mathematically impossible)", map_x(23), map_y(79.5), size=6.6, color=(0.60, 0.65, 0.74), align="center")

    # Compute Pareto Frontier (non-dominated in Best x Worst)
    pts_raw = []
    for rid, r in ranked:
        bx, wy = r["best_score"], r["worst_score"]
        cx, cy = map_x(bx), map_y(wy)
        rad = 7.5 + (r["overall_mean"] / 100.0) * 10.0
        pts_raw.append({
            "rid": rid,
            "r": r,
            "bx": bx,
            "wy": wy,
            "cx": cx,
            "cy": cy,
            "rad": rad,
            "box_w": 134.0,
            "box_h": 24.5,
        })

    pareto = []
    for p in pts_raw:
        dominated = any(
            (q["bx"] >= p["bx"] and q["wy"] >= p["wy"] and (q["bx"] > p["bx"] or q["wy"] > p["wy"]))
            for q in pts_raw
        )
        if not dominated:
            pareto.append(p)
    pareto.sort(key=lambda p: p["bx"])
    if len(pareto) >= 2:
        ctx.set_source_rgba(0.145, 0.388, 0.922, 0.40)
        ctx.set_line_width(1.4)
        ctx.set_dash([3.0, 3.0])
        ctx.move_to(pareto[0]["cx"], pareto[0]["cy"])
        for p in pareto[1:]:
            ctx.line_to(p["cx"], p["cy"])
        ctx.stroke()
        ctx.set_dash([])

    # Place non-overlapping labels
    label_boxes = place_labels(pts_raw, px0, py0, plot_size, plot_size)

    # Draw leader lines first (behind bubbles & callouts)
    for p in pts_raw:
        bx, by, bw, bh = label_boxes[p["rid"]]
        lx = max(bx, min(p["cx"], bx + bw))
        ly = max(by, min(p["cy"], by + bh))
        col = PALETTE.get(p["rid"], (0.2, 0.2, 0.2))
        ctx.set_source_rgba(*col, 0.55)
        ctx.set_line_width(0.95)
        ctx.move_to(p["cx"], p["cy"])
        ctx.line_to(lx, ly)
        ctx.stroke()

    # Draw bubbles (lowest mean first so top leader renders crispest on top)
    for p in reversed(pts_raw):
        col = PALETTE.get(p["rid"], (0.2, 0.2, 0.2))
        cx, cy, rad = p["cx"], p["cy"], p["rad"]
        # Translucent outer halo
        ctx.set_source_rgba(*col, 0.18)
        ctx.arc(cx, cy, rad + 4.0, 0, 2 * math.pi)
        ctx.fill()
        # Solid fill
        ctx.set_source_rgba(*col, 0.93)
        ctx.arc(cx, cy, rad, 0, 2 * math.pi)
        ctx.fill()
        # Crisp white border
        ctx.set_source_rgb(1.0, 1.0, 1.0)
        ctx.set_line_width(1.6)
        ctx.arc(cx, cy, rad, 0, 2 * math.pi)
        ctx.stroke()
        # Mean score centered in bubble
        draw_text(ctx, f"{p['r']['overall_mean']:.0f}", cx, cy + 3.0, size=8.4 if rad >= 15 else 7.2, bold=True, color=(1.0, 1.0, 1.0), align="center")

    # Draw callout boxes
    for p in pts_raw:
        col = PALETTE.get(p["rid"], (0.2, 0.2, 0.2))
        bx, by, bw, bh = label_boxes[p["rid"]]
        r = p["r"]
        rounded_rect(ctx, bx, by, bw, bh, 4.5)
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.94)
        ctx.fill_preserve()
        ctx.set_source_rgba(*col, 0.72)
        ctx.set_line_width(0.9)
        ctx.stroke()
        # Left color bar
        ctx.set_source_rgb(*col)
        ctx.rectangle(bx + 0.5, by + 3.0, 2.6, bh - 6.0)
        ctx.fill()

        b_short = SHORT_DIM[r["best_dim"]]
        w_short = SHORT_DIM[r["worst_dim"]]
        draw_text(ctx, f"{r['name']}  ({r['overall_mean']:.1f})", bx + 6.5, by + 10.5, size=7.7, bold=True, color=(0.07, 0.11, 0.20))
        draw_text(
            ctx,
            f"Best {r['best_score']:.0f} {b_short} · Worst {r['worst_score']:.0f} {w_short}",
            bx + 6.5, by + 20.5, size=6.5, color=(0.32, 0.38, 0.48),
        )

    ctx.restore()  # end plot clip

    # Plot frame & axis ticks
    ctx.set_source_rgb(0.68, 0.74, 0.82)
    ctx.set_line_width(1.0)
    ctx.rectangle(px0, py0, plot_size, plot_size)
    ctx.stroke()

    for tick in [0, 20, 40, 60, 80, 100]:
        gx = map_x(tick)
        gy = map_y(tick)
        draw_text(ctx, str(tick), gx, py1 + 14, size=8.0, color=(0.35, 0.42, 0.52), align="center")
        draw_text(ctx, str(tick), px0 - 8, gy + 3, size=8.0, color=(0.35, 0.42, 0.52), align="right")

    # Axis titles
    draw_text(ctx, "Best Dimension Score (0–100)", px0 + plot_size / 2, py1 + 30, size=9.2, bold=True, color=(0.12, 0.17, 0.28), align="center")

    ctx.save()
    ctx.translate(card_x + 19, py0 + plot_size / 2)
    ctx.rotate(-math.pi / 2.0)
    draw_text(ctx, "Worst Dimension Score (0–100)", 0, 0, size=9.2, bold=True, color=(0.12, 0.17, 0.28), align="center")
    ctx.restore()

    # Compact bubble size legend at bottom of left card
    leg_y = py1 + 48
    draw_text(ctx, "Bubble size = Overall Mean:", px0, leg_y, size=7.3, bold=True, color=(0.38, 0.44, 0.54))
    lx = px0 + 124
    for sample_v in [30, 65, 95]:
        sr = 5.0 + (sample_v / 100.0) * 5.0
        ctx.set_source_rgba(0.145, 0.388, 0.922, 0.22)
        ctx.arc(lx, leg_y - 2.5, sr, 0, 2 * math.pi)
        ctx.fill()
        ctx.set_source_rgba(0.145, 0.388, 0.922, 0.85)
        ctx.set_line_width(0.8)
        ctx.arc(lx, leg_y - 2.5, sr, 0, 2 * math.pi)
        ctx.stroke()
        draw_text(ctx, str(sample_v), lx + sr + 4, leg_y, size=7.2, color=(0.38, 0.44, 0.54))
        lx += sr * 2 + 28

    # -----------------------------------------------------------------------
    # 4. Right Column: Top Card = 6-Dimension Heatmap Matrix, Bottom = Telemetry & Findings
    # -----------------------------------------------------------------------
    rx, ry, rw = 526.0, 74.0, W - 32.0 - 526.0  # 284 pt wide
    h_top = 264.0
    rounded_rect(ctx, rx, ry, rw, h_top, 8)
    ctx.set_source_rgb(1.0, 1.0, 1.0)
    ctx.fill_preserve()
    ctx.set_source_rgb(0.88, 0.91, 0.95)
    ctx.set_line_width(0.9)
    ctx.stroke()

    draw_text(ctx, "6-Dimension Breakdown (0–100)", rx + 14, ry + 22, size=10.5, bold=True, color=(0.08, 0.12, 0.22))
    draw_text(ctx, "Sorted by Overall Mean · Every dimension weighted equally", rx + 14, ry + 34, size=7.2, color=(0.40, 0.46, 0.56))

    # Table grid inside top right card
    col_x0 = rx + 77.0
    cell_w = 25.5
    cell_h = 25.0
    gap = 2.4
    hdr_y = ry + 54.0

    draw_text(ctx, "Reader", rx + 12, hdr_y, size=7.4, bold=True, color=(0.36, 0.42, 0.52))
    for j, (_, short_lbl) in enumerate(DIM_ORDER):
        cx = col_x0 + j * (cell_w + gap) + cell_w / 2.0
        draw_text(ctx, short_lbl, cx, hdr_y, size=7.2, bold=True, color=(0.36, 0.42, 0.52), align="center")
    mean_cx = col_x0 + 6 * (cell_w + gap) + 14.5
    draw_text(ctx, "Mean", mean_cx, hdr_y, size=7.2, bold=True, color=(0.12, 0.22, 0.45), align="center")

    row_y0 = ry + 62.0
    row_step = 30.5
    for i, (rid, r) in enumerate(ranked):
        ry_i = row_y0 + i * row_step
        col = PALETTE.get(rid, (0.2, 0.2, 0.2))
        # Color dot + short name
        ctx.set_source_rgb(*col)
        ctx.arc(rx + 15, ry_i + cell_h / 2.0, 3.2, 0, 2 * math.pi)
        ctx.fill()
        disp_name = r["name"].replace(" 2.0", " 2").replace(" 0.1.4", "").replace(" 0.2.0", "").replace(" 0.1.0", "")
        draw_text(ctx, disp_name, rx + 22, ry_i + cell_h / 2.0 + 3.0, size=7.8, bold=(i == 0), color=(0.08, 0.12, 0.22))

        for j, (dk, _) in enumerate(DIM_ORDER):
            val = r["dims"][dk]
            cx = col_x0 + j * (cell_w + gap)
            bg, fg = heat_color(val)
            rounded_rect(ctx, cx, ry_i, cell_w, cell_h, 3.5)
            ctx.set_source_rgb(*bg)
            ctx.fill()
            # Highlight best & worst cells subtly with ring
            if dk == r["best_dim"]:
                ctx.set_source_rgba(0.06, 0.36, 0.24, 0.55)
                ctx.set_line_width(0.9)
                rounded_rect(ctx, cx + 0.5, ry_i + 0.5, cell_w - 1, cell_h - 1, 3.2)
                ctx.stroke()
            draw_text(ctx, f"{val:.0f}", cx + cell_w / 2.0, ry_i + cell_h / 2.0 + 3.0, size=7.6, bold=(dk == r["best_dim"]), color=fg, align="center")

        # Overall Mean pill
        mx = col_x0 + 6 * (cell_w + gap) + 2.0
        rounded_rect(ctx, mx, ry_i + 1.5, 26.0, cell_h - 3.0, 4.0)
        ctx.set_source_rgb(0.93, 0.95, 0.99) if i > 0 else ctx.set_source_rgb(0.145, 0.388, 0.922)
        ctx.fill()
        draw_text(
            ctx,
            f"{r['overall_mean']:.1f}",
            mx + 13.0, ry_i + cell_h / 2.0 + 2.8,
            size=7.4, bold=True,
            color=(1.0, 1.0, 1.0) if i == 0 else (0.12, 0.22, 0.45),
            align="center",
        )

    # Bottom Right Card: Pass Rates, Footprint & Spread Summary
    ry2 = ry + h_top + 12.0
    h_bot = (card_y + card_h) - ry2  # aligns bottom cleanly with left card!
    rounded_rect(ctx, rx, ry2, rw, h_bot, 8)
    ctx.set_source_rgb(1.0, 1.0, 1.0)
    ctx.fill_preserve()
    ctx.set_source_rgb(0.88, 0.91, 0.95)
    ctx.set_line_width(0.9)
    ctx.stroke()

    draw_text(ctx, "Coverage, Hostile Safety & Resource Telemetry", rx + 14, ry2 + 21, size=9.8, bold=True, color=(0.08, 0.12, 0.22))

    # Mini telemetry table
    ty_hdr = ry2 + 39.0
    draw_text(ctx, "Reader", rx + 14, ty_hdr, size=7.1, bold=True, color=(0.40, 0.46, 0.56))
    draw_text(ctx, "Valid A+B", rx + 108, ty_hdr, size=7.1, bold=True, color=(0.40, 0.46, 0.56), align="right")
    draw_text(ctx, "Hostile", rx + 150, ty_hdr, size=7.1, bold=True, color=(0.40, 0.46, 0.56), align="right")
    draw_text(ctx, "Med RSS", rx + 204, ty_hdr, size=7.1, bold=True, color=(0.40, 0.46, 0.56), align="right")
    draw_text(ctx, "Spread", rx + rw - 14, ty_hdr, size=7.1, bold=True, color=(0.40, 0.46, 0.56), align="right")

    ctx.set_source_rgb(0.90, 0.92, 0.96)
    ctx.set_line_width(0.6)
    ctx.move_to(rx + 12, ty_hdr + 4)
    ctx.line_to(rx + rw - 12, ty_hdr + 4)
    ctx.stroke()

    for i, (rid, r) in enumerate(ranked):
        y_row = ty_hdr + 18.0 + i * 18.5
        col = PALETTE.get(rid, (0.2, 0.2, 0.2))
        ctx.set_source_rgb(*col)
        ctx.arc(rx + 16, y_row - 2.6, 2.7, 0, 2 * math.pi)
        ctx.fill()
        disp_name = r["name"].replace(" 2.0", " 2").replace(" 0.1.4", "").replace(" 0.2.0", "").replace(" 0.1.0", "")
        draw_text(ctx, disp_name, rx + 23, y_row, size=7.5, bold=(i == 0), color=(0.10, 0.14, 0.24))
        draw_text(ctx, f"{r['ab_valid']}/{r['ab_total']}", rx + 108, y_row, size=7.4, color=(0.18, 0.24, 0.34), align="right")
        draw_text(ctx, f"{r['hostile_ok']}/{r['hostile_total']}", rx + 150, y_row, size=7.4, color=(0.18, 0.24, 0.34), align="right")
        draw_text(ctx, f"{r['median_rss_mb']:.0f} MB", rx + 204, y_row, size=7.4, color=(0.18, 0.24, 0.34), align="right")
        spread = r["best_score"] - r["worst_score"]
        draw_text(ctx, f"Δ{spread:.0f}", rx + rw - 14, y_row, size=7.4, bold=True, color=(0.14, 0.48, 0.34) if spread < 25 else (0.65, 0.25, 0.15), align="right")

    # Bottom takeaway note inside right-bottom card
    note_y = ry2 + h_bot - 12.0
    draw_text(
        ctx,
        "Spread (Δ = Best − Worst): lower Δ & higher Y = balanced real-world engine.",
        rx + 14, note_y, size=6.5, color=(0.38, 0.44, 0.54),
    )

    # -----------------------------------------------------------------------
    # 5. Footer Legend
    # -----------------------------------------------------------------------
    ctx.set_source_rgb(0.87, 0.90, 0.94)
    ctx.set_line_width(0.8)
    ctx.move_to(32, 540)
    ctx.line_to(W - 32, 540)
    ctx.stroke()

    draw_text(
        ctx,
        "Dimensions (0–100):  Real = Geomean wall speed on 24 real PDFs (10 domains) · Synth = Geomean wall speed on 12 seed-20261221 synthetic PDFs (incl. Cairo) · "
        "CPU = 1 / CPU-seconds · Mem = 1 / Peak RSS",
        32, 556, size=7.1, color=(0.36, 0.42, 0.52),
    )
    draw_text(
        ctx,
        "Fid = Multi-reference interval accuracy [min(Poppler, GS), max(Poppler, GS)] (40% Track A + 30% Track B + 30% 33 ISO Conformance) · "
        "Cmp = 50% Valid A+B rate + 50% Hostile survival (24 files). Failed/blank pages incur 20× penalty cap.",
        32, 570, size=7.1, color=(0.36, 0.42, 0.52),
    )

    surf.show_page()
    surf.finish()
    print(f"Wrote single-page vector PDF plot to {OUT_PDF} ({OUT_PDF.stat().st_size / 1024:.1f} KB)")


def main():
    if not RESULTS_PATH.exists():
        raise SystemExit(f"Missing {RESULTS_PATH}; run bench/pdf_bench.py first.")
    data = json.loads(RESULTS_PATH.read_text())
    render_pdf(data)


if __name__ == "__main__":
    main()
