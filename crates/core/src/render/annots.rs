//! Annotations and form fields, drawn over the page. Those with an
//! appearance stream use it; for the rest a content stream is written from
//! their properties and run like any other.

use super::interp::Interp;
use crate::document::Document;
use crate::geom::{Matrix, Rect};
use crate::object::{Dict, Object};
use crate::pages::Page;
use std::fmt::Write;
use std::sync::Arc;

const HIDDEN: i64 = 1 << 1;
const NO_VIEW: i64 = 1 << 5;

/// A drawing made up for an annotation, in page coordinates.
struct Drawing {
    ops: String,
    multiply: bool,
    resources: Option<Arc<Dict>>,
}

/// An annotation's dictionary with the lookups it needs.
struct Annot<'a> {
    doc: &'a Document,
    d: Arc<Dict>,
    rect: Rect,
}

fn dict(doc: &Document, o: Option<&Object>) -> Option<Arc<Dict>> {
    match doc.resolve(o?) {
        Object::Dict(d) => Some(d),
        _ => None,
    }
}

impl Interp<'_> {
    pub(super) fn draw_annotations(&mut self, page: &Page) {
        let doc = self.doc;
        let Some(Object::Array(list)) = page.dict.get("Annots").map(|o| doc.resolve(o)) else { return };
        for o in list.iter() {
            if self.check_cancel() {
                return;
            }
            let Some(d) = dict(doc, Some(o)) else { continue };
            let flags = d.get("F").and_then(|o| doc.resolve(o).as_i64()).unwrap_or(0);
            let sub = d.name("Subtype").map(|n| n.to_vec());
            let sub = sub.as_deref();
            if flags & (HIDDEN | NO_VIEW) != 0 || sub == Some(b"Popup") || d.get("OC").is_some_and(|oc| !self.shows(oc)) {
                continue;
            }
            let Some(rect) = d.get("Rect").and_then(|o| doc.resolve(o).f64_array()).and_then(|v| Rect::from_slice(&v)) else { continue };
            self.reset();
            let a = Annot { doc, d, rect };
            if let Some((ap, id)) = a.appearance() {
                let bbox = ap.dict.get("BBox").and_then(|o| doc.resolve(o).f64_array()).and_then(|v| Rect::from_slice(&v)).unwrap_or(rect);
                let m = ap.dict.get("Matrix").and_then(|o| doc.resolve(o).f64_array()).and_then(|v| Matrix::from_slice(&v)).unwrap_or_default();
                // Map the appearance's box, as its matrix leaves it, onto the rectangle.
                let b = m.transform_rect(&bbox);
                if b.width() <= 0.0 || b.height() <= 0.0 {
                    continue;
                }
                let (sx, sy) = (rect.width() / b.width(), rect.height() / b.height());
                let fit = Matrix::new(sx, 0.0, 0.0, sy, rect.x0 - b.x0 * sx, rect.y0 - b.y0 * sy);
                self.concat(&fit);
                self.draw_form(&ap, id);
                if sub != Some(b"Link") {
                    continue;
                }
                self.reset();
            }
            if let Some(g) = a.synthesize(self) {
                let alpha = a.num("CA").unwrap_or(1.0);
                self.run_made_up(g.ops.into_bytes(), g.resources, alpha as f32, g.multiply);
            }
        }
        self.reset();
    }
}

impl Annot<'_> {
    fn get(&self, k: &str) -> Option<Object> {
        self.d.get(k).map(|o| self.doc.resolve(o))
    }

    fn num(&self, k: &str) -> Option<f64> {
        self.get(k)?.as_f64()
    }

    fn nums(&self, k: &str) -> Option<Vec<f64>> {
        self.nums_of(&self.get(k)?)
    }

    fn nums_of(&self, o: &Object) -> Option<Vec<f64>> {
        o.as_array()?.iter().map(|v| self.doc.resolve(v).as_f64()).collect()
    }

    /// A field attribute, possibly inherited from the parent fields.
    fn field(&self, k: &str) -> Option<Object> {
        let mut d = self.d.clone();
        for _ in 0..16 {
            if let Some(v) = d.get(k) {
                return Some(self.doc.resolve(v));
            }
            d = dict(self.doc, d.get("Parent"))?;
        }
        None
    }

    /// The normal appearance for the current state.
    fn appearance(&self) -> Option<(Arc<crate::object::Stream>, Option<crate::object::ObjRef>)> {
        let ap = dict(self.doc, self.d.get("AP"))?;
        let n = ap.get("N")?;
        match self.doc.resolve(n) {
            Object::Stream(s) => Some((s, n.as_ref())),
            Object::Dict(states) => {
                let state = self.get("AS").or_else(|| self.field("V"))?;
                let s = states.get(std::str::from_utf8(state.as_name()?).ok()?)?;
                Some((self.doc.resolve(s).as_stream()?.clone(), s.as_ref()))
            }
            _ => None,
        }
    }

    /// Operator setting a color from 1, 3 or 4 components.
    fn color(&self, c: Option<Vec<f64>>, stroke: bool) -> Option<String> {
        let c = c?;
        let op = match (c.len(), stroke) {
            (1, false) => "g",
            (1, true) => "G",
            (3, false) => "rg",
            (3, true) => "RG",
            (4, false) => "k",
            (4, true) => "K",
            _ => return None,
        };
        let mut s = String::new();
        for v in c {
            let _ = write!(s, "{v} ");
        }
        Some(s + op + "\n")
    }

    /// Border width and the operators that set it up.
    fn border(&self) -> (f64, String) {
        let mut w = 1.0;
        let mut dash = None;
        if let Some(bs) = dict(self.doc, self.d.get("BS")) {
            w = bs.get("W").and_then(|o| self.doc.resolve(o).as_f64()).unwrap_or(1.0);
            if bs.name("S") == Some(b"D") {
                dash = Some(bs.get("D").and_then(|o| self.nums_of(&self.doc.resolve(o))).unwrap_or(vec![3.0]));
            }
        } else if let Some(Object::Array(b)) = self.get("Border") {
            w = b.get(2).and_then(|o| self.doc.resolve(o).as_f64()).unwrap_or(1.0);
            dash = b.get(3).and_then(|o| self.nums_of(&self.doc.resolve(o)));
        }
        let mut s = format!("{w} w\n");
        if let Some(d) = dash.filter(|d| d.iter().sum::<f64>() > 0.0 && d.iter().all(|&v| v >= 0.0)) {
            let _ = writeln!(s, "{d:?} 0 d");
        }
        (w, s)
    }

    fn synthesize(&self, it: &mut Interp) -> Option<Drawing> {
        let sub = self.d.name("Subtype")?;
        let r = self.rect;
        let (w, border) = self.border();
        let c = self.nums("C");
        let stroke = self.color(c.clone(), true);
        let mut s = String::new();
        let mut multiply = false;
        match sub {
            b"Highlight" | b"Underline" | b"StrikeOut" | b"Squiggly" => {
                let quads = self.nums("QuadPoints").unwrap_or_else(|| vec![r.x0, r.y1, r.x1, r.y1, r.x0, r.y0, r.x1, r.y0]);
                s += &if sub == b"Highlight" { self.color(c, false)? } else { stroke? };
                for q in quads.as_chunks::<8>().0 {
                    // Top left, top right, bottom left, bottom right.
                    let [ax, ay, bx, by, cx, cy, dx, dy] = *q;
                    let at = |t: f64| (cx + (ax - cx) * t, cy + (ay - cy) * t, dx + (bx - dx) * t, dy + (by - dy) * t);
                    let h = (ax - cx).hypot(ay - cy);
                    if sub == b"Highlight" {
                        multiply = true;
                        let _ = writeln!(s, "{ax} {ay} m {bx} {by} l {dx} {dy} l {cx} {cy} l h f");
                    } else {
                        let (x0, y0, x1, y1) = at(if sub == b"StrikeOut" { 0.45 } else { 0.1 });
                        let _ = writeln!(s, "{} w {x0} {y0} m {x1} {y1} l S", (h / 16.0).max(0.5));
                    }
                }
            }
            b"Square" | b"Circle" => {
                let fill = self.color(self.nums("IC"), false);
                let has_line = stroke.is_some() && w > 0.0;
                let op = match (&fill, has_line) {
                    (Some(_), true) => "B",
                    (Some(_), false) => "f",
                    (None, true) => "S",
                    _ => return None,
                };
                s += &border;
                s += &fill.unwrap_or_default();
                s += &stroke.unwrap_or_default();
                let rd = self.nums("RD").filter(|v| v.len() == 4).unwrap_or(vec![0.0; 4]);
                let i = w / 2.0;
                let (x0, y0, x1, y1) = (r.x0 + rd[0] + i, r.y0 + rd[1] + i, r.x1 - rd[2] - i, r.y1 - rd[3] - i);
                if sub == b"Square" {
                    let _ = writeln!(s, "{x0} {y0} {} {} re {op}", x1 - x0, y1 - y0);
                } else {
                    let (cx, cy, rx, ry) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0, (x1 - x0) / 2.0, (y1 - y0) / 2.0);
                    let (kx, ky) = (rx * 0.5523, ry * 0.5523);
                    let _ = writeln!(s, "{x1} {cy} m {x1} {} {} {y1} {cx} {y1} c {} {y1} {x0} {} {x0} {cy} c", cy + ky, cx + kx, cx - kx, cy + ky);
                    let _ = writeln!(s, "{x0} {} {} {y0} {cx} {y0} c {} {y0} {x1} {} {x1} {cy} c h {op}", cy - ky, cx - kx, cx + kx, cy - ky);
                }
            }
            b"Line" | b"PolyLine" | b"Polygon" | b"Ink" => {
                s += &border;
                let fill = (sub == b"Polygon").then(|| self.color(self.nums("IC"), false)).flatten();
                s += &stroke?;
                let lists = match sub {
                    b"Line" => vec![self.nums("L")?],
                    b"Ink" => self.get("InkList")?.as_array()?.iter().filter_map(|l| self.nums_of(&self.doc.resolve(l))).collect(),
                    _ => vec![self.nums("Vertices")?],
                };
                for l in &lists {
                    for (i, p) in l.as_chunks::<2>().0.iter().enumerate() {
                        let _ = writeln!(s, "{} {} {}", p[0], p[1], if i == 0 { "m" } else { "l" });
                    }
                    s += match (sub == b"Polygon", &fill) {
                        (true, Some(_)) => "b\n",
                        (true, None) => "s\n",
                        _ => "S\n",
                    };
                }
                if sub == b"Line" {
                    if let (Some(le), Some(pts)) = (
                        self.get("LE").and_then(|o| o.as_array().map(|a| a.to_vec())),
                        lists.first().filter(|p| p.len() >= 4),
                    ) {
                        let draw_head = |s: &mut String, tip: (f64, f64), tail: (f64, f64), closed: bool| {
                            let (dx, dy) = (tip.0 - tail.0, tip.1 - tail.1);
                            let len = dx.hypot(dy);
                            if len > 1e-3 {
                                let (ux, uy) = (dx / len, dy / len);
                                let max_hl = (len * 0.45).max(1.0);
                                let hl = (w * 5.0).max(7.0).min(max_hl);
                                let hw = hl * 0.5;
                                let (bx, by) = (tip.0 - ux * hl, tip.1 - uy * hl);
                                let (px, py) = (-uy * hw, ux * hw);
                                if closed {
                                    let _ = writeln!(s, "{} {} m {} {} l {} {} l h f", tip.0, tip.1, bx + px, by + py, bx - px, by - py);
                                } else {
                                    let _ = writeln!(s, "{} {} m {} {} l {} {} l S", bx + px, by + py, tip.0, tip.1, bx - px, by - py);
                                }
                            }
                        };
                        if let Some(fill_c) = self.color(c.clone(), false) {
                            s += &fill_c;
                        }
                        if let Some(end0) = le.first().and_then(|o| self.doc.resolve(o).as_name().map(|n| n.to_vec())) {
                            if matches!(end0.as_slice(), b"ClosedArrow" | b"OpenArrow") {
                                draw_head(&mut s, (pts[0], pts[1]), (pts[2], pts[3]), end0.as_slice() == b"ClosedArrow");
                            }
                        }
                        if let Some(end1) = le.get(1).and_then(|o| self.doc.resolve(o).as_name().map(|n| n.to_vec())) {
                            if matches!(end1.as_slice(), b"ClosedArrow" | b"OpenArrow") {
                                draw_head(&mut s, (pts[2], pts[3]), (pts[0], pts[1]), end1.as_slice() == b"ClosedArrow");
                            }
                        }
                    }
                }
                s.insert_str(0, &fill.unwrap_or_default());
            }
            b"Text" => {
                let fill = self.color(c.or(Some(vec![0.96, 0.78, 0.28])), false)?;
                let _ = writeln!(s, "{fill} 0.25 0.22 0.18 RG 1 w {} {} {} {} re B", r.x0 + 1.0, r.y0 + 1.0, (r.width() - 2.0).max(4.0), (r.height() - 2.0).max(4.0));
            }
            b"Link" => {
                // No border unless the file asks for one.
                if w <= 0.0 || !(self.d.contains("Border") || self.d.contains("BS") || self.d.contains("C")) {
                    return None;
                }
                s += &border;
                s += &stroke.unwrap_or_default();
                let _ = writeln!(s, "{} {} {} {} re S", r.x0, r.y0, r.width(), r.height());
            }
            b"Widget" => return self.widget(it),
            _ => return None,
        }
        Some(Drawing { ops: s, multiply, resources: None })
    }

    fn widget(&self, it: &mut Interp) -> Option<Drawing> {
        let r = self.rect;
        let mut s = String::new();
        let mk = dict(self.doc, self.d.get("MK"));
        let mk_color = |k: &str, stroke| self.color(mk.as_ref()?.get(k).and_then(|o| self.nums_of(&self.doc.resolve(o))), stroke);
        let (mut w, border) = self.border();
        if let Some(c) = mk_color("BG", false) {
            let _ = writeln!(s, "q {c} {} {} {} {} re f Q", r.x0, r.y0, r.width(), r.height());
        }
        match mk_color("BC", true) {
            Some(c) if w > 0.0 => {
                let _ = writeln!(s, "q {border} {c} {} {} {} {} re S Q", r.x0 + w / 2.0, r.y0 + w / 2.0, r.width() - w, r.height() - w);
            }
            _ => w = 0.0,
        }
        let form = dict(self.doc, self.doc.catalog()?.get("AcroForm"));
        let resources = form.as_ref().and_then(|f| dict(self.doc, f.get("DR")));
        if let Some(t) = self.field_text(it, form.as_deref(), &resources, w) {
            s += &t;
        }
        (!s.is_empty()).then_some(Drawing { ops: s, multiply: false, resources })
    }

    /// Operators that show a text or choice field's value.
    fn field_text(&self, it: &mut Interp, form: Option<&Dict>, resources: &Option<Arc<Dict>>, border: f64) -> Option<String> {
        let ft = self.field("FT")?;
        if !matches!(ft.as_name(), Some(b"Tx" | b"Ch")) {
            return None;
        }
        let flags = self.field("Ff").and_then(|o| o.as_i64()).unwrap_or(0);
        let is_text = ft.as_name() == Some(b"Tx");
        let (multiline, password, comb) = (is_text && flags & 1 << 12 != 0, is_text && flags & 1 << 13 != 0, is_text && flags & 1 << 24 != 0);
        let value = self.field("V")?;
        let text = text_string(value.as_str_bytes()?);
        if text.is_empty() || password {
            return None;
        }
        let da = self.field("DA").or_else(|| form?.get("DA").map(|o| self.doc.resolve(o)))?;
        let da = String::from_utf8_lossy(da.as_str_bytes()?).into_owned();
        let words: Vec<&str> = da.split_ascii_whitespace().collect();
        let tf = words.iter().rposition(|&w| w == "Tf").filter(|&i| i >= 2)?;
        let name = words[tf - 2].strip_prefix('/')?;
        let mut size: f64 = words[tf - 1].parse().unwrap_or(0.0);
        let rest = [&words[..tf - 2], &words[tf + 1..]].concat().join(" ");
        let font = it.font_in(resources.as_ref(), name.as_bytes())?;
        let width = |t: &[u8]| {
            let (mut p, mut w) = (0, 0.0);
            while p < t.len() {
                w += font.next_char(t, &mut p).width;
            }
            w
        };
        let r = self.rect;
        let pad = 2.0 + border;
        let (iw, ih) = ((r.width() - 2.0 * pad).max(1.0), (r.height() - 2.0 * border).max(1.0));
        let lines: Vec<Vec<u8>> = text.split(['\r', '\n']).map(encode).collect();
        if size <= 0.0 {
            size = if multiline {
                12.0
            } else {
                let w = width(&lines[0]);
                (ih * 0.7).min(if w > 0.0 { iw / w } else { f64::MAX }).clamp(4.0, 144.0)
            };
        }
        let mut s = format!("q {} {} {} {} re W n BT {rest} /{name} {size} Tf\n", r.x0 + border, r.y0 + border, r.width() - 2.0 * border, ih);
        let show = |s: &mut String, x: f64, y: f64, t: &[u8]| {
            let _ = write!(s, "1 0 0 1 {x} {y} Tm <");
            for b in t {
                let _ = write!(s, "{b:02x}");
            }
            *s += "> Tj\n";
        };
        // Baseline that centers capitals.
        let mid = (r.y0 + r.y1) / 2.0 - size * 0.35;
        let cells = self.field("MaxLen").and_then(|o| o.as_i64()).filter(|&n| comb && n > 0);
        if let Some(n) = cells {
            let cw = r.width() / n as f64;
            for (i, c) in lines[0].iter().enumerate() {
                show(&mut s, r.x0 + cw * (i as f64 + 0.5) - width(&[*c]) * size / 2.0, mid, &[*c]);
            }
            return Some(s + "ET Q\n");
        }
        let align = self.field("Q").or_else(|| form?.get("Q").map(|o| self.doc.resolve(o))).and_then(|o| o.as_i64()).unwrap_or(0);
        let place = |t: &[u8]| match align {
            1 => (r.x0 + r.x1 - width(t) * size) / 2.0,
            2 => r.x1 - pad - width(t) * size,
            _ => r.x0 + pad,
        };
        if !multiline {
            let t = lines.concat();
            show(&mut s, place(&t), mid, &t);
            return Some(s + "ET Q\n");
        }
        let mut y = r.y1 - pad - size * 0.8;
        for l in &lines {
            let mut row: Vec<u8> = Vec::new();
            for word in l.split(|&b| b == b' ') {
                let mut t = row.clone();
                if !t.is_empty() {
                    t.push(b' ');
                }
                t.extend_from_slice(word);
                if !row.is_empty() && width(&t) * size > iw {
                    show(&mut s, place(&row), y, &row);
                    y -= size * 1.15;
                    t = word.to_vec();
                }
                row = t;
            }
            show(&mut s, place(&row), y, &row);
            y -= size * 1.15;
            if y < r.y0 - size {
                break;
            }
        }
        Some(s + "ET Q\n")
    }
}

/// A text string object: UTF-16 or UTF-8 with a mark, else close to Latin-1.
pub(crate) fn text_string(b: &[u8]) -> String {
    match b {
        [0xfe, 0xff, t @ ..] => String::from_utf16_lossy(&t.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>()),
        [0xff, 0xfe, t @ ..] => String::from_utf16_lossy(&t.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()),
        [0xef, 0xbb, 0xbf, t @ ..] => String::from_utf8_lossy(t).into_owned(),
        _ => b.iter().map(|&c| c as char).collect(),
    }
}

/// One byte per character, the way simple fonts in forms are encoded.
fn encode(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| match c {
            '\u{20ac}' => 0x80,
            '\u{2026}' => 0x85,
            '\u{2018}' => 0x91,
            '\u{2019}' => 0x92,
            '\u{201c}' => 0x93,
            '\u{201d}' => 0x94,
            '\u{2022}' => 0x95,
            '\u{2013}' => 0x96,
            '\u{2014}' => 0x97,
            c if (c as u32) < 256 => c as u8,
            _ => b'?',
        })
        .collect()
}
