//! Area-accumulation rasterizer for very large paths.
//!
//! Each line segment deposits its exact signed area into a per-row
//! accumulation buffer; a prefix sum then yields the integral of the winding
//! number over each pixel. Work is proportional to the segments' length in
//! pixels, with no edge sorting, and row bands are processed in parallel.
//!
//! For ordinary (non-overlapping) geometry |sum| is the exact covered area.
//! For "thin" geometry (pieces far narrower than a pixel that overlap at
//! random, e.g. hairline meshes) each subpath is oriented positively and the
//! coverage is 1 - exp(-sum): the expected union of independent overlaps.

use super::canvas::IRect;
use super::path::{Seg, UPath};
use crate::geom::Matrix;
use crate::simd::F16;
use rayon::prelude::*;

#[derive(Clone, Copy)]
struct Line {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// |winding integral|, clamped (nonzero / even-odd without overlaps).
    Area,
    /// 1 - exp(-sum of positively oriented areas).
    Density,
}

/// Flatten `path` (user space) through `m` into lines relative to `rect`.
/// Returns the lines plus (total |area|, total perimeter, subpaths) in px.
fn flatten(path: &UPath, m: &Matrix, rect: IRect, orient: bool) -> (Vec<Line>, f64, f64, usize) {
    let (ox, oy) = (rect.x as f64, rect.y as f64);
    let mut lines: Vec<Line> = Vec::with_capacity(path.len() + 16);
    let mut sub: Vec<(f64, f64)> = Vec::new();
    let (mut area_tot, mut perim, mut nsub) = (0.0f64, 0.0f64, 0usize);
    let mut flush = |sub: &mut Vec<(f64, f64)>, lines: &mut Vec<Line>| {
        if sub.len() < 2 {
            sub.clear();
            return;
        }
        // Close.
        let first = sub[0];
        if *sub.last().unwrap() != first {
            sub.push(first);
        }
        let mut a = 0.0;
        for w in sub.windows(2) {
            a += w[0].0 * w[1].1 - w[1].0 * w[0].1;
            perim += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
        }
        area_tot += a.abs() * 0.5;
        nsub += 1;
        let flip = orient && a < 0.0;
        for w in sub.windows(2) {
            let (p, q) = if flip { (w[1], w[0]) } else { (w[0], w[1]) };
            lines.push(Line { x0: (p.0 - ox) as f32, y0: (p.1 - oy) as f32, x1: (q.0 - ox) as f32, y1: (q.1 - oy) as f32 });
        }
        sub.clear();
    };
    let mut cur = (0.0, 0.0);
    for s in path.segments() {
        match s {
            Seg::M(x, y) => {
                flush(&mut sub, &mut lines);
                cur = m.apply(x, y);
                sub.push(cur);
            }
            Seg::L(x, y) => {
                cur = m.apply(x, y);
                sub.push(cur);
            }
            Seg::C(x1, y1, x2, y2, x3, y3) => {
                let p1 = m.apply(x1, y1);
                let p2 = m.apply(x2, y2);
                let p3 = m.apply(x3, y3);
                // Segment count from the control polygon's deviation.
                let dd = ((p1.0 - 2.0 * p2.0 + p3.0).abs() + (p1.1 - 2.0 * p2.1 + p3.1).abs())
                    .max((cur.0 - 2.0 * p1.0 + p2.0).abs() + (cur.1 - 2.0 * p1.1 + p2.1).abs());
                let n = ((dd * 3.0).sqrt().ceil() as usize).clamp(1, 64);
                let p0 = cur;
                for i in 1..=n {
                    let t = i as f64 / n as f64;
                    let u = 1.0 - t;
                    let x = u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0;
                    let y = u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1;
                    sub.push((x, y));
                }
                cur = p3;
            }
            Seg::Z => {
                flush(&mut sub, &mut lines);
                // A new subpath implicitly starts at the closed point.
                sub.push(cur);
            }
        }
    }
    flush(&mut sub, &mut lines);
    (lines, area_tot, perim, nsub)
}

/// Rows handled together: one column of a band is one vector.
const ROWS: usize = 16;
type Column = [f32; ROWS];

/// Add a line to the bands of `acc` (w + 2 columns each), the first of which
/// starts at row `top`.
#[inline]
fn deposit(acc: &mut [Column], w: usize, top: f32, l: &Line) {
    let (dir, x0, y0, x1, y1) = if l.y0 < l.y1 { (1.0, l.x0, l.y0, l.x1, l.y1) } else { (-1.0, l.x1, l.y1, l.x0, l.y0) };
    if y1 - y0 < 1e-9 {
        return;
    }
    let wf = w as f32;
    if x0.min(x1) >= 0.0 && x0.max(x1) <= wf {
        return piece(acc, w, top, dir, (x0, y0, x1, y1));
    }
    // Split at x = 0 and x = w: outside parts become vertical lines on the border.
    let slope = (x1 - x0) / (y1 - y0);
    let mut cuts = [y0, y1, y1, y1];
    let mut n = 1;
    for x in if x0 < x1 { [0.0, wf] } else { [wf, 0.0] } {
        if (x0 < x) != (x1 < x) {
            cuts[n] = (y0 + (x - x0) / slope).clamp(cuts[n - 1], y1);
            n += 1;
        }
    }
    cuts[n] = y1;
    for c in cuts[..=n].windows(2) {
        if c[0] < c[1] {
            let at = |y: f32| (x0 + (y - y0) * slope).clamp(0.0, wf);
            let (a, b) = (at(c[0]), at(c[1]));
            // Rounding must not tilt what is on the border.
            let mid = x0 + ((c[0] + c[1]) * 0.5 - y0) * slope;
            let (a, b) = if mid <= 0.0 { (0.0, 0.0) } else if mid >= wf { (wf, wf) } else { (a, b) };
            piece(acc, w, top, dir, (a, c[0], b, c[1]));
        }
    }
}

/// The part of a line that is within the width, going down.
///
/// In a row where a line goes from `lo` to `hi`, the mean of max(u - x, 0)
/// over its points x is H(u) = t^2 / 2(hi - lo) + max(u - hi, 0), with t the
/// part of lo..hi before u. The area to the right of the line inside column
/// c is the height times H(c + 1) - H(c), and what is kept is how much that
/// differs from column to column. All of it goes for sixteen rows at once.
#[inline]
fn piece(acc: &mut [Column], w: usize, top: f32, dir: f32, (x0, y0, x1, y1): (f32, f32, f32, f32)) {
    let slope = (x1 - x0) / (y1 - y0);
    let (left, right) = (x0.min(x1), x0.max(x1));
    let at = |y: f32| (x0 + (y - y0) * slope).max(left).min(right);
    const R: f32 = ROWS as f32;
    const STEPS: [f32; ROWS] = {
        let mut s = [0.0; ROWS];
        let mut i = 0;
        while i < ROWS {
            s[i] = i as f32;
            i += 1;
        }
        s
    };
    let v = F16::splat;
    let (zero, one, steps) = (v(0.0), v(1.0), F16::load(&STEPS));
    let first = ((y0 - top).max(0.0) / R) as usize;
    for (b, acc) in acc.chunks_exact_mut(w + 2).enumerate().skip(first) {
        let t = top + (b * ROWS) as f32;
        if t >= y1 {
            break;
        }
        let (p, q) = (at(t.max(y0)), at((t + R).min(y1)));
        let from = p.min(q) as usize;
        let cols = &mut acc[from..=p.max(q) as usize + 1];
        let r = steps + v(t);
        let (ya, yb) = (r.max(v(y0)), (r + one).min(v(y1)));
        let d = (yb - ya).max(zero) * v(dir);
        let mut u = v((from + 1) as f32);
        if cols.len() == 2 {
            // Within one column: all of it but the part left of the line.
            let mid = (ya + yb - v(2.0 * y0)).mul_add(v(0.5 * slope), v(x0));
            let part = d * (u - mid).max(zero).min(one);
            (F16::load(&cols[0]) + part).store(&mut cols[0]);
            (F16::load(&cols[1]) + (d - part)).store(&mut cols[1]);
            continue;
        }
        if cols.len() > 3 * ROWS {
            shallow(cols, from, t, dir, slope, (ya.to_array(), yb.to_array()), &at);
            continue;
        }
        let x = |y: F16| (y - v(y0)).mul_add(v(slope), v(x0)).max(v(left)).min(v(right));
        let (p, q) = (x(ya), x(yb));
        let (lo, hi) = (p.min(q), p.max(q));
        let wide = hi - lo;
        let k = wide.max(v(1e-6)).recip_half();
        let (mut h0, mut h1) = (zero, zero);
        for a in cols {
            let t = (u - lo).max(zero).min(wide);
            let h = (t * t).mul_add(k, (u - hi).max(zero));
            d.mul_add((h - h1) - (h1 - h0), F16::load(a)).store(a);
            (h0, h1) = (h1, h);
            u = u + one;
        }
    }
}

/// Coverage (0..255) of `path` under `m` over `rect`.
/// `mode`: None picks Density for thin geometry, Area otherwise.
pub fn coverage(path: &UPath, m: &Matrix, rect: IRect, even_odd: bool, mode: Option<Mode>) -> (Vec<u8>, Mode) {
    let (w, h) = (rect.w.max(0) as usize, rect.h.max(0) as usize);
    if mode == Some(Mode::Area) {
        let lines = flatten(path, m, rect, false).0;
        return (resolve(&lines, w, h, Mode::Area, even_odd), Mode::Area);
    }
    let t0 = std::time::Instant::now();
    let (lines, area, perim, nsub) = flatten(path, m, rect, true);
    crate::trace("flatten", t0);
    let mode = mode.unwrap_or({
        // Mean width of the pieces, in pixels.
        let mean_w = if perim > 0.0 { 2.0 * area / perim } else { 1.0 };
        if nsub >= 64 && mean_w < 0.25 {
            Mode::Density
        } else {
            Mode::Area
        }
    });
    let lines = if mode == Mode::Area && !even_odd {
        // Area mode needs the original orientation (holes subtract).
        flatten(path, m, rect, false).0
    } else {
        lines
    };
    (resolve(&lines, w, h, mode, even_odd), mode)
}

/// Polylines (device px) of `path` under `m`, relative to `rect`.
/// Each entry: points and whether the subpath was closed.
fn polylines(path: &UPath, m: &Matrix, rect: IRect) -> Vec<(Vec<(f64, f64)>, bool)> {
    let (ox, oy) = (rect.x as f64, rect.y as f64);
    let mut out = Vec::new();
    let mut sub: Vec<(f64, f64)> = Vec::new();
    let mut cur = (0.0, 0.0);
    for s in path.segments() {
        match s {
            Seg::M(x, y) => {
                if sub.len() > 1 {
                    out.push((std::mem::take(&mut sub), false));
                }
                sub.clear();
                let p = m.apply(x, y);
                cur = (p.0 - ox, p.1 - oy);
                sub.push(cur);
            }
            Seg::L(x, y) => {
                let p = m.apply(x, y);
                cur = (p.0 - ox, p.1 - oy);
                sub.push(cur);
            }
            Seg::C(x1, y1, x2, y2, x3, y3) => {
                let p1 = m.apply(x1, y1);
                let p2 = m.apply(x2, y2);
                let p3 = m.apply(x3, y3);
                let (p1, p2, p3) = ((p1.0 - ox, p1.1 - oy), (p2.0 - ox, p2.1 - oy), (p3.0 - ox, p3.1 - oy));
                let dd = ((p1.0 - 2.0 * p2.0 + p3.0).abs() + (p1.1 - 2.0 * p2.1 + p3.1).abs())
                    .max((cur.0 - 2.0 * p1.0 + p2.0).abs() + (cur.1 - 2.0 * p1.1 + p2.1).abs());
                let n = ((dd * 3.0).sqrt().ceil() as usize).clamp(1, 64);
                let p0 = cur;
                for i in 1..=n {
                    let t = i as f64 / n as f64;
                    let u = 1.0 - t;
                    sub.push((
                        u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0,
                        u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1,
                    ));
                }
                cur = p3;
            }
            Seg::Z => {
                if sub.len() > 1 {
                    out.push((std::mem::take(&mut sub), true));
                }
                sub.clear();
                sub.push(cur);
            }
        }
    }
    if sub.len() > 1 {
        out.push((sub, false));
    }
    out
}

/// Coverage of a thin stroke (device width `w_px`, at most a few pixels):
/// every segment becomes a positively oriented quad, round/square joins and
/// caps are approximated by the quads' overlap. Overlaps saturate.
pub fn stroke_coverage(path: &UPath, m: &Matrix, rect: IRect, w_px: f64, square_ends: bool) -> Vec<u8> {
    let (w, h) = (rect.w.max(0) as usize, rect.h.max(0) as usize);
    let hw = w_px * 0.5;
    let mut lines: Vec<Line> = Vec::new();
    let quad = |a: (f64, f64), b: (f64, f64), lines: &mut Vec<Line>| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        let (ux, uy) = if len > 1e-12 { (dx / len, dy / len) } else { (1.0, 0.0) };
        let (nx, ny) = (-uy * hw, ux * hw);
        // Extend by half a width so joins close up (exact for square caps).
        let (ex, ey) = if square_ends { (ux * hw, uy * hw) } else { (0.0, 0.0) };
        let a = (a.0 - ex, a.1 - ey);
        let b = (b.0 + ex, b.1 + ey);
        let q = [(a.0 + nx, a.1 + ny), (b.0 + nx, b.1 + ny), (b.0 - nx, b.1 - ny), (a.0 - nx, a.1 - ny)];
        // Orientation: (b-a) x n has sign of hw^2 > 0 in a y-down frame; keep consistent.
        for i in 0..4 {
            let (p, r) = (q[i], q[(i + 1) % 4]);
            lines.push(Line { x0: p.0 as f32, y0: p.1 as f32, x1: r.0 as f32, y1: r.1 as f32 });
        }
    };
    for (pts, closed) in polylines(path, m, rect) {
        for s in pts.windows(2) {
            quad(s[0], s[1], &mut lines);
        }
        if closed {
            let (a, b) = (*pts.last().unwrap(), pts[0]);
            if a != b {
                quad(a, b, &mut lines);
            }
        }
    }
    resolve(&lines, w, h, Mode::Area, false)
}

/// Coverage of a hairline-thin stroke (device width < 1 px): each segment
/// deposits width x (length inside the pixel), summed and saturated. Exact
/// in the limit of thin strokes; joins/caps are negligible at this width.
/// Parallel over chunks of the path into a single shared atomic fixed-point
/// buffer with per-thread pixel coalescing.
pub fn thin_stroke_coverage(path: &UPath, m: &Matrix, rect: IRect, w_px: f64) -> Vec<u8> {
    let (w, h) = (rect.w.max(0) as usize, rect.h.max(0) as usize);
    if w == 0 || h == 0 {
        return vec![0u8; w * h];
    }
    let acc_buf = thin_stroke_accum(path, m, rect, w_px);
    const SHIFT: u32 = 18;
    const SAT: u32 = 1 << SHIFT;
    let mut out = vec![0u8; w * h];
    let cvt = |(dst, src): (&mut [u8], &[u32])| {
        for (d, &v) in dst.iter_mut().zip(src) {
            *d = ((v.min(SAT) * 255 + (SAT >> 1)) >> SHIFT) as u8;
        }
    };
    if out.len() >= 16384 {
        out.par_chunks_mut(16384).zip(acc_buf.par_chunks(16384)).for_each(cvt);
    } else {
        cvt((&mut out, &acc_buf));
    }
    out
}

/// Premultiplied RGBA directly from a thin stroke coverage accumulation, avoiding
/// an intermediate coverage buffer when composited asynchronously.
pub fn thin_stroke_rgba(path: &UPath, m: &Matrix, rect: IRect, w_px: f64, color: u32) -> Vec<u8> {
    let (w, h) = (rect.w.max(0) as usize, rect.h.max(0) as usize);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let acc_buf = thin_stroke_accum(path, m, rect, w_px);
    const SHIFT: u32 = 18;
    const SAT: u32 = 1 << SHIFT;
    let mut out = vec![0u8; w * h * 4];
    let cvt = |(dst, src): (&mut [u8], &[u32])| {
        for (d, &v) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src) {
            if v != 0 {
                let k = (v.min(SAT) * 255 + (SAT >> 1)) >> SHIFT;
                *d = super::fill::scale(color, k).to_le_bytes();
            }
        }
    };
    if acc_buf.len() >= 16384 {
        out.par_chunks_mut(16384 * 4).zip(acc_buf.par_chunks(16384)).for_each(cvt);
    } else {
        cvt((&mut out, &acc_buf));
    }
    out
}

/// Premultiplied RGBA directly from a thin-quad stroke coverage.
pub fn stroke_rgba(path: &UPath, m: &Matrix, rect: IRect, w_px: f64, square_ends: bool, color: u32) -> Vec<u8> {
    let cov = stroke_coverage(path, m, rect, w_px, square_ends);
    let mut out = vec![0u8; cov.len() * 4];
    let cvt = |(dst, src): (&mut [u8], &[u8])| {
        for (d, &k) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src) {
            if k != 0 {
                *d = super::fill::scale(color, k as u32).to_le_bytes();
            }
        }
    };
    if cov.len() >= 16384 {
        out.par_chunks_mut(16384 * 4).zip(cov.par_chunks(16384)).for_each(cvt);
    } else {
        cvt((&mut out, &cov));
    }
    out
}

fn thin_stroke_accum(path: &UPath, m: &Matrix, rect: IRect, w_px: f64) -> Vec<u32> {
    use std::sync::atomic::{AtomicU32, Ordering};
    let (w, h) = (rect.w.max(0) as usize, rect.h.max(0) as usize);
    let (ox, oy) = (rect.x as f64, rect.y as f64);
    let tf = |x: f64, y: f64| {
        let p = m.apply(x, y);
        (p.0 - ox, p.1 - oy)
    };
    let threads = rayon::current_num_threads().max(1);
    let nchunks = if path.len() < 50_000 { 1 } else { threads * 2 };
    let per = path.len().div_ceil(nchunks);
    const SHIFT: u32 = 18;
    const SAT: u32 = 1 << SHIFT;
    const FP: f32 = SAT as f32;
    let hw = w_px as f32;
    let (wf, hf) = (w as f32, h as f32);
    // Single OS-zeroed buffer shared across all chunks (5.76 MB for 1200x1200).
    let acc_buf = vec![0u32; w * h];
    // SAFETY: AtomicU32 has identical size, alignment, and validity as u32.
    let acc: &[AtomicU32] = unsafe { std::slice::from_raw_parts(acc_buf.as_ptr().cast(), acc_buf.len()) };
    let flush = |idx: usize, ink: u32| {
        if ink != 0 {
            // SAFETY: idx is always validated before caching.
            let slot = unsafe { acc.get_unchecked(idx) };
            if slot.load(Ordering::Relaxed) < SAT {
                slot.fetch_add(ink, Ordering::Relaxed);
            }
        }
    };
    path.chunks(per).into_par_iter().for_each(|(mut cur, mut start, segments)| {
        let mut last_idx = usize::MAX;
        let mut last_ink = 0u32;
        let mut deposit = |a: (f64, f64), b: (f64, f64)| {
            let (ax, ay, bx, by) = (a.0 as f32, a.1 as f32, b.0 as f32, b.1 as f32);
            if (ax < 0.0 && bx < 0.0) || (ay < 0.0 && by < 0.0) || (ax >= wf && bx >= wf) || (ay >= hf && by >= hf) {
                return;
            }
            let (dx, dy) = (bx - ax, by - ay);
            let len = (dx * dx + dy * dy).sqrt();
            if !(len > 0.0) || !len.is_finite() {
                return;
            }
            let n = ((len * 2.0).ceil() as usize).clamp(1, 1 << 16);
            let step = 1.0 / n as f32;
            let ink = (hw * len * step * FP + 0.5) as u32;
            if ink == 0 {
                return;
            }
            let (sx, sy) = (dx * step, dy * step);
            let mut x = ax + sx * 0.5;
            let mut y = ay + sy * 0.5;
            let inside = ax >= 0.0 && ay >= 0.0 && ax < wf && ay < hf && bx >= 0.0 && by >= 0.0 && bx < wf && by < hf;
            if inside {
                for _ in 0..n {
                    let idx = (y as usize) * w + (x as usize);
                    if idx == last_idx {
                        last_ink = last_ink.saturating_add(ink);
                    } else {
                        flush(last_idx, last_ink);
                        last_idx = idx;
                        last_ink = ink;
                    }
                    x += sx;
                    y += sy;
                }
            } else {
                for _ in 0..n {
                    if x >= 0.0 && y >= 0.0 && x < wf && y < hf {
                        let idx = (y as usize) * w + (x as usize);
                        if idx == last_idx {
                            last_ink = last_ink.saturating_add(ink);
                        } else {
                            flush(last_idx, last_ink);
                            last_idx = idx;
                            last_ink = ink;
                        }
                    }
                    x += sx;
                    y += sy;
                }
            }
        };
        for s in segments {
            match s {
                Seg::M(x, y) => {
                    cur = (x, y);
                    start = cur;
                }
                Seg::L(x, y) => {
                    deposit(tf(cur.0, cur.1), tf(x, y));
                    cur = (x, y);
                }
                Seg::C(x1, y1, x2, y2, x3, y3) => {
                    let p0 = tf(cur.0, cur.1);
                    let (p1, p2, p3) = (tf(x1, y1), tf(x2, y2), tf(x3, y3));
                    let dd = ((p1.0 - 2.0 * p2.0 + p3.0).abs() + (p1.1 - 2.0 * p2.1 + p3.1).abs())
                        .max((p0.0 - 2.0 * p1.0 + p2.0).abs() + (p0.1 - 2.0 * p1.1 + p2.1).abs());
                    let n = ((dd * 3.0).sqrt().ceil() as usize).clamp(1, 64);
                    let mut prev = p0;
                    for i in 1..=n {
                        let t = i as f64 / n as f64;
                        let u = 1.0 - t;
                        let q = (
                            u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0,
                            u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1,
                        );
                        deposit(prev, q);
                        prev = q;
                    }
                    cur = (x3, y3);
                }
                Seg::Z => {
                    deposit(tf(cur.0, cur.1), tf(start.0, start.1));
                    cur = start;
                }
            }
        }
        flush(last_idx, last_ink);
    });
    acc_buf
}

/// The same for a line that crosses many columns in each row: all but the
/// first and last two get the same.
#[allow(clippy::too_many_arguments)]
fn shallow(cols: &mut [Column], from: usize, top: f32, dir: f32, slope: f32, (ya, yb): ([f32; ROWS], [f32; ROWS]), at: &impl Fn(f32) -> f32) {
    let each = dir / slope.abs();
    for i in 0..ROWS {
        if yb[i] <= ya[i] {
            continue;
        }
        debug_assert!(ya[i] >= top);
        let d = (yb[i] - ya[i]) * dir;
        let (p, q) = (at(ya[i]), at(yb[i]));
        let (lo, hi) = (p.min(q), p.max(q));
        let (a, b) = (lo as usize, hi as usize);
        if b < a + 2 {
            // As in `piece`, for one row.
            let k = 0.5 / (hi - lo).max(1e-6);
            let (mut h0, mut h1) = (0.0, 0.0);
            for c in a..=b + 1 {
                let u = (c + 1) as f32;
                let t = (u - lo).max(0.0).min(hi - lo);
                let h = t * t * k + (u - hi).max(0.0);
                cols[c - from][i] += d * ((h - h1) - (h1 - h0));
                (h0, h1) = (h1, h);
            }
            continue;
        }
        // Area right of the line in the first column, and so on.
        let l = (a + 1) as f32 - lo;
        let first = 0.5 * each * l * l;
        cols[a - from][i] += first;
        cols[a + 1 - from][i] += each * (l + 0.5) - first;
        for c in &mut cols[a + 2 - from..b - from] {
            c[i] += each;
        }
        let r = hi - b as f32;
        // Up to column b, not included, with what is left for after it.
        let before = each * ((b as f32 - lo) - 0.5);
        let last = d - 0.5 * each * r * r;
        cols[b - from][i] += last - before;
        cols[b + 1 - from][i] += d - last;
    }
}

fn resolve(lines: &[Line], w: usize, h: usize, mode: Mode, even_odd: bool) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    if w == 0 || h == 0 {
        return out;
    }
    // Each task reads all the lines: not too many of them, and no more rows
    // than fit in the second level cache.
    const BANDS: usize = 2;
    let work = |(b, chunk): (usize, &mut [u8])| {
        let top = b * BANDS * ROWS;
        let mut acc = vec![[0f32; ROWS]; (w + 2) * (chunk.len() / w).div_ceil(ROWS)];
        let (t, e) = (top as f32, (top + chunk.len() / w) as f32);
        for l in lines {
            if l.y0.max(l.y1) > t && l.y0.min(l.y1) < e {
                deposit(&mut acc, w, t, l);
            }
        }
        for (acc, chunk) in acc.chunks(w + 2).zip(chunk.chunks_mut(w * ROWS)) {
            match (mode, even_odd) {
                (Mode::Density, _) => columns(acc, chunk, w, |s| 1.0 - exp_neg(s.abs())),
                // Triangle wave of the winding integral.
                (Mode::Area, true) => columns(acc, chunk, w, |s| (s - 2.0 * (s * 0.5).round_ties_even()).abs()),
                (Mode::Area, false) => columns(acc, chunk, w, |s| s.abs().min(1.0)),
            }
        }
    };
    if w * h <= 16384 {
        out.chunks_mut(BANDS * ROWS * w).enumerate().for_each(work);
    } else {
        out.par_chunks_mut(BANDS * ROWS * w).enumerate().with_max_len(1).for_each(work);
    }
    out
}

/// Sum a band from left to right and turn it into coverage.
#[inline(always)]
fn columns(acc: &[Column], out: &mut [u8], w: usize, cov: impl Fn(f32) -> f32) {
    let mut sum = [0f32; ROWS];
    let mut block = [[0u8; ROWS]; 64];
    for x in (0..w).step_by(64) {
        let n = (w - x).min(64);
        for (b, a) in block[..n].iter_mut().zip(&acc[x..]) {
            for i in 0..ROWS {
                sum[i] += a[i];
                // Within 0..=255: plain conversions vectorize better.
                b[i] = unsafe { (cov(sum[i]) * 255.0 + 0.5).to_int_unchecked::<i32>() } as u8;
            }
        }
        for (i, row) in out.chunks_mut(w).enumerate() {
            for (o, b) in row[x..x + n].iter_mut().zip(&block) {
                *o = b[i];
            }
        }
    }
}

/// exp(-x) for x >= 0, to about 2e-6.
#[inline(always)]
fn exp_neg(x: f32) -> f32 {
    let v = (x * -std::f32::consts::LOG2_E).max(-120.0);
    let n = v.round_ties_even();
    let f = v - n;
    let p = 1.0 + f * (0.693_147_2 + f * (0.240_226_5 + f * (0.055_504_11 + f * (0.009_618_13 + f * 0.001_333_36))));
    p * f32::from_bits(((unsafe { n.to_int_unchecked::<i32>() } + 127) << 23) as u32)
}

/// True when `path` is a single convex subpath (control points included),
/// so its winding number is 0 or +-1 everywhere and the area integral is
/// exactly its coverage under either fill rule.
pub fn is_single_convex(path: &UPath) -> bool {
    let mut pts: Vec<(f64, f64)> = Vec::with_capacity(16);
    let mut closed = false;
    for s in path.segments() {
        match s {
            Seg::M(x, y) => {
                if !pts.is_empty() && (closed || pts.len() > 1) {
                    return false; // second subpath
                }
                pts.clear();
                pts.push((x, y));
            }
            Seg::L(x, y) => {
                if closed {
                    return false;
                }
                pts.push((x, y));
            }
            Seg::C(a, b, c, d, e, f) => {
                if closed {
                    return false;
                }
                pts.extend([(a, b), (c, d), (e, f)]);
            }
            Seg::Z => closed = true,
        }
    }
    // Drop repeated points (and the closing duplicate).
    pts.dedup();
    if pts.len() > 1 && pts[0] == *pts.last().unwrap() {
        pts.pop();
    }
    let n = pts.len();
    if n < 3 {
        return true;
    }
    let mut sign = 0.0f64;
    let mut turn = 0.0f64;
    for i in 0..n {
        let (a, b, c) = (pts[i], pts[(i + 1) % n], pts[(i + 2) % n]);
        let (ux, uy, vx, vy) = (b.0 - a.0, b.1 - a.1, c.0 - b.0, c.1 - b.1);
        let cr = ux * vy - uy * vx;
        let dot = ux * vx + uy * vy;
        let scale = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
        if cr.abs() > 1e-12 * scale {
            if sign == 0.0 {
                sign = cr.signum();
            } else if cr.signum() != sign {
                return false;
            }
        } else if dot < 0.0 {
            return false; // folds back on itself
        }
        turn += cr.atan2(dot);
    }
    (turn.abs() - std::f64::consts::TAU).abs() < 1e-3
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Accumulate one line into band rows [by0, by0 + rows) of `acc` (width w+2).
    fn draw_line(acc: &mut [f32], w: usize, by0: usize, rows: usize, l: Line) {
        let (mut p0, mut p1) = ((l.x0, l.y0), (l.x1, l.y1));
        if (p0.1 - p1.1).abs() < 1e-9 {
            return;
        }
        let dir = if p0.1 < p1.1 {
            1.0f32
        } else {
            std::mem::swap(&mut p0, &mut p1);
            -1.0f32
        };
        let top = by0 as f32;
        let bot = (by0 + rows) as f32;
        if p1.1 <= top || p0.1 >= bot {
            return;
        }
        // Split at x = 0 and x = w: outside parts become vertical lines on the border.
        let wf = w as f32;
        let dxdy = (p1.0 - p0.0) / (p1.1 - p0.1);
        let mut pieces: [(f32, f32, f32, f32); 3] = [(0.0, 0.0, 0.0, 0.0); 3];
        let mut np = 0;
        {
            // Parametrize by y; find y where x crosses 0 and w.
            let mut cuts = [p0.1, p1.1, p1.1, p1.1];
            let mut nc = 1;
            for xb in [0.0f32, wf] {
                if (p0.0 - xb) * (p1.0 - xb) < 0.0 {
                    let y = p0.1 + (xb - p0.0) / dxdy;
                    cuts[nc] = y;
                    nc += 1;
                }
            }
            cuts[nc] = p1.1;
            nc += 1;
            let c = &mut cuts[..nc];
            c.sort_by(|a, b| a.partial_cmp(b).unwrap());
            for k in 0..nc - 1 {
                let (ya, yb) = (c[k], c[k + 1]);
                if yb - ya <= 0.0 {
                    continue;
                }
                let xa = (p0.0 + (ya - p0.1) * dxdy).clamp(0.0, wf);
                let xb = (p0.0 + (yb - p0.1) * dxdy).clamp(0.0, wf);
                pieces[np] = (xa, ya, xb, yb);
                np += 1;
            }
        }
        let stride = w + 2;
        for &(x0, y0, x1, y1) in &pieces[..np] {
            let y0c = y0.max(top);
            let y1c = y1.min(bot);
            if y1c <= y0c {
                continue;
            }
            let dxdy = if y1 > y0 { (x1 - x0) / (y1 - y0) } else { 0.0 };
            let mut x = x0 + (y0c - y0) * dxdy;
            let ys = y0c.floor() as usize;
            let ye = (y1c.ceil() as usize).min(by0 + rows);
            for y in ys..ye {
                let row = (y - by0) * stride;
                let dy = ((y + 1) as f32).min(y1c) - (y as f32).max(y0c);
                let xnext = (x + dxdy * dy).clamp(x0.min(x1), x0.max(x1));
                let d = dy * dir;
                let (xa, xb) = if x < xnext { (x, xnext) } else { (xnext, x) };
                let xaf = xa.floor();
                let xai = xaf as usize;
                let xbc = xb.ceil();
                let xbi = xbc as usize;
                if xbi <= xai + 1 {
                    let xmf = 0.5 * (x + xnext) - xaf;
                    acc[row + xai] += d - d * xmf;
                    acc[row + xai + 1] += d * xmf;
                } else {
                    let s = 1.0 / (xb - xa);
                    let x0f = xa - xaf;
                    let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
                    let x1f = xb - xbc + 1.0;
                    let am = 0.5 * s * x1f * x1f;
                    acc[row + xai] += d * a0;
                    if xbi == xai + 2 {
                        acc[row + xai + 1] += d * (1.0 - a0 - am);
                    } else {
                        let a1 = s * (1.5 - x0f);
                        acc[row + xai + 1] += d * (a1 - a0);
                        for xi in xai + 2..xbi - 1 {
                            acc[row + xi] += d * s;
                        }
                        let a2 = a1 + (xbi - xai - 3) as f32 * s;
                        acc[row + xbi - 1] += d * (1.0 - a2 - am);
                    }
                    acc[row + xbi] += d * am;
                }
                x = xnext;
            }
        }
    }

    #[test]
    fn sixteen_rows_at_once_give_the_same_as_one_by_one() {
        let mut seed = 9u64;
        let mut rnd = |a: f32, b: f32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            a + (b - a) * (seed >> 33) as f32 / (1u64 << 31) as f32
        };
        let (w, rows) = (70, 32);
        for case in 0..4000 {
            let l = match case % 5 {
                0 => Line { x0: rnd(0.0, 70.0), y0: rnd(0.0, 48.0), x1: rnd(0.0, 70.0), y1: rnd(0.0, 48.0) },
                1 => Line { x0: rnd(-90.0, 160.0), y0: rnd(-40.0, 90.0), x1: rnd(-90.0, 160.0), y1: rnd(-40.0, 90.0) },
                2 => {
                    let x = rnd(0.0, 70.0).floor() + [0.0, 0.5][case / 5 % 2];
                    Line { x0: x, y0: rnd(0.0, 48.0), x1: x, y1: rnd(0.0, 48.0) }
                }
                3 => {
                    let (x, y) = (rnd(0.0, 69.0), rnd(0.0, 47.0));
                    Line { x0: x, y0: y, x1: x + rnd(0.0, 1.0), y1: y + rnd(0.0, 1.0) }
                }
                _ => Line { x0: -5.0, y0: rnd(0.0, 48.0), x1: 75.0, y1: rnd(0.0, 48.0) },
            };
            let mut new = vec![[0f32; ROWS]; (w + 2) * 2];
            deposit(&mut new, w, 8.0, &l);
            let mut one = vec![0f32; (w + 2) * rows + 2];
            draw_line(&mut one, w, 8, rows, l);
            for r in 0..rows {
                let (mut a, mut b) = (0.0, 0.0);
                for c in 0..w {
                    a += new[r / ROWS * (w + 2) + c][r % ROWS];
                    b += one[r * (w + 2) + c];
                    assert!((a - b).abs() < 2e-3, "case {case} row {r} column {c}: {a} {b} of {:?}", (l.x0, l.y0, l.x1, l.y1));
                }
            }
        }
        for i in 0..1000 {
            let x = i as f32 * 0.02;
            assert!((exp_neg(x) - (-x).exp()).abs() < 4e-6, "{x}");
        }
    }
}
