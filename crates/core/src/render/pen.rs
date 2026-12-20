//! Strokes as they are queued: the path as it came and what to draw it with.
//! The outline is only made where it is drawn.

use super::path::{flat, Piece, UPath};
use crate::geom::{Matrix, Rect};
use tiny_skia::{LineCap, LineJoin, Path, PathBuilder, PathSegment, Point, Stroke, StrokeDash};

pub struct Pen {
    /// To the space it is stroked in: that of the device, if lines are as
    /// wide there in all directions.
    pub to: Matrix,
    /// From there to the device.
    pub on: Matrix,
    /// Put upright lines on pixels.
    pub snap: bool,
    pub width: f32,
    pub miter: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub dash: Option<StrokeDash>,
    /// Pixels to a unit of the space it is stroked in.
    pub scale: f32,
    /// What can be seen, in the space it is stroked in.
    pub seen: Rect,
}

/// Segments from which on a stroke is made in pieces, and of each of them.
pub const LONG: usize = 4096;
const PIECE: usize = 1024;

/// What a piece of a stroke begins or ends with.
#[derive(Clone, Copy, PartialEq)]
enum End {
    /// Straight across, where the next one goes on.
    Cut,
    /// As the line itself does.
    Cap,
}

/// Part of a line. All of one are to be filled together.
pub struct Part {
    /// Which of the lines of the path it is of.
    pub line: usize,
    path: Path,
    ends: [End; 2],
}

impl Pen {
    /// The outline of a long stroke, in pieces that can be made at the same
    /// time. None: it is not one, or there is nowhere to cut it.
    #[cfg(test)]
    pub fn parts(&self, path: &UPath) -> Option<Vec<Part>> {
        if self.dash.is_some() {
            return None;
        }
        cut(&self.line_from(path.to_device(&self.to, &self.seen)?)?.ok()?)
    }

    /// Same as [`Self::parts`] for a borrowed [`Piece`] inside `paths`.
    pub fn parts_piece(&self, paths: &UPath, p: &Piece) -> Option<Vec<Part>> {
        if self.dash.is_some() {
            return None;
        }
        cut(&self.line_from(paths.to_device_piece(p, &self.to, &self.seen)?)?.ok()?)
    }

    /// What to fill for one of them, in the space it is stroked in.
    pub fn outline_part(&self, p: &Part) -> Option<UPath> {
        if p.ends == [End::Cap; 2] {
            return self.stroke(&p.path, self.cap);
        }
        let mut u = self.stroke(&p.path, LineCap::Butt)?;
        if self.cap != LineCap::Butt {
            let pts: Vec<(f64, f64)> = flat(&p.path)?.points().iter().map(|p| (p.x as f64, p.y as f64)).collect();
            let r = self.width as f64 / 2.0;
            let mut cap = |mut at: &mut dyn Iterator<Item = &(f64, f64)>| {
                // From the end to the next point that is not the same.
                let &(x, y) = at.next()?;
                let (dx, dy, l) = (&mut at).map(|p| (x - p.0, y - p.1, (x - p.0).hypot(y - p.1))).find(|d| d.2 > 0.0)?;
                let (dx, dy) = (dx / l * r, dy / l * r);
                // To the side the stroke itself runs to.
                let (sx, sy) = (dy, -dx);
                u.move_to(x + sx, y + sy);
                let k = 0.552_284_749_830_793_6;
                let (fx, fy) = (x + dx, y + dy);
                if self.cap == LineCap::Round {
                    u.curve_to(x + sx + dx * k, y + sy + dy * k, fx + sx * k, fy + sy * k, fx, fy);
                    u.curve_to(fx - sx * k, fy - sy * k, x - sx + dx * k, y - sy + dy * k, x - sx, y - sy);
                } else {
                    u.line_to(fx + sx, fy + sy);
                    u.line_to(fx - sx, fy - sy);
                    u.line_to(x - sx, y - sy);
                }
                u.close();
                Some(())
            };
            if p.ends[0] == End::Cap {
                cap(&mut pts.iter());
            }
            if p.ends[1] == End::Cap {
                cap(&mut pts.iter().rev());
            }
        }
        Some(u)
    }

    fn stroke(&self, line: &Path, cap: LineCap) -> Option<UPath> {
        let pen = Stroke { width: self.width, miter_limit: self.miter, line_cap: cap, line_join: self.join, dash: None };
        line.stroke(&pen, self.scale).map(|o| UPath::from_skia(&o))
    }

    /// What to fill, in the space it is stroked in.
    #[cfg(test)]
    pub fn outline(&self, path: &UPath) -> Option<UPath> {
        match self.line_from(path.to_device(&self.to, &self.seen)?)? {
            Ok(line) => self.stroke(&line, self.cap),
            Err(outline) => Some(outline),
        }
    }

    /// Same as [`Self::outline`] for a borrowed [`Piece`] inside `paths`.
    pub fn outline_piece(&self, paths: &UPath, p: &Piece) -> Option<UPath> {
        match self.line_from(paths.to_device_piece(p, &self.to, &self.seen)?)? {
            Ok(line) => self.stroke(&line, self.cap),
            Err(outline) => Some(outline),
        }
    }

    /// The line to stroke, or what to fill right away.
    fn line_from(&self, mut line: Path) -> Option<Result<Path, UPath>> {
        if self.snap {
            let mut u = UPath::from_skia(&line);
            u.snap_to_pixels();
            if let Some(q) = u.segment_quad(self.width as f64, self.cap == LineCap::Square).filter(|_| self.dash.is_none() && self.cap != LineCap::Round) {
                return Some(Err(q));
            }
            line = u.to_device(&Matrix::IDENTITY, &self.seen)?;
        }
        if let Some(d) = &self.dash {
            line = line.dash(d, self.scale)?;
        }
        if self.width * self.scale <= 4.0 && self.scale == 1.0 {
            line = flat(&line).unwrap_or(line);
        }
        Some(Ok(line))
    }
}

/// Cut lines in the middle of straight segments, where what is stroked of the
/// two parts meets in one edge.
fn cut(line: &Path) -> Option<Vec<Part>> {
    let put = |b: &mut PathBuilder, s: PathSegment| match s {
        PathSegment::MoveTo(p) => b.move_to(p.x, p.y),
        PathSegment::LineTo(p) => b.line_to(p.x, p.y),
        PathSegment::QuadTo(a, p) => b.quad_to(a.x, a.y, p.x, p.y),
        PathSegment::CubicTo(a, c, p) => b.cubic_to(a.x, a.y, c.x, c.y, p.x, p.y),
        PathSegment::Close => b.close(),
    };
    let mut parts: Vec<Part> = Vec::new();
    let (mut b, mut n, mut no) = (PathBuilder::new(), 0, 0);
    let (mut start, mut cur) = (Point::zero(), Point::zero());
    // The first part of the line that is being cut: one that is closed goes
    // on with it at its end.
    let mut first: Option<Path> = None;
    let mut end = |b: &mut PathBuilder, first: &mut Option<Path>, closed: bool, no: &mut usize| {
        let mut path = std::mem::replace(b, PathBuilder::new());
        let whole = first.is_none();
        match first.take() {
            Some(f) if closed => {
                path.line_to(f.points()[0].x, f.points()[0].y);
                f.segments().skip(1).for_each(|s| put(&mut path, s));
            }
            Some(f) => parts.push(Part { line: *no, path: f, ends: [End::Cap, End::Cut] }),
            None if closed => path.close(),
            None => {}
        }
        if let Some(path) = path.finish() {
            let ends = if whole { [End::Cap; 2] } else if closed { [End::Cut; 2] } else { [End::Cut, End::Cap] };
            parts.push(Part { line: *no, path, ends });
        }
        *no += 1;
    };
    let mut middle: Vec<Part> = Vec::new();
    for s in line.segments() {
        match s {
            PathSegment::MoveTo(p) => {
                end(&mut b, &mut first, false, &mut no);
                b.move_to(p.x, p.y);
                (start, cur, n) = (p, p, 0);
                continue;
            }
            PathSegment::Close => {
                end(&mut b, &mut first, true, &mut no);
                // What follows without a move goes on from there.
                b.move_to(start.x, start.y);
                (cur, n) = (start, 0);
                continue;
            }
            PathSegment::LineTo(p) if n >= PIECE => {
                let m = Point::from_xy((cur.x + p.x) / 2.0, (cur.y + p.y) / 2.0);
                if m != cur && m != p && (p.x - cur.x).hypot(p.y - cur.y) > 0.01 {
                    b.line_to(m.x, m.y);
                    let path = std::mem::replace(&mut b, PathBuilder::new()).finish()?;
                    if first.is_none() {
                        first = Some(path);
                    } else {
                        middle.push(Part { line: no, path, ends: [End::Cut; 2] });
                    }
                    b.move_to(m.x, m.y);
                    n = 0;
                }
                b.line_to(p.x, p.y);
            }
            s => put(&mut b, s),
        }
        n += 1;
        cur = match s {
            PathSegment::LineTo(p) | PathSegment::QuadTo(_, p) | PathSegment::CubicTo(_, _, p) => p,
            _ => cur,
        };
    }
    end(&mut b, &mut first, false, &mut no);
    parts.append(&mut middle);
    (parts.len() > 1).then_some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::canvas::IRect;
    use crate::render::fill::{raster, raster_parts};

    /// A long stroke looks the same in pieces.
    #[test]
    fn pieces_make_the_whole() {
        let mut seed = 5u64;
        let mut rnd = |b: f64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            b * (seed >> 40) as f64 / (1u64 << 24) as f64
        };
        for case in 0..36 {
            let cap = [LineCap::Butt, LineCap::Round, LineCap::Square][case % 3];
            let join = [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel][case / 3 % 3];
            let closed = case / 9 % 2 == 1;
            let mut p = UPath::default();
            // Once around, some pixels at a time, so that few pixels have
            // more than one part of it.
            let steps = if case < 18 { 5000 } else { 2500 };
            for line in 0..2 {
                let (cx, cy, r) = (300.0, 300.0, 290.0 - 100.0 * line as f64);
                for i in 0..steps {
                    let a = i as f64 / steps as f64 * 6.0;
                    let r = r - if i % 2 == 0 { 0.0 } else { rnd(1.5) };
                    let (x, y) = (cx + r * a.cos(), cy + r * a.sin());
                    if i == 0 { p.move_to(x, y) } else { p.line_to(x, y) }
                }
                if closed {
                    p.close();
                }
            }
            let one = Matrix::IDENTITY;
            let seen = Rect::new(0.0, 0.0, 600.0, 600.0);
            let pen = Pen { to: one, on: one, snap: false, width: 1.0 + rnd(8.0) as f32, miter: 4.0, cap, join, dash: None, scale: 1.0, seen };
            let r = IRect { x: 0, y: 0, w: 600, h: 600 };
            let whole = raster(&pen.outline(&p).unwrap(), &one, r, false);
            let parts = pen.parts(&p).unwrap();
            assert!(parts.len() > 3);
            let outlines: Vec<_> = parts.iter().map(|q| (q.line, pen.outline_part(q).unwrap())).collect();
            let cut = raster_parts(&outlines, &one, r);
            let worst = whole.iter().zip(&cut).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            let off = whole.iter().zip(&cut).filter(|(a, b)| a.abs_diff(**b) > 2).count();
            assert!(worst <= 12 && off <= 40, "case {case}: {worst} {off}");
        }
    }
}
