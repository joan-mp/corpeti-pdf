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
    let mut lines: Vec<Line> = Vec::with_capacity(path.segs.len() + 16);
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
    for s in &path.segs {
        match *s {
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

/// Accumulate one line into band rows [by0, by0 + rows) of `acc` (width w+2).
#[inline]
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
            let xnext = x + dxdy * dy;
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

/// Coverage (0..255) of `path` under `m` over `rect`.
/// `mode`: None picks Density for thin geometry, Area otherwise.
pub fn coverage(path: &UPath, m: &Matrix, rect: IRect, even_odd: bool, mode: Option<Mode>) -> (Vec<u8>, Mode) {
    let (w, h) = (rect.w.max(0) as usize, rect.h.max(0) as usize);
    if mode == Some(Mode::Area) {
        let lines = flatten(path, m, rect, false).0;
        return (resolve(&lines, w, h, Mode::Area, even_odd), Mode::Area);
    }
    let (lines, area, perim, nsub) = flatten(path, m, rect, true);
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
    for s in &path.segs {
        match *s {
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
/// Parallel over chunks of the path, no intermediate geometry is stored.
pub fn thin_stroke_coverage(path: &UPath, m: &Matrix, rect: IRect, w_px: f64) -> Vec<u8> {
    let (w, h) = (rect.w.max(0) as usize, rect.h.max(0) as usize);
    if w == 0 || h == 0 {
        return vec![0u8; w * h];
    }
    let segs = &path.segs;
    let (ox, oy) = (rect.x as f64, rect.y as f64);
    let tf = |x: f64, y: f64| {
        let p = m.apply(x, y);
        (p.0 - ox, p.1 - oy)
    };
    let end_of = |s: &Seg| -> Option<(f64, f64)> {
        match *s {
            Seg::M(x, y) | Seg::L(x, y) | Seg::C(_, _, _, _, x, y) => Some((x, y)),
            Seg::Z => None,
        }
    };
    // State (current point, subpath start) at segment index i, in user space.
    let state_at = |i: usize| -> ((f64, f64), (f64, f64)) {
        let mut start = (0.0, 0.0);
        let mut j = i;
        while j > 0 {
            j -= 1;
            if let Seg::M(x, y) = segs[j] {
                start = (x, y);
                break;
            }
        }
        let cur = if i == 0 {
            (0.0, 0.0)
        } else {
            match end_of(&segs[i - 1]) {
                Some(p) => p,
                None => start,
            }
        };
        (cur, start)
    };
    let threads = rayon::current_num_threads().max(1);
    let nchunks = if segs.len() < 50_000 { 1 } else { threads * 2 };
    let per = segs.len().div_ceil(nchunks);
    let hw = w_px as f32;
    let (wf, hf) = (w as f32, h as f32);
    let deposit = |buf: &mut [f32], a: (f64, f64), b: (f64, f64)| {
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
        let ink = hw * len * step;
        for k in 0..n {
            let t = (k as f32 + 0.5) * step;
            let x = ax + dx * t;
            let y = ay + dy * t;
            if x >= 0.0 && y >= 0.0 && x < wf && y < hf {
                buf[y as usize * w + x as usize] += ink;
            }
        }
    };
    let acc: Vec<f32> = (0..nchunks)
        .into_par_iter()
        .map(|c| {
            let mut buf = vec![0f32; w * h];
            let i0 = c * per;
            let i1 = ((c + 1) * per).min(segs.len());
            if i0 >= i1 {
                return buf;
            }
            let (mut cur, mut start) = state_at(i0);
            for s in &segs[i0..i1] {
                match *s {
                    Seg::M(x, y) => {
                        cur = (x, y);
                        start = cur;
                    }
                    Seg::L(x, y) => {
                        deposit(&mut buf, tf(cur.0, cur.1), tf(x, y));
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
                            deposit(&mut buf, prev, q);
                            prev = q;
                        }
                        cur = (x3, y3);
                    }
                    Seg::Z => {
                        deposit(&mut buf, tf(cur.0, cur.1), tf(start.0, start.1));
                        cur = start;
                    }
                }
            }
            buf
        })
        .reduce(
            || Vec::new(),
            |mut a, b| {
                if a.is_empty() {
                    return b;
                }
                if !b.is_empty() {
                    a.iter_mut().zip(&b).for_each(|(x, y)| *x += y);
                }
                a
            },
        );
    acc.iter().map(|&v| (v.min(1.0) * 255.0 + 0.5) as u8).collect()
}

fn resolve(lines: &[Line], w: usize, h: usize, mode: Mode, even_odd: bool) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    if w == 0 || h == 0 {
        return out;
    }
    const BAND: usize = 16;
    let nb = h.div_ceil(BAND);
    let band_of = |y: f32| ((y.max(0.0) as usize) / BAND).min(nb - 1);
    // Bucket lines by band (CSR) when lines are short relative to the page;
    // long lines (spanning many bands) just scan everything.
    let entries: usize = lines
        .iter()
        .map(|l| {
            let (ya, yb) = if l.y0 < l.y1 { (l.y0, l.y1) } else { (l.y1, l.y0) };
            if yb <= 0.0 || ya >= h as f32 { 0 } else { band_of(yb) - band_of(ya) + 1 }
        })
        .sum();
    let bucket: Option<(Vec<u32>, Vec<u32>)> = (nb > 1 && entries <= 3 * lines.len() && lines.len() < u32::MAX as usize).then(|| {
        let mut start = vec![0u32; nb + 1];
        for l in lines {
            let (ya, yb) = if l.y0 < l.y1 { (l.y0, l.y1) } else { (l.y1, l.y0) };
            if yb <= 0.0 || ya >= h as f32 {
                continue;
            }
            for b in band_of(ya)..=band_of(yb) {
                start[b + 1] += 1;
            }
        }
        for b in 0..nb {
            start[b + 1] += start[b];
        }
        let mut fill = start.clone();
        let mut idx = vec![0u32; entries];
        for (i, l) in lines.iter().enumerate() {
            let (ya, yb) = if l.y0 < l.y1 { (l.y0, l.y1) } else { (l.y1, l.y0) };
            if yb <= 0.0 || ya >= h as f32 {
                continue;
            }
            for b in band_of(ya)..=band_of(yb) {
                idx[fill[b] as usize] = i as u32;
                fill[b] += 1;
            }
        }
        (start, idx)
    });
    let work = |(b, chunk): (usize, &mut [u8])| {
        let by0 = b * BAND;
        let rows = chunk.len() / w;
        let stride = w + 2;
        let mut acc = vec![0f32; stride * rows + 2];
        let (top, bot) = (by0 as f32, (by0 + rows) as f32);
        let mut one = |l: Line| {
            let (ya, yb) = if l.y0 < l.y1 { (l.y0, l.y1) } else { (l.y1, l.y0) };
            if yb <= top || ya >= bot {
                return;
            }
            draw_line(&mut acc, w, by0, rows, l);
        };
        match &bucket {
            Some((start, idx)) => {
                for &i in &idx[start[b] as usize..start[b + 1] as usize] {
                    one(lines[i as usize]);
                }
            }
            None => lines.iter().for_each(|&l| one(l)),
        }
        for r in 0..rows {
            let mut s = 0f32;
            let row = &acc[r * stride..r * stride + w];
            let o = &mut chunk[r * w..r * w + w];
            for x in 0..w {
                s += row[x];
                let c = match mode {
                    Mode::Density => 1.0 - (-s.abs()).exp(),
                    Mode::Area => {
                        if even_odd {
                            // Triangle wave of the winding integral.
                            let t = s.abs() % 2.0;
                            if t > 1.0 { 2.0 - t } else { t }
                        } else {
                            s.abs().min(1.0)
                        }
                    }
                };
                o[x] = (c * 255.0 + 0.5) as u8;
            }
        }
    };
    if w * h <= 16384 {
        out.chunks_mut(BAND * w).enumerate().for_each(work);
    } else {
        out.par_chunks_mut(BAND * w).enumerate().for_each(work);
    }
    out
}

/// True when `path` is a single convex subpath (control points included),
/// so its winding number is 0 or +-1 everywhere and the area integral is
/// exactly its coverage under either fill rule.
pub fn is_single_convex(path: &UPath) -> bool {
    let mut pts: Vec<(f64, f64)> = Vec::with_capacity(16);
    let mut closed = false;
    for s in &path.segs {
        match *s {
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
