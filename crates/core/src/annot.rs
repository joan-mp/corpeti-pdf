//! Standard ISO 32000-1 PDF annotations, AcroForm field inspection, and
//! appearance-stream synthesis for saving highlights, notes, ink, shapes,
//! filled forms, and signatures (stamped or flattened into page content).

use crate::document::Document;
use crate::geom::Rect;
use crate::object::{Dict, Name, ObjRef, Object};
use crate::pages::Page;
use crate::render::text_string;
use std::fmt::Write as _;
use std::sync::Arc;

/// Font family for Free-Text annotations (maps to standard PDF Base14 fonts).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FreeTextFont {
    #[default]
    Sans,
    Serif,
    Mono,
}

impl FreeTextFont {
    pub fn pdf_base_font(self) -> &'static [u8] {
        match self {
            FreeTextFont::Sans => b"Helvetica",
            FreeTextFont::Serif => b"Times-Roman",
            FreeTextFont::Mono => b"Courier",
        }
    }

    pub fn pdf_name(self) -> &'static str {
        match self {
            FreeTextFont::Sans => "Helv",
            FreeTextFont::Serif => "TiRo",
            FreeTextFont::Mono => "Cour",
        }
    }
}

/// A user-authored annotation in PDF page user-space coordinates (origin bottom-left).
#[derive(Clone, Debug, PartialEq)]
pub enum Annotation {
    /// Highlighted text quads (`[x1, y1, x2, y2, x3, y3, x4, y4]` per quad, top-left/top-right/bottom-left/bottom-right).
    Highlight {
        quads: Vec<[f64; 8]>,
        color: [f64; 3],
        opacity: f64,
        note: String,
    },
    /// Underlined text quads.
    Underline {
        quads: Vec<[f64; 8]>,
        color: [f64; 3],
        note: String,
    },
    /// Struck-out text quads.
    StrikeOut {
        quads: Vec<[f64; 8]>,
        color: [f64; 3],
        note: String,
    },
    /// Sticky note comment pin anchored at `(x, y)` (20×20 pt icon).
    StickyNote {
        x: f64,
        y: f64,
        color: [f64; 3],
        text: String,
    },
    /// Free-text box typed directly onto the page.
    FreeText {
        rect: Rect,
        text: String,
        font_size: f64,
        color: [f64; 3],
        font: FreeTextFont,
        bg_color: Option<[f64; 3]>,
    },
    /// Freehand ink drawing (one or more polylines in page user space).
    Ink {
        strokes: Vec<Vec<(f64, f64)>>,
        color: [f64; 3],
        width: f64,
        opacity: f64,
    },
    /// Straight arrow from `from` to `to` with a closed arrowhead at `to`.
    Arrow {
        from: (f64, f64),
        to: (f64, f64),
        color: [f64; 3],
        width: f64,
    },
    /// Axis-aligned rectangle shape.
    RectShape {
        rect: Rect,
        color: [f64; 3],
        width: f64,
        fill: Option<[f64; 3]>,
    },
    /// Axis-aligned ellipse/circle shape.
    CircleShape {
        rect: Rect,
        color: [f64; 3],
        width: f64,
        fill: Option<[f64; 3]>,
    },
    /// Hand-drawn vector strokes and/or imported RGBA image signature placed in `rect`.
    /// When `flatten` is true, saving embeds the signature directly into the page content stream.
    Signature {
        rect: Rect,
        /// Normalized strokes in `[0.0, 1.0] x [0.0, 1.0]` inside `rect` (y=0 top, y=1 bottom).
        strokes: Vec<Vec<(f64, f64)>>,
        /// Optional imported image `(width, height, straight RGBA bytes)`.
        image_rgba: Option<(u32, u32, Vec<u8>)>,
        color: [f64; 3],
        stroke_width: f64,
        flatten: bool,
    },
}

#[inline]
fn norm_rect(r: Rect) -> Rect {
    Rect::new(r.x0.min(r.x1), r.y0.min(r.y1), r.x0.max(r.x1), r.y0.max(r.y1))
}

#[inline]
fn pdf_str(bytes: &[u8]) -> Object {
    Object::String(Name::new(bytes))
}

impl Annotation {
    /// Bounding rectangle in PDF page user space.
    pub fn bounds(&self) -> Rect {
        match self {
            Annotation::Highlight { quads, .. }
            | Annotation::Underline { quads, .. }
            | Annotation::StrikeOut { quads, .. } => quads_bounds(quads),
            Annotation::StickyNote { x, y, .. } => Rect::new(x - 10.0, y - 10.0, x + 10.0, y + 10.0),
            Annotation::FreeText { rect, .. }
            | Annotation::RectShape { rect, .. }
            | Annotation::CircleShape { rect, .. }
            | Annotation::Signature { rect, .. } => norm_rect(*rect),
            Annotation::Ink { strokes, width, .. } => {
                let mut r = Rect::EMPTY;
                for st in strokes {
                    for &(x, y) in st {
                        r.x0 = r.x0.min(x);
                        r.y0 = r.y0.min(y);
                        r.x1 = r.x1.max(x);
                        r.y1 = r.y1.max(y);
                    }
                }
                if !r.x0.is_finite() {
                    Rect::new(0.0, 0.0, 1.0, 1.0)
                } else {
                    let pad = width.max(2.0) * 1.5;
                    Rect::new(r.x0 - pad, r.y0 - pad, r.x1 + pad, r.y1 + pad)
                }
            }
            Annotation::Arrow { from, to, width, .. } => {
                let pad = (width * 4.5).max(10.0);
                Rect::new(
                    from.0.min(to.0) - pad,
                    from.1.min(to.1) - pad,
                    from.0.max(to.0) + pad,
                    from.1.max(to.1) + pad,
                )
            }
        }
    }

    /// Translate the annotation in PDF page user space by `(dx, dy)`.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        match self {
            Annotation::Highlight { quads, .. }
            | Annotation::Underline { quads, .. }
            | Annotation::StrikeOut { quads, .. } => {
                for q in quads {
                    for i in (0..8).step_by(2) {
                        q[i] += dx;
                        q[i + 1] += dy;
                    }
                }
            }
            Annotation::StickyNote { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Annotation::FreeText { rect, .. }
            | Annotation::RectShape { rect, .. }
            | Annotation::CircleShape { rect, .. }
            | Annotation::Signature { rect, .. } => {
                rect.x0 += dx;
                rect.y0 += dy;
                rect.x1 += dx;
                rect.y1 += dy;
            }
            Annotation::Ink { strokes, .. } => {
                for st in strokes {
                    for p in st {
                        p.0 += dx;
                        p.1 += dy;
                    }
                }
            }
            Annotation::Arrow { from, to, .. } => {
                from.0 += dx;
                from.1 += dy;
                to.0 += dx;
                to.1 += dy;
            }
        }
    }
}

pub fn quads_bounds(quads: &[[f64; 8]]) -> Rect {
    let mut r = Rect::EMPTY;
    for q in quads {
        for i in (0..8).step_by(2) {
            r.x0 = r.x0.min(q[i]);
            r.y0 = r.y0.min(q[i + 1]);
            r.x1 = r.x1.max(q[i]);
            r.y1 = r.y1.max(q[i + 1]);
        }
    }
    if !r.x0.is_finite() {
        Rect::new(0.0, 0.0, 1.0, 1.0)
    } else {
        r
    }
}

// ------------------------------------------------------------ AcroForm inspection

#[derive(Clone, Debug, PartialEq)]
pub enum FormKind {
    Text {
        value: String,
        multiline: bool,
        password: bool,
        max_len: Option<usize>,
    },
    CheckBox {
        checked: bool,
        /// The `/AP /N` non-Off state name (typically `"Yes"`).
        on_state: String,
    },
    Radio {
        /// Shared group name (`/T` from parent field).
        group: String,
        /// This radio option's state name (from `/AP /N`).
        state_name: String,
        selected: bool,
    },
    Choice {
        options: Vec<String>,
        value: String,
        editable: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct FormField {
    /// Index inside the page's `/Annots` array.
    pub annot_index: usize,
    /// Bounding rectangle in PDF page user space.
    pub rect: Rect,
    /// Field name (`/T`, possibly inherited from parent).
    pub name: String,
    pub kind: FormKind,
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FormValue {
    Text(String),
    CheckBox { checked: bool, on_state: String },
    Radio { selected: bool, state_name: String },
    Choice(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct FormUpdate {
    /// Index inside the source page's `/Annots` array.
    pub annot_index: usize,
    pub value: FormValue,
}

/// An existing `/Text` sticky note already present in a PDF page.
#[derive(Clone, Debug, PartialEq)]
pub struct ExistingNote {
    pub rect: Rect,
    pub text: String,
    pub author: String,
}

fn resolve_dict(doc: &Document, o: Option<&Object>) -> Option<Arc<Dict>> {
    match doc.resolve(o?) {
        Object::Dict(d) => Some(d),
        _ => None,
    }
}

fn inherited_field(doc: &Document, d: &Arc<Dict>, key: &str) -> Option<Object> {
    let mut cur = d.clone();
    for _ in 0..16 {
        if let Some(v) = cur.get(key) {
            return Some(doc.resolve(v));
        }
        cur = resolve_dict(doc, cur.get("Parent"))?;
    }
    None
}

fn full_field_name(doc: &Document, d: &Arc<Dict>) -> String {
    let mut parts = Vec::new();
    let mut cur = Some(d.clone());
    for _ in 0..16 {
        let Some(c) = cur else { break };
        if let Some(t) = c.get("T").map(|o| doc.resolve(o)).and_then(|o| o.as_str_bytes().map(text_string)) {
            if !t.is_empty() {
                parts.push(t);
            }
        }
        cur = resolve_dict(doc, c.get("Parent"));
    }
    parts.reverse();
    parts.join(".")
}

fn widget_on_state(doc: &Document, d: &Dict) -> String {
    if let Some(ap) = resolve_dict(doc, d.get("AP")) {
        if let Some(Object::Dict(n)) = ap.get("N").map(|o| doc.resolve(o)) {
            for (k, _) in n.iter() {
                if k.as_bytes() != b"Off" {
                    return String::from_utf8_lossy(k.as_bytes()).into_owned();
                }
            }
        }
    }
    if let Some(as_name) = d.get("AS").map(|o| doc.resolve(o)).and_then(|o| o.as_name().map(|n| n.to_vec())) {
        if as_name != b"Off" {
            return String::from_utf8_lossy(&as_name).into_owned();
        }
    }
    "Yes".to_string()
}

/// Inspect all interactive AcroForm `/Widget` fields on a PDF page.
pub fn form_fields(doc: &Document, page: &Page) -> Vec<FormField> {
    let Some(Object::Array(annots)) = page.dict.get("Annots").map(|o| doc.resolve(o)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, item) in annots.iter().enumerate() {
        let Some(d) = resolve_dict(doc, Some(item)) else { continue };
        if d.name("Subtype") != Some(b"Widget") {
            continue;
        }
        let flags = d.get("F").map(|o| doc.resolve(o)).and_then(|o| o.as_i64()).unwrap_or(0);
        if flags & ((1 << 1) | (1 << 5)) != 0 {
            continue;
        }
        let Some(rect) = d
            .get("Rect")
            .map(|o| doc.resolve_deep(o))
            .and_then(|o| o.f64_array())
            .and_then(|v| Rect::from_slice(&v))
        else {
            continue;
        };
        let rect = norm_rect(rect);
        if rect.width() < 2.0 || rect.height() < 2.0 {
            continue;
        }
        let Some(ft) = inherited_field(doc, &d, "FT").and_then(|o| o.as_name().map(|n| n.to_vec())) else {
            continue;
        };
        let ff = inherited_field(doc, &d, "Ff").and_then(|o| o.as_i64()).unwrap_or(0);
        let read_only = ff & 1 != 0;
        let name = full_field_name(doc, &d);

        let kind = match ft.as_slice() {
            b"Tx" => {
                let value = inherited_field(doc, &d, "V")
                    .and_then(|o| o.as_str_bytes().map(text_string))
                    .unwrap_or_default();
                let multiline = ff & (1 << 12) != 0;
                let password = ff & (1 << 13) != 0;
                let max_len = inherited_field(doc, &d, "MaxLen")
                    .and_then(|o| o.as_i64())
                    .filter(|&n| n > 0)
                    .map(|n| n as usize);
                FormKind::Text { value, multiline, password, max_len }
            }
            b"Btn" => {
                // Skip pure pushbuttons (bit 17 = 1 << 16)
                if ff & (1 << 16) != 0 {
                    continue;
                }
                let is_radio = ff & (1 << 15) != 0;
                let on_state = widget_on_state(doc, &d);
                let cur_state = d
                    .get("AS")
                    .map(|o| doc.resolve(o))
                    .or_else(|| inherited_field(doc, &d, "V"))
                    .and_then(|o| o.as_name().map(|n| String::from_utf8_lossy(n).into_owned()))
                    .unwrap_or_else(|| "Off".into());
                if is_radio {
                    let selected = cur_state != "Off" && cur_state == on_state;
                    FormKind::Radio {
                        group: if name.is_empty() { format!("radio_{idx}") } else { name.clone() },
                        state_name: on_state,
                        selected,
                    }
                } else {
                    let checked = cur_state != "Off" && !cur_state.is_empty();
                    FormKind::CheckBox { checked, on_state }
                }
            }
            b"Ch" => {
                let value = inherited_field(doc, &d, "V")
                    .and_then(|o| o.as_str_bytes().map(text_string))
                    .unwrap_or_default();
                let editable = ff & (1 << 18) != 0;
                let mut options = Vec::new();
                if let Some(Object::Array(opts)) = inherited_field(doc, &d, "Opt") {
                    for opt in opts.iter() {
                        let o = doc.resolve(opt);
                        if let Some(s) = o.as_str_bytes() {
                            options.push(text_string(s));
                        } else if let Some(pair) = o.as_array() {
                            // [export_val, display_val]
                            let pick = pair.get(1).or_else(|| pair.first());
                            if let Some(s) = pick.and_then(|p| doc.resolve(p).as_str_bytes().map(text_string)) {
                                options.push(s);
                            }
                        }
                    }
                }
                FormKind::Choice { options, value, editable }
            }
            _ => continue,
        };
        out.push(FormField { annot_index: idx, rect, name, kind, read_only });
    }
    out
}

/// Inspect existing `/Text` sticky note annotations on a PDF page.
pub fn existing_notes(doc: &Document, page: &Page) -> Vec<ExistingNote> {
    let Some(Object::Array(annots)) = page.dict.get("Annots").map(|o| doc.resolve(o)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in annots.iter() {
        let Some(d) = resolve_dict(doc, Some(item)) else { continue };
        let sub = d.name("Subtype");
        if !matches!(sub, Some(b"Text" | b"Highlight" | b"Underline" | b"StrikeOut")) {
            continue;
        }
        let text = d
            .get("Contents")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_str_bytes().map(text_string))
            .unwrap_or_default();
        if text.trim().is_empty() && sub != Some(b"Text") {
            continue;
        }
        let Some(rect) = d
            .get("Rect")
            .map(|o| doc.resolve_deep(o))
            .and_then(|o| o.f64_array())
            .and_then(|v| Rect::from_slice(&v))
        else {
            continue;
        };
        let author = d
            .get("T")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_str_bytes().map(text_string))
            .unwrap_or_default();
        out.push(ExistingNote { rect: norm_rect(rect), text, author });
    }
    out
}

// ------------------------------------------------------------ PDF writing helpers

pub(crate) struct BuiltStream {
    pub num: u32,
    pub dict: Dict,
    pub data: Vec<u8>,
}

/// Build an ISO 32000-1 annotation dictionary + its `/AP /N` Form XObject stream(s).
/// Returns `(annot_dict, extra_indirect_objects)` — or `None` if `annot` is a flattened signature
/// (which is written directly into the page content stream via `build_flattened_signature`).
pub(crate) fn build_annotation_object(
    annot: &Annotation,
    page_ref: ObjRef,
    alloc: &mut dyn FnMut() -> u32,
) -> Option<(Object, Vec<BuiltStream>)> {
    if matches!(annot, Annotation::Signature { flatten: true, .. }) {
        return None;
    }

    let rect = annot.bounds();
    let mut d = Dict::new();
    d.insert("Type", Object::Name(Name::new(b"Annot")));
    d.insert("P", Object::Ref(page_ref));
    d.insert("F", Object::Int(4)); // Print flag
    d.insert("Rect", rect_arr(rect));

    let mut extras = Vec::new();
    let ap_num = alloc();
    let mut need_font: Option<FreeTextFont> = None;
    let mut need_mult_gs = false;
    let mut img_xobj: Option<(u32, Option<u32>)> = None;

    let mut ops = String::new();

    match annot {
        Annotation::Highlight { quads, color, opacity, note } => {
            d.insert("Subtype", Object::Name(Name::new(b"Highlight")));
            d.insert("C", rgb_arr(*color));
            d.insert("CA", Object::Real(*opacity));
            d.insert("QuadPoints", quads_arr(quads));
            if !note.is_empty() {
                d.insert("Contents", pdf_str(note.as_bytes()));
            }
            need_mult_gs = true;
            let _ = writeln!(ops, "q /GS1 gs {:.4} {:.4} {:.4} rg", color[0], color[1], color[2]);
            for q in quads {
                let [ax, ay, bx, by, cx, cy, dx, dy] = *q;
                let _ = writeln!(
                    ops,
                    "{:.3} {:.3} m {:.3} {:.3} l {:.3} {:.3} l {:.3} {:.3} l h f",
                    ax, ay, bx, by, dx, dy, cx, cy
                );
            }
            ops.push_str("Q\n");
        }
        Annotation::Underline { quads, color, note } => {
            d.insert("Subtype", Object::Name(Name::new(b"Underline")));
            d.insert("C", rgb_arr(*color));
            d.insert("QuadPoints", quads_arr(quads));
            if !note.is_empty() {
                d.insert("Contents", pdf_str(note.as_bytes()));
            }
            let _ = writeln!(ops, "q {:.4} {:.4} {:.4} RG 1 J", color[0], color[1], color[2]);
            for q in quads {
                let [ax, ay, bx, by, cx, cy, dx, dy] = *q;
                let h = (ax - cx).hypot(ay - cy);
                let lw = (h * 0.08).clamp(0.8, 2.5);
                let x0 = cx + (ax - cx) * 0.08;
                let y0 = cy + (ay - cy) * 0.08;
                let x1 = dx + (bx - dx) * 0.08;
                let y1 = dy + (by - dy) * 0.08;
                let _ = writeln!(ops, "{lw:.2} w {x0:.3} {y0:.3} m {x1:.3} {y1:.3} l S");
            }
            ops.push_str("Q\n");
        }
        Annotation::StrikeOut { quads, color, note } => {
            d.insert("Subtype", Object::Name(Name::new(b"StrikeOut")));
            d.insert("C", rgb_arr(*color));
            d.insert("QuadPoints", quads_arr(quads));
            if !note.is_empty() {
                d.insert("Contents", pdf_str(note.as_bytes()));
            }
            let _ = writeln!(ops, "q {:.4} {:.4} {:.4} RG 1 J", color[0], color[1], color[2]);
            for q in quads {
                let [ax, ay, bx, by, cx, cy, dx, dy] = *q;
                let h = (ax - cx).hypot(ay - cy);
                let lw = (h * 0.08).clamp(0.8, 2.5);
                let x0 = cx + (ax - cx) * 0.46;
                let y0 = cy + (ay - cy) * 0.46;
                let x1 = dx + (bx - dx) * 0.46;
                let y1 = dy + (by - dy) * 0.46;
                let _ = writeln!(ops, "{lw:.2} w {x0:.3} {y0:.3} m {x1:.3} {y1:.3} l S");
            }
            ops.push_str("Q\n");
        }
        Annotation::StickyNote { color, text, .. } => {
            d.insert("Subtype", Object::Name(Name::new(b"Text")));
            d.insert("Name", Object::Name(Name::new(b"Comment")));
            d.insert("C", rgb_arr(*color));
            d.insert("Contents", pdf_str(text.as_bytes()));
            d.insert("Open", Object::Bool(false));
            // Crisp rounded sticky-note icon appearance
            let (x0, y0, w, h) = (rect.x0 + 1.0, rect.y0 + 1.0, (rect.width() - 2.0).max(4.0), (rect.height() - 2.0).max(4.0));
            let _ = writeln!(
                ops,
                "q {:.4} {:.4} {:.4} rg 0.25 0.22 0.18 RG 1.1 w {x0:.2} {y0:.2} {w:.2} {h:.2} re B",
                color[0], color[1], color[2]
            );
            // 3 tiny note lines inside
            let lx0 = x0 + w * 0.22;
            let lx1 = x0 + w * 0.78;
            let _ = writeln!(
                ops,
                "0.9 w {lx0:.2} {:.2} m {lx1:.2} {:.2} l {lx0:.2} {:.2} m {lx1:.2} {:.2} l {lx0:.2} {:.2} m {:.2} {:.2} l S Q",
                y0 + h * 0.68,
                y0 + h * 0.68,
                y0 + h * 0.48,
                y0 + h * 0.48,
                y0 + h * 0.28,
                x0 + w * 0.60,
                y0 + h * 0.28
            );
        }
        Annotation::FreeText { rect: r, text, font_size, color, font, bg_color } => {
            d.insert("Subtype", Object::Name(Name::new(b"FreeText")));
            d.insert("Contents", pdf_str(text.as_bytes()));
            let fname = font.pdf_name();
            let da = format!("/{fname} {:.2} Tf {:.4} {:.4} {:.4} rg", font_size, color[0], color[1], color[2]);
            d.insert("DA", pdf_str(da.as_bytes()));
            if let Some(bg) = bg_color {
                d.insert("C", rgb_arr(*bg));
            }
            need_font = Some(*font);
            let rn = norm_rect(*r);
            let fs = font_size.clamp(6.0, 96.0);
            let _ = writeln!(ops, "q {:.3} {:.3} {:.3} {:.3} re W n", rn.x0, rn.y0, rn.width(), rn.height());
            if let Some(bg) = bg_color {
                let _ = writeln!(
                    ops,
                    "{:.4} {:.4} {:.4} rg {:.3} {:.3} {:.3} {:.3} re f",
                    bg[0], bg[1], bg[2], rn.x0, rn.y0, rn.width(), rn.height()
                );
            }
            let _ = writeln!(ops, "BT /{fname} {fs:.2} Tf {:.4} {:.4} {:.4} rg", color[0], color[1], color[2]);
            let mut y = rn.y1 - fs * 1.05;
            for line in wrap_pdf_lines(text, (rn.width() - 8.0).max(20.0), fs) {
                let _ = write!(ops, "1 0 0 1 {:.3} {:.3} Tm <", rn.x0 + 4.0, y);
                for b in encode_winansi(&line) {
                    let _ = write!(ops, "{b:02X}");
                }
                ops.push_str("> Tj\n");
                y -= fs * 1.25;
                if y < rn.y0 - fs {
                    break;
                }
            }
            ops.push_str("ET Q\n");
        }
        Annotation::Ink { strokes, color, width, opacity } => {
            d.insert("Subtype", Object::Name(Name::new(b"Ink")));
            d.insert("C", rgb_arr(*color));
            d.insert("CA", Object::Real(*opacity));
            d.insert("BS", border_style(*width));
            let ink_lists: Vec<Object> = strokes
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let mut arr = Vec::with_capacity(s.len() * 2);
                    for &(x, y) in s {
                        arr.push(Object::Real(x));
                        arr.push(Object::Real(y));
                    }
                    Object::Array(Arc::new(arr))
                })
                .collect();
            d.insert("InkList", Object::Array(Arc::new(ink_lists)));
            let _ = writeln!(ops, "q {:.4} {:.4} {:.4} RG {:.2} w 1 J 1 j", color[0], color[1], color[2], width.max(0.5));
            for st in strokes {
                if st.is_empty() {
                    continue;
                }
                if st.len() == 1 {
                    let (x, y) = st[0];
                    let _ = writeln!(ops, "{x:.3} {y:.3} m {:.3} {:.3} l S", x + 0.1, y + 0.1);
                    continue;
                }
                for (i, &(x, y)) in st.iter().enumerate() {
                    let _ = writeln!(ops, "{x:.3} {y:.3} {}", if i == 0 { "m" } else { "l" });
                }
                ops.push_str("S\n");
            }
            ops.push_str("Q\n");
        }
        Annotation::Arrow { from, to, color, width } => {
            d.insert("Subtype", Object::Name(Name::new(b"Line")));
            d.insert("C", rgb_arr(*color));
            d.insert("BS", border_style(*width));
            d.insert(
                "L",
                Object::Array(Arc::new(vec![
                    Object::Real(from.0),
                    Object::Real(from.1),
                    Object::Real(to.0),
                    Object::Real(to.1),
                ])),
            );
            d.insert(
                "LE",
                Object::Array(Arc::new(vec![
                    Object::Name(Name::new(b"None")),
                    Object::Name(Name::new(b"ClosedArrow")),
                ])),
            );
            let lw = width.max(0.8);
            let _ = writeln!(
                ops,
                "q {:.4} {:.4} {:.4} RG {:.4} {:.4} {:.4} rg {lw:.2} w 1 J 1 j",
                color[0], color[1], color[2], color[0], color[1], color[2]
            );
            let (dx, dy) = (to.0 - from.0, to.1 - from.1);
            let len = dx.hypot(dy);
            if len > 1e-3 {
                let (ux, uy) = (dx / len, dy / len);
                let max_hl = (len * 0.45).max(1.0);
                let head_len = (lw * 5.0).max(8.0).min(max_hl);
                let head_w = head_len * 0.52;
                let base_x = to.0 - ux * head_len;
                let base_y = to.1 - uy * head_len;
                let (px, py) = (-uy * head_w, ux * head_w);
                let _ = writeln!(ops, "{:.3} {:.3} m {:.3} {:.3} l S", from.0, from.1, base_x, base_y);
                let _ = writeln!(
                    ops,
                    "{:.3} {:.3} m {:.3} {:.3} l {:.3} {:.3} l h f",
                    to.0,
                    to.1,
                    base_x + px,
                    base_y + py,
                    base_x - px,
                    base_y - py
                );
            }
            ops.push_str("Q\n");
        }
        Annotation::RectShape { rect: r, color, width, fill } => {
            d.insert("Subtype", Object::Name(Name::new(b"Square")));
            d.insert("C", rgb_arr(*color));
            d.insert("BS", border_style(*width));
            if let Some(fc) = fill {
                d.insert("IC", rgb_arr(*fc));
            }
            let rn = norm_rect(*r);
            let lw = width.max(0.5);
            let i = lw * 0.5;
            let _ = writeln!(ops, "q {:.4} {:.4} {:.4} RG {lw:.2} w", color[0], color[1], color[2]);
            if let Some(fc) = fill {
                let _ = writeln!(ops, "{:.4} {:.4} {:.4} rg", fc[0], fc[1], fc[2]);
            }
            let op = if fill.is_some() { "B" } else { "S" };
            let _ = writeln!(
                ops,
                "{:.3} {:.3} {:.3} {:.3} re {op} Q",
                rn.x0 + i,
                rn.y0 + i,
                (rn.width() - lw).max(0.5),
                (rn.height() - lw).max(0.5)
            );
        }
        Annotation::CircleShape { rect: r, color, width, fill } => {
            d.insert("Subtype", Object::Name(Name::new(b"Circle")));
            d.insert("C", rgb_arr(*color));
            d.insert("BS", border_style(*width));
            if let Some(fc) = fill {
                d.insert("IC", rgb_arr(*fc));
            }
            let rn = norm_rect(*r);
            let lw = width.max(0.5);
            let i = lw * 0.5;
            let (x0, y0, x1, y1) = (rn.x0 + i, rn.y0 + i, rn.x1 - i, rn.y1 - i);
            let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
            let (rx, ry) = (((x1 - x0) * 0.5).max(0.5), ((y1 - y0) * 0.5).max(0.5));
            let (kx, ky) = (rx * 0.55228475, ry * 0.55228475);
            let _ = writeln!(ops, "q {:.4} {:.4} {:.4} RG {lw:.2} w", color[0], color[1], color[2]);
            if let Some(fc) = fill {
                let _ = writeln!(ops, "{:.4} {:.4} {:.4} rg", fc[0], fc[1], fc[2]);
            }
            let op = if fill.is_some() { "B" } else { "S" };
            let _ = writeln!(
                ops,
                "{x1:.3} {cy:.3} m {x1:.3} {:.3} {:.3} {y1:.3} {cx:.3} {y1:.3} c {:.3} {y1:.3} {x0:.3} {:.3} {x0:.3} {cy:.3} c",
                cy + ky, cx + kx, cx - kx, cy + ky
            );
            let _ = writeln!(
                ops,
                "{x0:.3} {:.3} {:.3} {y0:.3} {cx:.3} {y0:.3} c {:.3} {y0:.3} {x1:.3} {:.3} {x1:.3} {cy:.3} c h {op} Q",
                cy - ky, cx - kx, cx + kx, cy - ky
            );
        }
        Annotation::Signature { rect: r, strokes, image_rgba, color, stroke_width, .. } => {
            d.insert("Subtype", Object::Name(Name::new(b"Stamp")));
            d.insert("Name", Object::Name(Name::new(b"Signed")));
            let rn = norm_rect(*r);
            if let Some((iw, ih, rgba)) = image_rgba {
                let (im_num, sm_num, mut im_streams) = build_rgba_image_xobject(*iw, *ih, rgba, alloc);
                extras.append(&mut im_streams);
                img_xobj = Some((im_num, sm_num));
                let _ = writeln!(
                    ops,
                    "q {:.3} 0 0 {:.3} {:.3} {:.3} cm /ImSig Do Q",
                    rn.width(),
                    rn.height(),
                    rn.x0,
                    rn.y0
                );
            }
            append_signature_stroke_ops(&mut ops, rn, strokes, *color, *stroke_width);
        }
    }

    // Build Form XObject /AP /N stream
    let mut resources = Dict::new();
    if let Some(ft_font) = need_font {
        let mut fdict = Dict::new();
        fdict.insert("Type", Object::Name(Name::new(b"Font")));
        fdict.insert("Subtype", Object::Name(Name::new(b"Type1")));
        fdict.insert("BaseFont", Object::Name(Name::new(ft_font.pdf_base_font())));
        fdict.insert("Encoding", Object::Name(Name::new(b"WinAnsiEncoding")));
        let mut fonts = Dict::new();
        fonts.insert(ft_font.pdf_name(), Object::Dict(Arc::new(fdict)));
        resources.insert("Font", Object::Dict(Arc::new(fonts)));
    }
    if need_mult_gs {
        let mut gs = Dict::new();
        gs.insert("Type", Object::Name(Name::new(b"ExtGState")));
        gs.insert("BM", Object::Name(Name::new(b"Multiply")));
        if let Annotation::Highlight { opacity, .. } = annot {
            gs.insert("ca", Object::Real(*opacity));
            gs.insert("CA", Object::Real(*opacity));
        }
        let mut gss = Dict::new();
        gss.insert("GS1", Object::Dict(Arc::new(gs)));
        resources.insert("ExtGState", Object::Dict(Arc::new(gss)));
    }
    if let Some((im_num, _)) = img_xobj {
        let mut xobjs = Dict::new();
        xobjs.insert("ImSig", Object::Ref(ObjRef::new(im_num, 0)));
        resources.insert("XObject", Object::Dict(Arc::new(xobjs)));
    }

    let ap_bytes = ops.into_bytes();
    let mut ap_dict = Dict::new();
    ap_dict.insert("Type", Object::Name(Name::new(b"XObject")));
    ap_dict.insert("Subtype", Object::Name(Name::new(b"Form")));
    ap_dict.insert("FormType", Object::Int(1));
    ap_dict.insert("BBox", rect_arr(rect));
    ap_dict.insert("Length", Object::Int(ap_bytes.len() as i64));
    if !resources.is_empty() {
        ap_dict.insert("Resources", Object::Dict(Arc::new(resources)));
    }
    extras.push(BuiltStream { num: ap_num, dict: ap_dict, data: ap_bytes });

    let mut ap_entry = Dict::new();
    ap_entry.insert("N", Object::Ref(ObjRef::new(ap_num, 0)));
    d.insert("AP", Object::Dict(Arc::new(ap_entry)));

    Some((Object::Dict(Arc::new(d)), extras))
}

/// Build content operators (and optional XObject image streams) for a flattened signature.
pub(crate) fn build_flattened_signature(
    rect: Rect,
    strokes: &[Vec<(f64, f64)>],
    image_rgba: Option<&(u32, u32, Vec<u8>)>,
    color: [f64; 3],
    stroke_width: f64,
    sig_index: usize,
    alloc: &mut dyn FnMut() -> u32,
) -> (String, Option<(String, ObjRef)>, Vec<BuiltStream>) {
    let rn = norm_rect(rect);
    let mut ops = String::new();
    let mut xobj_entry = None;
    let mut extras = Vec::new();
    if let Some((iw, ih, rgba)) = image_rgba {
        let (im_num, _, mut im_streams) = build_rgba_image_xobject(*iw, *ih, rgba, alloc);
        extras.append(&mut im_streams);
        let name = format!("CorpetiSig{sig_index}");
        let _ = writeln!(
            ops,
            "q {:.3} 0 0 {:.3} {:.3} {:.3} cm /{name} Do Q",
            rn.width(),
            rn.height(),
            rn.x0,
            rn.y0
        );
        xobj_entry = Some((name, ObjRef::new(im_num, 0)));
    }
    append_signature_stroke_ops(&mut ops, rn, strokes, color, stroke_width);
    (ops, xobj_entry, extras)
}

fn append_signature_stroke_ops(ops: &mut String, rn: Rect, strokes: &[Vec<(f64, f64)>], color: [f64; 3], stroke_width: f64) {
    if strokes.is_empty() {
        return;
    }
    let lw = stroke_width.max(0.8);
    let _ = writeln!(ops, "q {:.4} {:.4} {:.4} RG {lw:.2} w 1 J 1 j", color[0], color[1], color[2]);
    for st in strokes {
        if st.is_empty() {
            continue;
        }
        let map_pt = |(nx, ny): (f64, f64)| (rn.x0 + nx * rn.width(), rn.y1 - ny * rn.height());
        if st.len() == 1 {
            let (x, y) = map_pt(st[0]);
            let _ = writeln!(ops, "{x:.3} {y:.3} m {:.3} {:.3} l S", x + 0.1, y + 0.1);
            continue;
        }
        for (i, &p) in st.iter().enumerate() {
            let (x, y) = map_pt(p);
            let _ = writeln!(ops, "{x:.3} {y:.3} {}", if i == 0 { "m" } else { "l" });
        }
        ops.push_str("S\n");
    }
    ops.push_str("Q\n");
}

fn build_rgba_image_xobject(
    w: u32,
    h: u32,
    rgba: &[u8],
    alloc: &mut dyn FnMut() -> u32,
) -> (u32, Option<u32>, Vec<BuiltStream>) {
    let pixels = (w as usize) * (h as usize);
    let mut rgb = Vec::with_capacity(pixels * 3);
    let mut alpha = Vec::with_capacity(pixels);
    let mut has_transparency = false;
    for chunk in rgba.chunks_exact(4).take(pixels) {
        rgb.push(chunk[0]);
        rgb.push(chunk[1]);
        rgb.push(chunk[2]);
        alpha.push(chunk[3]);
        if chunk[3] < 255 {
            has_transparency = true;
        }
    }
    let mut streams = Vec::new();
    let smask_num = if has_transparency {
        let sm_num = alloc();
        let mut sm = Dict::new();
        sm.insert("Type", Object::Name(Name::new(b"XObject")));
        sm.insert("Subtype", Object::Name(Name::new(b"Image")));
        sm.insert("Width", Object::Int(w as i64));
        sm.insert("Height", Object::Int(h as i64));
        sm.insert("ColorSpace", Object::Name(Name::new(b"DeviceGray")));
        sm.insert("BitsPerComponent", Object::Int(8));
        sm.insert("Length", Object::Int(alpha.len() as i64));
        streams.push(BuiltStream { num: sm_num, dict: sm, data: alpha });
        Some(sm_num)
    } else {
        None
    };

    let im_num = alloc();
    let mut im = Dict::new();
    im.insert("Type", Object::Name(Name::new(b"XObject")));
    im.insert("Subtype", Object::Name(Name::new(b"Image")));
    im.insert("Width", Object::Int(w as i64));
    im.insert("Height", Object::Int(h as i64));
    im.insert("ColorSpace", Object::Name(Name::new(b"DeviceRGB")));
    im.insert("BitsPerComponent", Object::Int(8));
    im.insert("Length", Object::Int(rgb.len() as i64));
    if let Some(sm) = smask_num {
        im.insert("SMask", Object::Ref(ObjRef::new(sm, 0)));
    }
    streams.push(BuiltStream { num: im_num, dict: im, data: rgb });
    (im_num, smask_num, streams)
}

/// Apply a `FormUpdate` onto a copied widget dictionary and generate a fresh `/AP /N` stream.
pub(crate) fn apply_form_update(
    widget_dict: &mut Dict,
    rect: Rect,
    update: &FormValue,
    alloc: &mut dyn FnMut() -> u32,
) -> Vec<BuiltStream> {
    let mut extras = Vec::new();
    let rn = norm_rect(rect);
    let (w, h) = (rn.width().max(2.0), rn.height().max(2.0));
    let ap_num = alloc();

    match update {
        FormValue::Text(val) | FormValue::Choice(val) => {
            widget_dict.insert("V", pdf_str(&encode_winansi(val)));
            let fs = (h * 0.62).clamp(7.0, 14.0);
            let mut ops = format!("q 0 0 {w:.3} {h:.3} re W n BT /Helv {fs:.2} Tf 0.08 0.08 0.10 rg\n");
            let y = if val.contains('\n') { h - fs * 1.15 } else { (h - fs * 0.72) * 0.5 };
            let mut cy = y;
            for line in val.split('\n') {
                let _ = write!(ops, "1 0 0 1 3.0 {cy:.3} Tm <");
                for b in encode_winansi(line) {
                    let _ = write!(ops, "{b:02X}");
                }
                ops.push_str("> Tj\n");
                cy -= fs * 1.25;
            }
            ops.push_str("ET Q\n");
            let data = ops.into_bytes();
            let mut helv = Dict::new();
            helv.insert("Type", Object::Name(Name::new(b"Font")));
            helv.insert("Subtype", Object::Name(Name::new(b"Type1")));
            helv.insert("BaseFont", Object::Name(Name::new(b"Helvetica")));
            helv.insert("Encoding", Object::Name(Name::new(b"WinAnsiEncoding")));
            let mut fonts = Dict::new();
            fonts.insert("Helv", Object::Dict(Arc::new(helv)));
            let mut res = Dict::new();
            res.insert("Font", Object::Dict(Arc::new(fonts)));

            let mut ap = Dict::new();
            ap.insert("Type", Object::Name(Name::new(b"XObject")));
            ap.insert("Subtype", Object::Name(Name::new(b"Form")));
            ap.insert("FormType", Object::Int(1));
            ap.insert("BBox", rect_arr(Rect::new(0.0, 0.0, w, h)));
            ap.insert("Resources", Object::Dict(Arc::new(res)));
            ap.insert("Length", Object::Int(data.len() as i64));
            extras.push(BuiltStream { num: ap_num, dict: ap, data });

            let mut ap_dict = Dict::new();
            ap_dict.insert("N", Object::Ref(ObjRef::new(ap_num, 0)));
            widget_dict.insert("AP", Object::Dict(Arc::new(ap_dict)));
        }
        FormValue::CheckBox { checked, on_state } => {
            let state = if *checked { on_state.as_bytes() } else { b"Off" };
            widget_dict.insert("V", Object::Name(Name::new(state)));
            widget_dict.insert("AS", Object::Name(Name::new(state)));
            // Synthesize both checked and unchecked states in /AP /N
            let on_ops = format!(
                "q 0.15 0.15 0.18 RG 1.0 w 0.5 0.5 {:.3} {:.3} re S 0.10 0.10 0.12 RG {:.2} w 1 J 1 j {:.3} {:.3} m {:.3} {:.3} l {:.3} {:.3} l S Q\n",
                (w - 1.0).max(1.0),
                (h - 1.0).max(1.0),
                (w.min(h) * 0.14).clamp(1.2, 3.0),
                w * 0.22,
                h * 0.50,
                w * 0.42,
                h * 0.26,
                w * 0.80,
                h * 0.76
            )
            .into_bytes();
            let off_ops = format!(
                "q 0.25 0.25 0.28 RG 1.0 w 0.5 0.5 {:.3} {:.3} re S Q\n",
                (w - 1.0).max(1.0),
                (h - 1.0).max(1.0)
            )
            .into_bytes();
            let off_num = alloc();
            for (num, data) in [(ap_num, on_ops), (off_num, off_ops)] {
                let mut ap = Dict::new();
                ap.insert("Type", Object::Name(Name::new(b"XObject")));
                ap.insert("Subtype", Object::Name(Name::new(b"Form")));
                ap.insert("FormType", Object::Int(1));
                ap.insert("BBox", rect_arr(Rect::new(0.0, 0.0, w, h)));
                ap.insert("Length", Object::Int(data.len() as i64));
                extras.push(BuiltStream { num, dict: ap, data });
            }
            let mut states = Dict::new();
            states.insert(on_state.as_str(), Object::Ref(ObjRef::new(ap_num, 0)));
            states.insert("Off", Object::Ref(ObjRef::new(off_num, 0)));
            let mut ap_dict = Dict::new();
            ap_dict.insert("N", Object::Dict(Arc::new(states)));
            widget_dict.insert("AP", Object::Dict(Arc::new(ap_dict)));
        }
        FormValue::Radio { selected, state_name } => {
            let state = if *selected { state_name.as_bytes() } else { b"Off" };
            widget_dict.insert("V", Object::Name(Name::new(state)));
            widget_dict.insert("AS", Object::Name(Name::new(state)));
            let (cx, cy) = (w * 0.5, h * 0.5);
            let r_out = (w.min(h) * 0.44).max(1.5);
            let r_in = r_out * 0.52;
            let k_out = r_out * 0.55228475;
            let k_in = r_in * 0.55228475;
            let ring = format!(
                "{:.3} {cy:.3} m {:.3} {:.3} {:.3} {:.3} {cx:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {cy:.3} c {:.3} {:.3} {:.3} {:.3} {cx:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {cy:.3} c h",
                cx + r_out,
                cx + r_out, cy + k_out, cx + k_out, cy + r_out, cy + r_out,
                cx - k_out, cy + r_out, cx - r_out, cy + k_out, cx - r_out,
                cx - r_out, cy - k_out, cx - k_out, cy - r_out, cy - r_out,
                cx + k_out, cy - r_out, cx + r_out, cy - k_out, cx + r_out,
            );
            let dot = format!(
                "{:.3} {cy:.3} m {:.3} {:.3} {:.3} {:.3} {cx:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {cy:.3} c {:.3} {:.3} {:.3} {:.3} {cx:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {cy:.3} c h",
                cx + r_in,
                cx + r_in, cy + k_in, cx + k_in, cy + r_in, cy + r_in,
                cx - k_in, cy + r_in, cx - r_in, cy + k_in, cx - r_in,
                cx - r_in, cy - k_in, cx - k_in, cy - r_in, cy - r_in,
                cx + k_in, cy - r_in, cx + r_in, cy - k_in, cx + r_in,
            );
            let on_ops = format!("q 0.2 0.2 0.25 RG 1.0 w {ring} S 0.10 0.10 0.14 rg {dot} f Q\n").into_bytes();
            let off_ops = format!("q 0.25 0.25 0.30 RG 1.0 w {ring} S Q\n").into_bytes();
            let off_num = alloc();
            for (num, data) in [(ap_num, on_ops), (off_num, off_ops)] {
                let mut ap = Dict::new();
                ap.insert("Type", Object::Name(Name::new(b"XObject")));
                ap.insert("Subtype", Object::Name(Name::new(b"Form")));
                ap.insert("FormType", Object::Int(1));
                ap.insert("BBox", rect_arr(Rect::new(0.0, 0.0, w, h)));
                ap.insert("Length", Object::Int(data.len() as i64));
                extras.push(BuiltStream { num, dict: ap, data });
            }
            let mut states = Dict::new();
            states.insert(state_name.as_str(), Object::Ref(ObjRef::new(ap_num, 0)));
            states.insert("Off", Object::Ref(ObjRef::new(off_num, 0)));
            let mut ap_dict = Dict::new();
            ap_dict.insert("N", Object::Dict(Arc::new(states)));
            widget_dict.insert("AP", Object::Dict(Arc::new(ap_dict)));
        }
    }
    extras
}

fn rect_arr(r: Rect) -> Object {
    let rn = norm_rect(r);
    Object::Array(Arc::new(vec![
        Object::Real(rn.x0),
        Object::Real(rn.y0),
        Object::Real(rn.x1),
        Object::Real(rn.y1),
    ]))
}

fn rgb_arr(c: [f64; 3]) -> Object {
    Object::Array(Arc::new(vec![Object::Real(c[0]), Object::Real(c[1]), Object::Real(c[2])]))
}

fn quads_arr(quads: &[[f64; 8]]) -> Object {
    let mut out = Vec::with_capacity(quads.len() * 8);
    for q in quads {
        for &v in q {
            out.push(Object::Real(v));
        }
    }
    Object::Array(Arc::new(out))
}

fn border_style(w: f64) -> Object {
    let mut bs = Dict::new();
    bs.insert("Type", Object::Name(Name::new(b"Border")));
    bs.insert("W", Object::Real(w.max(0.5)));
    bs.insert("S", Object::Name(Name::new(b"S")));
    Object::Dict(Arc::new(bs))
}

fn wrap_pdf_lines(text: &str, max_w: f64, font_size: f64) -> Vec<String> {
    let approx_char = (font_size * 0.54).max(3.0);
    let max_chars = ((max_w / approx_char) as usize).max(6);
    let mut out = Vec::new();
    for para in text.split('\n') {
        if para.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for word in para.split_whitespace() {
            if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > max_chars {
                out.push(cur);
                cur = word.to_string();
            } else {
                if !cur.is_empty() {
                    cur.push(' ');
                }
                cur.push_str(word);
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

fn encode_winansi(s: &str) -> Vec<u8> {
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
