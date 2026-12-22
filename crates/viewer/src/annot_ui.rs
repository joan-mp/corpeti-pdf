//! Interactive PDF Annotation, AcroForm & Signature UI state, top-bar icon
//! strip, Free-Text contextual styling menu, geometry hit-testing, and local
//! signature vault (`~/.local/share/corpeti/signatures/`).

use crate::md_media;
use crate::paint::{Area, Fonts, Painter, Rgb, Style, ACCENT, BAR, CANVAS, DIM, EDGE, RAISED, TEXT};
use crate::view::Placed;
use corpeti_core::annot::{Annotation, ExistingNote, FormField, FormValue, FreeTextFont};
use corpeti_core::geom::Rect;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tiny_skia::{Pixmap, PremultipliedColorU8};

/// Height of the embedded top annotation sub-bar when Annotate mode is active.
pub const ANNOT_BAR: f32 = 40.0;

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

    pub fn tip(self) -> &'static str {
        match self {
            AnnotTool::Select => "Select / Forms  Esc",
            AnnotTool::Highlight => "Highlight selected text  H",
            AnnotTool::Underline => "Underline selected text  U",
            AnnotTool::StrikeOut => "Strikethrough selected text  S",
            AnnotTool::Note => "Sticky Note  N",
            AnnotTool::FreeText => "Free-Text  T",
            AnnotTool::Ink => "Freehand Pen  P",
            AnnotTool::Arrow => "Arrow (Shift: 45°)  A",
            AnnotTool::Rect => "Rectangle (Shift: Square)  R",
            AnnotTool::Circle => "Circle / Ellipse (Shift: Circle)  O",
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

pub const TEXT_COLORS: [([f64; 3], Rgb, &str); 6] = [
    ([0.10, 0.14, 0.22], [0x1c, 0x24, 0x38], "Ink"),
    ([0.86, 0.22, 0.22], [0xdc, 0x38, 0x38], "Red"),
    ([0.14, 0.46, 0.88], [0x24, 0x75, 0xe0], "Blue"),
    ([0.14, 0.62, 0x38 as f64 / 255.0], [0x24, 0x9e, 0x38], "Green"),
    ([0.85, 0.56, 0.08], [0xd9, 0x8f, 0x14], "Amber"),
    ([0.96, 0.96, 0.96], [0xf5, 0xf5, 0xf5], "White"),
];

pub const TEXT_BG_COLORS: [(Option<[f64; 3]>, Rgb, &str); 5] = [
    (None, [0x2a, 0x2b, 0x30], "Transparent"),
    (Some([1.0, 1.0, 1.0]), [0xff, 0xff, 0xff], "White"),
    (Some([1.0, 0.97, 0.84]), [0xff, 0xf7, 0xd6], "Cream"),
    (Some([0.90, 0.95, 1.0]), [0xe6, 0xf2, 0xff], "Sky"),
    (Some([0.14, 0.16, 0.21]), [0x24, 0x29, 0x36], "Slate"),
];

#[inline]
pub fn rgb_from_f64(c: [f64; 3]) -> Rgb {
    [
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

#[inline]
pub fn freetext_style(font: FreeTextFont) -> Style {
    match font {
        FreeTextFont::Sans => Style::Regular,
        FreeTextFont::Serif => Style::Math,
        FreeTextFont::Mono => Style::Mono,
    }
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
    MoveAnnot { page: usize, index: usize, start: (f64, f64), last: (f64, f64), moved: bool, pushed_undo: bool },
    ResizeRect { page: usize, index: usize, anchor: (f64, f64), orig_size: (f64, f64) },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoteEditKind {
    StickyNote,
    HighlightNote,
    FreeText,
}

/// Reusable inline text buffer with cursor, selection range, word navigation, and clipboard support.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextBuf {
    pub text: String,
    pub cursor: usize,
    pub anchor: usize,
}

impl TextBuf {
    pub fn new(text: String) -> Self {
        let end = text.len();
        Self { text, cursor: end, anchor: end }
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        let a = self.anchor.min(self.text.len());
        let b = self.cursor.min(self.text.len());
        (a != b).then_some((a.min(b), a.max(b)))
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (a, b) = self.selection()?;
        self.text.get(a..b)
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
    }

    pub fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else { return false };
        self.text.replace_range(a..b, "");
        self.cursor = a;
        self.anchor = a;
        true
    }

    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        let pos = self.cursor.min(self.text.len());
        self.text.insert_str(pos, s);
        self.cursor = pos + s.len();
        self.anchor = self.cursor;
    }

    fn prev_char(&self, pos: usize) -> usize {
        self.text[..pos.min(self.text.len())].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn next_char(&self, pos: usize) -> usize {
        let p = pos.min(self.text.len());
        self.text[p..].chars().next().map_or(self.text.len(), |c| p + c.len_utf8())
    }

    fn prev_word(&self, pos: usize) -> usize {
        let s = &self.text[..pos.min(self.text.len())];
        let mut idx = s.len();
        let mut iter = s.char_indices().rev().peekable();
        while let Some(&(i, c)) = iter.peek() {
            if c.is_whitespace() {
                idx = i;
                iter.next();
            } else {
                break;
            }
        }
        while let Some(&(i, c)) = iter.peek() {
            if !c.is_whitespace() {
                idx = i;
                iter.next();
            } else {
                break;
            }
        }
        idx
    }

    fn next_word(&self, pos: usize) -> usize {
        let start = pos.min(self.text.len());
        let s = &self.text[start..];
        let mut off = 0;
        let mut iter = s.char_indices().peekable();
        while let Some(&(_, c)) = iter.peek() {
            if !c.is_whitespace() {
                off += c.len_utf8();
                iter.next();
            } else {
                break;
            }
        }
        while let Some(&(_, c)) = iter.peek() {
            if c.is_whitespace() {
                off += c.len_utf8();
                iter.next();
            } else {
                break;
            }
        }
        start + off
    }

    pub fn backspace(&mut self, by_word: bool) {
        if self.delete_selection() {
            return;
        }
        let pos = self.cursor.min(self.text.len());
        if pos == 0 {
            return;
        }
        let target = if by_word { self.prev_word(pos) } else { self.prev_char(pos) };
        self.text.replace_range(target..pos, "");
        self.cursor = target;
        self.anchor = target;
    }

    pub fn delete_forward(&mut self, by_word: bool) {
        if self.delete_selection() {
            return;
        }
        let pos = self.cursor.min(self.text.len());
        if pos >= self.text.len() {
            return;
        }
        let target = if by_word { self.next_word(pos) } else { self.next_char(pos) };
        self.text.replace_range(pos..target, "");
        self.anchor = pos;
    }

    pub fn move_left(&mut self, shift: bool, by_word: bool) {
        if !shift {
            if let Some((a, _)) = self.selection() {
                self.cursor = a;
                self.anchor = a;
                return;
            }
        }
        self.cursor = if by_word { self.prev_word(self.cursor) } else { self.prev_char(self.cursor) };
        if !shift {
            self.anchor = self.cursor;
        }
    }

    pub fn move_right(&mut self, shift: bool, by_word: bool) {
        if !shift {
            if let Some((_, b)) = self.selection() {
                self.cursor = b;
                self.anchor = b;
                return;
            }
        }
        self.cursor = if by_word { self.next_word(self.cursor) } else { self.next_char(self.cursor) };
        if !shift {
            self.anchor = self.cursor;
        }
    }

    pub fn move_home(&mut self, shift: bool) {
        self.cursor = 0;
        if !shift {
            self.anchor = 0;
        }
    }

    pub fn move_end(&mut self, shift: bool) {
        self.cursor = self.text.len();
        if !shift {
            self.anchor = self.cursor;
        }
    }
}

#[derive(Clone)]
pub struct ActiveNoteEdit {
    pub page: usize,
    pub index: usize,
    pub buf: TextBuf,
    pub kind: NoteEditKind,
}

#[derive(Clone)]
pub enum ActiveFormEdit {
    Text { page: usize, annot_index: usize, buf: TextBuf, multiline: bool },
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
    /// Defaults for newly created Free-Text annotations.
    pub text_font: FreeTextFont,
    pub text_size: f64,
    pub text_color: [f64; 3],
    pub text_bg: Option<[f64; 3]>,
    /// User-added annotations keyed by virtual page index.
    pub per_page: HashMap<usize, Vec<Annotation>>,
    /// Currently selected annotation `(page, index)` for move/resize/delete/contextual edit.
    pub selected: Option<(usize, usize)>,
    pub draft: Option<AnnotDraft>,
    /// Inline editor for a Sticky Note popup, Highlight Note popup, or FreeText box.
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
            text_font: FreeTextFont::Sans,
            text_size: 13.0,
            text_color: TEXT_COLORS[0].0,
            text_bg: None,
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
                            *text = ed.buf.text;
                        }
                        Annotation::Highlight { note, .. } => {
                            *note = ed.buf.text;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    pub fn commit_form_edit(&mut self) {
        if let Some(ActiveFormEdit::Text { page, annot_index, buf, .. }) = self.active_form.take() {
            self.push_undo();
            self.form_values.insert((page, annot_index), FormValue::Text(buf.text));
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

    /// Return `(page, index)` if the currently selected or edited annotation is a `FreeText`.
    pub fn active_freetext_target(&self) -> Option<(usize, usize)> {
        if let Some(ed) = &self.note_edit {
            if ed.kind == NoteEditKind::FreeText {
                return Some((ed.page, ed.index));
            }
        }
        let (p, i) = self.selected?;
        matches!(self.per_page.get(&p)?.get(i)?, Annotation::FreeText { .. }).then_some((p, i))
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

// ------------------------------------------------------------ True Geometry Hit-Testing

fn dist_pt_to_seg(pt: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (vx, vy) = (b.0 - a.0, b.1 - a.1);
    let len2 = vx * vx + vy * vy;
    if len2 <= 1e-9 {
        return (pt.0 - a.0).hypot(pt.1 - a.1);
    }
    let t = (((pt.0 - a.0) * vx + (pt.1 - a.1) * vy) / len2).clamp(0.0, 1.0);
    let (px, py) = (a.0 + vx * t, a.1 + vy * t);
    (pt.0 - px).hypot(pt.1 - py)
}

/// Accurate geometry hit-testing in PDF page user-space so freehand `Ink` drawings,
/// `Arrow` shafts, hollow `Rect`/`Circle` borders, and `Highlight` quads can always
/// be selected cleanly without overlapping bounding boxes blocking clicks.
pub fn hit_test_annotation(ann: &Annotation, pt: (f64, f64), tol_pt: f64) -> bool {
    let tol = tol_pt.max(6.0);
    match ann {
        Annotation::Highlight { quads, .. }
        | Annotation::Underline { quads, .. }
        | Annotation::StrikeOut { quads, .. } => quads.iter().any(|q| {
            let x0 = q[0].min(q[2]).min(q[4]).min(q[6]) - 3.0;
            let x1 = q[0].max(q[2]).max(q[4]).max(q[6]) + 3.0;
            let y0 = q[1].min(q[3]).min(q[5]).min(q[7]) - 3.0;
            let y1 = q[1].max(q[3]).max(q[5]).max(q[7]) + 3.0;
            pt.0 >= x0 && pt.0 <= x1 && pt.1 >= y0 && pt.1 <= y1
        }),
        Annotation::StickyNote { .. } | Annotation::FreeText { .. } | Annotation::Signature { .. } => {
            let b = ann.bounds();
            pt.0 >= b.x0 - 4.0 && pt.0 <= b.x1 + 4.0 && pt.1 >= b.y0 - 4.0 && pt.1 <= b.y1 + 4.0
        }
        Annotation::Ink { strokes, width, .. } => {
            let r = (width * 0.5 + tol).max(9.0);
            for st in strokes {
                if st.len() == 1 {
                    if (pt.0 - st[0].0).hypot(pt.1 - st[0].1) <= r {
                        return true;
                    }
                } else {
                    for seg in st.windows(2) {
                        if dist_pt_to_seg(pt, seg[0], seg[1]) <= r {
                            return true;
                        }
                    }
                }
            }
            false
        }
        Annotation::Arrow { from, to, width, .. } => {
            let r = (width * 0.5 + tol).max(9.0);
            dist_pt_to_seg(pt, *from, *to) <= r
        }
        Annotation::RectShape { rect, width, fill, .. } => {
            let b = Rect::new(rect.x0.min(rect.x1), rect.y0.min(rect.y1), rect.x0.max(rect.x1), rect.y0.max(rect.y1));
            let r = (width * 0.5 + tol).max(8.0);
            if fill.is_some() {
                return pt.0 >= b.x0 - r && pt.0 <= b.x1 + r && pt.1 >= b.y0 - r && pt.1 <= b.y1 + r;
            }
            let edges = [
                ((b.x0, b.y0), (b.x1, b.y0)),
                ((b.x1, b.y0), (b.x1, b.y1)),
                ((b.x1, b.y1), (b.x0, b.y1)),
                ((b.x0, b.y1), (b.x0, b.y0)),
            ];
            edges.iter().any(|&(a, e)| dist_pt_to_seg(pt, a, e) <= r)
        }
        Annotation::CircleShape { rect, width, fill, .. } => {
            let b = Rect::new(rect.x0.min(rect.x1), rect.y0.min(rect.y1), rect.x0.max(rect.x1), rect.y0.max(rect.y1));
            let cx = (b.x0 + b.x1) * 0.5;
            let cy = (b.y0 + b.y1) * 0.5;
            let rx = (b.width() * 0.5).max(1.0);
            let ry = (b.height() * 0.5).max(1.0);
            let dx = (pt.0 - cx) / rx;
            let dy = (pt.1 - cy) / ry;
            let d = dx.hypot(dy);
            if fill.is_some() {
                return d <= 1.0 + tol / rx.min(ry);
            }
            let band = ((width * 0.5 + tol).max(8.0)) / rx.min(ry);
            (d - 1.0).abs() <= band.max(0.12)
        }
    }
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
    editing_freetext: Option<(usize, &TextBuf)>,
    draft: Option<&AnnotDraft>,
    tool: AnnotTool,
    draft_color: [f64; 3],
    stroke_width: f64,
) {
    let map = |x: f64, y: f64| page_pt_to_screen(placed, crop, rot, pane_px, k, x, y);
    let map_r = |r: Rect| page_rect_to_area(placed, crop, rot, pane_px, k, r);

    for (idx, ann) in annots.iter().enumerate() {
        let edit_buf = editing_freetext.filter(|(i, _)| *i == idx).map(|(_, b)| b);
        draw_one_annotation(p, ann, &map, &map_r, scale_pt_to_logical, edit_buf);
        if selected_idx == Some(idx) {
            let a = map_r(ann.bounds());
            let sel_box = Area::new(a.x - 3.0, a.y - 3.0, a.w + 6.0, a.h + 6.0);
            p.stroke_rect(sel_box, 3.0, 1.5, ACCENT, 0.95);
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
                draw_one_annotation(p, &preview, &map, &map_r, scale_pt_to_logical, None);
            }
            AnnotDraft::Ink { pts, .. } => {
                let preview = Annotation::Ink {
                    strokes: vec![pts.clone()],
                    color: draft_color,
                    width: stroke_width,
                    opacity: 1.0,
                };
                draw_one_annotation(p, &preview, &map, &map_r, scale_pt_to_logical, None);
            }
            AnnotDraft::Shape { from, to, .. } => {
                let r = Rect::new(from.0.min(to.0), from.1.min(to.1), from.0.max(to.0), from.1.max(to.1));
                let preview = match tool {
                    AnnotTool::Arrow => Annotation::Arrow { from: *from, to: *to, color: draft_color, width: stroke_width },
                    AnnotTool::Circle => Annotation::CircleShape { rect: r, color: draft_color, width: stroke_width, fill: None },
                    _ => Annotation::RectShape { rect: r, color: draft_color, width: stroke_width, fill: None },
                };
                draw_one_annotation(p, &preview, &map, &map_r, scale_pt_to_logical, None);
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
    edit_buf: Option<&TextBuf>,
) {
    match ann {
        Annotation::Highlight { quads, color, opacity, note } => {
            let rgb = rgb_from_f64(*color);
            for q in quads {
                let pts = [map(q[0], q[1]), map(q[2], q[3]), map(q[6], q[7]), map(q[4], q[5])];
                p.fill_poly(&pts, rgb, (*opacity as f32).clamp(0.15, 0.55));
            }
            // Small crisp note indicator badge when a highlight has an attached comment
            if !note.trim().is_empty() {
                if let Some(q0) = quads.first() {
                    let (rx, ry) = map(q0[2], q0[3]);
                    let badge = Area::new(rx - 5.0, ry - 5.0, 11.0, 11.0);
                    p.rect(badge, 3.0, ACCENT, 0.96);
                    p.stroke_rect(badge, 3.0, 1.0, EDGE, 0.9);
                    p.polyline(
                        &[(badge.x + 2.5, badge.y + 4.0), (badge.x + 8.5, badge.y + 4.0)],
                        1.0,
                        EDGE,
                        0.9,
                    );
                    p.polyline(
                        &[(badge.x + 2.5, badge.y + 7.0), (badge.x + 6.8, badge.y + 7.0)],
                        1.0,
                        EDGE,
                        0.9,
                    );
                }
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
        Annotation::FreeText { rect, text, font_size, color, font, bg_color } => {
            let a = map_r(*rect);
            let is_editing_ft = edit_buf.is_some();
            if let Some(bg) = bg_color {
                p.rect(a, 3.0, rgb_from_f64(*bg), 0.96);
            } else if is_editing_ft {
                p.rect(a, 3.0, [0xff, 0xff, 0xff], 0.40);
            }
            let rgb = rgb_from_f64(*color);
            let style = freetext_style(*font);
            let fs = (*font_size as f32 * scale).clamp(7.0, 72.0);
            let line_h = fs * 1.25;
            let src = edit_buf.map_or(text.as_str(), |b| b.text.as_str());
            let spans = wrap_lines_with_spans(p.fonts, style, src, fs, (a.w - 8.0).max(24.0));
            let sel = edit_buf.and_then(TextBuf::selection);
            let cursor = edit_buf.map(|b| b.cursor);
            let mut y = a.y + fs * 1.08;
            let mut caret_drawn = false;
            for (li, &(s0, s1, line)) in spans.iter().enumerate() {
                if y > a.y + a.h + fs {
                    break;
                }
                if let Some((a0, a1)) = sel {
                    let o0 = a0.max(s0);
                    let o1 = a1.min(s1);
                    if o0 < o1 {
                        let pre = p.fonts.width_styled(style, &src[s0..o0], fs);
                        let sw = p.fonts.width_styled(style, &src[o0..o1], fs).max(4.0);
                        p.rect(Area::new(a.x + 4.0 + pre, y - fs * 0.88, sw, fs * 1.12), 2.0, [0x4a, 0x86, 0xd8], 0.36);
                    }
                }
                p.text_styled(style, line, a.x + 4.0, y, fs, rgb);
                if let Some(c) = cursor {
                    let is_last = li + 1 == spans.len();
                    if !caret_drawn
                        && c >= s0
                        && (c < s1
                            || (c == s1
                                && (is_last
                                    || src.as_bytes().get(c) == Some(&b'\n')
                                    || spans.get(li + 1).is_some_and(|n| n.0 > c))))
                    {
                        let cx = a.x + 4.0 + p.fonts.width_styled(style, &src[s0..c.min(s1)], fs);
                        p.rect(Area::new(cx + 0.5, y - fs * 0.85, 1.5, fs * 1.05), 0.0, ACCENT, 1.0);
                        caret_drawn = true;
                    }
                }
                y += line_h;
            }
            if src.is_empty() && is_editing_ft {
                p.text_styled(style, "Type text…", a.x + 10.0, a.y + fs * 1.08, fs, [0x88, 0x8a, 0x92]);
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
                let max_hl = (len * 0.45).max(1.0);
                let hl = (w * 5.0).max(8.0).min(max_hl);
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

        if let Some(ActiveFormEdit::Text { page: fp, annot_index, buf, multiline }) = active_form {
            if *fp == page && *annot_index == f.annot_index {
                let fs = if *multiline { 12.0f32.min(a.h * 0.35).max(9.0) } else { (a.h * 0.62).clamp(9.0, 15.0) };
                let sel = buf.selection();
                let src = buf.text.as_str();
                if *multiline {
                    let line_h = fs * 1.28;
                    let spans = wrap_lines_with_spans(p.fonts, Style::Regular, src, fs, (a.w - 8.0).max(24.0));
                    let mut y = a.y + fs * 1.15;
                    let mut caret_drawn = false;
                    for (li, &(s0, s1, line)) in spans.iter().enumerate() {
                        if y > a.y + a.h - 2.0 {
                            break;
                        }
                        if let Some((a0, a1)) = sel {
                            let o0 = a0.max(s0);
                            let o1 = a1.min(s1);
                            if o0 < o1 {
                                let pre = p.fonts.width(&src[s0..o0], fs);
                                let sw = p.fonts.width(&src[o0..o1], fs).max(4.0);
                                p.rect(Area::new(a.x + 4.0 + pre, y - fs * 0.88, sw, fs * 1.12), 2.0, [0x4a, 0x86, 0xd8], 0.34);
                            }
                        }
                        p.text(line, a.x + 4.0, y, fs, [0x12, 0x13, 0x16]);
                        let is_last = li + 1 == spans.len();
                        let c = buf.cursor;
                        if !caret_drawn
                            && c >= s0
                            && (c < s1
                                || (c == s1
                                    && (is_last
                                        || src.as_bytes().get(c) == Some(&b'\n')
                                        || spans.get(li + 1).is_some_and(|n| n.0 > c))))
                        {
                            let cx = a.x + 4.0 + p.fonts.width(&src[s0..c.min(s1)], fs);
                            p.rect(Area::new(cx + 0.5, y - fs * 0.85, 1.5, fs * 1.05), 0.0, ACCENT, 1.0);
                            caret_drawn = true;
                        }
                        y += line_h;
                    }
                } else {
                    let y = a.y + (a.h + fs * 0.72) * 0.5;
                    let max_w = (a.w - 8.0).max(16.0);
                    let mut start = 0usize;
                    while start < buf.cursor && p.fonts.width(&src[start..buf.cursor], fs) > max_w {
                        start += src[start..].chars().next().map_or(1, char::len_utf8);
                    }
                    let mut end = start;
                    for (off, ch) in src[start..].char_indices() {
                        if p.fonts.width(&src[start..start + off + ch.len_utf8()], fs) > max_w {
                            break;
                        }
                        end = start + off + ch.len_utf8();
                    }
                    if let Some((a0, a1)) = sel {
                        let o0 = a0.max(start);
                        let o1 = a1.min(end);
                        if o0 < o1 {
                            let pre = p.fonts.width(&src[start..o0], fs);
                            let sw = p.fonts.width(&src[o0..o1], fs).max(4.0);
                            p.rect(Area::new(a.x + 4.0 + pre, y - fs * 0.88, sw, fs * 1.12), 2.0, [0x4a, 0x86, 0xd8], 0.34);
                        }
                    }
                    p.text(&src[start..end], a.x + 4.0, y, fs, [0x12, 0x13, 0x16]);
                    let cx = a.x + 4.0 + p.fonts.width(&src[start..buf.cursor.clamp(start, end)], fs);
                    p.rect(Area::new(cx + 0.5, y - fs * 0.85, 1.5, fs * 1.05), 0.0, ACCENT, 1.0);
                }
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

// ------------------------------------------------------------ Top-Bar Embedded Icon Toolbar

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolbarHit {
    Tool(AnnotTool),
    Color(usize),
    Undo,
    Delete,
    Close,
}

pub fn toolbar_rect(win_w: f32, header_h: f32) -> Area {
    Area::new(0.0, header_h, win_w, ANNOT_BAR)
}

pub fn toolbar_items(win_w: f32, header_h: f32) -> (Area, Vec<(ToolbarHit, Area)>) {
    let bar = toolbar_rect(win_w, header_h);
    let mut items = Vec::new();
    let bh = 30.0;
    let y = bar.y + (bar.h - bh) * 0.5;

    // Centered compact row of 11 icon buttons + 5 color dots + Delete/Undo/Close
    let tool_w = 32.0f32;
    let tools_total = AnnotTool::ALL.len() as f32 * (tool_w + 2.0);
    let colors_total = ANNOT_COLORS.len() as f32 * 22.0;
    let actions_total = 3.0 * 30.0;
    let group_w = tools_total + 16.0 + colors_total + 16.0 + actions_total;
    let mut x = ((win_w - group_w) * 0.5).max(8.0);

    for t in AnnotTool::ALL {
        items.push((ToolbarHit::Tool(t), Area::new(x, y, tool_w, bh)));
        x += tool_w + 2.0;
    }

    x += 14.0;
    for i in 0..ANNOT_COLORS.len() {
        items.push((ToolbarHit::Color(i), Area::new(x, y + 5.0, 20.0, 20.0)));
        x += 22.0;
    }

    x += 14.0;
    items.push((ToolbarHit::Delete, Area::new(x, y, 28.0, bh)));
    x += 30.0;
    items.push((ToolbarHit::Undo, Area::new(x, y, 28.0, bh)));
    x += 30.0;
    items.push((ToolbarHit::Close, Area::new(x, y, 28.0, bh)));
    (bar, items)
}

pub fn toolbar_hit(win_w: f32, header_h: f32, mx: f32, my: f32) -> Option<ToolbarHit> {
    let (bar, items) = toolbar_items(win_w, header_h);
    if !bar.has(mx, my) {
        return None;
    }
    items.into_iter().find(|(_, a)| a.has(mx, my)).map(|(h, _)| h)
}

/// Crisp vector SVG-style icons for every annotation tool (no text words).
fn draw_tool_icon(p: &mut Painter, tool: AnnotTool, a: Area, c: Rgb, swatch: Rgb) {
    let cx = a.x + a.w * 0.5;
    let cy = a.y + a.h * 0.5;
    match tool {
        AnnotTool::Select => {
            // Classic sharp cursor pointer arrow
            let pts = [
                (cx - 4.0, cy - 6.5),
                (cx - 4.0, cy + 5.5),
                (cx - 0.8, cy + 2.5),
                (cx + 1.8, cy + 6.5),
                (cx + 3.6, cy + 5.5),
                (cx + 1.2, cy + 1.6),
                (cx + 5.2, cy + 1.6),
            ];
            p.polyline(&[pts[0], pts[1], pts[2], pts[3], pts[4], pts[5], pts[6], pts[0]], 1.4, c, 1.0);
        }
        AnnotTool::Highlight => {
            // Angled chisel highlighter marker + colored highlight bar underneath
            p.polyline(
                &[
                    (cx - 5.5, cy + 2.0),
                    (cx + 1.5, cy - 5.5),
                    (cx + 5.5, cy - 1.5),
                    (cx - 1.5, cy + 5.5),
                    (cx - 5.5, cy + 2.0),
                ],
                1.4,
                c,
                1.0,
            );
            p.polyline(&[(cx - 6.5, cy + 6.5), (cx + 6.5, cy + 6.5)], 2.6, swatch, 0.95);
        }
        AnnotTool::Underline => {
            // Crisp U glyph vector + underline stroke
            let u_pts = [
                (cx - 4.2, cy - 6.0),
                (cx - 4.2, cy + 0.5),
                (cx - 3.2, cy + 2.8),
                (cx - 1.2, cy + 3.8),
                (cx + 1.2, cy + 3.8),
                (cx + 3.2, cy + 2.8),
                (cx + 4.2, cy + 0.5),
                (cx + 4.2, cy - 6.0),
            ];
            p.polyline(&u_pts, 1.5, c, 1.0);
            p.polyline(&[(cx - 5.8, cy + 6.5), (cx + 5.8, cy + 6.5)], 1.6, swatch, 1.0);
        }
        AnnotTool::StrikeOut => {
            // Crisp S curve + horizontal strikethrough bar
            let s_pts = [
                (cx + 3.8, cy - 4.6),
                (cx + 1.5, cy - 6.0),
                (cx - 1.8, cy - 6.0),
                (cx - 3.8, cy - 4.4),
                (cx - 3.4, cy - 1.8),
                (cx + 3.4, cy + 1.6),
                (cx + 3.8, cy + 4.4),
                (cx + 1.6, cy + 6.0),
                (cx - 1.8, cy + 6.0),
                (cx - 4.0, cy + 4.4),
            ];
            p.polyline(&s_pts, 1.4, c, 1.0);
            p.polyline(&[(cx - 6.8, cy), (cx + 6.8, cy)], 1.6, swatch, 1.0);
        }
        AnnotTool::Note => {
            // Sticky note square with folded bottom-right corner + 2 lines
            p.polyline(
                &[
                    (cx - 5.8, cy - 5.8),
                    (cx + 5.8, cy - 5.8),
                    (cx + 5.8, cy + 2.2),
                    (cx + 2.2, cy + 5.8),
                    (cx - 5.8, cy + 5.8),
                    (cx - 5.8, cy - 5.8),
                ],
                1.4,
                c,
                1.0,
            );
            p.polyline(&[(cx + 2.2, cy + 5.8), (cx + 2.2, cy + 2.2), (cx + 5.8, cy + 2.2)], 1.3, c, 1.0);
            p.polyline(&[(cx - 3.2, cy - 2.0), (cx + 3.2, cy - 2.0)], 1.2, c, 0.85);
            p.polyline(&[(cx - 3.2, cy + 1.0), (cx + 1.0, cy + 1.0)], 1.2, c, 0.85);
        }
        AnnotTool::FreeText => {
            // Crisp vector typography "T"
            p.polyline(&[(cx - 5.5, cy - 4.2), (cx - 5.5, cy - 5.8), (cx + 5.5, cy - 5.8), (cx + 5.5, cy - 4.2)], 1.5, c, 1.0);
            p.polyline(&[(cx, cy - 5.8), (cx, cy + 5.8)], 1.6, c, 1.0);
            p.polyline(&[(cx - 2.8, cy + 5.8), (cx + 2.8, cy + 5.8)], 1.5, c, 1.0);
        }
        AnnotTool::Ink => {
            // Freehand wavy ink curve + pen tip
            let wave = [
                (cx - 6.5, cy + 4.0),
                (cx - 4.0, cy - 2.5),
                (cx - 1.5, cy + 3.5),
                (cx + 1.2, cy - 3.0),
                (cx + 3.8, cy + 2.5),
                (cx + 6.5, cy - 4.0),
            ];
            p.polyline(&wave, 1.7, c, 1.0);
        }
        AnnotTool::Arrow => {
            // Diagonal arrow from bottom-left to top-right
            p.polyline(&[(cx - 5.8, cy + 5.5), (cx + 5.2, cy - 5.2)], 1.6, c, 1.0);
            p.fill_poly(&[(cx + 6.2, cy - 6.2), (cx + 0.6, cy - 5.6), (cx + 5.6, cy - 0.6)], c, 1.0);
        }
        AnnotTool::Rect => {
            p.stroke_rect(Area::new(cx - 6.2, cy - 4.8, 12.4, 9.6), 1.2, 1.5, c, 1.0);
        }
        AnnotTool::Circle => {
            p.stroke_ellipse(Area::new(cx - 6.0, cy - 5.2, 12.0, 10.4), 1.5, c, 1.0);
        }
        AnnotTool::Sign => {
            // Cursive signature flourish + baseline
            let sig = [
                (cx - 6.2, cy + 2.0),
                (cx - 3.6, cy - 4.8),
                (cx - 1.6, cy + 1.6),
                (cx + 0.6, cy - 2.4),
                (cx + 2.4, cy + 1.4),
                (cx + 5.8, cy - 0.6),
            ];
            p.polyline(&sig, 1.5, c, 1.0);
            p.polyline(&[(cx - 6.5, cy + 5.2), (cx + 6.5, cy + 5.2)], 1.2, c, 0.7);
        }
    }
}

pub fn draw_toolbar(p: &mut Painter, win_w: f32, header_h: f32, st: &AnnotState, hover: Option<ToolbarHit>) {
    let (bar, items) = toolbar_items(win_w, header_h);
    p.rect(bar, 0.0, BAR, 1.0);
    p.rect(Area::new(bar.x, bar.y + bar.h - 1.0, bar.w, 1.0), 0.0, EDGE, 1.0);

    // Subtle dividers between Tools | Colors | Actions
    if let (Some((_, last_tool)), Some((_, first_col))) = (
        items.iter().find(|(h, _)| *h == ToolbarHit::Tool(AnnotTool::Sign)),
        items.iter().find(|(h, _)| *h == ToolbarHit::Color(0)),
    ) {
        let dx = (last_tool.x + last_tool.w + first_col.x) * 0.5;
        p.rect(Area::new(dx, bar.y + 9.0, 1.0, bar.h - 18.0), 0.0, RAISED, 0.9);
    }
    if let (Some((_, last_col)), Some((_, del_btn))) = (
        items.iter().find(|(h, _)| *h == ToolbarHit::Color(ANNOT_COLORS.len() - 1)),
        items.iter().find(|(h, _)| *h == ToolbarHit::Delete),
    ) {
        let dx = (last_col.x + last_col.w + del_btn.x) * 0.5;
        p.rect(Area::new(dx, bar.y + 9.0, 1.0, bar.h - 18.0), 0.0, RAISED, 0.9);
    }

    let swatch = ANNOT_COLORS[st.color_idx.min(ANNOT_COLORS.len() - 1)].1;
    let mut hover_area = None;
    for (hit, a) in items {
        let is_hover = hover == Some(hit);
        if is_hover {
            hover_area = Some((hit, a));
        }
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
                draw_tool_icon(p, t, a, fg, swatch);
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

    // Hover tooltip right below the embedded top annotation sub-bar
    if let Some((h, ha)) = hover_area {
        let tip = match h {
            ToolbarHit::Tool(t) => t.tip(),
            ToolbarHit::Color(ci) => ANNOT_COLORS[ci].2,
            ToolbarHit::Delete => "Delete selected  Del",
            ToolbarHit::Undo => "Undo  Ctrl+Z",
            ToolbarHit::Close => "Close Annotate  Esc",
        };
        let tw = p.fonts.width(tip, 11.8) + 16.0;
        let tx = (ha.x + (ha.w - tw) * 0.5).clamp(8.0, (win_w - tw - 8.0).max(8.0));
        let ta = Area::new(tx, bar.y + bar.h + 5.0, tw, 24.0);
        p.rect(ta, 6.0, BAR, 0.97);
        p.stroke_rect(ta, 6.0, 1.0, RAISED, 0.95);
        p.label(tip, ta, 11.8, TEXT);
    }
}

// ------------------------------------------------------------ Contextual Free-Text Styling Menu

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextCtxHit {
    Font(FreeTextFont),
    SizeDown,
    SizeUp,
    TextColor(usize),
    BgColor(usize),
}

pub fn text_ctx_items(
    anchor_box: Area,
    min_y: f32,
    win_w: f32,
    win_h: f32,
) -> (Area, Vec<(TextCtxHit, Area)>) {
    let w = 442.0f32;
    let h = 36.0f32;
    let x = (anchor_box.x + (anchor_box.w - w) * 0.5).clamp(10.0, (win_w - w - 10.0).max(10.0));
    let above = anchor_box.y - h - 10.0;
    let below = anchor_box.y + anchor_box.h + 10.0;
    let y = if above >= min_y + 4.0 {
        above
    } else if below + h <= win_h - 10.0 {
        below
    } else {
        (min_y + 6.0).min((win_h - h - 10.0).max(min_y))
    };
    let bar = Area::new(x, y, w, h);
    let mut items = Vec::new();
    let mut cx = bar.x + 8.0;
    let cy = bar.y + 5.0;
    let bh = 26.0;

    // 3 Font family pills: Sans / Serif / Mono
    for (font, fw) in [(FreeTextFont::Sans, 36.0), (FreeTextFont::Serif, 38.0), (FreeTextFont::Mono, 38.0)] {
        items.push((TextCtxHit::Font(font), Area::new(cx, cy, fw, bh)));
        cx += fw + 2.0;
    }
    cx += 6.0;
    // Size - / +
    items.push((TextCtxHit::SizeDown, Area::new(cx, cy, 22.0, bh)));
    cx += 44.0; // leave 22px in middle for numeric size display
    items.push((TextCtxHit::SizeUp, Area::new(cx, cy, 22.0, bh)));
    cx += 30.0;

    // Text color dots (6)
    for i in 0..TEXT_COLORS.len() {
        items.push((TextCtxHit::TextColor(i), Area::new(cx, cy + 4.0, 18.0, 18.0)));
        cx += 20.0;
    }
    cx += 8.0;

    // Background color chips (5: Transparent + 4 fills)
    for i in 0..TEXT_BG_COLORS.len() {
        items.push((TextCtxHit::BgColor(i), Area::new(cx, cy + 4.0, 18.0, 18.0)));
        cx += 20.0;
    }
    (bar, items)
}

pub fn text_ctx_hit(
    anchor_box: Area,
    min_y: f32,
    win_w: f32,
    win_h: f32,
    mx: f32,
    my: f32,
) -> Option<TextCtxHit> {
    let (bar, items) = text_ctx_items(anchor_box, min_y, win_w, win_h);
    if !bar.has(mx, my) {
        return None;
    }
    items.into_iter().find(|(_, a)| a.has(mx, my)).map(|(h, _)| h)
}

#[allow(clippy::too_many_arguments)]
pub fn draw_text_ctx_menu(
    p: &mut Painter,
    anchor_box: Area,
    min_y: f32,
    win_w: f32,
    win_h: f32,
    font: FreeTextFont,
    font_size: f64,
    color: [f64; 3],
    bg_color: Option<[f64; 3]>,
    pointer: Option<(f32, f32)>,
) {
    let (bar, items) = text_ctx_items(anchor_box, min_y, win_w, win_h);
    p.rect(Area::new(bar.x, bar.y + 3.0, bar.w, bar.h), 9.0, EDGE, 0.55);
    p.rect(bar, 9.0, BAR, 0.98);
    p.stroke_rect(bar, 9.0, 1.1, RAISED, 0.95);

    let close_rgb = |a: [f64; 3], b: [f64; 3]| (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs() < 0.08;

    let mut size_label_x = None;
    for (hit, a) in items {
        let hov = pointer.is_some_and(|(mx, my)| a.has(mx, my));
        match hit {
            TextCtxHit::Font(f) => {
                let active = f == font;
                if active {
                    p.rect(a, 5.0, ACCENT, 0.22);
                    p.stroke_rect(a, 5.0, 1.0, ACCENT, 0.9);
                } else if hov {
                    p.rect(a, 5.0, RAISED, 1.0);
                }
                let (lbl, st) = match f {
                    FreeTextFont::Sans => ("Sans", Style::Regular),
                    FreeTextFont::Serif => ("Serif", Style::Math),
                    FreeTextFont::Mono => ("Mono", Style::Mono),
                };
                let tw = p.fonts.width_styled(st, lbl, 11.2);
                p.text_styled(
                    st,
                    lbl,
                    a.x + (a.w - tw) * 0.5,
                    a.y + a.h * 0.5 + 3.8,
                    11.2,
                    if active { ACCENT } else { TEXT },
                );
            }
            TextCtxHit::SizeDown => {
                size_label_x = Some(a.x + a.w);
                if hov {
                    p.rect(a, 5.0, RAISED, 1.0);
                }
                p.label("−", a, 13.0, TEXT);
            }
            TextCtxHit::SizeUp => {
                if hov {
                    p.rect(a, 5.0, RAISED, 1.0);
                }
                p.label("+", a, 13.0, TEXT);
            }
            TextCtxHit::TextColor(i) => {
                let (c_f64, rgb, _) = TEXT_COLORS[i];
                let active = close_rgb(color, c_f64);
                p.fill_ellipse(Area::new(a.x + 2.5, a.y + 2.5, a.w - 5.0, a.h - 5.0), rgb, 1.0);
                if active {
                    p.stroke_ellipse(Area::new(a.x + 0.5, a.y + 0.5, a.w - 1.0, a.h - 1.0), 1.5, ACCENT, 1.0);
                } else if hov {
                    p.stroke_ellipse(Area::new(a.x + 1.0, a.y + 1.0, a.w - 2.0, a.h - 2.0), 1.1, TEXT, 0.85);
                }
            }
            TextCtxHit::BgColor(i) => {
                let (bg_opt, rgb, _) = TEXT_BG_COLORS[i];
                let active = match (bg_color, bg_opt) {
                    (None, None) => true,
                    (Some(a), Some(b)) => close_rgb(a, b),
                    _ => false,
                };
                let sq = Area::new(a.x + 2.0, a.y + 2.0, a.w - 4.0, a.h - 4.0);
                p.rect(sq, 3.5, rgb, 1.0);
                p.stroke_rect(sq, 3.5, 0.9, DIM, 0.7);
                if bg_opt.is_none() {
                    // Transparent diagonal slash indicator
                    p.polyline(&[(sq.x + 2.0, sq.y + sq.h - 2.0), (sq.x + sq.w - 2.0, sq.y + 2.0)], 1.3, [0xeb, 0x4d, 0x4d], 0.95);
                }
                if active {
                    p.stroke_rect(Area::new(a.x + 0.5, a.y + 0.5, a.w - 1.0, a.h - 1.0), 4.5, 1.5, ACCENT, 1.0);
                } else if hov {
                    p.stroke_rect(Area::new(a.x + 0.5, a.y + 0.5, a.w - 1.0, a.h - 1.0), 4.5, 1.1, TEXT, 0.85);
                }
            }
        }
    }
    if let Some(sx) = size_label_x {
        let sa = Area::new(sx, bar.y + 5.0, 22.0, 26.0);
        p.label(&format!("{}", font_size.round() as i32), sa, 11.2, DIM);
    }
}

// ------------------------------------------------------------ Note & Dropdown Popups

/// Word-wrap `text` using exact rendered glyph widths, returning `(byte_start, byte_end, slice)`
/// for every visual line so selection highlights and carets map cleanly onto wrapped lines.
pub fn wrap_lines_with_spans<'a>(
    fonts: &Fonts,
    style: Style,
    text: &'a str,
    size: f32,
    max_w: f32,
) -> Vec<(usize, usize, &'a str)> {
    let max_w = max_w.max(size * 2.0);
    let mut out = Vec::new();
    let mut base = 0usize;
    for raw in text.split('\n') {
        if raw.is_empty() {
            out.push((base, base, ""));
            base += 1;
            continue;
        }
        let mut line_start = 0usize;
        let mut line_end = 0usize;
        let mut line_w = 0.0f32;
        let mut i = 0usize;
        let bytes = raw.as_bytes();
        while i < raw.len() {
            let start = i;
            let is_ws = bytes[i].is_ascii_whitespace();
            while i < raw.len() && bytes[i].is_ascii_whitespace() == is_ws {
                i += raw[i..].chars().next().map_or(1, char::len_utf8);
            }
            let tok = &raw[start..i];
            let tok_w = fonts.width_styled(style, tok, size);
            if line_end > line_start && line_w + tok_w > max_w {
                if is_ws {
                    out.push((base + line_start, base + line_end, &raw[line_start..line_end]));
                    line_start = i;
                    line_end = i;
                    line_w = 0.0;
                    continue;
                }
                let trimmed = raw[line_start..line_end].trim_end();
                out.push((base + line_start, base + line_start + trimmed.len(), trimmed));
                line_start = start;
                line_end = start;
                line_w = 0.0;
            }
            if tok_w <= max_w {
                line_end = i;
                line_w += tok_w;
            } else {
                for (rel, ch) in tok.char_indices() {
                    let cw = fonts.char_width(style, ch, size);
                    let abs = start + rel;
                    if line_end > line_start && line_w + cw > max_w {
                        out.push((base + line_start, base + line_end, &raw[line_start..line_end]));
                        line_start = abs;
                        line_w = 0.0;
                    }
                    line_end = abs + ch.len_utf8();
                    line_w += cw;
                }
            }
        }
        out.push((base + line_start, base + line_end, &raw[line_start..line_end]));
        base += raw.len() + 1;
    }
    if out.is_empty() {
        out.push((0, 0, ""));
    }
    out
}

/// Return the exact byte offset in `text` closest to `(x, y)` inside a wrapped text box.
pub fn wrapped_char_offset_at(
    fonts: &Fonts,
    style: Style,
    text: &str,
    size: f32,
    line_h: f32,
    box_x: f32,
    box_y: f32,
    box_w: f32,
    skip_lines: usize,
    x: f32,
    y: f32,
) -> usize {
    let spans = wrap_lines_with_spans(fonts, style, text, size, box_w);
    let vis_idx = ((y - box_y) / line_h).floor().max(0.0) as usize;
    let li = (skip_lines + vis_idx).min(spans.len().saturating_sub(1));
    let (s0, s1, line) = spans[li];
    let target_x = (x - box_x).max(0.0);
    let mut cx = 0.0f32;
    for (rel, ch) in line.char_indices() {
        let cw = fonts.char_width(style, ch, size);
        if target_x < cx + cw * 0.5 {
            return s0 + rel;
        }
        cx += cw;
    }
    s1
}

/// Return the exact byte offset in single-line `text` closest to `x`.
pub fn single_line_char_offset_at(
    fonts: &Fonts,
    text: &str,
    size: f32,
    cursor: usize,
    box_x: f32,
    max_w: f32,
    x: f32,
) -> usize {
    let mut start = 0usize;
    let cur = cursor.min(text.len());
    while start < cur && fonts.width(&text[start..cur], size) > max_w {
        start += text[start..].chars().next().map_or(1, char::len_utf8);
    }
    let target_x = (x - box_x).max(0.0);
    let mut cx = 0.0f32;
    for (rel, ch) in text[start..].char_indices() {
        let cw = fonts.char_width(Style::Regular, ch, size);
        if target_x < cx + cw * 0.5 {
            return start + rel;
        }
        cx += cw;
    }
    text.len()
}

pub fn note_popup_layout(
    fonts: &Fonts,
    anchor: (f32, f32),
    min_y: f32,
    win_w: f32,
    win_h: f32,
    text: &str,
    editable: bool,
) -> (Area, Area, usize) {
    let w = 296.0f32.min((win_w - 24.0).max(180.0));
    let font_size = 12.5;
    let line_h = 17.5;
    let inner_w = (w - 36.0).max(80.0);
    let spans = wrap_lines_with_spans(fonts, Style::Regular, text, font_size, inner_w);
    let vis_count = spans.len().clamp(4, 12);
    let h = (46.0 + vis_count as f32 * line_h + 16.0).clamp(132.0, (win_h - min_y - 32.0).max(132.0));
    let x = (anchor.0 + 14.0).clamp(12.0, (win_w - w - 12.0).max(12.0));
    let y = (anchor.1 - 12.0).clamp(min_y + 8.0, (win_h - h - 20.0).max(min_y + 8.0));
    let card = Area::new(x, y, w, h);
    let box_a = Area::new(x + 10.0, y + 36.0, w - 20.0, h - 46.0);
    let fit_lines = ((box_a.h - 10.0) / line_h).floor().max(1.0) as usize;
    let skip = if editable { spans.len().saturating_sub(fit_lines) } else { 0 };
    (card, box_a, skip)
}

#[allow(clippy::too_many_arguments)]
pub fn draw_note_popup(
    p: &mut Painter,
    anchor: (f32, f32),
    min_y: f32,
    win_w: f32,
    win_h: f32,
    title: &str,
    text: &str,
    edit_buf: Option<&TextBuf>,
) -> Area {
    let editable = edit_buf.is_some();
    let src = edit_buf.map_or(text, |b| b.text.as_str());
    let font_size = 12.5;
    let line_h = 17.5;
    let (card, box_a, skip) = note_popup_layout(p.fonts, anchor, min_y, win_w, win_h, src, editable);
    let (x, y, w, h) = (card.x, card.y, card.w, card.h);
    let inner_w = (w - 36.0).max(80.0);
    let spans = wrap_lines_with_spans(p.fonts, Style::Regular, src, font_size, inner_w);
    p.rect(Area::new(x, y + 3.0, w, h), 9.0, EDGE, 0.55);
    p.rect(card, 9.0, BAR, 0.98);
    p.stroke_rect(card, 9.0, 1.1, ACCENT, 0.80);

    p.text_styled(Style::Bold, title, x + 12.0, y + 21.0, 12.2, ACCENT);
    let hint = if editable { "Enter: save  •  Esc: close" } else { "Click outside to close" };
    let hw = p.fonts.width(hint, 10.2);
    p.text(hint, x + w - hw - 10.0, y + 20.0, 10.2, DIM);
    p.rect(Area::new(x + 10.0, y + 29.0, w - 20.0, 1.0), 0.0, RAISED, 0.85);

    p.rect(box_a, 6.0, CANVAS, 0.95);

    let fit_lines = ((box_a.h - 10.0) / line_h).floor().max(1.0) as usize;
    let sel = edit_buf.and_then(TextBuf::selection);
    let cursor = edit_buf.map(|b| b.cursor);
    let mut cy = box_a.y + 18.0;
    let mut caret_drawn = false;
    for (rel_i, &(s0, s1, line)) in spans.iter().skip(skip).take(fit_lines).enumerate() {
        let li = skip + rel_i;
        if let Some((a0, a1)) = sel {
            let o0 = a0.max(s0);
            let o1 = a1.min(s1);
            if o0 < o1 {
                let pre = p.fonts.width(&src[s0..o0], font_size);
                let sw = p.fonts.width(&src[o0..o1], font_size).max(4.0);
                p.rect(Area::new(box_a.x + 8.0 + pre, cy - 11.5, sw, 15.0), 2.5, [0x4a, 0x86, 0xd8], 0.45);
            }
        }
        p.text(line, box_a.x + 8.0, cy, font_size, TEXT);
        if let Some(c) = cursor {
            let is_last = li + 1 == spans.len();
            if !caret_drawn
                && c >= s0
                && (c < s1
                    || (c == s1
                        && (is_last
                            || src.as_bytes().get(c) == Some(&b'\n')
                            || spans.get(li + 1).is_some_and(|n| n.0 > c))))
            {
                let cx = box_a.x + 8.0 + p.fonts.width(&src[s0..c.min(s1)], font_size);
                p.rect(Area::new(cx + 0.5, cy - 11.0, 1.5, 14.0), 0.0, ACCENT, 1.0);
                caret_drawn = true;
            }
        }
        cy += line_h;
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

    let ry = canvas.y + canvas.h + 10.0;
    for (idx, ci) in [4usize, 1, 3].into_iter().enumerate() {
        hits.push((SignPadHit::Color(ci), Area::new(card.x + 18.0 + idx as f32 * 24.0, ry + 3.0, 20.0, 20.0)));
    }
    hits.push((SignPadHit::Clear, Area::new(card.x + card.w - 190.0, ry, 72.0, 26.0)));
    hits.push((SignPadHit::Import, Area::new(card.x + card.w - 110.0, ry, 92.0, 26.0)));

    let sy = ry + 38.0;
    let slot_w = (card.w - 36.0 - 24.0) / 4.0;
    for i in 0..4 {
        let sx = card.x + 18.0 + i as f32 * (slot_w + 8.0);
        hits.push((SignPadHit::SavedSlot(i), Area::new(sx, sy, slot_w, 46.0)));
        hits.push((SignPadHit::DeleteSaved(i), Area::new(sx + slot_w - 18.0, sy + 2.0, 16.0, 16.0)));
    }

    let fy = card.y + card.h - 42.0;
    hits.push((SignPadHit::FlattenToggle, Area::new(card.x + 18.0, fy + 4.0, 190.0, 24.0)));
    hits.push((SignPadHit::Cancel, Area::new(card.x + card.w - 208.0, fy, 74.0, 30.0)));
    hits.push((SignPadHit::SaveAndPlace, Area::new(card.x + card.w - 126.0, fy, 108.0, 30.0)));
    (card, canvas, hits)
}

pub fn sign_pad_hit(win_w: f32, win_h: f32, mx: f32, my: f32, saved_len: usize) -> Option<SignPadHit> {
    let (_, _, hits) = sign_pad_layout(win_w, win_h);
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

    p.rect(canvas, 8.0, [0xf8, 0xf8, 0xf6], 1.0);
    p.stroke_rect(canvas, 8.0, 1.0, RAISED, 0.9);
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

/// Apply Shift-key geometric constraints when drawing a shape or arrow:
/// - `Arrow`: snaps angle to the nearest multiple of 45° while preserving length.
/// - `Rect` / `Circle`: constrains to a perfect square or circle (circumference).
pub fn constrain_shape_end(tool: AnnotTool, from: (f64, f64), pt: (f64, f64), shift: bool) -> (f64, f64) {
    if !shift {
        return pt;
    }
    let (dx, dy) = (pt.0 - from.0, pt.1 - from.1);
    match tool {
        AnnotTool::Arrow => {
            let len = dx.hypot(dy);
            if len <= 1e-6 {
                return pt;
            }
            let step = std::f64::consts::FRAC_PI_4;
            let ang = (dy.atan2(dx) / step).round() * step;
            (from.0 + len * ang.cos(), from.1 + len * ang.sin())
        }
        AnnotTool::Rect | AnnotTool::Circle => {
            let side = dx.abs().max(dy.abs());
            let sx = if dx < 0.0 { -1.0 } else { 1.0 };
            let sy = if dy < 0.0 { -1.0 } else { 1.0 };
            (from.0 + sx * side, from.1 + sy * side)
        }
        _ => pt,
    }
}

/// Compute resized rectangle from `anchor` toward `pt`, preserving `orig_size`
/// aspect ratio when `keep_ratio` (Shift) is held.
pub fn constrain_resize_rect(
    anchor: (f64, f64),
    pt: (f64, f64),
    orig_size: (f64, f64),
    keep_ratio: bool,
) -> Rect {
    let (ax, ay) = anchor;
    let (dx, dy) = (pt.0 - ax, pt.1 - ay);
    let (w, h) = if keep_ratio {
        let ow = orig_size.0.max(1.0);
        let oh = orig_size.1.max(1.0);
        let min_s = (18.0 / ow).max(14.0 / oh);
        let s = (dx.abs() / ow).max(dy.abs() / oh).max(min_s);
        (ow * s, oh * s)
    } else {
        (dx.abs().max(18.0), dy.abs().max(14.0))
    };
    let ex = ax + if dx < 0.0 { -w } else { w };
    let ey = ay + if dy > 0.0 { h } else { -h };
    Rect::new(ax, ay, ex, ey)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_tests_freehand_ink_and_short_arrow_without_panic() {
        let ink = Annotation::Ink {
            strokes: vec![vec![(100.0, 200.0), (150.0, 250.0), (200.0, 200.0)]],
            color: [0.1, 0.2, 0.8],
            width: 2.0,
            opacity: 1.0,
        };
        assert!(hit_test_annotation(&ink, (125.0, 225.0), 8.0));
        assert!(!hit_test_annotation(&ink, (150.0, 205.0), 6.0)); // empty middle below peak

        // Short arrow (len ~3.6 px) must render without panic
        let fonts = Fonts::default();
        let mut p = Painter::new(Area::new(0.0, 0.0, 100.0, 100.0), 1.0, &fonts);
        let arrow = Annotation::Arrow { from: (10.0, 10.0), to: (13.0, 12.0), color: [0.9, 0.2, 0.2], width: 2.0 };
        let map = |x: f64, y: f64| (x as f32, y as f32);
        let map_r = |r: Rect| Area::new(r.x0 as f32, r.y0 as f32, r.width() as f32, r.height() as f32);
        draw_one_annotation(&mut p, &arrow, &map, &map_r, 1.0, None);
        assert!(hit_test_annotation(&arrow, (11.5, 11.0), 8.0));
    }

    #[test]
    fn shift_constrains_shapes_arrows_and_aspect_ratio_resize() {
        // 1) Square / Circle constraint
        let sq = constrain_shape_end(AnnotTool::Rect, (100.0, 200.0), (180.0, 150.0), true);
        assert!(((sq.0 - 100.0).abs() - (sq.1 - 200.0).abs()).abs() < 1e-6);
        assert!((sq.0 - 180.0).abs() < 1e-6 && (sq.1 - 120.0).abs() < 1e-6);

        let ci = constrain_shape_end(AnnotTool::Circle, (100.0, 200.0), (70.0, 290.0), true);
        assert!(((ci.0 - 100.0).abs() - (ci.1 - 200.0).abs()).abs() < 1e-6);
        assert!((ci.0 - 10.0).abs() < 1e-6 && (ci.1 - 290.0).abs() < 1e-6);

        // 2) Arrow snaps to multiples of 45°
        let a0 = constrain_shape_end(AnnotTool::Arrow, (0.0, 0.0), (100.0, 12.0), true);
        assert!(a0.1.abs() < 1e-6 && a0.0 > 100.0);
        let a45 = constrain_shape_end(AnnotTool::Arrow, (0.0, 0.0), (100.0, 82.0), true);
        assert!((a45.0 - a45.1).abs() < 1e-6 && a45.0 > 0.0);
        let a90 = constrain_shape_end(AnnotTool::Arrow, (0.0, 0.0), (-8.0, -100.0), true);
        assert!(a90.0.abs() < 1e-6 && a90.1 < -100.0);

        // 3) Aspect-ratio resize preserves original 2:1 ratio
        let r = constrain_resize_rect((100.0, 300.0), (400.0, 250.0), (200.0, 100.0), true);
        assert!((r.width() - 300.0).abs() < 1e-6);
        assert!((r.height() - 150.0).abs() < 1e-6);
        assert!((r.width() / r.height() - 2.0).abs() < 1e-6);
    }

    #[test]
    fn wraps_notes_on_word_boundaries_and_supports_textbuf_selection() {
        let fonts = Fonts::default();
        let text = "I can add notes to highlighted text and it wraps cleanly across lines";
        let spans = wrap_lines_with_spans(&fonts, Style::Regular, text, 12.5, 220.0);
        assert!(spans.len() >= 2, "expected multi-line wrap, got {spans:?}");
        for &(_, _, line) in &spans {
            assert!(
                !line.ends_with(" te") && !line.starts_with("xt"),
                "must wrap on word boundary, never mid-word: {spans:?}"
            );
        }

        // TextBuf: select all -> Backspace deletes everything at once
        let mut buf = TextBuf::new("Hello Corpeti PDF".into());
        buf.select_all();
        assert_eq!(buf.selected_text(), Some("Hello Corpeti PDF"));
        buf.backspace(false);
        assert_eq!(buf.text, "");
        assert_eq!(buf.cursor, 0);

        // Partial Shift+Left selection -> typing replaces selected suffix
        buf.insert("alpha beta gamma");
        buf.move_left(true, true); // select "gamma"
        assert_eq!(buf.selected_text(), Some("gamma"));
        buf.insert("delta");
        assert_eq!(buf.text, "alpha beta delta");
    }
}
