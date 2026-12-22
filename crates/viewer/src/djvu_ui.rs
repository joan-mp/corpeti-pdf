//! What annotations of DjVu documents look like, and those made here written
//! as theirs.

use crate::annot_ui::page_pt_to_screen;
use crate::paint::{Area as Box2, Painter, Rgb, Style};
use crate::view::Placed;
use corpeti_core::annot::Annotation;
use corpeti_core::djvu::{Area, Border, Shape};
use corpeti_core::geom::Rect;

/// Where a page is on the screen.
#[derive(Clone, Copy)]
pub struct Spot<'a> {
    pub placed: &'a Placed,
    pub crop: Rect,
    pub rot: i32,
    pub pane: [i32; 4],
    pub k: f32,
    /// Pixels of the document in an inch.
    pub dpi: f64,
}

impl Spot<'_> {
    fn at(&self, x: i32, y: i32) -> (f32, f32) {
        let pt = |v: i32| v as f64 * 72.0 / self.dpi;
        page_pt_to_screen(self.placed, self.crop, self.rot, self.pane, self.k, pt(x), pt(y))
    }

    /// The length of a pixel of the document.
    fn unit(&self) -> f32 {
        let turned = self.rot.rem_euclid(180) == 90;
        let wide = if turned { self.crop.height() } else { self.crop.width() };
        (self.placed.w as f64 / self.k as f64 / wide.max(1e-3) * 72.0 / self.dpi) as f32
    }

    fn square(&self, r: [i32; 4]) -> Box2 {
        let ((x0, y0), (x1, y1)) = (self.at(r[0], r[1]), self.at(r[2], r[3]));
        Box2::new(x0.min(x1), y0.min(y1), (x1 - x0).abs().max(1.0), (y1 - y0).abs().max(1.0))
    }
}

fn corners(a: Box2) -> [(f32, f32); 5] {
    [(a.x, a.y), (a.x + a.w, a.y), (a.x + a.w, a.y + a.h), (a.x, a.y + a.h), (a.x, a.y)]
}

/// `over`: the area the mouse is on.
pub fn draw(p: &mut Painter, s: &Spot, areas: &[Area], over: Option<usize>) {
    for (i, a) in areas.iter().enumerate() {
        let seen = a.always || over == Some(i);
        match &a.shape {
            Shape::Rect(r) => {
                let b = s.square(*r);
                if let Some((c, how)) = a.marked {
                    p.rect(b, 0.0, c, how);
                }
                if seen {
                    border(p, b, a.border, s.unit());
                }
            }
            Shape::Oval(r) => {
                let b = s.square(*r);
                match a.border {
                    _ if !seen => {}
                    Border::Plain(c) => p.stroke_ellipse(b, 1.4, c, 1.0),
                    Border::None => {}
                    _ => {
                        p.stroke_ellipse(b, 3.0, [255; 3], 0.75);
                        p.stroke_ellipse(b, 1.2, [0; 3], 1.0);
                    }
                }
            }
            Shape::Poly(all) => {
                let mut pts: Vec<_> = all.iter().map(|&(x, y)| s.at(x, y)).collect();
                pts.extend(pts.first().copied());
                match a.border {
                    _ if !seen => {}
                    Border::Plain(c) => p.polyline(&pts, 1.4, c, 1.0),
                    Border::None => {}
                    _ => {
                        p.polyline(&pts, 3.0, [255; 3], 0.75);
                        p.polyline(&pts, 1.2, [0; 3], 1.0);
                    }
                }
            }
            Shape::Line(from, to) => {
                let wide = (a.width as f32 * s.unit()).max(1.0);
                let ((x0, y0), (x1, y1)) = (s.at(from.0, from.1), s.at(to.0, to.1));
                let (dx, dy) = (x1 - x0, y1 - y0);
                let len = dx.hypot(dy).max(1e-3);
                let (ux, uy) = (dx / len, dy / len);
                let head = if a.arrow { (3.5 * wide).max(7.0).min(len) } else { 0.0 };
                let (hx, hy) = (x1 - ux * head, y1 - uy * head);
                p.polyline(&[(x0, y0), (hx + ux * 0.5, hy + uy * 0.5)], wide, a.line, 1.0);
                if a.arrow {
                    let half = head * 0.45;
                    p.fill_poly(&[(x1, y1), (hx - uy * half, hy + ux * half), (hx + uy * half, hy - ux * half)], a.line, 1.0);
                }
            }
            Shape::Text(r) if a.pin => pin(p, pin_box(s.square(*r)), a.back.unwrap_or([255, 230, 120])),
            Shape::Text(r) => {
                let b = s.square(*r);
                if let Some(c) = a.back {
                    p.rect(b, 0.0, c, 1.0);
                }
                text(p, b, &a.comment, a.text, s.unit() * s.dpi as f32 / 72.0);
                if !matches!(a.border, Border::None) {
                    border(p, b, a.border, s.unit());
                }
            }
        }
    }
}

fn border(p: &mut Painter, b: Box2, how: Border, unit: f32) {
    let wide = |n: i32| (n as f32 * unit).clamp(1.0, b.w.min(b.h) / 2.0);
    let (light, dark): (Rgb, Rgb) = ([255; 3], [0; 3]);
    // Light and shadow at the left and top, and at the right and bottom.
    let mut raised = |b: Box2, n: f32, up: bool| {
        let (a, c) = if up { (light, dark) } else { (dark, light) };
        let (x0, y0, x1, y1) = (b.x, b.y, b.x + b.w, b.y + b.h);
        p.fill_poly(&[(x0, y0), (x1, y0), (x1 - n, y0 + n), (x0 + n, y0 + n), (x0 + n, y1 - n), (x0, y1)], a, 0.55);
        p.fill_poly(&[(x1, y1), (x0, y1), (x0 + n, y1 - n), (x1 - n, y1 - n), (x1 - n, y0 + n), (x1, y0)], c, 0.45);
    };
    match how {
        Border::None => {}
        Border::Plain(c) => p.polyline(&corners(b), 1.4, c, 1.0),
        Border::Xor => {
            p.polyline(&corners(b), 3.0, light, 0.75);
            p.polyline(&corners(b), 1.2, dark, 1.0);
        }
        Border::Out(n) => raised(b, wide(n), true),
        Border::In(n) => raised(b, wide(n), false),
        Border::EdgeIn(n) | Border::EdgeOut(n) => {
            let half = wide(n) / 2.0;
            let up = matches!(how, Border::EdgeOut(_));
            raised(b, half, up);
            raised(Box2::new(b.x + half, b.y + half, (b.w - 2.0 * half).max(1.0), (b.h - 2.0 * half).max(1.0)), half, !up);
        }
    }
}

/// Words in lines, smaller if they would not fit.
fn text(p: &mut Painter, b: Box2, s: &str, c: Rgb, zoom: f32) {
    let mut size = 12.0 * zoom;
    loop {
        let (pad, high) = (size * 0.35, size * 1.25);
        let mut lines = Vec::new();
        for part in s.lines() {
            let mut line = String::new();
            for w in part.split_whitespace() {
                let longer = if line.is_empty() { w.to_string() } else { format!("{line} {w}") };
                if !line.is_empty() && p.fonts.width(&longer, size) > b.w - 2.0 * pad {
                    lines.push(std::mem::replace(&mut line, w.to_string()));
                } else {
                    line = longer;
                }
            }
            lines.push(line);
        }
        let fits = lines.len() as f32 * high + pad <= b.h && lines.iter().all(|l| p.fonts.width(l, size) <= b.w - 2.0 * pad);
        if fits || size < 5.0 * zoom.min(1.0) || size < 2.0 {
            for (i, l) in lines.iter().enumerate() {
                let y = b.y + pad * 0.5 + (i as f32 + 0.85) * high;
                if y > b.y + b.h {
                    break;
                }
                p.text_styled(Style::Regular, l, b.x + pad, y, size, c);
            }
            return;
        }
        size *= 0.92;
    }
}

/// A pin has the same size however large its text is.
fn pin_box(b: Box2) -> Box2 {
    Box2::new(b.x, b.y, 20.0, 18.0)
}

fn pin(p: &mut Painter, b: Box2, c: Rgb) {
    p.rect(Box2::new(b.x, b.y + 1.0, b.w, b.h), 3.0, [0; 3], 0.25);
    p.rect(b, 3.0, c, 1.0);
    p.stroke_rect(b, 3.0, 1.0, [60, 50, 20], 0.9);
    for y in [5.5, 9.0, 12.5] {
        p.polyline(&[(b.x + 4.0, b.y + y), (b.x + b.w - 4.0, b.y + y)], 1.1, [60, 50, 20], 0.8);
    }
}

/// The topmost area at a point on the screen.
pub fn at(s: &Spot, areas: &[Area], x: f32, y: f32) -> Option<usize> {
    let pt = crate::annot_ui::screen_to_page_pt(s.placed, s.crop, s.rot, s.pane, s.k, x, y);
    let (u, v) = (pt.0 * s.dpi / 72.0, pt.1 * s.dpi / 72.0);
    areas.iter().rposition(|a| match &a.shape {
        Shape::Text(r) if a.pin => pin_box(s.square(*r)).has(x, y),
        shape => shape.has(u, v, (a.width as f64 / 2.0).max(4.0 / s.unit().max(1e-3) as f64)),
    })
}

/// Annotations made here as those of DjVu, for a page that shows `crop` of
/// where they are, turned by `rot` degrees. `None` if one of them can't be.
pub fn from_annotations(all: &[Annotation], crop: Rect, rot: i32, dpi: f64) -> Option<String> {
    let px = |v: f64| (v * dpi / 72.0).round() as i32;
    let size = (crop.width(), crop.height());
    let point_in = |(x, y): (f64, f64)| match rot.rem_euclid(360) {
        90 => (px(y), px(size.0 - x)),
        180 => (px(size.0 - x), px(size.1 - y)),
        270 => (px(size.1 - y), px(x)),
        _ => (px(x), px(y)),
    };
    let point = |x: f64, y: f64| point_in((x - crop.x0, y - crop.y0));
    let square = |r: &Rect| {
        let (a, b) = (point(r.x0, r.y0), point(r.x1, r.y1));
        [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]
    };
    let rgb = |c: &[f64; 3]| c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    let mut out = String::new();
    let mut put = |shape: Shape, note: &str, f: &dyn Fn(&mut Area)| {
        let mut a = Area::new(String::new(), shape);
        a.comment = note.to_string();
        f(&mut a);
        out += &a.text();
    };
    let wide = |w: f64| px(w).clamp(1, 32);
    for a in all {
        match a {
            Annotation::Highlight { quads, color, opacity, note } => {
                for q in quads {
                    put(Shape::Rect(square(&around(q))), note, &|a| a.marked = Some((rgb(color), *opacity as f32)));
                }
            }
            Annotation::Underline { quads, color, note } | Annotation::StrikeOut { quads, color, note } => {
                let strike = matches!(a, Annotation::StrikeOut { .. });
                for q in quads {
                    let r = around(q);
                    let y = if strike { (r.y0 + r.y1) / 2.0 } else { r.y0 + 0.6 };
                    put(Shape::Line(point(r.x0, y), point(r.x1, y)), note, &|a| (a.width, a.line) = (wide(1.2), rgb(color)));
                }
            }
            Annotation::StickyNote { color, text, .. } => {
                put(Shape::Text(square(&a.bounds())), text, &|a| (a.pin, a.back) = (true, Some(rgb(color))));
            }
            Annotation::FreeText { rect, text, color, bg_color, .. } => {
                put(Shape::Text(square(rect)), text, &|a| (a.text, a.back) = (rgb(color), bg_color.as_ref().map(rgb)));
            }
            Annotation::Ink { strokes, color, width, .. } => {
                for s in strokes {
                    lines(s.iter().map(|p| point(p.0, p.1)), &mut |shape| put(shape, "", &|a| (a.width, a.line) = (wide(*width), rgb(color))));
                }
            }
            Annotation::Arrow { from, to, color, width } => {
                put(Shape::Line(point(from.0, from.1), point(to.0, to.1)), "", &|a| (a.arrow, a.width, a.line) = (true, wide(*width), rgb(color)));
            }
            Annotation::RectShape { rect, color, width, fill } => {
                if let Some(f) = fill {
                    put(Shape::Rect(square(rect)), "", &|a| a.marked = Some((rgb(f), 1.0)));
                }
                let [x0, y0, x1, y1] = square(rect);
                lines([(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)].into_iter(), &mut |shape| put(shape, "", &|a| (a.width, a.line) = (wide(*width), rgb(color))));
            }
            Annotation::CircleShape { rect, color, width, fill } => {
                // There are no filled ovals.
                if fill.is_some() {
                    return None;
                }
                let [x0, y0, x1, y1] = square(rect).map(f64::from);
                let round = (0..=48).map(|i| {
                    let t = i as f64 / 48.0 * std::f64::consts::TAU;
                    (((x0 + x1) / 2.0 + (x1 - x0) / 2.0 * t.cos()).round() as i32, ((y0 + y1) / 2.0 + (y1 - y0) / 2.0 * t.sin()).round() as i32)
                });
                lines(round, &mut |shape| put(shape, "", &|a| (a.width, a.line) = (wide(*width), rgb(color))));
            }
            Annotation::Signature { rect, strokes, image_rgba: None, color, stroke_width, .. } => {
                for s in strokes {
                    let on = s.iter().map(|p| point(rect.x0 + p.0 * rect.width(), rect.y1 - p.1 * rect.height()));
                    lines(on, &mut |shape| put(shape, "", &|a| (a.width, a.line) = (wide(*stroke_width), rgb(color))));
                }
            }
            Annotation::Signature { .. } => return None,
        }
    }
    Some(out)
}

fn around(q: &[f64; 8]) -> Rect {
    let of = |i: usize| q.iter().skip(i).step_by(2).copied();
    Rect::new(of(0).fold(f64::MAX, f64::min), of(1).fold(f64::MAX, f64::min), of(0).fold(f64::MIN, f64::max), of(1).fold(f64::MIN, f64::max))
}

/// Points as lines from one to the next, but for those that hardly move.
fn lines(all: impl Iterator<Item = (i32, i32)>, put: &mut dyn FnMut(Shape)) {
    let mut last: Option<(i32, i32)> = None;
    let mut all = all.peekable();
    while let Some(p) = all.next() {
        let Some(q) = last else {
            last = Some(p);
            continue;
        };
        if (p.0 - q.0).abs().max((p.1 - q.1).abs()) >= 3 || all.peek().is_none() {
            put(Shape::Line(q, p));
            last = Some(p);
        }
    }
}

/// The other way around, for PDF documents: marks, and links to the web.
pub fn to_annotations(areas: &[Area], dpi: f64) -> (Vec<Annotation>, Vec<(f64, f64, f64, f64, String)>) {
    let pt = |v: i32| v as f64 * 72.0 / dpi;
    let rgb = |c: [u8; 3]| c.map(|v| v as f64 / 255.0);
    let (mut out, mut links) = (Vec::new(), Vec::new());
    for a in areas {
        let [x0, y0, x1, y1] = a.shape.bounds().map(pt);
        let rect = Rect::new(x0, y0, x1, y1);
        if a.url.contains("://") || a.url.starts_with("mailto:") {
            links.push((x0, y0, x1, y1, a.url.clone()));
        }
        if let Some((c, how)) = a.marked {
            out.push(Annotation::Highlight { quads: vec![[x0, y1, x1, y1, x0, y0, x1, y0]], color: rgb(c), opacity: how as f64, note: a.comment.clone() });
        }
        let edge = if let Border::Plain(c) = a.border { Some(rgb(c)) } else { None };
        match &a.shape {
            Shape::Line(f, t) => {
                let (from, to, color, width) = ((pt(f.0), pt(f.1)), (pt(t.0), pt(t.1)), rgb(a.line), pt(a.width).max(0.5));
                out.push(if a.arrow { Annotation::Arrow { from, to, color, width } } else { Annotation::Ink { strokes: vec![vec![from, to]], color, width, opacity: 1.0 } });
            }
            Shape::Text(_) if a.pin => out.push(Annotation::StickyNote { x: x0, y: y1, color: rgb(a.back.unwrap_or([255, 230, 120])), text: a.comment.clone() }),
            Shape::Text(_) => out.push(Annotation::FreeText { rect, text: a.comment.clone(), font_size: 10.0, color: rgb(a.text), font: corpeti_core::annot::FreeTextFont::Sans, bg_color: a.back.map(rgb) }),
            Shape::Rect(_) => out.extend(edge.filter(|_| a.always).map(|color| Annotation::RectShape { rect, color, width: 0.8, fill: None })),
            Shape::Oval(_) => out.extend(edge.filter(|_| a.always).map(|color| Annotation::CircleShape { rect, color, width: 0.8, fill: None })),
            Shape::Poly(p) => out.extend(edge.filter(|_| a.always).map(|color| {
                let stroke = p.iter().chain(p.first()).map(|p| (pt(p.0), pt(p.1))).collect();
                Annotation::Ink { strokes: vec![stroke], color, width: 0.8, opacity: 1.0 }
            })),
        }
    }
    (out, links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use corpeti_core::djvu::Notes;

    #[test]
    fn annotations_there_and_back() {
        let all = [
            Annotation::Highlight { quads: vec![[72.0, 144.0, 144.0, 144.0, 72.0, 108.0, 144.0, 108.0]], color: [1.0, 1.0, 0.0], opacity: 0.4, note: "a \"note\"".into() },
            Annotation::Arrow { from: (0.0, 0.0), to: (72.0, 36.0), color: [1.0, 0.0, 0.0], width: 2.0 },
            Annotation::Ink { strokes: vec![vec![(0.0, 0.0), (0.1, 0.1), (36.0, 0.0), (72.0, 72.0)]], color: [0.0; 3], width: 1.0, opacity: 1.0 },
        ];
        let areas = Notes::read(&from_annotations(&all, Rect::new(0.0, 0.0, 200.0, 300.0), 0, 144.0).expect("all of them")).areas;
        assert_eq!(areas.len(), 4);
        assert_eq!((&areas[0].shape, areas[0].comment.as_str()), (&Shape::Rect([144, 216, 288, 288]), "a \"note\""));
        assert_eq!((areas[1].arrow, areas[1].width), (true, 4));
        assert_eq!(areas[3].shape, Shape::Line((72, 0), (144, 144)));
        let (back, _) = to_annotations(&areas, 144.0);
        assert_eq!(back[1], all[1]);
        // The page was turned to the right: what was at the left is on top.
        let turned = Notes::read(&from_annotations(&all[..1], Rect::new(0.0, 0.0, 200.0, 300.0), 90, 72.0).expect("all")).areas;
        assert_eq!(turned[0].shape, Shape::Rect([108, 56, 144, 128]));
        let image = Annotation::Signature { rect: Rect::new(0.0, 0.0, 9.0, 9.0), strokes: vec![], image_rgba: Some((1, 1, vec![0; 4])), color: [0.0; 3], stroke_width: 1.0, flatten: true };
        assert!(from_annotations(&[image], Rect::new(0.0, 0.0, 9.0, 9.0), 0, 72.0).is_none());
    }
}
