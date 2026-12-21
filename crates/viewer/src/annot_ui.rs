//! Interactive PDF Annotation, AcroForm & Signature UI state, rendering,
//! hit-testing, and local signature vault (`~/.local/share/corpeti/signatures/`).

use crate::md_media;
use crate::paint::{Area, Fonts, Painter, Rgb, Style, ACCENT, BAR, CANVAS, DIM, EDGE, RAISED, TEXT};
use crate::view::Placed;
use corpeti_core::annot::{Annotation, ExistingNote, FormField, FormValue};
use corpeti_core::geom::Rect;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tiny_skia::{Pixmap, PremultipliedColorU8};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AnnotTool {
    #[default]
    Select,
    Highlight,
    Underline,
    StrikeOut,
    Note,
    FreeText,
    Ink,
    Arrow,
    Rect,
    Circle,
    Sign,
}

impl AnnotTool {
    pub const ALL: [AnnotTool; 11] = [
        AnnotTool::Select,
        AnnotTool::Highlight,
        AnnotTool::Underline,
        AnnotTool::StrikeOut,
        AnnotTool::Note,
        AnnotTool::FreeText,
        AnnotTool::Ink,
        AnnotTool::Arrow,
        AnnotTool::Rect,
        AnnotTool::Circle,
        AnnotTool::Sign,
    ];

    pub fn short(self) -> &'static str {
        match self {
            AnnotTool::Select => "Sel",
            AnnotTool::Highlight => "Hi",
            AnnotTool::Underline => "U",
            AnnotTool::StrikeOut => "S",
            AnnotTool::Note => "Note",
            AnnotTool::FreeText => "Txt",
            AnnotTool::Ink => "Pen",
            AnnotTool::Arrow => "Arr",
            AnnotTool::Rect => "Box",
            AnnotTool::Circle => "Ovl",
            AnnotTool::Sign => "Sign",
        }
    }

    pub fn tip(self) -> &'static str {
        match self {
            AnnotTool::Select => "Select / Forms  Esc",
            AnnotTool::Highlight => "Highlight text  H",
            AnnotTool::Underline => "Underline text  U",
            AnnotTool::StrikeOut => "Strikethrough text  S",
            AnnotTool::Note => "Sticky Note  N",
            AnnotTool::FreeText => "Free-Text  T",
            AnnotTool::Ink => "Freehand Pen  P",
            AnnotTool::Arrow => "Arrow  A",
            AnnotTool::Rect => "Rectangle  R",
            AnnotTool::Circle => "Circle / Ellipse  O",
            AnnotTool::Sign => "Sign PDF  G",
        }
    }
}

pub const ANNOT_COLORS: [([f64; 3], Rgb, &str); 5] = [
    ([0.96, 0.78, 0.22], [0xf5, 0xc7, 0x38], "Amber"),
    ([0.22, 0.60, 0.96], [0x38, 0x99, 0xf5], "Blue"),
    ([0.22, 0.78, 0.48], [0x38, 0xc7, 0x7a], "Green"),
    ([0.92, 0.30, 0.30], [0xeb, 0x4d, 0x4d], "Red"),
    ([0.10, 0.14, 0.28], [0x26, 0x32, 0x52], "Ink"),
];

#[inline]
pub fn rgb_from_f64(c: [f64; 3]) -> Rgb {
    [
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Locally saved signature (vector pen strokes and/or imported PNG/SVG image).
#[derive(Clone)]
pub struct SavedSignature {
    pub id: String,
    pub strokes: Vec<Vec<(f64, f64)>>,
    pub image_rgba: Option<(u32, u32, Vec<u8>)>,
    pub pixmap: Option<Arc<Pixmap>>,
    pub color: [f64; 3],
}

#[derive(Clone)]
pub struct SignPadState {
    pub strokes: Vec<Vec<(f64, f64)>>,
    pub drawing: bool,
    pub color_idx: usize,
    pub flatten: bool,
    pub selected_saved: Option<usize>,
    pub imported: Option<(u32, u32, Vec<u8>, Arc<Pixmap>)>,
}

impl Default for SignPadState {
    fn default() -> Self {
        SignPadState {
            strokes: Vec::new(),
            drawing: false,
            color_idx: 4, // Deep Ink
            flatten: true,
            selected_saved: None,
            imported: None,
        }
    }
}

#[derive(Clone)]
pub enum AnnotDraft {
    TextMarkup { page: usize, start: (f64, f64), end: (f64, f64) },
    Ink { page: usize, pts: Vec<(f64, f64)> },
    Shape { page: usize, from: (f64, f64), to: (f64, f64) },
    MoveAnnot { page: usize, index: usize, last: (f64, f64) },
    ResizeRect { page: usize, index: usize, anchor: (f64, f64) },
}

#[derive(Clone)]
pub struct ActiveNoteEdit {
    pub page: usize,
    pub index: usize,
    pub text: String,
    pub is_freetext: bool,
}

#[derive(Clone)]
pub enum ActiveFormEdit {
    Text { page: usize, annot_index: usize, text: String, multiline: bool },
    Choice { page: usize, annot_index: usize, options: Vec<String>, selected: String },
}

#[derive(Clone)]
pub struct AnnotSnapshot {
    pub per_page: HashMap<usize, Vec<Annotation>>,
    pub form_values: HashMap<(usize, usize), FormValue>,
}

pub struct AnnotState {
    pub open: bool,
    pub tool: AnnotTool,
    pub color_idx: usize,
    pub stroke_width: f64,
    /// User-added annotations keyed by virtual page index.
    pub per_page: HashMap<usize, Vec<Annotation>>,
    /// Currently selected annotation `(page, index)` for move/resize/delete.
    pub selected: Option<(usize, usize)>,
    pub draft: Option<AnnotDraft>,
    /// Inline editor for a Sticky Note popup or FreeText box.
    pub note_edit: Option<ActiveNoteEdit>,
    /// Read-only popup when clicking an existing PDF sticky note.
    pub viewing_note: Option<(usize, ExistingNote)>,
    /// Cached AcroForm widgets per virtual page.
    pub form_fields: HashMap<usize, Vec<FormField>>,
    /// Cached existing sticky notes per virtual page.
    pub existing_notes: HashMap<usize, Vec<ExistingNote>>,
    /// Modified AcroForm values keyed by `(virtual_page, annot_index)`.
    pub form_values: HashMap<(usize, usize), FormValue>,
    /// Active inline form text editor or choice dropdown.
    pub active_form: Option<ActiveFormEdit>,
    /// Signature pad modal when creating/selecting a signature.
    pub sign_pad: Option<SignPadState>,
    /// Signature ready to place on click: `(sig, flatten)`.
    pub placing_sig: Option<(SavedSignature, bool)>,
    /// Locally persisted signatures loaded from disk.
    pub saved_sigs: Vec<SavedSignature>,
    pub sigs_loaded: bool,
    /// Undo / Redo stacks for annotations & form fills.
    pub undo: Vec<AnnotSnapshot>,
    pub redo: Vec<AnnotSnapshot>,
}

impl Default for AnnotState {
    fn default() -> Self {
        AnnotState {
            open: false,
            tool: AnnotTool::Select,
            color_idx: 0,
            stroke_width: 2.2,
            per_page: HashMap::new(),
            selected: None,
            draft: None,
            note_edit: None,
            viewing_note: None,
            form_fields: HashMap::new(),
            existing_notes: HashMap::new(),
            form_values: HashMap::new(),
            active_form: None,
            sign_pad: None,
            placing_sig: None,
            saved_sigs: Vec::new(),
            sigs_loaded: false,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }
}

impl AnnotState {
    pub fn color(&self) -> [f64; 3] {
        ANNOT_COLORS[self.color_idx.min(ANNOT_COLORS.len() - 1)].0
    }

    pub fn push_undo(&mut self) {
        self.undo.push(AnnotSnapshot {
            per_page: self.per_page.clone(),
            form_values: self.form_values.clone(),
        });
        if self.undo.len() > 64 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else { return false };
        self.redo.push(AnnotSnapshot {
            per_page: std::mem::replace(&mut self.per_page, prev.per_page),
            form_values: std::mem::replace(&mut self.form_values, prev.form_values),
        });
        self.selected = None;
        self.note_edit = None;
        self.active_form = None;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else { return false };
        self.undo.push(AnnotSnapshot {
            per_page: std::mem::replace(&mut self.per_page, next.per_page),
            form_values: std::mem::replace(&mut self.form_values, next.form_values),
        });
        self.selected = None;
        self.note_edit = None;
        self.active_form = None;
        true
    }

    pub fn has_changes(&self) -> bool {
        self.per_page.values().any(|v| !v.is_empty()) || !self.form_values.is_empty()
    }

    pub fn ensure_sigs_loaded(&mut self) {
        if !self.sigs_loaded {
            self.saved_sigs = load_saved_signatures();
            self.sigs_loaded = true;
        }
    }

    pub fn commit_note_edit(&mut self) {
        if let Some(ed) = self.note_edit.take() {
            if let Some(list) = self.per_page.get_mut(&ed.page) {
                if let Some(ann) = list.get_mut(ed.index) {
                    match ann {
                        Annotation::StickyNote { text, .. } | Annotation::FreeText { text, .. } => {
                            *text = ed.text;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    pub fn commit_form_edit(&mut self) {
        if let Some(ActiveFormEdit::Text { page, annot_index, text, .. }) = self.active_form.take() {
            self.push_undo();
            self.form_values.insert((page, annot_index), FormValue::Text(text));
        } else {
            self.active_form = None;
        }
    }

    pub fn delete_selected(&mut self) -> bool {
        let Some((page, idx)) = self.selected.take() else { return false };
        self.note_edit = None;
        self.push_undo();
        if let Some(list) = self.per_page.get_mut(&page) {
            if idx < list.len() {
                list.remove(idx);
                return true;
            }
        }
        false
    }
}

// ------------------------------------------------------------ Coordinate mapping

/// Convert PDF page user-space point `(ux, uy)` (origin bottom-left of `crop_box`)
/// to logical window coordinates `(sx, sy)` inside a placed page.
pub fn page_pt_to_screen(
    p: &Placed,
    crop: Rect,
    rot: i32,
    pane_px: [i32; 4],
    k: f32,
    ux: f64,
    uy: f64,
) -> (f32, f32) {
    let cw = (crop.width()).max(1e-3);
    let ch = (crop.height()).max(1e-3);
    let u = (ux - crop.x0) / cw;
    let v = (uy - crop.y0) / ch;
    let (nx, ny) = match rot.rem_euclid(360) {
        90 => (1.0 - v, 1.0 - u),
        180 => (1.0 - u, v),
        270 => (v, u),
        _ => (u, 1.0 - v),
    };
    let sx = (pane_px[0] as f64 + p.x as f64 + nx * p.w as f64) / k as f64;
    let sy = (pane_px[1] as f64 + p.y as f64 + ny * p.h as f64) / k as f64;
    (sx as f32, sy as f32)
}

/// Convert logical window coordinates `(sx, sy)` to PDF page user-space `(ux, uy)`.
pub fn screen_to_page_pt(
    p: &Placed,
    crop: Rect,
    rot: i32,
    pane_px: [i32; 4],
    k: f32,
    sx: f32,
    sy: f32,
) -> (f64, f64) {
    let nx = (sx as f64 * k as f64 - pane_px[0] as f64 - p.x as f64) / (p.w.max(1) as f64);
    let ny = (sy as f64 * k as f64 - pane_px[1] as f64 - p.y as f64) / (p.h.max(1) as f64);
    let (u, v) = match rot.rem_euclid(360) {
        90 => (1.0 - ny, 1.0 - nx),
        180 => (1.0 - nx, ny),
        270 => (ny, nx),
        _ => (nx, 1.0 - ny),
    };
    (crop.x0 + u * crop.width(), crop.y0 + v * crop.height())
}

pub fn page_rect_to_area(
    p: &Placed,
    crop: Rect,
    rot: i32,
    pane_px: [i32; 4],
    k: f32,
    r: Rect,
) -> Area {
    let (x0, y0) = page_pt_to_screen(p, crop, rot, pane_px, k, r.x0, r.y0);
    let (x1, y1) = page_pt_to_screen(p, crop, rot, pane_px, k, r.x1, r.y1);
    let lx = x0.min(x1);
    let ty = y0.min(y1);
    Area::new(lx, ty, (x0 - x1).abs().max(2.0), (y0 - y1).abs().max(2.0))
}

// ------------------------------------------------------------ Overlay rendering

pub fn rgba_to_pixmap(w: u32, h: u32, rgba: &[u8]) -> Option<Pixmap> {
    let mut pix = Pixmap::new(w, h)?;
    let dst = pix.pixels_mut();
    for (d, s) in dst.iter_mut().zip(rgba.chunks_exact(4)) {
        let a = s[3] as u32;
        let r = (s[0] as u32 * a + 127) / 255;
        let g = (s[1] as u32 * a + 127) / 255;
        let b = (s[2] as u32 * a + 127) / 255;
        *d = PremultipliedColorU8::from_rgba(r as u8, g as u8, b as u8, s[3]).unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
    Some(pix)
}

#[allow(clippy::too_many_arguments)]
pub fn draw_page_annotations(
    p: &mut Painter,
    placed: &Placed,
    crop: Rect,
    rot: i32,
    pane_px: [i32; 4],
    k: f32,
    scale_pt_to_logical: f32,
    annots: &[Annotation],
    selected_idx: Option<usize>,
    draft: Option<&AnnotDraft>,
    tool: AnnotTool,
    draft_color: [f64; 3],
    stroke_width: f64,
) {
    let map = |x: f64, y: f64| page_pt_to_screen(placed, crop, rot, pane_px, k, x, y);
    let map_r = |r: Rect| page_rect_to_area(placed, crop, rot, pane_px, k, r);

    for (idx, ann) in annots.iter().enumerate() {
        draw_one_annotation(p, ann, &map, &map_r, scale_pt_to_logical);
        if selected_idx == Some(idx) {
            let a = map_r(ann.bounds());
            let sel_box = Area::new(a.x - 3.0, a.y - 3.0, a.w + 6.0, a.h + 6.0);
            p.stroke_rect(sel_box, 3.0, 1.5, ACCENT, 0.95);
            // Bottom-right resize handle for resizable boxes/signatures
            if matches!(
                ann,
                Annotation::Signature { .. }
                    | Annotation::RectShape { .. }
                    | Annotation::CircleShape { .. }
                    | Annotation::FreeText { .. }
            ) {
                let h = Area::new(sel_box.x + sel_box.w - 5.0, sel_box.y + sel_box.h - 5.0, 10.0, 10.0);
                p.rect(h, 2.5, ACCENT, 1.0);
                p.stroke_rect(h, 2.5, 1.0, EDGE, 1.0);
            }
        }
    }

    // Live preview of in-progress drag draft
    if let Some(d) = draft {
        match d {
            AnnotDraft::TextMarkup { start, end, .. } => {
                let r = Rect::new(start.0.min(end.0), start.1.min(end.1), start.0.max(end.0), start.1.max(end.1));
                let q = [r.x0, r.y1, r.x1, r.y1, r.x0, r.y0, r.x1, r.y0];
                let preview = match tool {
                    AnnotTool::Underline => Annotation::Underline { quads: vec![q], color: draft_color, note: String::new() },
                    AnnotTool::StrikeOut => Annotation::StrikeOut { quads: vec![q], color: draft_color, note: String::new() },
                    _ => Annotation::Highlight { quads: vec![q], color: draft_color, opacity: 0.40, note: String::new() },
                };
                draw_one_annotation(p, &preview, &map, &map_r, scale_pt_to_logical);
            }
            AnnotDraft::Ink { pts, .. } => {
                let preview = Annotation::Ink {
                    strokes: vec![pts.clone()],
                    color: draft_color,
                    width: stroke_width,
                    opacity: 1.0,
                };
                draw_one_annotation(p, &preview, &map, &map_r, scale_pt_to_logical);
            }
            AnnotDraft::Shape { from, to, .. } => {
                let r = Rect::new(from.0.min(to.0), from.1.min(to.1), from.0.max(to.0), from.1.max(to.1));
                let preview = match tool {
                    AnnotTool::Arrow => Annotation::Arrow { from: *from, to: *to, color: draft_color, width: stroke_width },
                    AnnotTool::Circle => Annotation::CircleShape { rect: r, color: draft_color, width: stroke_width, fill: None },
                    _ => Annotation::RectShape { rect: r, color: draft_color, width: stroke_width, fill: None },
                };
                draw_one_annotation(p, &preview, &map, &map_r, scale_pt_to_logical);
            }
            _ => {}
        }
    }
}

fn draw_one_annotation(
    p: &mut Painter,
    ann: &Annotation,
    map: &dyn Fn(f64, f64) -> (f32, f32),
    map_r: &dyn Fn(Rect) -> Area,
    scale: f32,
) {
    match ann {
        Annotation::Highlight { quads, color, opacity, .. } => {
            let rgb = rgb_from_f64(*color);
            for q in quads {
                let pts = [map(q[0], q[1]), map(q[2], q[3]), map(q[6], q[7]), map(q[4], q[5])];
                p.fill_poly(&pts, rgb, (*opacity as f32).clamp(0.15, 0.55));
            }
        }
        Annotation::Underline { quads, color, .. } => {
            let rgb = rgb_from_f64(*color);
            for q in quads {
                let (ax, ay) = map(q[0], q[1]);
                let (bx, by) = map(q[2], q[3]);
                let (cx, cy) = map(q[4], q[5]);
                let (dx, dy) = map(q[6], q[7]);
                let h = (ax - cx).hypot(ay - cy);
                let p0 = (cx + (ax - cx) * 0.08, cy + (ay - cy) * 0.08);
                let p1 = (dx + (bx - dx) * 0.08, dy + (by - dy) * 0.08);
                p.polyline(&[p0, p1], (h * 0.10).clamp(1.2, 3.2), rgb, 0.95);
            }
        }
        Annotation::StrikeOut { quads, color, .. } => {
            let rgb = rgb_from_f64(*color);
            for q in quads {
                let (ax, ay) = map(q[0], q[1]);
                let (bx, by) = map(q[2], q[3]);
                let (cx, cy) = map(q[4], q[5]);
                let (dx, dy) = map(q[6], q[7]);
                let h = (ax - cx).hypot(ay - cy);
                let p0 = (cx + (ax - cx) * 0.48, cy + (ay - cy) * 0.48);
                let p1 = (dx + (bx - dx) * 0.48, dy + (by - dy) * 0.48);
                p.polyline(&[p0, p1], (h * 0.10).clamp(1.2, 3.2), rgb, 0.95);
            }
        }
        Annotation::StickyNote { color, .. } => {
            let a = map_r(ann.bounds());
            let rgb = rgb_from_f64(*color);
            p.rect(a, 4.0, rgb, 0.96);
            p.stroke_rect(a, 4.0, 1.2, [0x2a, 0x24, 0x1c], 0.85);
            let lx0 = a.x + a.w * 0.22;
            let lx1 = a.x + a.w * 0.78;
            for frac in [0.32, 0.52, 0.72] {
                let y = a.y + a.h * frac;
                let rx = if frac > 0.6 { a.x + a.w * 0.6 } else { lx1 };
                p.polyline(&[(lx0, y), (rx, y)], 1.2, [0x2a, 0x24, 0x1c], 0.8);
            }
        }
        Annotation::FreeText { rect, text, font_size, color } => {
            let a = map_r(*rect);
            let rgb = rgb_from_f64(*color);
            let fs = (*font_size as f32 * scale).clamp(7.0, 72.0);
            let mut y = a.y + fs * 1.05;
            for line in text.split('\n') {
                p.text(line, a.x + 3.0, y, fs, rgb);
                y += fs * 1.25;
                if y > a.y + a.h + fs {
                    break;
                }
            }
        }
        Annotation::Ink { strokes, color, width, opacity } => {
            let rgb = rgb_from_f64(*color);
            let w = (*width as f32 * scale).clamp(1.0, 18.0);
            for st in strokes {
                if st.len() < 2 {
                    continue;
                }
                let pts: Vec<(f32, f32)> = st.iter().map(|&(x, y)| map(x, y)).collect();
                p.polyline(&pts, w, rgb, *opacity as f32);
            }
        }
        Annotation::Arrow { from, to, color, width } => {
            let rgb = rgb_from_f64(*color);
            let w = (*width as f32 * scale).clamp(1.2, 16.0);
            let p0 = map(from.0, from.1);
            let p1 = map(to.0, to.1);
            let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
            let len = dx.hypot(dy);
            if len > 1.5 {
                let (ux, uy) = (dx / len, dy / len);
                let hl = (w * 5.0).clamp(8.0, len * 0.45);
                let hw = hl * 0.52;
                let base = (p1.0 - ux * hl, p1.1 - uy * hl);
                let (px, py) = (-uy * hw, ux * hw);
                p.polyline(&[p0, base], w, rgb, 0.98);
                p.fill_poly(&[p1, (base.0 + px, base.1 + py), (base.0 - px, base.1 - py)], rgb, 0.98);
            }
        }
        Annotation::RectShape { rect, color, width, fill } => {
            let a = map_r(*rect);
            let w = (*width as f32 * scale).clamp(1.0, 16.0);
            if let Some(fc) = fill {
                p.rect(a, 0.0, rgb_from_f64(*fc), 0.35);
            }
            p.stroke_rect(a, 0.0, w, rgb_from_f64(*color), 0.96);
        }
        Annotation::CircleShape { rect, color, width, fill } => {
            let a = map_r(*rect);
            let w = (*width as f32 * scale).clamp(1.0, 16.0);
            if let Some(fc) = fill {
                p.fill_ellipse(a, rgb_from_f64(*fc), 0.35);
            }
            p.stroke_ellipse(a, w, rgb_from_f64(*color), 0.96);
        }
        Annotation::Signature { rect, strokes, image_rgba, color, stroke_width, .. } => {
            let a = map_r(*rect);
            if let Some((iw, ih, rgba)) = image_rgba {
                if let Some(pix) = rgba_to_pixmap(*iw, *ih, rgba) {
                    p.draw_pixmap(&pix, a);
                }
            }
            let rgb = rgb_from_f64(*color);
            let w = (*stroke_width as f32 * scale).clamp(1.1, 14.0);
            for st in strokes {
                if st.len() < 2 {
                    continue;
                }
                let pts: Vec<(f32, f32)> = st
                    .iter()
                    .map(|&(nx, ny)| (a.x + nx as f32 * a.w, a.y + ny as f32 * a.h))
                    .collect();
                p.polyline(&pts, w, rgb, 0.98);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_page_forms(
    p: &mut Painter,
    page: usize,
    placed: &Placed,
    crop: Rect,
    rot: i32,
    pane_px: [i32; 4],
    k: f32,
    fields: &[FormField],
    values: &HashMap<(usize, usize), FormValue>,
    active_form: Option<&ActiveFormEdit>,
    pointer: Option<(f32, f32)>,
) {
    for f in fields {
        let a = page_rect_to_area(placed, crop, rot, pane_px, k, f.rect);
        let hovered = pointer.is_some_and(|(mx, my)| a.has(mx, my));
        let is_active = match active_form {
            Some(ActiveFormEdit::Text { page: fp, annot_index, .. })
            | Some(ActiveFormEdit::Choice { page: fp, annot_index, .. }) => *fp == page && *annot_index == f.annot_index,
            None => false,
        };
        let modified = values.get(&(page, f.annot_index));

        // Subtle interactive form tint so fillable fields feel discoverable without clutter
        if is_active {
            p.rect(a, 2.0, [0xff, 0xff, 0xff], 0.96);
            p.stroke_rect(a, 2.0, 1.6, ACCENT, 0.98);
        } else if modified.is_some() {
            p.rect(a, 1.5, [0xfc, 0xfd, 0xff], 0.96);
            p.stroke_rect(a, 1.5, 1.0, [0x4a, 0x86, 0xd8], if hovered { 0.85 } else { 0.35 });
        } else if hovered && !f.read_only {
            p.rect(a, 2.0, [0x4a, 0x86, 0xd8], 0.14);
            p.stroke_rect(a, 2.0, 1.2, [0x4a, 0x86, 0xd8], 0.65);
        }

        // Render live edited or active value over the widget rect
        if let Some(ActiveFormEdit::Text { page: fp, annot_index, text, multiline }) = active_form {
            if *fp == page && *annot_index == f.annot_index {
                let fs = (a.h * 0.62).clamp(9.0, 15.0);
                let y = if *multiline { a.y + fs * 1.15 } else { a.y + (a.h + fs * 0.72) * 0.5 };
                let shown = format!("{text}|");
                let elided = p.fonts.elide(&shown, fs, (a.w - 6.0).max(16.0));
                p.text(&elided, a.x + 3.0, y, fs, [0x12, 0x13, 0x16]);
                continue;
            }
        }
        if let Some(ActiveFormEdit::Choice { page: fp, annot_index, selected, .. }) = active_form {
            if *fp == page && *annot_index == f.annot_index {
                let fs = (a.h * 0.62).clamp(9.0, 15.0);
                let y = a.y + (a.h + fs * 0.72) * 0.5;
                let elided = p.fonts.elide(selected, fs, (a.w - 6.0).max(16.0));
                p.text(&elided, a.x + 3.0, y, fs, [0x12, 0x13, 0x16]);
                continue;
            }
        }
        if let Some(val) = modified {
            match val {
                FormValue::Text(t) | FormValue::Choice(t) => {
                    let fs = (a.h * 0.62).clamp(9.0, 15.0);
                    let y = a.y + (a.h + fs * 0.72) * 0.5;
                    let elided = p.fonts.elide(t, fs, (a.w - 6.0).max(16.0));
                    p.text(&elided, a.x + 3.0, y, fs, [0x12, 0x13, 0x16]);
                }
                FormValue::CheckBox { checked, .. } => {
                    p.stroke_rect(a, 2.0, 1.1, [0x30, 0x34, 0x3e], 0.85);
                    if *checked {
                        p.check(a, [0x12, 0x15, 0x1c]);
                    }
                }
                FormValue::Radio { selected, .. } => {
                    p.stroke_ellipse(a, 1.2, [0x30, 0x34, 0x3e], 0.85);
                    if *selected {
                        let pad = a.w.min(a.h) * 0.26;
                        p.fill_ellipse(
                            Area::new(a.x + pad, a.y + pad, (a.w - pad * 2.0).max(2.0), (a.h - pad * 2.0).max(2.0)),
                            [0x12, 0x15, 0x1c],
                            0.95,
                        );
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------ Floating Toolbar

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolbarHit {
    Tool(AnnotTool),
    Color(usize),
    Undo,
    Delete,
    Close,
}

pub fn toolbar_rect(win_w: f32, win_h: f32) -> Area {
    let w = (win_w - 28.0).clamp(420.0, 690.0);
    let h = 44.0;
    Area::new(((win_w - w) * 0.5).max(14.0), (win_h - h - 18.0).max(52.0), w, h)
}

pub fn toolbar_items(win_w: f32, win_h: f32) -> (Area, Vec<(ToolbarHit, Area)>) {
    let bar = toolbar_rect(win_w, win_h);
    let mut items = Vec::new();
    let mut x = bar.x + 8.0;
    let y = bar.y + 6.0;
    let bh = bar.h - 12.0;

    // 11 compact tool pills
    let tool_w = ((bar.w - 196.0) / AnnotTool::ALL.len() as f32).clamp(28.0, 42.0);
    for t in AnnotTool::ALL {
        items.push((ToolbarHit::Tool(t), Area::new(x, y, tool_w, bh)));
        x += tool_w + 2.0;
    }

    // Divider gap + 5 color dots
    x += 8.0;
    for i in 0..ANNOT_COLORS.len() {
        items.push((ToolbarHit::Color(i), Area::new(x, y + 6.0, 20.0, 20.0)));
        x += 22.0;
    }

    // Right actions: Delete (if selected), Undo, Close
    let rx = bar.x + bar.w - 8.0;
    items.push((ToolbarHit::Close, Area::new(rx - 26.0, y, 26.0, bh)));
    items.push((ToolbarHit::Undo, Area::new(rx - 56.0, y, 26.0, bh)));
    items.push((ToolbarHit::Delete, Area::new(rx - 86.0, y, 26.0, bh)));
    (bar, items)
}

pub fn toolbar_hit(win_w: f32, win_h: f32, mx: f32, my: f32) -> Option<ToolbarHit> {
    let (bar, items) = toolbar_items(win_w, win_h);
    if !bar.has(mx, my) {
        return None;
    }
    items.into_iter().find(|(_, a)| a.has(mx, my)).map(|(h, _)| h)
}

pub fn draw_toolbar(p: &mut Painter, win_w: f32, win_h: f32, st: &AnnotState, hover: Option<ToolbarHit>) {
    let (bar, items) = toolbar_items(win_w, win_h);
    p.rect(Area::new(bar.x, bar.y + 3.0, bar.w, bar.h), 12.0, EDGE, 0.55);
    p.rect(bar, 11.0, BAR, 0.97);
    p.stroke_rect(bar, 11.0, 1.0, RAISED, 0.95);

    for (hit, a) in items {
        let is_hover = hover == Some(hit);
        match hit {
            ToolbarHit::Tool(t) => {
                let active = st.tool == t;
                if active {
                    p.rect(a, 6.0, ACCENT, 0.22);
                    p.stroke_rect(a, 6.0, 1.1, ACCENT, 0.90);
                } else if is_hover {
                    p.rect(a, 6.0, RAISED, 0.95);
                }
                let fg = if active { ACCENT } else if is_hover { TEXT } else { DIM };
                p.label(t.short(), a, 11.2, fg);
            }
            ToolbarHit::Color(ci) => {
                let rgb = ANNOT_COLORS[ci].1;
                let dot = Area::new(a.x + 3.0, a.y + 3.0, a.w - 6.0, a.h - 6.0);
                p.fill_ellipse(dot, rgb, 1.0);
                if st.color_idx == ci {
                    p.stroke_ellipse(Area::new(a.x + 1.0, a.y + 1.0, a.w - 2.0, a.h - 2.0), 1.6, TEXT, 0.95);
                } else if is_hover {
                    p.stroke_ellipse(Area::new(a.x + 1.5, a.y + 1.5, a.w - 3.0, a.h - 3.0), 1.2, DIM, 0.9);
                }
            }
            ToolbarHit::Delete => {
                let enabled = st.selected.is_some();
                if is_hover && enabled {
                    p.rect(a, 6.0, RAISED, 0.95);
                }
                p.icon(crate::paint::Icon::Trash, a, if enabled { [0xf0, 0x7a, 0x6a] } else { [0x55, 0x56, 0x5c] });
            }
            ToolbarHit::Undo => {
                let enabled = !st.undo.is_empty();
                if is_hover && enabled {
                    p.rect(a, 6.0, RAISED, 0.95);
                }
                p.icon(crate::paint::Icon::RotateLeft, a, if enabled { TEXT } else { [0x55, 0x56, 0x5c] });
            }
            ToolbarHit::Close => {
                if is_hover {
                    p.rect(a, 6.0, RAISED, 0.95);
                }
                p.icon(crate::paint::Icon::Close, a, if is_hover { TEXT } else { DIM });
            }
        }
    }

    // Subtle hover tooltip right above the floating toolbar
    if let Some(h) = hover {
        let tip = match h {
            ToolbarHit::Tool(t) => t.tip(),
            ToolbarHit::Color(ci) => ANNOT_COLORS[ci].2,
            ToolbarHit::Delete => "Delete selected  Del",
            ToolbarHit::Undo => "Undo  Ctrl+Z",
            ToolbarHit::Close => "Close Annotate  Esc",
        };
        let tw = p.fonts.width(tip, 11.8) + 16.0;
        let tx = (bar.x + (bar.w - tw) * 0.5).clamp(8.0, (win_w - tw - 8.0).max(8.0));
        let ta = Area::new(tx, bar.y - 30.0, tw, 24.0);
        p.rect(ta, 6.0, BAR, 0.96);
        p.stroke_rect(ta, 6.0, 1.0, RAISED, 0.9);
        p.label(tip, ta, 11.8, TEXT);
    }
}

// ------------------------------------------------------------ Note & Dropdown Popups

pub fn draw_note_popup(p: &mut Painter, anchor: (f32, f32), win_w: f32, win_h: f32, title: &str, text: &str, editable: bool) -> Area {
    let w = 270.0f32.min((win_w - 24.0).max(160.0));
    let h = 132.0f32;
    let x = (anchor.0 + 14.0).clamp(12.0, (win_w - w - 12.0).max(12.0));
    let y = (anchor.1 - 12.0).clamp(52.0, (win_h - h - 72.0).max(52.0));
    let card = Area::new(x, y, w, h);
    p.rect(Area::new(x, y + 3.0, w, h), 9.0, EDGE, 0.55);
    p.rect(card, 9.0, BAR, 0.98);
    p.stroke_rect(card, 9.0, 1.1, ACCENT, 0.80);

    p.text_styled(Style::Bold, title, x + 12.0, y + 21.0, 12.2, ACCENT);
    let hint = if editable { "Enter: save  •  Esc: close" } else { "Click outside to close" };
    let hw = p.fonts.width(hint, 10.2);
    p.text(hint, x + w - hw - 10.0, y + 20.0, 10.2, DIM);
    p.rect(Area::new(x + 10.0, y + 29.0, w - 20.0, 1.0), 0.0, RAISED, 0.85);

    let box_a = Area::new(x + 10.0, y + 36.0, w - 20.0, h - 46.0);
    p.rect(box_a, 6.0, CANVAS, 0.95);
    let body = if editable { format!("{text}|") } else { text.to_string() };
    let mut cy = box_a.y + 18.0;
    let max_chars = ((box_a.w - 16.0) / 7.2) as usize;
    for raw_line in body.split('\n') {
        let mut s = raw_line;
        loop {
            if s.is_empty() {
                break;
            }
            let take = s.char_indices().nth(max_chars.max(12)).map_or(s.len(), |(i, _)| i);
            p.text(&s[..take], box_a.x + 8.0, cy, 12.5, TEXT);
            cy += 17.0;
            if cy > box_a.y + box_a.h - 4.0 {
                break;
            }
            s = &s[take..];
        }
        if cy > box_a.y + box_a.h - 4.0 {
            break;
        }
    }
    card
}

pub fn choice_dropdown_rect(field_area: Area, opt_count: usize, win_w: f32, win_h: f32) -> Area {
    let row_h = 26.0;
    let shown = opt_count.clamp(1, 8);
    let w = field_area.w.clamp(140.0, 280.0);
    let h = shown as f32 * row_h + 8.0;
    let x = field_area.x.clamp(8.0, (win_w - w - 8.0).max(8.0));
    let y = if field_area.y + field_area.h + h + 12.0 <= win_h {
        field_area.y + field_area.h + 3.0
    } else {
        (field_area.y - h - 3.0).max(48.0)
    };
    Area::new(x, y, w, h)
}

pub fn draw_choice_dropdown(
    p: &mut Painter,
    field_area: Area,
    options: &[String],
    selected: &str,
    pointer: Option<(f32, f32)>,
    win_w: f32,
    win_h: f32,
) -> Area {
    let menu = choice_dropdown_rect(field_area, options.len(), win_w, win_h);
    p.rect(Area::new(menu.x, menu.y + 3.0, menu.w, menu.h), 8.0, EDGE, 0.55);
    p.rect(menu, 8.0, BAR, 0.98);
    p.stroke_rect(menu, 8.0, 1.1, RAISED, 0.95);
    for (i, opt) in options.iter().take(8).enumerate() {
        let ra = Area::new(menu.x + 4.0, menu.y + 4.0 + i as f32 * 26.0, menu.w - 8.0, 26.0);
        let hov = pointer.is_some_and(|(mx, my)| ra.has(mx, my));
        let is_sel = opt == selected;
        if hov {
            p.rect(ra, 5.0, RAISED, 1.0);
        } else if is_sel {
            p.rect(ra, 5.0, ACCENT, 0.16);
        }
        let elided = p.fonts.elide(opt, 12.5, ra.w - 14.0);
        p.text(&elided, ra.x + 8.0, ra.y + 17.5, 12.5, if is_sel { ACCENT } else { TEXT });
    }
    menu
}

// ------------------------------------------------------------ Signature Pad Modal

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignPadHit {
    Canvas,
    Clear,
    Import,
    FlattenToggle,
    SaveAndPlace,
    Cancel,
    SavedSlot(usize),
    DeleteSaved(usize),
    Color(usize),
}

pub fn sign_pad_layout(win_w: f32, win_h: f32) -> (Area, Area, Vec<(SignPadHit, Area)>) {
    let mw = 520.0f32.min((win_w - 32.0).max(320.0));
    let mh = 368.0f32.min((win_h - 64.0).max(280.0));
    let card = Area::new((win_w - mw) * 0.5, (win_h - mh) * 0.5, mw, mh);
    let canvas = Area::new(card.x + 18.0, card.y + 48.0, card.w - 36.0, 152.0);
    let mut hits = vec![(SignPadHit::Canvas, canvas)];

    // Color swatches + Clear / Import row below canvas
    let ry = canvas.y + canvas.h + 10.0;
    for (idx, ci) in [4usize, 1, 3].into_iter().enumerate() {
        hits.push((SignPadHit::Color(ci), Area::new(card.x + 18.0 + idx as f32 * 24.0, ry + 3.0, 20.0, 20.0)));
    }
    hits.push((SignPadHit::Clear, Area::new(card.x + card.w - 190.0, ry, 72.0, 26.0)));
    hits.push((SignPadHit::Import, Area::new(card.x + card.w - 110.0, ry, 92.0, 26.0)));

    // Saved signatures strip (up to 4 visible slots)
    let sy = ry + 38.0;
    let slot_w = (card.w - 36.0 - 24.0) / 4.0;
    for i in 0..4 {
        let sx = card.x + 18.0 + i as f32 * (slot_w + 8.0);
        hits.push((SignPadHit::SavedSlot(i), Area::new(sx, sy, slot_w, 46.0)));
        hits.push((SignPadHit::DeleteSaved(i), Area::new(sx + slot_w - 18.0, sy + 2.0, 16.0, 16.0)));
    }

    // Footer: Flatten checkbox + Cancel + Place Signature
    let fy = card.y + card.h - 42.0;
    hits.push((SignPadHit::FlattenToggle, Area::new(card.x + 18.0, fy + 4.0, 190.0, 24.0)));
    hits.push((SignPadHit::Cancel, Area::new(card.x + card.w - 208.0, fy, 74.0, 30.0)));
    hits.push((SignPadHit::SaveAndPlace, Area::new(card.x + card.w - 126.0, fy, 108.0, 30.0)));
    (card, canvas, hits)
}

pub fn sign_pad_hit(win_w: f32, win_h: f32, mx: f32, my: f32, saved_len: usize) -> Option<SignPadHit> {
    let (_, _, hits) = sign_pad_layout(win_w, win_h);
    // Check delete buttons before slot rects
    for (h, a) in &hits {
        if let SignPadHit::DeleteSaved(i) = *h {
            if i < saved_len && a.has(mx, my) {
                return Some(*h);
            }
        }
    }
    for (h, a) in hits {
        if let SignPadHit::SavedSlot(i) = h {
            if i >= saved_len {
                continue;
            }
        }
        if matches!(h, SignPadHit::DeleteSaved(_)) {
            continue;
        }
        if a.has(mx, my) {
            return Some(h);
        }
    }
    None
}

pub fn draw_sign_pad(
    p: &mut Painter,
    win_w: f32,
    win_h: f32,
    pad: &SignPadState,
    saved: &[SavedSignature],
    pointer: Option<(f32, f32)>,
) {
    let (card, canvas, hits) = sign_pad_layout(win_w, win_h);
    p.rect(Area::new(0.0, 0.0, win_w, win_h), 0.0, EDGE, 0.58);
    p.rect(Area::new(card.x, card.y + 4.0, card.w, card.h), 12.0, EDGE, 0.65);
    p.rect(card, 12.0, BAR, 0.99);
    p.stroke_rect(card, 12.0, 1.0, RAISED, 1.0);

    p.text_styled(Style::Bold, "Sign PDF", card.x + 18.0, card.y + 29.0, 15.0, TEXT);
    p.text("Draw below, import PNG/SVG, or pick a saved signature", card.x + 92.0, card.y + 29.0, 11.8, DIM);

    // Drawing canvas (crisp off-white paper)
    p.rect(canvas, 8.0, [0xf8, 0xf8, 0xf6], 1.0);
    p.stroke_rect(canvas, 8.0, 1.0, RAISED, 0.9);
    // Subtle signature baseline rule
    let base_y = canvas.y + canvas.h * 0.78;
    p.polyline(&[(canvas.x + 24.0, base_y), (canvas.x + canvas.w - 24.0, base_y)], 1.0, [0xc8, 0xc9, 0xce], 0.8);

    if let Some((_, _, _, ref pix)) = pad.imported {
        let inset = Area::new(canvas.x + 12.0, canvas.y + 8.0, canvas.w - 24.0, canvas.h - 16.0);
        p.draw_pixmap(pix, inset);
    }
    let ink_rgb = ANNOT_COLORS[pad.color_idx.min(ANNOT_COLORS.len() - 1)].1;
    for st in &pad.strokes {
        if st.len() < 2 {
            continue;
        }
        let pts: Vec<(f32, f32)> = st
            .iter()
            .map(|&(nx, ny)| (canvas.x + nx as f32 * canvas.w, canvas.y + ny as f32 * canvas.h))
            .collect();
        p.polyline(&pts, 2.4, ink_rgb, 0.98);
    }
    if pad.strokes.is_empty() && pad.imported.is_none() {
        p.label("Draw your signature here", canvas, 13.0, [0x90, 0x92, 0x9a]);
    }

    for (h, a) in hits {
        let hov = pointer.is_some_and(|(mx, my)| a.has(mx, my));
        match h {
            SignPadHit::Canvas => {}
            SignPadHit::Color(ci) => {
                p.fill_ellipse(Area::new(a.x + 3.0, a.y + 3.0, a.w - 6.0, a.h - 6.0), ANNOT_COLORS[ci].1, 1.0);
                if pad.color_idx == ci {
                    p.stroke_ellipse(Area::new(a.x + 1.0, a.y + 1.0, a.w - 2.0, a.h - 2.0), 1.6, TEXT, 0.95);
                }
            }
            SignPadHit::Clear => {
                p.rect(a, 6.0, if hov { RAISED } else { CANVAS }, 1.0);
                p.label("Clear", a, 12.0, TEXT);
            }
            SignPadHit::Import => {
                p.rect(a, 6.0, if hov { RAISED } else { CANVAS }, 1.0);
                p.label("Import…", a, 12.0, TEXT);
            }
            SignPadHit::SavedSlot(i) => {
                if let Some(sig) = saved.get(i) {
                    let sel = pad.selected_saved == Some(i);
                    p.rect(a, 6.0, [0xf2, 0xf2, 0xef], 1.0);
                    p.stroke_rect(a, 6.0, if sel { 2.0 } else { 1.0 }, if sel { ACCENT } else { RAISED }, 1.0);
                    if let Some(pix) = &sig.pixmap {
                        p.draw_pixmap(pix, Area::new(a.x + 4.0, a.y + 4.0, a.w - 8.0, a.h - 8.0));
                    }
                    let rgb = rgb_from_f64(sig.color);
                    for st in &sig.strokes {
                        if st.len() < 2 {
                            continue;
                        }
                        let pts: Vec<(f32, f32)> = st
                            .iter()
                            .map(|&(nx, ny)| (a.x + 4.0 + nx as f32 * (a.w - 8.0), a.y + 4.0 + ny as f32 * (a.h - 8.0)))
                            .collect();
                        p.polyline(&pts, 1.4, rgb, 0.95);
                    }
                } else {
                    p.rect(a, 6.0, CANVAS, 0.55);
                    p.stroke_rect(a, 6.0, 1.0, RAISED, 0.5);
                }
            }
            SignPadHit::DeleteSaved(i) => {
                if i < saved.len() {
                    p.rect(a, 4.0, if hov { [0xc4, 0x45, 0x40] } else { BAR }, 0.88);
                    p.label("×", a, 11.5, TEXT);
                }
            }
            SignPadHit::FlattenToggle => {
                let cbox = Area::new(a.x, a.y + 5.0, 14.0, 14.0);
                if pad.flatten {
                    p.rect(cbox, 3.5, ACCENT, 1.0);
                    p.check(cbox, EDGE);
                } else {
                    p.rect(cbox, 3.5, CANVAS, 1.0);
                    p.stroke_rect(cbox, 3.5, 1.2, DIM, 0.9);
                }
                p.text("Flatten into page content", a.x + 21.0, a.y + 16.5, 12.2, TEXT);
            }
            SignPadHit::Cancel => {
                p.rect(a, 6.0, if hov { RAISED } else { CANVAS }, 1.0);
                p.label("Cancel", a, 12.5, TEXT);
            }
            SignPadHit::SaveAndPlace => {
                let ready = !pad.strokes.is_empty() || pad.imported.is_some() || pad.selected_saved.is_some();
                p.rect(a, 6.0, if ready { ACCENT } else { RAISED }, if hov && ready { 1.0 } else { 0.88 });
                p.label("Place", a, 12.5, if ready { EDGE } else { DIM });
            }
        }
    }
}

// ------------------------------------------------------------ Signature Vault (Disk)

fn sig_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("corpeti").join("signatures");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn load_saved_signatures() -> Vec<SavedSignature> {
    let dir = sig_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut paths: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    let mut out = Vec::new();
    for p in paths {
        let Some(ext) = p.extension().and_then(|e| e.to_str()) else { continue };
        let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("sig").to_string();
        if ext == "sig" {
            if let Ok(txt) = std::fs::read_to_string(&p) {
                let mut color = [0.10, 0.14, 0.28];
                let mut strokes = Vec::new();
                for line in txt.lines() {
                    if let Some(rest) = line.strip_prefix("C ") {
                        let nums: Vec<f64> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                        if nums.len() == 3 {
                            color = [nums[0], nums[1], nums[2]];
                        }
                    } else if let Some(rest) = line.strip_prefix("S ") {
                        let mut pts = Vec::new();
                        for pair in rest.split_whitespace() {
                            if let Some((a, b)) = pair.split_once(',') {
                                if let (Ok(x), Ok(y)) = (a.parse::<f64>(), b.parse::<f64>()) {
                                    pts.push((x, y));
                                }
                            }
                        }
                        if pts.len() >= 2 {
                            strokes.push(pts);
                        }
                    }
                }
                if !strokes.is_empty() {
                    out.push(SavedSignature { id, strokes, image_rgba: None, pixmap: None, color });
                }
            }
        } else if ext == "png" {
            if let Ok(bytes) = std::fs::read(&p) {
                if let Some((w, h, rgba)) = decode_png_rgba(&bytes) {
                    let pixmap = rgba_to_pixmap(w, h, &rgba).map(Arc::new);
                    out.push(SavedSignature {
                        id,
                        strokes: Vec::new(),
                        image_rgba: Some((w, h, rgba)),
                        pixmap,
                        color: [0.10, 0.14, 0.28],
                    });
                }
            }
        }
    }
    out
}

pub fn save_signature_to_disk(sig: &SavedSignature) {
    let dir = sig_dir();
    if !sig.strokes.is_empty() {
        let mut s = format!("C {:.4} {:.4} {:.4}\n", sig.color[0], sig.color[1], sig.color[2]);
        for st in &sig.strokes {
            s.push_str("S");
            for &(x, y) in st {
                s.push_str(&format!(" {x:.4},{y:.4}"));
            }
            s.push('\n');
        }
        let _ = std::fs::write(dir.join(format!("{}.sig", sig.id)), s);
    } else if let Some((w, h, rgba)) = &sig.image_rgba {
        let p = dir.join(format!("{}.png", sig.id));
        if let Ok(f) = std::fs::File::create(p) {
            let mut enc = png::Encoder::new(f, *w, *h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            if let Ok(mut writer) = enc.write_header() {
                let _ = writer.write_image_data(rgba);
            }
        }
    }
}

pub fn delete_saved_signature(sig: &SavedSignature) {
    let dir = sig_dir();
    let _ = std::fs::remove_file(dir.join(format!("{}.sig", sig.id)));
    let _ = std::fs::remove_file(dir.join(format!("{}.png", sig.id)));
}

pub fn import_signature_file(path: &Path, fonts: &Fonts) -> Option<(u32, u32, Vec<u8>, Arc<Pixmap>)> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        let (w, h, rgba) = decode_png_rgba(&bytes)?;
        let pix = Arc::new(rgba_to_pixmap(w, h, &rgba)?);
        return Some((w, h, rgba, pix));
    }
    if let Ok(text) = std::str::from_utf8(&bytes) {
        if text.to_ascii_lowercase().contains("<svg") {
            let img = md_media::render_svg(text, fonts)?;
            let w = img.pix.width();
            let h = img.pix.height();
            // Convert premultiplied Pixmap RGBA back to straight RGBA for PDF SMask export
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for p in img.pix.pixels() {
                let a = p.alpha();
                if a == 0 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let r = ((p.red() as u32 * 255) / a as u32).min(255) as u8;
                    let g = ((p.green() as u32 * 255) / a as u32).min(255) as u8;
                    let b = ((p.blue() as u32 * 255) / a as u32).min(255) as u8;
                    rgba.extend_from_slice(&[r, g, b, a]);
                }
            }
            return Some((w, h, rgba, Arc::clone(&img.pix)));
        }
    }
    None
}

fn decode_png_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width, info.height);
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        return None;
    }
    let src = &buf[..info.buffer_size()];
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(src),
        png::ColorType::Rgb => {
            for c in src.chunks_exact(3) {
                rgba.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for c in src.chunks_exact(2) {
                rgba.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in src {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        _ => return None,
    }
    Some((w, h, rgba))
}

/// Convert a PDF `PageText` character selection range into standard PDF bottom-left `QuadPoints`.
pub fn text_boxes_to_quads(boxes: &[[f32; 4]], crop: Rect, rot: i32) -> Vec<[f64; 8]> {
    let (pw, ph) = if rot.rem_euclid(180) == 90 {
        (crop.height(), crop.width())
    } else {
        (crop.width(), crop.height())
    };
    let mut out = Vec::with_capacity(boxes.len());
    for &[l, t, r, b] in boxes {
        // Convert page-display top-left points -> normalized (nx, ny) -> PDF user-space (ux, uy)
        let to_pdf = |dx: f32, dy: f32| -> (f64, f64) {
            let nx = dx as f64 / pw.max(1e-3);
            let ny = dy as f64 / ph.max(1e-3);
            let (u, v) = match rot.rem_euclid(360) {
                90 => (1.0 - ny, 1.0 - nx),
                180 => (1.0 - nx, ny),
                270 => (ny, nx),
                _ => (nx, 1.0 - ny),
            };
            (crop.x0 + u * crop.width(), crop.y0 + v * crop.height())
        };
        let (x0, y1) = to_pdf(l, t);
        let (x1, y1b) = to_pdf(r, t);
        let (x0b, y0) = to_pdf(l, b);
        let (x1b, y0b) = to_pdf(r, b);
        out.push([x0, y1, x1, y1b, x0b, y0, x1b, y0b]);
    }
    out
}
