//! User-space paths (f64) and their conversion to device-space tiny-skia paths.

use crate::geom::{Matrix, Rect};
use crate::object::Object;
use tiny_skia::PathBuilder;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    M(f64, f64),
    L(f64, f64),
    C(f64, f64, f64, f64, f64, f64),
    Z,
}

#[derive(Clone, Copy, PartialEq)]
enum Verb {
    Move,
    Line,
    Cubic,
    Close,
}

type Point = (f64, f64);

/// Store only the coordinates each command needs. A line costs 17 bytes
/// and a close costs one, with full f64 precision even at extreme zoom.
#[derive(Default, Clone)]
pub struct UPath {
    verbs: Vec<Verb>,
    points: Vec<Point>,
    cur: Option<(f64, f64)>,
    start: (f64, f64),
    /// Verbs before this belong to other pieces, see [`UPath::piece`].
    base: usize,
}

/// One of the paths kept one after another in a [`UPath`].
#[derive(Clone)]
pub struct Piece {
    verbs: std::ops::Range<usize>,
    points: std::ops::Range<usize>,
    cur: Option<Point>,
    start: Point,
}

impl Piece {
    pub fn len(&self) -> usize {
        self.verbs.len()
    }
}

impl UPath {
    /// Two that are equal have the same one.
    pub fn hash(&self) -> u64 {
        let mix = |h: u64, v: u64| (h.rotate_left(23) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut h = [1u64, 2, 3, 4];
        let (four, rest) = self.points.as_chunks::<2>();
        for p in four {
            let v = [p[0].0, p[0].1, p[1].0, p[1].1];
            (0..4).for_each(|i| h[i] = mix(h[i], v[i].to_bits()));
        }
        let mut all = h.iter().fold(self.verbs.len() as u64, |a, &b| mix(a, b));
        for p in rest {
            all = mix(mix(all, p.0.to_bits()), p.1.to_bits());
        }
        all ^ all >> 29
    }

    /// Whether both are made of the same segments.
    pub fn same(&self, o: &UPath) -> bool {
        self.verbs == o.verbs && self.points == o.points
    }

    /// Start a path after the ones that are there.
    pub fn begin(&mut self) -> Piece {
        self.base = self.verbs.len();
        self.cur = None;
        Piece { verbs: self.base..self.base, points: self.points.len()..0, cur: None, start: (0.0, 0.0) }
    }
    /// The path begun as `p`, finished.
    pub fn piece(&self, p: Piece) -> Piece {
        Piece { verbs: p.verbs.start..self.verbs.len(), points: p.points.start..self.points.len(), cur: self.cur, start: self.start }
    }
    /// Go on with a path kept in another one. It starts with a point.
    pub fn append(&mut self, from: &UPath, p: &Piece) {
        if self.verbs.len() > self.base && matches!(self.verbs.last(), Some(Verb::Move)) {
            self.verbs.pop();
            self.points.pop();
        }
        self.verbs.extend_from_slice(&from.verbs[p.verbs.clone()]);
        self.points.extend_from_slice(&from.points[p.points.clone()]);
        (self.cur, self.start) = (p.cur, p.start);
    }
    /// Run a path operator; false if it isn't one.
    #[inline]
    pub fn op(&mut self, op: &[u8], a: &[Object]) -> bool {
        self.op_with(op, |i| a.get(i).and_then(|o| o.as_f64()).unwrap_or(0.0))
    }
    /// The same with operands from elsewhere, 0 for those that are missing.
    #[inline(always)]
    pub fn op_with(&mut self, op: &[u8], n: impl Fn(usize) -> f64) -> bool {
        match op {
            b"l" => self.line_to(n(0), n(1)),
            b"m" => self.move_to(n(0), n(1)),
            b"c" => self.curve_to(n(0), n(1), n(2), n(3), n(4), n(5)),
            b"v" => {
                let (x, y) = self.cur.unwrap_or((n(0), n(1)));
                self.curve_to(x, y, n(0), n(1), n(2), n(3));
            }
            b"y" => self.curve_to(n(0), n(1), n(2), n(3), n(2), n(3)),
            b"h" => self.close(),
            b"re" => self.rect(n(0), n(1), n(2), n(3)),
            _ => return false,
        }
        true
    }
    pub fn clear(&mut self) {
        self.verbs.clear();
        self.points.clear();
        self.cur = None;
        self.base = 0;
    }
    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }
    pub fn len(&self) -> usize {
        self.verbs.len()
    }
    /// One of the paths in it, by itself.
    pub fn copy(&self, p: &Piece) -> UPath {
        UPath { verbs: self.verbs[p.verbs.clone()].to_vec(), points: self.points[p.points.clone()].to_vec(), ..Default::default() }
    }
    /// Put all paths of another one behind; moves pieces of it to where they
    /// are now.
    pub fn join(&mut self, o: &UPath) -> impl Fn(&mut Piece) + use<> {
        let (v, p) = (self.verbs.len(), self.points.len());
        self.append_all(o);
        move |q| {
            q.verbs = q.verbs.start + v..q.verbs.end + v;
            q.points = q.points.start + p..q.points.end + p;
        }
    }
    /// Put all of another path behind.
    pub fn append_all(&mut self, p: &UPath) {
        self.verbs.extend_from_slice(&p.verbs);
        self.points.extend_from_slice(&p.points);
    }
    /// What [`UPath::segments`] is for one of the paths in it.
    pub fn part(&self, p: &Piece) -> impl ExactSizeIterator<Item = Seg> + '_ {
        Self::iter(&self.verbs[p.verbs.clone()], &self.points[p.points.clone()])
    }
    pub fn segments(&self) -> impl ExactSizeIterator<Item = Seg> + '_ {
        Self::iter(&self.verbs, &self.points)
    }

    fn iter<'a>(verbs: &'a [Verb], points: &'a [Point]) -> impl ExactSizeIterator<Item = Seg> + 'a {
        let mut points = points.iter().copied();
        verbs.iter().map(move |verb| match verb {
            Verb::Move => {
                let (x, y) = points.next().unwrap();
                Seg::M(x, y)
            }
            Verb::Line => {
                let (x, y) = points.next().unwrap();
                Seg::L(x, y)
            }
            Verb::Cubic => {
                let (a, b) = points.next().unwrap();
                let (c, d) = points.next().unwrap();
                let (x, y) = points.next().unwrap();
                Seg::C(a, b, c, d, x, y)
            }
            Verb::Close => Seg::Z,
        })
    }

    /// Split a stroke without changing its subpaths. One forward pass over
    /// the verbs locates chunk boundaries, even for one long polyline.
    pub(super) fn chunks(&self, per: usize) -> Vec<(Point, Point, impl Iterator<Item = Seg> + '_)> {
        let mut chunks = Vec::new();
        let mut start = (0.0, 0.0);
        let mut cur = start;
        let mut offset = 0;
        for verbs in self.verbs.chunks(per.max(1)) {
            chunks.push((cur, start, Self::iter(verbs, &self.points[offset..])));
            if chunks.len() * per >= self.len() {
                break;
            }
            for verb in verbs {
                match verb {
                    Verb::Move => {
                        start = self.points[offset];
                        offset += 1;
                    }
                    Verb::Line => offset += 1,
                    Verb::Cubic => offset += 3,
                    Verb::Close => {}
                }
            }
            cur = if matches!(verbs.last(), Some(Verb::Close)) { start } else { self.points[offset - 1] };
        }
        chunks
    }

    pub fn current(&self) -> Option<(f64, f64)> {
        self.cur
    }
    pub fn move_to(&mut self, x: f64, y: f64) {
        // Collapse consecutive movetos.
        if let (true, Some(Verb::Move)) = (self.verbs.len() > self.base, self.verbs.last()) {
            self.points.pop();
        } else {
            self.verbs.push(Verb::Move);
        }
        self.points.push((x, y));
        self.cur = Some((x, y));
        self.start = (x, y);
    }
    pub fn line_to(&mut self, x: f64, y: f64) {
        if self.cur.is_none() {
            self.move_to(x, y);
            return;
        }
        self.verbs.push(Verb::Line);
        self.points.push((x, y));
        self.cur = Some((x, y));
    }
    pub fn curve_to(&mut self, a: f64, b: f64, c: f64, d: f64, x: f64, y: f64) {
        if self.cur.is_none() {
            self.move_to(a, b);
        }
        self.verbs.push(Verb::Cubic);
        self.points.extend([(a, b), (c, d), (x, y)]);
        self.cur = Some((x, y));
    }
    pub fn close(&mut self) {
        if self.cur.is_some() {
            self.verbs.push(Verb::Close);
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

    /// If every segment is horizontal or vertical, move each onto the middle
    /// of its row or column of pixels, so that one-pixel lines come out
    /// sharp. Open ends keep their place along the line.
    pub fn snap_to_pixels(&mut self) {
        // Which coordinates of each point lie on a vertical / horizontal line.
        let mut on = vec![(false, false); self.points.len()];
        let (mut start, mut i) = (0, 0);
        let mut join = |a: usize, b: usize| {
            let (p, q) = (self.points[a], self.points[b]);
            let (dx, dy) = ((p.0 - q.0).abs(), (p.1 - q.1).abs());
            if dx.min(dy) >= 0.01 {
                return false;
            }
            if dx > dy {
                (on[a].1, on[b].1) = (true, true);
            } else if dy > dx {
                (on[a].0, on[b].0) = (true, true);
            }
            true
        };
        for v in &self.verbs {
            let ok = match v {
                Verb::Move => {
                    start = i;
                    i += 1;
                    true
                }
                Verb::Line => {
                    i += 1;
                    i < 2 || join(i - 2, i - 1)
                }
                Verb::Close => i == 0 || join(i - 1, start),
                _ => false,
            };
            if !ok {
                return;
            }
        }
        for (p, on) in self.points.iter_mut().zip(on) {
            if on.0 {
                p.0 = p.0.floor() + 0.5;
            }
            if on.1 {
                p.1 = p.1.floor() + 0.5;
            }
        }
    }

    /// The outline of a path made of one open segment stroked `w` wide.
    /// None for anything else.
    pub fn segment_quad(&self, w: f64, square: bool) -> Option<UPath> {
        if !matches!(self.verbs[..], [Verb::Move, Verb::Line]) {
            return None;
        }
        let (mut p, mut q) = (self.points[0], self.points[1]);
        let (dx, dy) = (q.0 - p.0, q.1 - p.1);
        let len = dx.hypot(dy);
        if !(len > 0.0) {
            return None;
        }
        let k = w * 0.5 / len;
        let (ux, uy) = (dx * k, dy * k);
        if square {
            p = (p.0 - ux, p.1 - uy);
            q = (q.0 + ux, q.1 + uy);
        }
        let mut o = UPath::default();
        o.move_to(p.0 - uy, p.1 + ux);
        o.line_to(q.0 - uy, q.1 + ux);
        o.line_to(q.0 + uy, q.1 - ux);
        o.line_to(p.0 + uy, p.1 - ux);
        o.close();
        Some(o)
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
        for &(x, y) in &self.points {
            let (a, b) = m.apply(x, y);
            r.add_point(a, b);
        }
        r
    }

    /// If what it encloses is a single upright rectangle in device space, that.
    pub fn as_rect(&self, m: &Matrix) -> Option<Rect> {
        use Verb::*;
        // Points it only goes to, and nowhere from there, enclose nothing.
        let moves = self.verbs.iter().rev().take_while(|v| **v == Move).count();
        let n = match self.verbs[..self.verbs.len() - moves] {
            [Move, Line, Line, Line] | [Move, Line, Line, Line, Close] => 4,
            [Move, Line, Line, Line, Line] | [Move, Line, Line, Line, Line, Close] if self.points[4] == self.points[0] => 4,
            _ => return None,
        };
        let p: [Point; 4] = std::array::from_fn(|i| m.apply(self.points[i].0, self.points[i].1));
        let upright = (0..n).all(|i| {
            let (a, b) = (p[i], p[(i + 1) % n]);
            (a.0 - b.0).abs() < 1e-4 || (a.1 - b.1).abs() < 1e-4
        });
        upright.then(|| {
            let mut r = Rect { x0: p[0].0, y0: p[0].1, x1: p[0].0, y1: p[0].1 };
            p[1..].iter().for_each(|p| r.add_point(p.0, p.1));
            r
        })
    }

    /// True if this path is a simple convex polygon (3..=8 vertices) under `m`
    /// that completely encloses `r` (all 4 corners of `r` lie inside or on its
    /// boundary). Used to elide redundant rotated/clipped full-viewport clips.
    pub fn covers_rect(&self, m: &Matrix, r: &Rect) -> bool {
        use Verb::*;
        let moves = self.verbs.iter().rev().take_while(|v| **v == Move).count();
        let verbs = &self.verbs[..self.verbs.len() - moves];
        if verbs.len() < 3 || verbs[0] != Move {
            return false;
        }
        let closed = verbs.last() == Some(&Close);
        let body = if closed { &verbs[1..verbs.len() - 1] } else { &verbs[1..] };
        if body.len() < 2 || body.len() > 8 || !body.iter().all(|&v| v == Line) {
            return false;
        }
        let mut n = 1 + body.len();
        if n > 3 && self.points[n - 1] == self.points[0] {
            n -= 1;
        }
        if !(3..=8).contains(&n) {
            return false;
        }
        let mut pts = [(0.0f64, 0.0f64); 8];
        let mut k = 0usize;
        for i in 0..n {
            let q = m.apply(self.points[i].0, self.points[i].1);
            if !(q.0.is_finite() && q.1.is_finite()) {
                return false;
            }
            if k == 0 || (q.0 - pts[k - 1].0).abs() + (q.1 - pts[k - 1].1).abs() > 0.0 {
                pts[k] = q;
                k += 1;
            }
        }
        if k > 1 && (pts[k - 1].0 - pts[0].0).abs() + (pts[k - 1].1 - pts[0].1).abs() == 0.0 {
            k -= 1;
        }
        if k < 3 {
            return false;
        }
        // Verify strict convexity and y-monotonicity (winding number 1, no stars).
        let mut sign = 0.0f64;
        let mut dy_flips = 0u32;
        let mut prev_dy = 0i8;
        for i in 0..k {
            let a = pts[i];
            let b = pts[(i + 1) % k];
            let c = pts[(i + 2) % k];
            let (dx1, dy1) = (b.0 - a.0, b.1 - a.1);
            let (dx2, dy2) = (c.0 - b.0, c.1 - b.1);
            let turn = dx1 * dy2 - dy1 * dx2;
            if turn != 0.0 {
                if sign == 0.0 {
                    sign = turn;
                } else if (turn > 0.0) != (sign > 0.0) {
                    return false;
                }
            }
            let d = if dy1 > 0.0 { 1 } else if dy1 < 0.0 { -1 } else { 0 };
            if d != 0 {
                if prev_dy != 0 && d != prev_dy {
                    dy_flips += 1;
                }
                prev_dy = d;
            }
        }
        if sign == 0.0 || dy_flips > 2 {
            return false;
        }
        let corners = [(r.x0, r.y0), (r.x1, r.y0), (r.x1, r.y1), (r.x0, r.y1)];
        let pos = sign > 0.0;
        for i in 0..k {
            let a = pts[i];
            let b = pts[(i + 1) % k];
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            for &(cx, cy) in &corners {
                let side = dx * (cy - a.1) - dy * (cx - a.0);
                if if pos { side < 0.0 } else { side > 0.0 } {
                    return false;
                }
            }
        }
        true
    }

    /// Transform a stored [`Piece`] to device space without cloning its vectors.
    pub fn to_device_piece(&self, p: &Piece, m: &Matrix, clip: &Rect) -> Option<tiny_skia::Path> {
        let mut b = Rect::EMPTY;
        for &(x, y) in &self.points[p.points.clone()] {
            let (a, c) = m.apply(x, y);
            b.add_point(a, c);
        }
        if !b.x0.is_finite() || !b.x1.is_finite() || !b.y0.is_finite() || !b.y1.is_finite() {
            return None;
        }
        const LIMIT: f64 = 3.0e4;
        if b.x0 < -LIMIT || b.y0 < -LIMIT || b.x1 > LIMIT || b.y1 > LIMIT {
            return self.copy(p).to_device_clipped(m, clip);
        }
        let mut pb = PathBuilder::with_capacity(p.verbs.len(), p.points.len());
        for s in self.part(p) {
            match s {
                Seg::M(x, y) => {
                    let (a, c) = m.apply(x, y);
                    pb.move_to(a as f32, c as f32);
                }
                Seg::L(x, y) => {
                    let (a, c) = m.apply(x, y);
                    pb.line_to(a as f32, c as f32);
                }
                Seg::C(x1, y1, x2, y2, x3, y3) => {
                    let (a, c) = m.apply(x1, y1);
                    let (d, e) = m.apply(x2, y2);
                    let (f, g) = m.apply(x3, y3);
                    pb.cubic_to(a as f32, c as f32, d as f32, e as f32, f as f32, g as f32);
                }
                Seg::Z => pb.close(),
            }
        }
        pb.finish()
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
        let mut pb = PathBuilder::with_capacity(self.len(), self.points.len());
        for s in self.segments() {
            match s {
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
        for s in self.segments() {
            match s {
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

/// Lines in place of curves, within a tenth of a pixel. For thin strokes that
/// is as good, and the outline of a line takes far less than that of a curve.
pub fn flat(p: &tiny_skia::Path) -> Option<tiny_skia::Path> {
    use tiny_skia::PathSegment as S;
    let mut out = Thin { to: PathBuilder::with_capacity(p.len(), p.len()), from: (0.0, 0.0), last: None, cone: Cone::ALL };
    let (mut cur, mut start) = ((0f32, 0f32), (0f32, 0f32));
    for s in p.segments() {
        let (p1, p2, p3) = match s {
            S::MoveTo(a) => {
                cur = (a.x, a.y);
                start = cur;
                out.move_to(cur);
                continue;
            }
            S::LineTo(a) => {
                cur = (a.x, a.y);
                out.line_to(cur);
                continue;
            }
            S::Close => {
                out.close();
                cur = start;
                continue;
            }
            S::QuadTo(c, a) => {
                let third = |p: f32, c: f32| p + (c - p) * (2.0 / 3.0);
                ((third(cur.0, c.x), third(cur.1, c.y)), (third(a.x, c.x), third(a.y, c.y)), (a.x, a.y))
            }
            S::CubicTo(a, b, c) => ((a.x, a.y), (b.x, b.y), (c.x, c.y)),
        };
        let bend = |a: (f32, f32), b: (f32, f32), c: (f32, f32)| {
            let (x, y) = (a.0 - 2.0 * b.0 + c.0, a.1 - 2.0 * b.1 + c.1);
            x * x + y * y
        };
        let n = (bend(cur, p1, p2).max(bend(p1, p2, p3)).sqrt() * 7.5).sqrt().ceil().clamp(1.0, 500.0);
        let k = |a: f32, b: f32, c: f32, d: f32| (d - 3.0 * c + 3.0 * b - a, 3.0 * (c - 2.0 * b + a), 3.0 * (b - a));
        let ((ax, bx, cx), (ay, by, cy)) = (k(cur.0, p1.0, p2.0, p3.0), k(cur.1, p1.1, p2.1, p3.1));
        for i in 1..n as usize {
            let t = i as f32 / n;
            out.line_to((((ax * t + bx) * t + cx) * t + cur.0, ((ay * t + by) * t + cy) * t + cur.1));
        }
        out.line_to(p3);
        cur = p3;
    }
    out.flush();
    out.to.finish()
}

/// Directions, as the two that bound them, turning from the first to the
/// second by less than half a turn.
#[derive(Clone, Copy)]
struct Cone(Option<((f32, f32), (f32, f32))>);

impl Cone {
    const ALL: Cone = Cone(None);
}

/// Lines without the points that are less than this off a line drawn past
/// them, in pixels. Maps have hundreds of them in each pixel.
const SLACK: f32 = 0.05;

struct Thin {
    to: PathBuilder,
    /// The last point that was put out.
    from: (f32, f32),
    /// The last one that came, if it was not, and how far it is from there.
    last: Option<((f32, f32), f32)>,
    /// A line from there in one of these directions passes all in between.
    cone: Cone,
}

impl Thin {
    fn flush(&mut self) {
        if let Some((p, _)) = self.last.take() {
            self.to.line_to(p.0, p.1);
            self.from = p;
        }
        self.cone = Cone::ALL;
    }
    fn move_to(&mut self, p: (f32, f32)) {
        self.flush();
        self.to.move_to(p.0, p.1);
        self.from = p;
    }
    fn close(&mut self) {
        self.flush();
        self.to.close();
    }
    #[inline]
    fn line_to(&mut self, p: (f32, f32)) {
        let cross = |a: (f32, f32), b: (f32, f32)| a.0 * b.1 - a.1 * b.0;
        let way = |from: (f32, f32)| {
            let d = (p.0 - from.0, p.1 - from.1);
            (d, (d.0 * d.0 + d.1 * d.1).sqrt())
        };
        let (mut d, mut far) = way(self.from);
        let fits = match (self.last, self.cone.0) {
            (None, _) => true,
            // Not back, or a tip would be lost.
            (Some((_, so_far)), None) => far >= so_far,
            (Some((_, so_far)), Some((a, b))) => far >= so_far && cross(a, d) >= 0.0 && cross(d, b) >= 0.0,
        };
        if !fits {
            self.flush();
            (d, far) = way(self.from);
        }
        self.last = Some((p, far));
        // Any direction passes a point that is closer than that.
        if far > SLACK {
            let (u, t) = ((d.0 / far, d.1 / far), SLACK / far);
            let side = (-u.1 * t, u.0 * t);
            let (a, b) = ((u.0 - side.0, u.1 - side.1), (u.0 + side.0, u.1 + side.1));
            self.cone = Cone(Some(match self.cone.0 {
                None => (a, b),
                Some((c, e)) => (if cross(c, a) > 0.0 { a } else { c }, if cross(b, e) > 0.0 { b } else { e }),
            }));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_are_known_by_what_they_enclose() {
        let of = |text: &str| {
            let mut p = UPath::default();
            let mut args = Vec::new();
            for t in text.split(' ') {
                match t.parse::<f64>() {
                    Ok(v) => args.push(crate::object::Object::Real(v)),
                    Err(_) => {
                        assert!(p.op(t.as_bytes(), &args));
                        args.clear();
                    }
                }
            }
            p.as_rect(&Matrix::new(2.0, 0.0, 0.0, -2.0, 0.0, 100.0)).map(|r| (r.x0, r.y0, r.x1, r.y1))
        };
        let r = Some((2.0, 40.0, 20.0, 90.0));
        assert_eq!(of("1 5 9 25 re"), r);
        assert_eq!(of("1 5 m 1 30 l 10 30 l 10 5 l h"), r);
        assert_eq!(of("1 5 m 1 30 l 10 30 l 10 5 l 1 5 l"), r);
        assert_eq!(of("1 5 m 1 30 l 10 30 l 10 5 l h 1 30 m"), r);
        assert_eq!(of("1 5 m 1 30 l 10 30 l 10 5 l h 90 90 m"), r);
        assert_eq!(of("1 5 m 1 30 l 10 30 l 10 5 l h 1 30 m 2 2 l"), None);
        assert_eq!(of("1 5 m 1 30 l 10 31 l 10 5 l h"), None);
        assert_eq!(of("1 5 m"), None);
    }

    #[test]
    fn splits_recover_current_point_and_subpath_start() {
        let mut path = UPath::default();
        path.line_to(0.0, 0.0);
        path.move_to(1.0, 2.0);
        path.line_to(3.0, 4.0);
        path.curve_to(5.0, 6.0, 7.0, 8.0, 9.0, 10.0);
        path.close();
        path.line_to(11.0, 12.0);
        path.rect(13.0, 14.0, 15.0, 16.0);
        let expected = path.segments().collect::<Vec<_>>();
        assert_eq!(expected[0], Seg::M(1.0, 2.0));
        assert_eq!(expected[2], Seg::C(5.0, 6.0, 7.0, 8.0, 9.0, 10.0));
        for per in 1..=path.len() {
            let mut start = (0.0, 0.0);
            let mut cur = start;
            let mut actual = Vec::new();
            for (c, s, chunk) in path.chunks(per) {
                assert_eq!((c, s), (cur, start));
                for seg in chunk {
                    actual.push(seg);
                    match seg {
                        Seg::M(x, y) => { start = (x, y); cur = start; }
                        Seg::L(x, y) | Seg::C(_, _, _, _, x, y) => cur = (x, y),
                        Seg::Z => cur = start,
                    }
                }
            }
            assert_eq!(actual, expected);
        }
        path.clear();
        path.curve_to(1.0, 2.0, 3.0, 4.0, 5.0, 6.0);
        assert_eq!(path.len(), 2);
        assert_eq!(path.segments().next(), Some(Seg::M(1.0, 2.0)));
    }

    /// Every point stays within reach of the line that is left, and so do the
    /// tips of spikes.
    #[test]
    fn thinner_lines_pass_all_points() {
        let mut seed = 7u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
        };
        for step in [0.02f32, 0.2, 3.0] {
            let (mut at, mut way) = ((300f32, 300f32), 0f32);
            let mut points = vec![at];
            let mut pb = PathBuilder::new();
            pb.move_to(at.0, at.1);
            for i in 0..20_000 {
                // Wander, and turn right back now and then.
                way += rnd() * 0.6 + if i % 97 == 0 { std::f32::consts::PI } else { 0.0 };
                at = (at.0 + way.cos() * step, at.1 + way.sin() * step);
                pb.line_to(at.0, at.1);
                points.push(at);
            }
            let out: Vec<(f32, f32)> = flat(&pb.finish().unwrap())
                .unwrap()
                .segments()
                .map(|s| match s {
                    tiny_skia::PathSegment::MoveTo(p) | tiny_skia::PathSegment::LineTo(p) => (p.x, p.y),
                    _ => unreachable!(),
                })
                .collect();
            assert_eq!((out[0], out.last()), (points[0], points.last()));
            let mut k = 0;
            for &p in &points {
                let off = |k: usize| {
                    let (a, b) = (out[k], out[k + 1]);
                    let (d, e) = ((b.0 - a.0, b.1 - a.1), (p.0 - a.0, p.1 - a.1));
                    let t = ((d.0 * e.0 + d.1 * e.1) / (d.0 * d.0 + d.1 * d.1).max(1e-12)).clamp(0.0, 1.0);
                    (e.0 - d.0 * t).hypot(e.1 - d.1 * t)
                };
                // In order: on this line, or else on the next one.
                while off(k) > SLACK * 1.05 {
                    k += 1;
                    assert!(k + 1 < out.len(), "{p:?} is off");
                }
            }
            println!("steps of {step}: {} of {} points left", out.len(), points.len());
            assert!(step > 1.0 || out.len() < points.len() / if step < 0.1 { 8 } else { 2 });
        }
    }
}
