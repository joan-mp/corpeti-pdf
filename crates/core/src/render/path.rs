//! User-space paths (f64) and their conversion to device-space tiny-skia paths.

use crate::geom::{Matrix, Rect};
use tiny_skia::PathBuilder;

#[derive(Clone, Copy, Debug)]
pub enum Seg {
    M(f64, f64),
    L(f64, f64),
    C(f64, f64, f64, f64, f64, f64),
    Z,
}

#[derive(Default, Clone)]
pub struct UPath {
    pub segs: Vec<Seg>,
    cur: Option<(f64, f64)>,
    start: (f64, f64),
}

impl UPath {
    pub fn clear(&mut self) {
        self.segs.clear();
        self.cur = None;
    }
    pub fn is_empty(&self) -> bool {
        self.segs.is_empty()
    }
    pub fn current(&self) -> Option<(f64, f64)> {
        self.cur
    }
    pub fn move_to(&mut self, x: f64, y: f64) {
        // Collapse consecutive movetos.
        if let Some(Seg::M(..)) = self.segs.last() {
            self.segs.pop();
        }
        self.segs.push(Seg::M(x, y));
        self.cur = Some((x, y));
        self.start = (x, y);
    }
    pub fn line_to(&mut self, x: f64, y: f64) {
        if self.cur.is_none() {
            self.move_to(x, y);
            return;
        }
        self.segs.push(Seg::L(x, y));
        self.cur = Some((x, y));
    }
    pub fn curve_to(&mut self, a: f64, b: f64, c: f64, d: f64, x: f64, y: f64) {
        if self.cur.is_none() {
            self.move_to(a, b);
        }
        self.segs.push(Seg::C(a, b, c, d, x, y));
        self.cur = Some((x, y));
    }
    pub fn close(&mut self) {
        if self.cur.is_some() {
            self.segs.push(Seg::Z);
            self.cur = Some(self.start);
        }
    }
    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        self.move_to(x, y);
        self.line_to(x + w, y);
        self.line_to(x + w, y + h);
        self.line_to(x, y + h);
        self.close();
    }

    /// Convert a tiny-skia path (e.g. a stroke outline) to an f64 path.
    pub fn from_skia(p: &tiny_skia::Path) -> UPath {
        use tiny_skia::PathSegment as S;
        let mut u = UPath::default();
        for seg in p.segments() {
            match seg {
                S::MoveTo(a) => u.move_to(a.x as f64, a.y as f64),
                S::LineTo(a) => u.line_to(a.x as f64, a.y as f64),
                S::QuadTo(c, a) => {
                    let (x0, y0) = u.current().unwrap_or((c.x as f64, c.y as f64));
                    let (cx, cy, x, y) = (c.x as f64, c.y as f64, a.x as f64, a.y as f64);
                    u.curve_to(x0 + 2.0 / 3.0 * (cx - x0), y0 + 2.0 / 3.0 * (cy - y0), x + 2.0 / 3.0 * (cx - x), y + 2.0 / 3.0 * (cy - y), x, y);
                }
                S::CubicTo(a, b, c) => u.curve_to(a.x as f64, a.y as f64, b.x as f64, b.y as f64, c.x as f64, c.y as f64),
                S::Close => u.close(),
            }
        }
        u
    }

    /// Bounding box of the control points in device space.
    pub fn device_bounds(&self, m: &Matrix) -> Rect {
        let mut r = Rect::EMPTY;
        for s in &self.segs {
            match *s {
                Seg::M(x, y) | Seg::L(x, y) => {
                    let (a, b) = m.apply(x, y);
                    r.add_point(a, b);
                }
                Seg::C(x1, y1, x2, y2, x3, y3) => {
                    for (x, y) in [(x1, y1), (x2, y2), (x3, y3)] {
                        let (a, b) = m.apply(x, y);
                        r.add_point(a, b);
                    }
                }
                Seg::Z => {}
            }
        }
        r
    }

    /// Transform to device space. Coordinates are clamped to a sane range
    /// (far-away geometry only matters through its slope near the viewport,
    /// which the polygon clipper below preserves).
    pub fn to_device(&self, m: &Matrix, clip: &Rect) -> Option<tiny_skia::Path> {
        let b = self.device_bounds(m);
        if !b.x0.is_finite() || !b.x1.is_finite() || !b.y0.is_finite() || !b.y1.is_finite() {
            return None;
        }
        // tiny-skia rasterizes in fixed point: keep coordinates well inside its range.
        const LIMIT: f64 = 3.0e4;
        if b.x0 < -LIMIT || b.y0 < -LIMIT || b.x1 > LIMIT || b.y1 > LIMIT {
            return self.to_device_clipped(m, clip);
        }
        let mut pb = PathBuilder::with_capacity(self.segs.len(), self.segs.len() * 2);
        for s in &self.segs {
            match *s {
                Seg::M(x, y) => {
                    let (a, b) = m.apply(x, y);
                    pb.move_to(a as f32, b as f32);
                }
                Seg::L(x, y) => {
                    let (a, b) = m.apply(x, y);
                    pb.line_to(a as f32, b as f32);
                }
                Seg::C(x1, y1, x2, y2, x3, y3) => {
                    let (a, b) = m.apply(x1, y1);
                    let (c, d) = m.apply(x2, y2);
                    let (e, f) = m.apply(x3, y3);
                    pb.cubic_to(a as f32, b as f32, c as f32, d as f32, e as f32, f as f32);
                }
                Seg::Z => pb.close(),
            }
        }
        pb.finish()
    }

    /// Flatten, then clip each subpath against an enlarged `clip` rectangle
    /// (Sutherland-Hodgman). Winding numbers inside the rectangle are kept.
    fn to_device_clipped(&self, m: &Matrix, clip: &Rect) -> Option<tiny_skia::Path> {
        let pad = 16.0;
        let cr = Rect::new(clip.x0 - pad, clip.y0 - pad, clip.x1 + pad, clip.y1 + pad);
        let mut pb = PathBuilder::new();
        let mut poly: Vec<(f64, f64)> = Vec::new();
        let flush = |poly: &mut Vec<(f64, f64)>, pb: &mut PathBuilder| {
            if poly.len() >= 2 {
                let c = clip_polygon(poly, &cr);
                if c.len() >= 2 {
                    pb.move_to(c[0].0 as f32, c[0].1 as f32);
                    for p in &c[1..] {
                        pb.line_to(p.0 as f32, p.1 as f32);
                    }
                    pb.close();
                }
            }
            poly.clear();
        };
        let mut cur = (0.0, 0.0);
        for s in &self.segs {
            match *s {
                Seg::M(x, y) => {
                    flush(&mut poly, &mut pb);
                    cur = m.apply(x, y);
                    poly.push(cur);
                }
                Seg::L(x, y) => {
                    cur = m.apply(x, y);
                    poly.push(cur);
                }
                Seg::C(x1, y1, x2, y2, x3, y3) => {
                    let p1 = m.apply(x1, y1);
                    let p2 = m.apply(x2, y2);
                    let p3 = m.apply(x3, y3);
                    let n = 16;
                    for i in 1..=n {
                        let t = i as f64 / n as f64;
                        let u = 1.0 - t;
                        let x = u * u * u * cur.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0;
                        let y = u * u * u * cur.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1;
                        poly.push((x, y));
                    }
                    cur = p3;
                }
                Seg::Z => {}
            }
        }
        flush(&mut poly, &mut pb);
        pb.finish()
    }
}

fn clip_polygon(poly: &[(f64, f64)], r: &Rect) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = poly.to_vec();
    // Edges: x >= x0, x <= x1, y >= y0, y <= y1
    for edge in 0..4 {
        if out.is_empty() {
            break;
        }
        let inp = std::mem::take(&mut out);
        let inside = |p: &(f64, f64)| match edge {
            0 => p.0 >= r.x0,
            1 => p.0 <= r.x1,
            2 => p.1 >= r.y0,
            _ => p.1 <= r.y1,
        };
        let inter = |a: &(f64, f64), b: &(f64, f64)| -> (f64, f64) {
            match edge {
                0 | 1 => {
                    let x = if edge == 0 { r.x0 } else { r.x1 };
                    let t = (x - a.0) / (b.0 - a.0);
                    (x, a.1 + t * (b.1 - a.1))
                }
                _ => {
                    let y = if edge == 2 { r.y0 } else { r.y1 };
                    let t = (y - a.1) / (b.1 - a.1);
                    (a.0 + t * (b.0 - a.0), y)
                }
            }
        };
        let n = inp.len();
        for i in 0..n {
            let a = &inp[(i + n - 1) % n];
            let b = &inp[i];
            match (inside(a), inside(b)) {
                (true, true) => out.push(*b),
                (true, false) => out.push(inter(a, b)),
                (false, true) => {
                    out.push(inter(a, b));
                    out.push(*b);
                }
                (false, false) => {}
            }
        }
    }
    out
}
