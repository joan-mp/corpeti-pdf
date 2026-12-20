//! Path filling. Lines deposit signed area into a small band of rows; a
//! bitmap of the touched cells lets everything between two edges come out as
//! one run, so a shape costs its outline plus plain span fills.
//!
//! Summed area equals coverage as long as edges of unrelated subpaths do not
//! share a pixel with opposite windings (or at all, for even-odd). When that
//! can happen, the winding number is tracked at 16 samples per pixel instead.

use super::canvas::IRect;
use super::path::Seg;
use crate::geom::{Matrix, Rect};
use crate::simd::{bits16, F16};

#[derive(Clone, Copy)]
pub struct Line {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

/// Coverage of consecutive pixels of one row.
pub enum Cov<'a> {
    Run(usize, u8),
    Cells(&'a [u8]),
}

struct Sub {
    bounds: Rect,
    /// Twice the signed area.
    area: f64,
}

const GROUP: usize = 8;
/// Lines a shape may have for its rows to be looked at one by one.
const FEW: usize = 8;
const BAND: usize = 64;
const BAND16: usize = 16;

/// Sample positions (1/16 pixel, plus a half step): every row and column once.
/// How far into its pixel each sample is.
pub const SX: [f32; 16] = {
    let mut t = [0.0; 16];
    let mut k = 0;
    while k < 16 {
        t[k] = (k as f32 + 0.5) / 16.0;
        k += 1;
    }
    t
};
pub const SY: [f32; 16] = {
    let rev = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];
    let mut s = [0.0; 16];
    let mut i = 0;
    while i < 16 {
        s[i] = (rev[i] as f32 + 0.5) / 16.0;
        i += 1;
    }
    s
};

/// Reusable buffers, left zeroed between shapes.
#[derive(Default)]
pub struct Scratch {
    active: Vec<Line>,
    acc: Vec<f32>,
    win: Vec<[i8; 16]>,
    touched: Vec<u64>,
    cells: Vec<u8>,
}

/// A flattened path, ready to rasterize any of its rows.
pub struct Shape {
    /// Its lines in the shared list, relative to the rectangle it covers.
    lines: std::ops::Range<usize>,
    w: usize,
    /// Rows with anything in them.
    rows: std::ops::Range<usize>,
    even_odd: bool,
    /// Whether summed area is coverage.
    exact: bool,
    /// Whether lines are in order of their upper end.
    sorted: bool,
    /// It covers all of the rectangle.
    pub full: bool,
}

impl Shape {
    /// Flatten `path` through `m` over `rect`. None if nothing is covered.
    pub fn new(path: impl Iterator<Item = Seg>, m: &Matrix, rect: IRect, even_odd: bool, lines: &mut Vec<Line>) -> Option<Shape> {
        if rect.w <= 0 || rect.h <= 0 {
            return None;
        }
        let from = lines.len();
        let subs = flatten(path, m, rect, lines);
        Self::of(subs, from, rect, even_odd, lines)
    }

    /// The same for what is filled together but comes in parts, each with the
    /// number of what it is a part of. Those are one after the other there,
    /// or in any order.
    pub fn of_parts(parts: Vec<(usize, Outline)>, rect: IRect, lines: &mut Vec<Line>) -> Option<Shape> {
        let from = lines.len();
        lines.reserve(parts.iter().map(|p| p.1.lines.len()).sum());
        let mut subs: Vec<Sub> = Vec::new();
        for (k, p) in parts {
            lines.extend_from_slice(&p.lines);
            while subs.len() <= k {
                subs.push(Sub { bounds: Rect::EMPTY, area: 0.0 });
            }
            for s in p.subs {
                subs[k].area += s.area;
                subs[k].bounds = subs[k].bounds.union(&s.bounds);
            }
        }
        subs.retain(|s| s.area != 0.0);
        Self::of(subs, from, rect, false, lines)
    }

    fn of(subs: Vec<Sub>, from: usize, rect: IRect, even_odd: bool, lines: &mut Vec<Line>) -> Option<Shape> {
        let own = &mut lines[from..];
        if own.is_empty() {
            return None;
        }
        let (mut ymin, mut ymax) = (f32::MAX, 0f32);
        for l in own.iter() {
            ymin = ymin.min(l.y0.min(l.y1));
            ymax = ymax.max(l.y0.max(l.y1));
        }
        let rows = ymin as usize..(ymax.ceil() as usize).min(rect.h as usize);
        // Worth it when a band sees few of them.
        let sorted = own.len() > 64 && rows.len() > BAND16;
        if sorted {
            by_row(own, rows.start, rows.end);
        }
        let exact = area_is_coverage(&subs, even_odd);
        // Only what is left of everything, once from top to bottom.
        let full = exact && own.len() <= 4 && own.iter().all(|l| l.x0 == 0.0 && l.x1 == 0.0) && own.iter().map(|l| l.y1 - l.y0).sum::<f32>().abs() == rect.h as f32 && own.iter().all(|l| (l.y1 > l.y0) == (own[0].y1 > own[0].y0));
        Some(Shape { lines: from..lines.len(), w: rect.w as usize, rows, even_odd, exact, sorted, full })
    }

    /// Rough drawing time in nanoseconds.

    /// Rasterize the given rows, calling `emit(x, y, n, coverage)` left to
    /// right, top to bottom. Uncovered runs are not reported.
    pub fn draw(&self, s: &mut Scratch, lines: &[Line], rows: std::ops::Range<usize>, emit: &mut impl FnMut(usize, usize, usize, Cov)) {
        if !self.exact || self.lines.len() > FEW {
            return self.draw_any(s, lines, rows, emit);
        }
        // Between the corners of a simple shape rows are crossed by two edges
        // from top to bottom. Others go the general way.
        let all = &lines[self.lines.clone()];
        let (mut r, end) = (rows.start.max(self.rows.start), rows.end.min(self.rows.end));
        let mut other = r;
        while r < end {
            let (t, b) = (r as f32, (r + 1) as f32);
            let (mut n, mut to, mut plain) = (0, end as f32, true);
            let mut two = [&all[0]; 2];
            for l in all {
                let (lo, hi) = (l.y0.min(l.y1), l.y0.max(l.y1));
                if hi <= t || lo == hi {
                } else if lo >= b {
                    to = to.min(lo);
                } else if lo <= t && hi >= b && n < 2 {
                    to = to.min(hi);
                    two[n] = l;
                    n += 1;
                } else {
                    plain = false;
                    break;
                }
            }
            if !plain || n == 2 && (two[0].y0 < two[0].y1) == (two[1].y0 < two[1].y1) {
                r += 1;
                continue;
            }
            if other < r {
                self.draw_any(s, lines, other..r, emit);
            }
            let to = to as usize;
            if n > 0 {
                self.between(&two[..n], r..to, emit);
            }
            (r, other) = (to, to);
        }
        if other < end {
            self.draw_any(s, lines, other..end, emit);
        }
    }

    /// Rows between two edges, or right of one: nothing else crosses them.
    fn between(&self, edges: &[&Line], rows: std::ops::Range<usize>, emit: &mut impl FnMut(usize, usize, usize, Cov)) {
        let v = F16::splat;
        let w = self.w;
        let edge = |l: &Line| {
            let (x0, y0, x1, y1) = if l.y0 < l.y1 { (l.x0, l.y0, l.x1, l.y1) } else { (l.x1, l.y1, l.x0, l.y0) };
            (x0, y0, (x1 - x0) / (y1 - y0), x0.min(x1), x0.max(x1))
        };
        let (a, b) = (edge(edges[0]), edges.get(1).map(|l| edge(l)));
        // Where an edge is in a row: from, to.
        let at = |(x0, y0, s, lo, hi): (f32, f32, f32, f32, f32), y: usize| {
            let x = |y: f32| (x0 + (y - y0) * s).clamp(lo, hi);
            let (p, q) = (x(y as f32), x((y + 1) as f32));
            (p.min(q), p.max(q))
        };
        const COUNT: [f32; 16] = {
            let mut t = [0.0; 16];
            let mut k = 0;
            while k < 16 {
                t[k] = k as f32;
                k += 1;
            }
            t
        };
        // How much of each pixel from x on is right of an edge: the area
        // right of it up to one side of the pixel less that up to the other.
        let right = |x: F16, (lo, hi): (f32, f32)| {
            let (d, half) = (v(hi - lo), v(0.5 / (hi - lo).max(1e-6)));
            let upto = |t: F16| {
                let u = (t - v(lo)).max(v(0.0));
                let m = u.min(d);
                (m * m).mul_add(half, u - m)
            };
            upto(x + v(1.0)) - upto(x)
        };
        for y in rows {
            let mut l = at(a, y);
            let mut r = b.map_or((f32::INFINITY, f32::INFINITY), |b| at(b, y));
            if l.0 + l.1 > r.0 + r.1 {
                std::mem::swap(&mut l, &mut r);
            }
            let cells = |from: usize, to: usize, emit: &mut dyn FnMut(usize, &[u8])| {
                let mut x = from;
                while x < to {
                    let p = v(x as f32) + F16::load(&COUNT);
                    let mut c = right(p, l);
                    if r.0 < f32::INFINITY {
                        c = c - right(p, r);
                        c = c.max(v(0.0) - c);
                    }
                    let c = (c.min(v(1.0))).mul_add(v(255.0), v(0.5)).to_bytes();
                    emit(x, &c[..(w - x).min(16)]);
                    x += 16;
                }
            };
            let mut put = |x: usize, c: &[u8]| emit(x, y, c.len(), Cov::Cells(c));
            let (from, full) = (l.0.min(r.0) as usize, l.1.ceil() as usize);
            let (until, to) = if r.0 < f32::INFINITY { (r.0 as usize, (r.1.max(l.1).ceil() as usize).min(w)) } else { (w, w) };
            if until < full + 16 && r.0 < f32::INFINITY {
                cells(from, to, &mut put);
                continue;
            }
            // Blocks that begin before a run may reach into it.
            let a = from + (full - from).next_multiple_of(16);
            cells(from, full.min(w), &mut put);
            if a < until {
                emit(a, y, until - a, Cov::Run(until - a, 255));
                if until < to {
                    cells(until, to, &mut |x, c| emit(x, y, c.len(), Cov::Cells(c)));
                }
            } else if a < to {
                cells(a, to, &mut |x, c| emit(x, y, c.len(), Cov::Cells(c)));
            }
        }
    }

    fn draw_any(&self, s: &mut Scratch, lines: &[Line], rows: std::ops::Range<usize>, emit: &mut impl FnMut(usize, usize, usize, Cov)) {
        self.walk(s, lines, rows, self.exact, &mut |g, s, r, w, y| {
            let mut put = |x: usize, c: Cov| {
                let n = match &c {
                    Cov::Run(n, _) => *n,
                    Cov::Cells(c) => c.len(),
                };
                emit(x, y, n, c)
            };
            match (self.exact, self.even_odd) {
                (true, false) => g.row_area(r, w, s, |s| s.abs().min(1.0), &mut put),
                // Triangle wave: distance to the nearest even number.
                (true, true) => g.row_area(r, w, s, |s| (s - 2.0 * (s * 0.5).round_ties_even()).abs(), &mut put),
                (false, eo) => g.row_samples(r, w, s, if eo { 1 } else { !0 }, &mut put),
            }
        });
    }

    /// Which of 16 samples of each pixel it covers, as [`Shape::draw`] does
    /// for how much: `emit(x, y, masks)`, or one mask for `n` pixels.
    pub fn samples(&self, s: &mut Scratch, lines: &[Line], rows: std::ops::Range<usize>, emit: &mut impl FnMut(usize, usize, Result<&[u16], (usize, u16)>)) {
        self.walk(s, lines, rows, false, &mut |g, _, r, w, y| g.row_masks(r, w, if self.even_odd { 1 } else { !0 }, &mut |x, m| emit(x, y, m)));
    }

    /// Put the lines in a grid, some rows at a time, and take each row out
    /// with `each(grid, cells, row in it, width, row)`.
    fn walk(&self, s: &mut Scratch, lines: &[Line], rows: std::ops::Range<usize>, exact: bool, each: &mut impl FnMut(&mut Grid, &mut Vec<u8>, usize, usize, usize)) {
        let w = self.w;
        let all = &lines[self.lines.clone()];
        let (mut top, end) = (rows.start.max(self.rows.start), rows.end.min(self.rows.end));
        if top >= end {
            return;
        }
        let band = if exact { BAND } else { BAND16 };
        let stride = (w + 2).next_multiple_of(GROUP);
        let words = (stride / GROUP).div_ceil(64);
        let height = band.min(end - top);
        if exact && s.acc.len() < stride * height {
            s.acc.resize(stride * height, 0.0);
        }
        if !exact && s.win.len() < stride * height {
            s.win.resize(stride * height, [0; 16]);
        }
        if s.touched.len() < words * height {
            s.touched.resize(words * height, 0);
        }
        let mut next = 0;
        s.active.clear();
        while top < end {
            let n = band.min(end - top);
            let (t, b) = (top as f32, (top + n) as f32);
            let mut grid = Grid { stride, words, top, rows: n, acc: &mut s.acc, win: &mut s.win, touched: &mut s.touched };
            if self.sorted {
                s.active.retain(|l| l.y0.max(l.y1) > t);
                while next < all.len() && all[next].y0.min(all[next].y1) < b {
                    if all[next].y0.max(all[next].y1) > t {
                        s.active.push(all[next]);
                    }
                    next += 1;
                }
            }
            for l in if self.sorted { &s.active[..] } else { all } {
                if exact {
                    grid.area(l);
                } else {
                    grid.samples(l);
                }
            }
            for r in 0..n {
                each(&mut grid, &mut s.cells, r, w, top + r);
            }
            top += n;
        }
    }
}

/// Where the outline of a shape crosses the 16 sample lines of each row of a
/// band, going down and going up.
#[derive(Default)]
pub struct Crossings {
    pub x: [Vec<Wide>; 2],
    /// Which there are.
    pub seen: [Vec<u16>; 2],
}

#[derive(Clone, Copy, Default)]
#[repr(align(64))]
pub struct Wide(pub [f32; 16]);

impl Shape {
    /// Work out the crossings of `rows`. False if a sample line is crossed
    /// twice in the same direction: then it takes more to tell the inside.
    pub fn cross(&self, lines: &[Line], rows: std::ops::Range<usize>, out: &mut Crossings) -> bool {
        let v = F16::splat;
        let n = rows.len();
        for (x, seen) in out.x.iter_mut().zip(&mut out.seen) {
            if x.len() < n {
                x.resize(n, Wide::default());
            }
            seen.clear();
            seen.resize(n, 0);
        }
        let (top, end) = (rows.start as f32, rows.end as f32);
        for l in &lines[self.lines.clone()] {
            let up = l.y0 > l.y1;
            let (lo, hi) = if up { (l.y1, l.y0) } else { (l.y0, l.y1) };
            if lo >= end {
                if self.sorted {
                    break;
                }
                continue;
            }
            if hi <= top {
                continue;
            }
            let slope = (l.x1 - l.x0) / (l.y1 - l.y0);
            let (left, right) = (l.x0.min(l.x1), l.x0.max(l.x1));
            let (x, seen) = (&mut out.x[up as usize], &mut out.seen[up as usize]);
            for r in (lo.max(top) as usize)..(hi.min(end).ceil() as usize) {
                let y = v(r as f32) + F16::load(&SY);
                let here = v(lo).le(y) & y.lt(v(hi));
                let m = bits16(here);
                let r = r - rows.start;
                if seen[r] & m != 0 {
                    return false;
                }
                seen[r] |= m;
                let at = (y - v(l.y0)).mul_add(v(slope), v(l.x0)).max(v(left)).min(v(right));
                F16::pick(here, at, F16::load(&x[r].0)).store(&mut x[r].0);
            }
        }
        true
    }
}

/// Put lines in order of the row they begin in.
fn by_row(lines: &mut [Line], first: usize, end: usize) {
    let row = |l: &Line| l.y0.min(l.y1) as usize;
    if lines.len() < (end - first) / 4 {
        return lines.sort_by_key(row);
    }
    let mut at = vec![0u32; end - first + 2];
    // Lines along the lower border begin right after the last row.
    let k = |l: &Line| row(l).clamp(first, end) - first;
    lines.iter().for_each(|l| at[k(l) + 1] += 1);
    let mut sum = 0;
    at.iter_mut().for_each(|a| {
        sum += *a;
        *a = sum;
    });
    let old = lines.to_vec();
    for l in old {
        let a = &mut at[k(&l)];
        lines[*a as usize] = l;
        *a += 1;
    }
}

/// Lines of a part of a path.
pub struct Outline {
    lines: Vec<Line>,
    subs: Vec<Sub>,
}

impl Outline {
    pub fn new(path: impl Iterator<Item = Seg>, m: &Matrix, rect: IRect) -> Outline {
        let mut lines = Vec::new();
        let subs = if rect.w <= 0 || rect.h <= 0 { Vec::new() } else { flatten(path, m, rect, &mut lines) };
        Outline { lines, subs }
    }
}

/// Transform, flatten and clip to the rectangle. What lies to the left
/// is kept as vertical lines on the border, as it still winds.
fn flatten(path: impl Iterator<Item = Seg>, m: &Matrix, rect: IRect, lines: &mut Vec<Line>) -> Vec<Sub> {
    let mut subs = Vec::new();
    let (w, h) = (rect.w as f64, rect.h as f64);
    let m = m.then(&Matrix::translate(-rect.x as f64, -rect.y as f64));
    let mut sub = Sub { bounds: Rect::EMPTY, area: 0.0 };
    let mut start = (0.0, 0.0);
    let mut cur = start;
    let mut line = |sub: &mut Sub, p: (f64, f64), q: (f64, f64)| {
        sub.area += p.0 * q.1 - q.0 * p.1;
        sub.bounds.add_point(q.0, q.1);
        clip_line(lines, p, q, w, h);
    };
    let mut finish = |sub: &mut Sub| {
        let s = std::mem::replace(sub, Sub { bounds: Rect::EMPTY, area: 0.0 });
        if s.area != 0.0 {
            subs.push(s);
        }
    };
    for s in path {
        match s {
            Seg::M(x, y) => {
                line(&mut sub, cur, start);
                finish(&mut sub);
                cur = m.apply(x, y);
                start = cur;
            }
            Seg::L(x, y) => {
                let p = m.apply(x, y);
                line(&mut sub, cur, p);
                cur = p;
            }
            Seg::C(x1, y1, x2, y2, x3, y3) => {
                let (p0, p1, p2, p3) = (cur, m.apply(x1, y1), m.apply(x2, y2), m.apply(x3, y3));
                cur = p3;
                let (lo, hi) = (p0.1.min(p1.1).min(p2.1).min(p3.1), p0.1.max(p1.1).max(p2.1).max(p3.1));
                let left = p0.0.min(p1.0).min(p2.0).min(p3.0);
                if hi <= 0.0 || lo >= h || left >= w {
                    // Out of sight: only its ends matter.
                    line(&mut sub, p0, p3);
                    continue;
                }
                // Within a tenth of a pixel of the curve.
                let d = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| {
                    let (x, y) = (a.0 - 2.0 * b.0 + c.0, a.1 - 2.0 * b.1 + c.1);
                    x * x + y * y
                };
                let n = (d(p0, p1, p2).max(d(p1, p2, p3)).sqrt() * 7.5).sqrt().ceil().clamp(1.0, 500.0) as usize;
                // Power basis.
                let c = |a: f64, b: f64, c: f64, d: f64| (d - 3.0 * c + 3.0 * b - a, 3.0 * (c - 2.0 * b + a), 3.0 * (b - a));
                let (ax, bx, cx) = c(p0.0, p1.0, p2.0, p3.0);
                let (ay, by, cy) = c(p0.1, p1.1, p2.1, p3.1);
                let mut p = p0;
                for i in 1..=n {
                    let t = i as f64 / n as f64;
                    let q = if i == n { p3 } else { (((ax * t + bx) * t + cx) * t + p0.0, ((ay * t + by) * t + cy) * t + p0.1) };
                    line(&mut sub, p, q);
                    p = q;
                }
            }
            Seg::Z => {
                line(&mut sub, cur, start);
                cur = start;
            }
        }
    }
    line(&mut sub, cur, start);
    finish(&mut sub);
    subs
}

/// Whether summed area gives the coverage in every pixel.
fn area_is_coverage(s: &[Sub], even_odd: bool) -> bool {
    if s.len() <= 1 {
        return true;
    }
    let within = |a: &Rect, b: &Rect| a.x0 >= b.x0 && a.x1 <= b.x1 && a.y0 >= b.y0 && a.y1 <= b.y1;
    if even_odd {
        // Each pair apart by a pixel, or one inside the other.
        let apart = |a: &Rect, b: &Rect| a.x1 + 1.0 < b.x0 || b.x1 + 1.0 < a.x0 || a.y1 + 1.0 < b.y0 || b.y1 + 1.0 < a.y0;
        return s.len() <= 16
            && s.iter().enumerate().all(|(i, a)| s[..i].iter().all(|b| {
                apart(&a.bounds, &b.bounds) || within(&a.bounds, &b.bounds) && a.bounds != b.bounds || within(&b.bounds, &a.bounds) && a.bounds != b.bounds
            }));
    }
    let first = s[0].area > 0.0;
    if s.iter().all(|s| (s.area > 0.0) == first) {
        return true;
    }
    // Mixed windings: fine if the odd ones are holes in the others.
    let total: f64 = s.iter().map(|s| s.area).sum();
    let (solid, holes): (Vec<&Sub>, Vec<&Sub>) = s.iter().partition(|s| (s.area > 0.0) == (total > 0.0));
    solid.len() * holes.len() <= 4096 && holes.iter().all(|h| solid.iter().any(|s| within(&h.bounds, &s.bounds)))
}

/// Keep the part of p-q inside 0..w x 0..h; parts to the left move onto
/// x = 0, parts to the right are dropped.
#[inline]
fn clip_line(out: &mut Vec<Line>, p: (f64, f64), q: (f64, f64), w: f64, h: f64) {
    if p.1 == q.1 || (p.1 <= 0.0 && q.1 <= 0.0) || (p.1 >= h && q.1 >= h) || (p.0 >= w && q.0 >= w) {
        return;
    }
    let mut push = |a: (f64, f64), b: (f64, f64)| {
        out.push(Line { x0: a.0 as f32, y0: a.1 as f32, x1: b.0 as f32, y1: b.1 as f32 });
    };
    if p.0 >= 0.0 && q.0 >= 0.0 && p.0 <= w && q.0 <= w && p.1 >= 0.0 && q.1 >= 0.0 && p.1 <= h && q.1 <= h {
        return push(p, q);
    }
    let slope = (q.0 - p.0) / (q.1 - p.1);
    if !slope.is_finite() {
        return;
    }
    let at = |y: f64| p.0 + (y - p.1) * slope;
    let clip_y = |v: (f64, f64)| if v.1 < 0.0 { (at(0.0), 0.0) } else if v.1 > h { (at(h), h) } else { v };
    let (a, b) = (clip_y(p), clip_y(q));
    // Cut where it crosses the sides.
    let mut pts = [a, b, b, b];
    let mut n = 1;
    let mut cross = |x: f64| {
        if (a.0 < x) != (b.0 < x) {
            let y = (p.1 + (x - p.0) / slope).clamp(a.1.min(b.1), a.1.max(b.1));
            pts[n] = (x, y);
            n += 1;
        }
    };
    if a.0 < b.0 {
        cross(0.0);
        cross(w);
    } else {
        cross(w);
        cross(0.0);
    }
    pts[n] = b;
    for k in 0..n {
        let (a, b) = (pts[k], pts[k + 1]);
        let mid = (a.0 + b.0) * 0.5;
        if mid > w || a.1 == b.1 {
            continue;
        }
        push((a.0.clamp(0.0, w), a.1), (b.0.clamp(0.0, w), b.1));
    }
}

struct Grid<'a> {
    stride: usize,
    words: usize,
    top: usize,
    rows: usize,
    acc: &'a mut [f32],
    win: &'a mut [[i8; 16]],
    touched: &'a mut [u64],
}

/// Add `dir` to the samples of a row at the first pixel right of a line, from
/// (x0, y0) down to y1. Gives the first and last such pixel.
#[cfg(not(all(target_arch = "x86_64", target_feature = "avx512bw", target_feature = "avx512vl")))]
#[inline(always)]
fn cross(cells: &mut [[i8; 16]], row: f32, dir: i8, line: (f32, f32, f32, f32), ends: (f32, f32)) -> (usize, usize) {
    cross_slow(cells, row, dir, line, ends)
}

#[allow(dead_code)]
fn cross_slow(cells: &mut [[i8; 16]], row: f32, dir: i8, (x0, y0, y1, s): (f32, f32, f32, f32), (lo, hi): (f32, f32)) -> (usize, usize) {
    let (mut a, mut z) = (usize::MAX, 0);
    for k in 0..16 {
        let y = row + SY[k];
        if y < y0 || y >= y1 {
            continue;
        }
        let x = ((y - y0).mul_add(s, x0)).max(lo).min(hi);
        // First pixel whose sample k is at or right of x.
        let c = (x - (k as f32 + 0.5) / 16.0).ceil().max(0.0) as usize;
        cells[c][k] = cells[c][k].wrapping_add(dir);
        a = a.min(c);
        z = z.max(c);
    }
    (a, z)
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx512bw", target_feature = "avx512vl"))]
#[inline(always)]
fn cross(cells: &mut [[i8; 16]], row: f32, dir: i8, (x0, y0, y1, s): (f32, f32, f32, f32), (lo, hi): (f32, f32)) -> (usize, usize) {
    use std::arch::x86_64::*;
    // SAFETY: the features are there at compile time; cells are indexed with
    // bounds checks.
    unsafe {
        let y = _mm512_add_ps(_mm512_set1_ps(row), _mm512_loadu_ps(SY.as_ptr()));
        let (from, to) = (_mm512_set1_ps(y0), _mm512_set1_ps(y1));
        let mut left = _mm512_cmp_ps_mask::<_CMP_GE_OQ>(y, from) & _mm512_cmp_ps_mask::<_CMP_LT_OQ>(y, to);
        if left == 0 {
            return (usize::MAX, 0);
        }
        let x = _mm512_fmadd_ps(_mm512_sub_ps(y, from), _mm512_set1_ps(s), _mm512_set1_ps(x0));
        let x = _mm512_min_ps(_mm512_max_ps(x, _mm512_set1_ps(lo)), _mm512_set1_ps(hi));
        let x = _mm512_roundscale_ps::<{ _MM_FROUND_TO_POS_INF | _MM_FROUND_NO_EXC }>(_mm512_sub_ps(x, _mm512_loadu_ps(SX.as_ptr())));
        let c = _mm512_cvttps_epi32(_mm512_max_ps(x, _mm512_setzero_ps()));
        let mut at = [0i32; 16];
        _mm512_storeu_si512(at.as_mut_ptr().cast(), c);
        let add = _mm_set1_epi8(dir);
        let (mut a, mut z) = (usize::MAX, 0);
        while left != 0 {
            // All samples in the same pixel at once.
            let p = at[left.trailing_zeros() as usize];
            let same = _mm512_mask_cmpeq_epi32_mask(left, c, _mm512_set1_epi32(p));
            left &= !same;
            let p = p as usize;
            let cell = &mut cells[p];
            let old = _mm_loadu_si128(cell.as_ptr().cast());
            _mm_storeu_si128(cell.as_mut_ptr().cast(), _mm_mask_add_epi8(old, same, old, add));
            a = a.min(p);
            z = z.max(p);
        }
        (a, z)
    }
}

/// Samples of a pixel whose winding number is inside.
#[inline(always)]
fn inside(sum: &[i8; 16], rule: i8) -> u16 {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512bw", target_feature = "avx512vl"))]
    // SAFETY: the features are there at compile time.
    unsafe {
        use std::arch::x86_64::*;
        _mm_test_epi8_mask(_mm_loadu_si128(sum.as_ptr().cast()), _mm_set1_epi8(rule))
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512bw", target_feature = "avx512vl")))]
    {
        (0..16).fold(0, |m, k| m | ((sum[k] & rule != 0) as u16) << k)
    }
}

impl Grid<'_> {
    /// Mark cells a..=b of a row.
    #[inline(always)]
    fn mark(&mut self, row: usize, a: usize, b: usize) {
        let (ga, gb) = (a / GROUP, b / GROUP);
        let t = &mut self.touched[row * self.words..(row + 1) * self.words];
        for g in ga..=gb {
            t[g / 64] |= 1 << (g % 64);
        }
    }

    /// Deposit a line's signed area.
    #[inline]
    fn area(&mut self, l: &Line) {
        let (dir, x0, y0, x1, y1) = if l.y0 < l.y1 { (1.0, l.x0, l.y0, l.x1, l.y1) } else { (-1.0, l.x1, l.y1, l.x0, l.y0) };
        let (t, b) = (self.top as f32, (self.top + self.rows) as f32);
        if y1 <= t || y0 >= b || y0 == y1 {
            return;
        }
        let (ya, yb) = (y0.max(t), y1.min(b));
        let ra = ya as usize;
        let rb = (yb.ceil() as usize).min(self.top + self.rows);
        if x0 == x1 {
            let c = x0 as usize;
            let f = x0 - c as f32;
            for r in ra..rb {
                let d = dir * (yb.min((r + 1) as f32) - ya.max(r as f32));
                let i = (r - self.top) * self.stride + c;
                self.acc[i] += d * (1.0 - f);
                self.acc[i + 1] += d * f;
                self.mark(r - self.top, c, c + 1);
            }
            return;
        }
        let s = (x1 - x0) / (y1 - y0);
        let (lo, hi) = if x0 < x1 { (x0, x1) } else { (x1, x0) };
        let mut x = (x0 + (ya - y0) * s).clamp(lo, hi);
        for r in ra..rb {
            let bot = yb.min((r + 1) as f32);
            let d = bot - ya.max(r as f32);
            let xn = if bot == y1 { x1 } else { (x0 + (bot - y0) * s).clamp(lo, hi) };
            let row = r - self.top;
            let (l, r) = if x < xn { (x, xn) } else { (xn, x) };
            let d = d * dir;
            let (li, ri) = (l as usize, r as usize);
            let acc = &mut self.acc[row * self.stride..(row + 1) * self.stride];
            if li == ri {
                let f = (l + r) * 0.5 - li as f32;
                acc[li] += d * (1.0 - f);
                acc[li + 1] += d * f;
            } else {
                // Height gained per column crossed.
                let k = d / (r - l);
                let first = (li + 1) as f32 - l;
                let mut prev = 0.5 * k * first * first;
                acc[li] += prev;
                let mut run = k * first;
                for c in li + 1..ri {
                    let cum = run + 0.5 * k;
                    acc[c] += cum - prev;
                    prev = cum;
                    run += k;
                }
                let last = r - ri as f32;
                let cum = run + (d - run) * (1.0 - 0.5 * last);
                acc[ri] += cum - prev;
                acc[ri + 1] += d - cum;
            }
            self.mark(row, li, ri + 1);
            x = xn;
        }
    }

    /// Note which samples a line passes on their left.
    #[inline]
    fn samples(&mut self, l: &Line) {
        let (dir, x0, y0, x1, y1) = if l.y0 < l.y1 { (1i8, l.x0, l.y0, l.x1, l.y1) } else { (-1, l.x1, l.y1, l.x0, l.y0) };
        let (t, b) = (self.top as f32, (self.top + self.rows) as f32);
        if y1 <= t || y0 >= b || y0 == y1 {
            return;
        }
        let s = (x1 - x0) / (y1 - y0);
        let (lo, hi) = (x0.min(x1), x0.max(x1));
        let ra = y0.max(t) as usize;
        let rb = (y1.min(b).ceil() as usize).min(self.top + self.rows);
        for r in ra..rb {
            let row = r - self.top;
            let cells = &mut self.win[row * self.stride..(row + 1) * self.stride];
            let (a, z) = cross(cells, r as f32, dir, (x0, y0, y1, s), (lo, hi));
            if a <= z {
                self.mark(row, a, z);
            }
        }
    }

    #[inline(always)]
    fn row(&mut self, r: usize, w: usize, cells: &mut Vec<u8>, mut step: impl FnMut(&mut Self, usize, &mut Vec<u8>) -> u8, put: &mut impl FnMut(usize, Cov)) {
        // `level` is the coverage to the right of everything seen so far.
        let mut level = 0u8;
        let mut x = 0;
        cells.clear();
        for word in 0..self.words {
            let mut bits = std::mem::take(&mut self.touched[r * self.words + word]);
            while bits != 0 {
                let g = word * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let gx = g * GROUP;
                let at = x + cells.len();
                if gx > at {
                    if !cells.is_empty() {
                        put(x, Cov::Cells(cells));
                        cells.clear();
                    }
                    if level != 0 {
                        put(at, Cov::Run(gx - at, level));
                    }
                    x = gx;
                }
                level = step(self, r * self.stride + gx, cells);
            }
        }
        let n = cells.len().min(w.saturating_sub(x));
        if n > 0 {
            put(x, Cov::Cells(&cells[..n]));
        }
        let at = x + cells.len();
        if level != 0 && at < w {
            put(at, Cov::Run(w - at, level));
        }
    }

    fn row_area(&mut self, r: usize, w: usize, cells: &mut Vec<u8>, cov: impl Fn(f32) -> f32, put: &mut impl FnMut(usize, Cov)) {
        let mut sum = 0f32;
        self.row(
            r,
            w,
            cells,
            |g, i, cells| {
                let a: &mut [f32; GROUP] = (&mut g.acc[i..i + GROUP]).try_into().unwrap();
                // Prefix sum in three steps of eight lanes.
                let b = [a[0], a[0] + a[1], a[1] + a[2], a[2] + a[3], a[3] + a[4], a[4] + a[5], a[5] + a[6], a[6] + a[7]];
                let c = [b[0], b[1], b[2] + b[0], b[3] + b[1], b[4] + b[2], b[5] + b[3], b[6] + b[4], b[7] + b[5]];
                let d = [c[0], c[1], c[2], c[3], c[4] + c[0], c[5] + c[1], c[6] + c[2], c[7] + c[3]];
                *a = [0.0; GROUP];
                let mut out = [0u8; GROUP];
                for k in 0..GROUP {
                    // Within 0..=255: plain conversions vectorize better.
                    out[k] = unsafe { (cov(sum + d[k]) * 255.0 + 0.5).to_int_unchecked::<i32>() } as u8;
                }
                sum += d[GROUP - 1];
                cells.extend_from_slice(&out);
                out[GROUP - 1]
            },
            put,
        );
    }

    /// Masks of the samples inside, for touched cells and what is between.
    fn row_masks(&mut self, r: usize, w: usize, rule: i8, put: &mut impl FnMut(usize, Result<&[u16], (usize, u16)>)) {
        let mut sum = [0i8; 16];
        let (mut at, mut level) = (0, 0u16);
        for word in 0..self.words {
            let mut bits = std::mem::take(&mut self.touched[r * self.words + word]);
            while bits != 0 {
                let x = (word * 64 + bits.trailing_zeros() as usize) * GROUP;
                bits &= bits - 1;
                if x > at && level != 0 {
                    put(at, Err((x - at, level)));
                }
                let mut out = [0u16; GROUP];
                for (a, o) in self.win[r * self.stride + x..][..GROUP].iter_mut().zip(&mut out) {
                    for k in 0..16 {
                        sum[k] = sum[k].wrapping_add(a[k]);
                    }
                    *o = inside(&sum, rule);
                    *a = [0; 16];
                }
                level = out[GROUP - 1];
                at = x + GROUP;
                if x < w {
                    put(x, Ok(&out[..GROUP.min(w - x)]));
                }
            }
        }
        if level != 0 && at < w {
            put(at, Err((w - at, level)));
        }
    }

    fn row_samples(&mut self, r: usize, w: usize, cells: &mut Vec<u8>, rule: i8, put: &mut impl FnMut(usize, Cov)) {
        let mut sum = [0i8; 16];
        self.row(
            r,
            w,
            cells,
            |g, i, cells| {
                let mut c = 0;
                for a in &mut g.win[i..i + GROUP] {
                    for k in 0..16 {
                        sum[k] = sum[k].wrapping_add(a[k]);
                    }
                    let n = inside(&sum, rule).count_ones();
                    *a = [0; 16];
                    c = ((n * 255 + 8) / 16) as u8;
                    cells.push(c);
                }
                c
            },
            put,
        );
    }
}

/// What some pixels of a row are painted with.
pub trait Ink: Copy {
    /// Premultiplied RGBA for one of them, as it is in memory.
    fn at(&self, i: usize) -> u32;
    /// Nothing shows through anywhere.
    fn opaque(&self) -> bool;
    /// From pixel `i` on.
    fn from(&self, i: usize) -> Self;
    /// Sixteen of them, from pixel `i` on; those there are not are anything.
    fn colors(&self, i: usize) -> [u32; 16];
    /// `dst` is RGBA; `mask` gives one more factor per pixel.
    fn blend(&self, dst: &mut [u8], cov: Cov, mask: Option<&[u8]>);
}

/// Premultiplied pixels, all made paler by `alpha`.
#[derive(Clone, Copy)]
pub struct Colors<'a> {
    pub px: &'a [[u8; 4]],
    pub alpha: u8,
}

impl Ink for Colors<'_> {
    fn colors(&self, i: usize) -> [u32; 16] {
        std::array::from_fn(|k| self.px.get(i + k).map_or(0, |p| scale(u32::from_le_bytes(*p), self.alpha as u32)))
    }
    #[inline(always)]
    fn at(&self, i: usize) -> u32 {
        let c = u32::from_le_bytes(self.px[i]);
        if self.alpha == 255 {
            c
        } else {
            scale(c, self.alpha as u32)
        }
    }
    fn opaque(&self) -> bool {
        false
    }
    fn from(&self, i: usize) -> Self {
        Colors { px: &self.px[i..], ..*self }
    }
    fn blend(&self, dst: &mut [u8], cov: Cov, mask: Option<&[u8]>) {
        mix_colors(dst, cov, mask, self.alpha, |at, out| {
            let s = &self.px[at..];
            match s.first_chunk() {
                Some(s) => *out = *s,
                None => out[..s.len()].copy_from_slice(s),
            }
        });
    }
}

/// Source-over of pixels that `read` gives, sixteen from some place on.
#[inline(always)]
pub fn mix_colors(dst: &mut [u8], cov: Cov, mask: Option<&[u8]>, alpha: u8, read: impl Fn(usize, &mut [[u8; 4]; 16])) {
    const N: usize = 16;
    for (b, d) in dst.as_chunks_mut::<4>().0.chunks_mut(N).enumerate() {
        let (n, at) = (d.len(), b * N);
        let mut k = [0u32; N];
        match cov {
            Cov::Run(_, c) => k.fill(c as u32),
            Cov::Cells(c) => k.iter_mut().zip(&c[at..at + n]).for_each(|(k, &c)| *k = c as u32),
        }
        if let Some(m) = mask {
            k.iter_mut().zip(&m[at..at + n]).for_each(|(k, &m)| *k = div255(*k as u16 * m as u16) as u32);
        }
        if k == [0; N] {
            continue;
        }
        if alpha != 255 {
            k.iter_mut().for_each(|k| *k = div255(*k as u16 * alpha as u16) as u32);
        }
        let mut s = [[0u8; 4]; N];
        read(at, &mut s);
        let mix = |d: &mut [[u8; 4]; N]| {
            for i in 0..N {
                let s = scale(u32::from_le_bytes(s[i]), k[i]);
                d[i] = (s + scale(u32::from_le_bytes(d[i]), 255 - (s >> 24))).to_le_bytes();
            }
        };
        if let Ok(d) = (&mut *d).try_into() {
            mix(d);
        } else {
            let mut t = [[0; 4]; N];
            t[..n].copy_from_slice(d);
            mix(&mut t);
            d.copy_from_slice(&t[..n]);
        }
    }
}

/// Source-over of one premultiplied color over a row of pixels.
#[derive(Clone, Copy)]
pub struct SolidBlend {
    /// RGBA as one word: written as bytes and read as a word, it stalls.
    c: u32,
}

/// Rounded x / 255 for x <= 255 * 255.
#[inline(always)]
pub fn div255(x: u16) -> u16 {
    let x = x + 128;
    (x + (x >> 8)) >> 8
}

impl SolidBlend {
    pub fn new(rgb: [f32; 3], alpha: f32) -> SolidBlend {
        let a = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let c = rgb.map(|v| (v.clamp(0.0, 1.0) * a as f32 + 0.5) as u8);
        SolidBlend { c: u32::from_le_bytes([c[0], c[1], c[2], a as u8]) }
    }

}

impl Ink for SolidBlend {
    #[inline(always)]
    fn at(&self, _: usize) -> u32 {
        self.c
    }

    fn colors(&self, _: usize) -> [u32; 16] {
        [self.c; 16]
    }

    #[inline(always)]
    fn opaque(&self) -> bool {
        self.c >> 24 == 255
    }

    #[inline(always)]
    fn from(&self, _: usize) -> Self {
        *self
    }

    #[inline]
    fn blend(&self, dst: &mut [u8], cov: Cov, mask: Option<&[u8]>) {
        match (cov, mask) {
            (Cov::Run(_, k), None) => self.run(dst, k),
            (Cov::Run(n, 255), Some(m)) => self.cells(dst, &m[..n]),
            (Cov::Cells(c), None) => self.cells(dst, c),
            (cov, Some(m)) => {
                for (i, (d, m)) in dst.chunks_mut(256).zip(m.chunks(64)).enumerate() {
                    let mut k = [0u8; 64];
                    match cov {
                        Cov::Run(_, c) => k.iter_mut().zip(m).for_each(|(k, &m)| *k = div255(c as u16 * m as u16) as u8),
                        Cov::Cells(c) => k.iter_mut().zip(m.iter().zip(&c[i * 64..])).for_each(|(k, (&m, &c))| *k = div255(c as u16 * m as u16) as u8),
                    }
                    self.cells(d, &k[..d.len() / 4]);
                }
            }
        }
    }

}

impl SolidBlend {
    fn run(&self, dst: &mut [u8], k: u8) {
        let s = scale(self.c, k as u32);
        let px = dst.as_chunks_mut::<4>().0;
        let inv = 255 - (s >> 24);
        if inv == 0 {
            return px.fill(s.to_le_bytes());
        }
        for d in px {
            *d = (s + scale(u32::from_le_bytes(*d), inv)).to_le_bytes();
        }
    }

    fn cells(&self, dst: &mut [u8], cov: &[u8]) {
        const N: usize = 16;
        let (dn, d) = dst.as_chunks_mut::<{ N * 4 }>();
        let (kn, k) = cov.as_chunks::<N>();
        for (d, k) in dn.iter_mut().zip(kn) {
            match u128::from_ne_bytes(*k) {
                0 => {}
                u128::MAX if self.opaque() => d.as_chunks_mut::<4>().0.fill(self.c.to_le_bytes()),
                _ => self.mix(d, k),
            }
        }
        // Most shapes that are not wide come in eights.
        let (d, k) = match (d.split_first_chunk_mut::<32>(), k.split_first_chunk::<8>()) {
            (Some((d, dr)), Some((k, kr))) => {
                self.mix(d, k);
                (dr, kr)
            }
            _ => (d, k),
        };
        if !k.is_empty() {
            let (mut t, mut c) = ([0u8; 32], [0u8; 8]);
            t[..d.len()].copy_from_slice(d);
            c[..k.len()].copy_from_slice(k);
            self.mix(&mut t, &c);
            d.copy_from_slice(&t[..d.len()]);
        }
    }

    /// Some pixels at once. Each is one 32-bit lane from start to end:
    /// anything that gathers bytes of a pixel compiles to scalar code whose
    /// small stores stall the wide load after them.
    #[inline(always)]
    fn mix<const N: usize, const K: usize>(&self, d: &mut [u8; N], k: &[u8; K]) {
        let c = self.c;
        let px = d.as_chunks_mut::<4>().0;
        let mut v = [0u32; K];
        for i in 0..K {
            v[i] = u32::from_le_bytes(px[i]);
        }
        for i in 0..K {
            let s = scale(c, k[i] as u32);
            v[i] = s + scale(v[i], 255 - (s >> 24));
        }
        for i in 0..K {
            px[i] = v[i].to_le_bytes();
        }
    }
}

/// The four bytes of a pixel times k / 255, rounded.
#[inline(always)]
pub fn scale(p: u32, k: u32) -> u32 {
    const M: u32 = 0x00ff00ff;
    let half = |v: u32| {
        let v = v * k + 0x00800080;
        (v + (v >> 8 & M)) >> 8 & M
    };
    half(p & M) | half(p >> 8 & M) << 8
}

#[cfg(test)]
pub use tests::{raster, raster_parts};

#[cfg(test)]
mod tests {
    use super::super::path::UPath;
    use super::*;

    pub fn raster(p: &UPath, m: &Matrix, r: IRect, eo: bool) -> Vec<u8> {
        let mut lines = Vec::new();
        paint(Shape::new(p.segments(), m, r, eo, &mut lines), &lines, r)
    }

    pub fn raster_parts(p: &[(usize, UPath)], m: &Matrix, r: IRect) -> Vec<u8> {
        let mut lines = Vec::new();
        let parts = p.iter().map(|(n, p)| (*n, Outline::new(p.segments(), m, r))).collect();
        paint(Shape::of_parts(parts, r, &mut lines), &lines, r)
    }

    fn paint(shape: Option<Shape>, lines: &[Line], r: IRect) -> Vec<u8> {
        let mut out = vec![0u8; (r.w * r.h) as usize];
        let Some(shape) = shape else { return out };
        shape.draw(&mut Scratch::default(), lines, 0..r.h as usize, &mut |x, y, _, c| {
            let o = y * r.w as usize + x;
            match c {
                Cov::Run(n, k) => out[o..o + n].fill(k),
                Cov::Cells(c) => out[o..o + c.len()].copy_from_slice(c),
            }
        });
        out
    }

    /// Reference: winding numbers on a 16x16 grid per pixel.
    fn truth(p: &UPath, r: IRect, eo: bool) -> Vec<u8> {
        let mut lines = Vec::new();
        let (mut s, mut c) = ((0.0, 0.0), (0.0, 0.0));
        for g in p.segments() {
            match g {
                Seg::M(x, y) => {
                    lines.push((c, s));
                    s = (x, y);
                    c = s;
                }
                Seg::L(x, y) => {
                    lines.push((c, (x, y)));
                    c = (x, y);
                }
                Seg::Z => {
                    lines.push((c, s));
                    c = s;
                }
                _ => unreachable!(),
            }
        }
        lines.push((c, s));
        let mut out = Vec::new();
        for y in 0..r.h {
            for x in 0..r.w {
                let mut n = 0;
                for j in 0..16 {
                    for i in 0..16 {
                        let (px, py) = ((r.x + x) as f64 + (i as f64 + 0.5) / 16.0, (r.y + y) as f64 + (j as f64 + 0.5) / 16.0);
                        let w: i32 = lines
                            .iter()
                            .filter(|(a, b)| (a.1 <= py) != (b.1 <= py) && a.0 + (py - a.1) * (b.0 - a.0) / (b.1 - a.1) < px)
                            .map(|(a, b)| if a.1 < b.1 { 1 } else { -1 })
                            .sum();
                        n += if eo { w & 1 } else { (w != 0) as i32 };
                    }
                }
                out.push((n as f64 * 255.0 / 256.0 + 0.5) as u8);
            }
        }
        out
    }

    #[test]
    fn matches_dense_sampling() {
        let mut seed = 3u64;
        let mut rnd = |a: f64, b: f64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            a + (b - a) * (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let r = IRect { x: 5, y: -3, w: 41, h: 90 };
        for case in 0..60 {
            let mut p = UPath::default();
            let eo = case % 2 == 1;
            // Triangles of either winding, inside, crossing and outside.
            for _ in 0..1 + case % 5 {
                p.move_to(rnd(-40.0, 90.0), rnd(-40.0, 120.0));
                p.line_to(rnd(-40.0, 90.0), rnd(-40.0, 120.0));
                p.line_to(rnd(-40.0, 90.0), rnd(-40.0, 120.0));
                p.close();
            }
            let (a, b) = (raster(&p, &Matrix::IDENTITY, r, eo), truth(&p, r, eo));
            let worst = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            let mean = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / a.len() as f64;
            let simple = p.len() == 4;
            assert!(mean < 1.5 && (!simple || worst < 24), "case {case}: worst {worst} mean {mean}");
        }
    }

    #[test]
    fn blending_is_exact_for_every_value() {
        for k in 0..=255u32 {
            for v in 0..=255u32 {
                let want = (v * k * 2 + 255) / 510;
                assert_eq!(scale(v * 0x01010101, k), want * 0x01010101);
                assert_eq!(div255((v * k) as u16) as u32, want);
            }
        }
        // Any length and mix of coverages, against one pixel at a time.
        let b = SolidBlend::new([0.9, 0.2, 0.5], 0.7);
        for n in 0..70usize {
            let cov: Vec<u8> = (0..n).map(|i| [0, 255, 13, 128, 200][(i / 20 + i % 3) % 5]).collect();
            let old: Vec<u8> = (0..n * 4).map(|i| (i * 37 % 256) as u8).collect();
            let mut new = old.clone();
            b.cells(&mut new, &cov);
            for i in 0..n {
                let mut one = [0; 4];
                one.copy_from_slice(&old[i * 4..i * 4 + 4]);
                b.run(&mut one, cov[i]);
                assert_eq!(new[i * 4..i * 4 + 4], one);
            }
        }
    }

    #[test]
    fn opposite_neighbours_leave_no_seam() {
        let mut p = UPath::default();
        p.rect(0.0, 0.0, 10.5, 20.0);
        p.move_to(10.5, 0.0);
        p.line_to(10.5, 20.0);
        p.line_to(20.0, 20.0);
        p.line_to(20.0, 0.0);
        p.close();
        let r = IRect { x: 0, y: 0, w: 20, h: 20 };
        assert!(raster(&p, &Matrix::IDENTITY, r, false).iter().all(|&c| c == 255));
    }

    #[test]
    fn far_coordinates_and_reuse() {
        let mut p = UPath::default();
        p.move_to(-1e9, -1e9);
        p.line_to(1e9, -1e9);
        p.line_to(1e9, 1e9);
        p.close();
        let r = IRect { x: 0, y: 0, w: 100, h: 100 };
        let mut scratch = Scratch::default();
        let mut lines = Vec::new();
        for _ in 0..2 {
            let mut sum = 0.0;
            let shape = Shape::new(p.segments(), &Matrix::IDENTITY, r, false, &mut lines).unwrap();
            shape.draw(&mut scratch, &lines, 0..100, &mut |_, _, _, c| match c {
                Cov::Run(n, k) => sum += n as f64 * k as f64 / 255.0,
                Cov::Cells(c) => sum += c.iter().map(|&k| k as f64 / 255.0).sum::<f64>(),
            });
            assert!((sum - 5000.0).abs() < 1.0, "{sum}");
        }
    }

    #[test]
    fn sixteen_samples_at_once_or_not() {
        let mut seed = 3u64;
        let mut rnd = |b: f32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            b * (seed >> 40) as f32 / (1u64 << 24) as f32
        };
        for i in 0..20_000 {
            let (x0, y0, y1) = (rnd(60.0), rnd(2.0), 2.0 + rnd(3.0));
            let x1 = if i % 2 == 0 { rnd(60.0) } else { (x0 + rnd(2.0) - 1.0).max(0.0) };
            let line = (x0, y0, y1, (x1 - x0) / (y1 - y0));
            let ends = (x0.min(x1), x0.max(x1));
            let (mut a, mut b) = ([[0i8; 16]; 64], [[0i8; 16]; 64]);
            let row = (i % 5) as f32;
            assert_eq!(cross(&mut a, row, 1, line, ends), cross_slow(&mut b, row, 1, line, ends));
            assert!(a == b);
        }
    }

    /// Thin strokes of curves made from lines are as good as from curves.
    #[test]
    fn strokes_of_lines_for_curves() {
        let mut seed = 11u64;
        let mut rnd = |b: f32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            b * (seed >> 40) as f32 / (1u64 << 24) as f32
        };
        let (mut curves, mut lines) = (0.0, 0.0);
        for i in 0..200 {
            let mut b = tiny_skia::PathBuilder::new();
            b.move_to(8.0 + rnd(48.0), 8.0 + rnd(48.0));
            for _ in 0..1 + i % 3 {
                b.cubic_to(8.0 + rnd(48.0), 8.0 + rnd(48.0), 8.0 + rnd(48.0), 8.0 + rnd(48.0), 8.0 + rnd(48.0), 8.0 + rnd(48.0));
            }
            let path = b.finish().unwrap();
            let width = 0.5 + rnd(3.5);
            let join = [tiny_skia::LineJoin::Miter, tiny_skia::LineJoin::Round, tiny_skia::LineJoin::Bevel][i % 3];
            let draw = |p: &tiny_skia::Path, k: f32| {
                let p = p.clone().transform(tiny_skia::Transform::from_scale(k, k)).unwrap();
                let o = p.stroke(&tiny_skia::Stroke { width: width * k, line_join: join, ..Default::default() }, 1.0).unwrap();
                let n = (64.0 * k) as i32;
                raster(&UPath::from_skia(&o), &Matrix::IDENTITY, IRect { x: 0, y: 0, w: n, h: n }, false)
            };
            let big = draw(&path, 8.0);
            let truth: Vec<f32> = (0..64 * 64).map(|i| (0..64).map(|j| big[(i / 64 * 8 + j / 8) * 512 + i % 64 * 8 + j % 8] as f32).sum::<f32>() / 64.0).collect();
            let off = |c: Vec<u8>| c.iter().zip(&truth).map(|(&a, &b)| (a as f32 - b).abs()).sum::<f32>() / truth.iter().sum::<f32>();
            curves += off(draw(&path, 1.0));
            lines += off(draw(&super::super::path::flat(&path).unwrap(), 1.0));
        }
        assert!(lines < curves && lines / 200.0 < 0.04);
    }
}
