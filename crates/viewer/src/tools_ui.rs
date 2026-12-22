//! Corpeti Document Studio modal, Redact sub-bar & overlays, and Interactive PDF Diff view.
//!
//! Designed with calm dark-slate hierarchy, crisp typography, generous spacing,
//! and real-time miniature previews.

use crate::annot_ui;
use crate::paint::{
    pack, Area, Fonts, Frame, Icon, Painter, Rgb, Style, ACCENT, ALERT, BAR, CANVAS, DIM, EDGE, OK, RAISED, TEXT,
};
use crate::view::Placed;
use corpeti_core::crypt::EncryptConfig;
use corpeti_core::diff::{render_visual_diff, DiffLine, DiffSummary};
use corpeti_core::geom::Rect;
use corpeti_core::render::{Cancel, Renderer};
use corpeti_core::security::{MetadataReport, RedactionRect};
use corpeti_core::stamp::{HeaderFooterConfig, WatermarkConfig};
use corpeti_core::Document;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tiny_skia::{Color, FillRule, Paint, Pixmap, Transform};

pub const SUB_BAR_H: f32 = 40.0;

const SURFACE: Rgb = [0x1f, 0x20, 0x24];
const RAIL: Rgb = [0x18, 0x19, 0x1d];
const CARD_BG: Rgb = [0x26, 0x28, 0x2d];
const INPUT_BG: Rgb = [0x16, 0x17, 0x1a];
const BORDER_SOFT: Rgb = [0x3c, 0x3f, 0x47];
const REDACT_RED: Rgb = [0xe8, 0x4c, 0x4c];
const BLUE_SOFT: Rgb = [0x5c, 0x9e, 0xf2];

pub const WM_COLORS: [(Rgb, [f64; 3], &str); 4] = [
    ([0xd9, 0x45, 0x45], [0.82, 0.22, 0.22], "Crimson"),
    ([0x8c, 0x94, 0xa2], [0.45, 0.48, 0.54], "Slate"),
    ([0x4a, 0x89, 0xd8], [0.22, 0.45, 0.78], "Cobalt"),
    ([0xd8, 0x8c, 0x32], [0.78, 0.48, 0.14], "Amber"),
];

pub const WM_ANGLES: [(f64, &str); 3] = [(-45.0, "-45°"), (0.0, "0°"), (45.0, "45°")];
pub const WM_OPACITIES: [(f64, &str); 3] = [(0.12, "12%"), (0.22, "22%"), (0.36, "36%")];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StudioTab {
    Redact,
    Security,
    Optimize,
    Stamp,
    Convert,
}

impl StudioTab {
    pub const ALL: [StudioTab; 5] = [
        StudioTab::Redact,
        StudioTab::Security,
        StudioTab::Optimize,
        StudioTab::Stamp,
        StudioTab::Convert,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Redact => "Redact",
            Self::Security => "Privacy & Lock",
            Self::Optimize => "Optimize",
            Self::Stamp => "Watermarks",
            Self::Convert => "Convert & Diff",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Redact => "Permanent content removal",
            Self::Security => "Metadata, AES-256 & Unlock",
            Self::Optimize => "Compress & deduplicate",
            Self::Stamp => "Watermarks & page numbers",
            Self::Convert => "Markdown, PDF & Diff",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StudioField {
    UserPw,
    OwnerPw,
    WatermarkText,
    HeaderText,
    FooterText,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OptPreset {
    Lossless,
    Balanced,
    Compact,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PendingOptimize {
    pub recompress_streams: bool,
    pub dedup_objects: bool,
    pub strip_metadata: bool,
    pub downsample_dpi: Option<u32>,
}

/// Document Studio edits applied in-memory to the current PDF/DjVu and written on Save / Save As….
#[derive(Default, Clone)]
pub struct PendingStudio {
    /// Permanent redactions applied in memory (irreversible!).
    pub redacted: bool,
    /// Vector watermark / header-footer stamp applied in memory (irreversible once saved!).
    pub stamped: bool,
    /// Metadata & EXIF scrub staged for write (irreversible!).
    pub scrub_metadata: bool,
    /// AES-256 R6 encryption staged for write (irreversible!).
    pub encrypt: Option<EncryptConfig>,
    /// Explicitly remove password protection from an encrypted source PDF.
    pub unlock: bool,
    /// Optimize/compress settings staged for write.
    pub optimize: Option<PendingOptimize>,
}

impl PendingStudio {
    pub fn has_any(&self) -> bool {
        self.redacted
            || self.stamped
            || self.scrub_metadata
            || self.encrypt.is_some()
            || self.unlock
            || self.optimize.is_some()
    }

    /// Whether there is something that only PDF files can have.
    pub fn needs_pdf(&self) -> bool {
        self.encrypt.is_some() || self.optimize.is_some() || self.scrub_metadata || self.unlock
    }

    /// Short explanation if overwriting the original file via `Save` must be disabled.
    pub fn save_disabled_reason(&self, is_djvu: bool) -> Option<&'static str> {
        if is_djvu {
            if self.needs_pdf() {
                return Some("DjVu has no encryption or optimizing — use Save As for a PDF.");
            }
        }
        if self.redacted {
            return Some("Permanent redactions cannot be undone — use Save As.");
        }
        if self.encrypt.is_some() {
            return Some("Encrypting locks the original file — use Save As.");
        }
        if self.stamped {
            return Some("Watermarks & stamps cannot be undone — use Save As.");
        }
        if self.optimize.is_some_and(|o| o.downsample_dpi.is_some()) {
            return Some("Image downsampling is irreversible — use Save As.");
        }
        if self.scrub_metadata || self.optimize.is_some_and(|o| o.strip_metadata) {
            return Some("Scrubbed metadata cannot be restored — use Save As.");
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SaveMenuHit {
    Save,
    SaveAs,
    Inside,
    Outside,
}

pub fn save_menu_areas(anchor: Area, win_w: f32) -> (Area, Area, Area) {
    let mw = 196.0;
    let mh = 76.0;
    let x = anchor.x.clamp(8.0, (win_w - mw - 8.0).max(8.0));
    let y = anchor.y + anchor.h + 5.0;
    let card = Area::new(x, y, mw, mh);
    let r_save = Area::new(x + 5.0, y + 5.0, mw - 10.0, 31.0);
    let r_save_as = Area::new(x + 5.0, y + 40.0, mw - 10.0, 31.0);
    (card, r_save, r_save_as)
}

pub fn save_menu_hit(anchor: Area, win_w: f32, x: f32, y: f32) -> SaveMenuHit {
    let (card, r_save, r_save_as) = save_menu_areas(anchor, win_w);
    if r_save.has(x, y) {
        SaveMenuHit::Save
    } else if r_save_as.has(x, y) {
        SaveMenuHit::SaveAs
    } else if card.has(x, y) {
        SaveMenuHit::Inside
    } else {
        SaveMenuHit::Outside
    }
}

pub fn draw_save_menu(
    p: &mut Painter,
    anchor: Area,
    win_w: f32,
    disabled_reason: Option<&str>,
    pointer: Option<(f32, f32)>,
) {
    let (card, r_save, r_save_as) = save_menu_areas(anchor, win_w);

    // Subtle elevation border + dark-glass surface
    p.rect(Area::new(card.x - 1.0, card.y - 1.0, card.w + 2.0, card.h + 3.0), 9.0, EDGE, 0.85);
    p.rect(card, 8.0, SURFACE, 1.0);
    p.stroke_rect(card, 8.0, 1.0, BORDER_SOFT, 0.85);

    let save_disabled = disabled_reason.is_some();
    let hov_save = hovered(pointer, r_save);
    let hov_as = hovered(pointer, r_save_as);

    // Row 1: Save
    if hov_save && !save_disabled {
        p.rect(r_save, 6.0, RAISED, 1.0);
    } else if hov_save && save_disabled {
        p.rect(r_save, 6.0, CARD_BG, 0.65);
    }
    let save_fg = if save_disabled { [0x68, 0x6b, 0x74] } else { TEXT };
    let sc_fg = if save_disabled { [0x54, 0x57, 0x60] } else { DIM };
    p.text("Save", r_save.x + 10.0, r_save.y + 20.0, 13.0, save_fg);
    let sw = p.fonts.width("Ctrl+S", 11.2);
    p.text("Ctrl+S", r_save.x + r_save.w - sw - 10.0, r_save.y + 19.5, 11.2, sc_fg);

    // Subtle hairline separator
    p.rect(Area::new(card.x + 10.0, card.y + 38.0, card.w - 20.0, 1.0), 0.0, EDGE, 0.7);

    // Row 2: Save As…
    if hov_as {
        p.rect(r_save_as, 6.0, RAISED, 1.0);
    }
    p.text("Save As…", r_save_as.x + 10.0, r_save_as.y + 20.0, 13.0, TEXT);
    let aw = p.fonts.width("Ctrl+Shift+S", 11.2);
    p.text("Ctrl+Shift+S", r_save_as.x + r_save_as.w - aw - 10.0, r_save_as.y + 19.5, 11.2, DIM);

    // Hover explanation card when pointer is over the greyed-out Save item
    if let Some(reason) = disabled_reason.filter(|_| hov_save) {
        let tw = p.fonts.width(reason, 11.8) + 22.0;
        let tip_x = if card.x + card.w + 8.0 + tw <= win_w - 8.0 {
            card.x + card.w + 8.0
        } else {
            (card.x - tw - 8.0).max(8.0)
        };
        let tip = Area::new(tip_x, r_save.y + 1.0, tw, 29.0);
        p.rect(Area::new(tip.x - 1.0, tip.y - 1.0, tip.w + 2.0, tip.h + 2.0), 7.5, EDGE, 0.85);
        p.rect(tip, 6.5, CARD_BG, 1.0);
        p.stroke_rect(tip, 6.5, 1.0, ACCENT, 0.65);
        p.label(reason, tip, 11.8, TEXT);
    }
}

pub struct StudioState {
    pub open: bool,
    pub tab: StudioTab,
    pub focus: Option<StudioField>,

    // Security / Privacy
    pub meta: Option<MetadataReport>,
    pub file_size: u64,
    pub is_encrypted: bool,
    pub user_pw: String,
    pub owner_pw: String,
    pub show_pw: bool,
    pub perm_print: bool,
    pub perm_copy: bool,
    pub perm_modify: bool,
    pub perm_annotate: bool,

    // Optimize
    pub opt_preset: OptPreset,
    pub opt_recompress: bool,
    pub opt_dedup: bool,
    pub opt_strip_meta: bool,
    pub opt_downsample_dpi: Option<u32>,

    // Watermark & Headers/Footers
    pub wm_text: String,
    pub wm_angle_idx: usize,
    pub wm_opacity_idx: usize,
    pub wm_color_idx: usize,
    pub hf_header: String,
    pub hf_footer: String,
}

impl Default for StudioState {
    fn default() -> Self {
        Self {
            open: false,
            tab: StudioTab::Security,
            focus: None,
            meta: None,
            file_size: 0,
            is_encrypted: false,
            user_pw: String::new(),
            owner_pw: String::new(),
            show_pw: false,
            perm_print: true,
            perm_copy: true,
            perm_modify: false,
            perm_annotate: true,
            opt_preset: OptPreset::Balanced,
            opt_recompress: true,
            opt_dedup: true,
            opt_strip_meta: true,
            opt_downsample_dpi: None,
            wm_text: "CONFIDENTIAL".to_string(),
            wm_angle_idx: 2,   // 45°
            wm_opacity_idx: 1, // 22%
            wm_color_idx: 0,   // Crimson
            hf_header: String::new(),
            hf_footer: "Page {page} of {total}".to_string(),
        }
    }
}

impl StudioState {
    pub fn apply_preset(&mut self, p: OptPreset) {
        self.opt_preset = p;
        match p {
            OptPreset::Lossless => {
                self.opt_recompress = true;
                self.opt_dedup = true;
                self.opt_strip_meta = false;
                self.opt_downsample_dpi = None;
            }
            OptPreset::Balanced => {
                self.opt_recompress = true;
                self.opt_dedup = true;
                self.opt_strip_meta = true;
                self.opt_downsample_dpi = None;
            }
            OptPreset::Compact => {
                self.opt_recompress = true;
                self.opt_dedup = true;
                self.opt_strip_meta = true;
                self.opt_downsample_dpi = Some(150);
            }
        }
    }

    pub fn focused_string_mut(&mut self) -> Option<&mut String> {
        match self.focus? {
            StudioField::UserPw => Some(&mut self.user_pw),
            StudioField::OwnerPw => Some(&mut self.owner_pw),
            StudioField::WatermarkText => Some(&mut self.wm_text),
            StudioField::HeaderText => Some(&mut self.hf_header),
            StudioField::FooterText => Some(&mut self.hf_footer),
        }
    }

    pub fn watermark_config(&self) -> Option<WatermarkConfig> {
        let t = self.wm_text.trim();
        if t.is_empty() {
            return None;
        }
        Some(WatermarkConfig {
            text: t.to_string(),
            opacity: WM_OPACITIES[self.wm_opacity_idx].0,
            angle_deg: WM_ANGLES[self.wm_angle_idx].0,
            font_size: 0.0,
            color: WM_COLORS[self.wm_color_idx].1,
            pages: None,
        })
    }

    pub fn header_footer_config(&self, title: &str) -> Option<HeaderFooterConfig> {
        let h = self.hf_header.trim();
        let f = self.hf_footer.trim();
        if h.is_empty() && f.is_empty() {
            return None;
        }
        Some(HeaderFooterConfig {
            header_center: h.to_string(),
            footer_center: f.to_string(),
            font_size: 9.5,
            margin_pt: 28.0,
            color: [0.35, 0.37, 0.42],
            title: title.to_string(),
            ..Default::default()
        })
    }
}

#[derive(Default)]
pub struct RedactState {
    pub active: bool,
    pub boxes: HashMap<usize, Vec<RedactionRect>>,
    pub draft: Option<(usize, f64, f64, f64, f64)>,
    pub selected: Option<(usize, usize)>,
}

impl RedactState {
    pub fn total_count(&self) -> usize {
        self.boxes.values().map(Vec::len).sum()
    }

    pub fn page_count(&self) -> usize {
        self.boxes.values().filter(|v| !v.is_empty()).count()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiffViewMode {
    Overlay,
    SideBySide,
    TextDiff,
}

pub struct CachedDiffOverlay {
    pub page: usize,
    pub max_w: u32,
    pub max_h: u32,
    pub pix: Pixmap,
    pub changed_ratio: f32,
}

pub struct CachedSideBySide {
    pub page: usize,
    pub max_w: u32,
    pub max_h: u32,
    pub left: Option<Pixmap>,
    pub right: Option<Pixmap>,
}

pub struct DiffState {
    pub other_path: PathBuf,
    pub other_doc: Arc<Document>,
    pub view_mode: DiffViewMode,
    pub page: usize,
    pub total_pages: usize,
    pub summary: DiffSummary,
    pub text_scroll: f32,
    pub overlay_cache: Option<CachedDiffOverlay>,
    pub side_cache: Option<CachedSideBySide>,
}

impl DiffState {
    pub fn new(other_path: PathBuf, other_doc: Arc<Document>, summary: DiffSummary) -> Self {
        let total_pages = summary.total_pages.max(1);
        let first_changed = summary.changed_pages.first().copied().unwrap_or(0);
        Self {
            other_path,
            other_doc,
            view_mode: DiffViewMode::Overlay,
            page: first_changed.min(total_pages - 1),
            total_pages,
            summary,
            text_scroll: 0.0,
            overlay_cache: None,
            side_cache: None,
        }
    }

    pub fn changed_pages_count(&self) -> usize {
        self.summary.changed_pages.len()
    }

    pub fn jump_change(&mut self, forward: bool) {
        let changed = &self.summary.changed_pages;
        if changed.is_empty() {
            return;
        }
        self.page = if forward {
            changed.iter().copied().find(|&p| p > self.page).unwrap_or(changed[0])
        } else {
            changed.iter().rev().copied().find(|&p| p < self.page).unwrap_or(*changed.last().unwrap())
        };
        self.text_scroll = 0.0;
    }

    pub fn step_page(&mut self, delta: isize) {
        let next = (self.page as isize + delta).clamp(0, self.total_pages.saturating_sub(1) as isize) as usize;
        if next != self.page {
            self.page = next;
            self.text_scroll = 0.0;
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum StudioHit {
    Outside,
    Inside,
    Close,
    Tab(StudioTab),
    Focus(StudioField),
    // Redact
    StartRedactMode,
    ApplyRedactions,
    ClearRedactions,
    // Security
    ScrubMetadata,
    ToggleShowPw,
    TogglePerm(u8),
    EncryptSave,
    UnlockSave,
    // Optimize
    OptPreset(OptPreset),
    ToggleOptRecompress,
    ToggleOptDedup,
    ToggleOptStripMeta,
    CycleOptDpi,
    OptimizeSave,
    // Stamp
    WmAngle(usize),
    WmOpacity(usize),
    WmColor(usize),
    HfPreset(&'static str),
    StampSave,
    // Convert & Diff
    ExportMdToPdf,
    PdfToMdOpen,
    PdfToMdSave,
    ComparePdf,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RedactBarHit {
    RedactSelection,
    ApplySave,
    Clear,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiffBarHit {
    Mode(DiffViewMode),
    PrevPage,
    NextPage,
    PrevChange,
    NextChange,
    Close,
}

// ============================================================ Geometry

pub fn studio_rect(w: f32, h: f32) -> Area {
    let mw = (w - 36.0).clamp(500.0, 756.0);
    let mh = (h - 68.0).clamp(420.0, 534.0);
    Area::new(((w - mw) * 0.5).floor(), ((h - mh) * 0.5 + 10.0).max(52.0).floor(), mw, mh)
}

fn format_bytes(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.2} MB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn hovered(pointer: Option<(f32, f32)>, a: Area) -> bool {
    pointer.is_some_and(|(x, y)| a.has(x, y))
}

// ============================================================ Document Studio Layout Collector

struct StudioLayout {
    card: Area,
    close_btn: Area,
    tabs: Vec<(StudioTab, Area)>,
    hits: Vec<(StudioHit, Area)>,
}

fn compute_studio_layout(
    w: f32,
    h: f32,
    state: &StudioState,
    has_book: bool,
    is_pdf: bool,
    has_md: bool,
) -> StudioLayout {
    let card = studio_rect(w, h);
    let rail_w = 196.0;
    let close_btn = Area::new(card.x + card.w - 38.0, card.y + 12.0, 26.0, 26.0);

    let mut tabs = Vec::new();
    let mut ty = card.y + 62.0;
    for t in StudioTab::ALL {
        let enabled = match t {
            StudioTab::Convert => has_book || has_md,
            _ => has_book,
        };
        if enabled {
            tabs.push((t, Area::new(card.x + 10.0, ty, rail_w - 20.0, 44.0)));
            ty += 50.0;
        }
    }

    let cx = card.x + rail_w + 22.0;
    let cw = card.w - rail_w - 44.0;
    let cy = card.y + 56.0;
    let mut hits = Vec::new();

    match state.tab {
        StudioTab::Redact => {
            let btn_y = card.y + card.h - 62.0;
            hits.push((StudioHit::StartRedactMode, Area::new(cx, btn_y, 204.0, 38.0)));
            hits.push((StudioHit::ApplyRedactions, Area::new(cx + 214.0, btn_y, 174.0, 38.0)));
            hits.push((StudioHit::ClearRedactions, Area::new(cx + cw - 78.0, btn_y, 78.0, 38.0)));
        }
        StudioTab::Security => {
            // Card 1: Metadata Inspector (top)
            let meta_h = if state.is_encrypted { 118.0 } else { 142.0 };
            hits.push((
                StudioHit::ScrubMetadata,
                Area::new(cx + cw - 168.0, cy + 14.0, 154.0, 32.0),
            ));
            let mut y = cy + meta_h + 12.0;
            if state.is_encrypted {
                hits.push((
                    StudioHit::UnlockSave,
                    Area::new(cx + cw - 196.0, y + 12.0, 182.0, 32.0),
                ));
                y += 66.0;
            }
            // Card 2: Protect PDF (AES-256 R6)
            let field_w = (cw - 28.0 - 12.0) * 0.5;
            let inp_y = y + 58.0;
            hits.push((StudioHit::Focus(StudioField::UserPw), Area::new(cx + 14.0, inp_y, field_w, 32.0)));
            hits.push((
                StudioHit::Focus(StudioField::OwnerPw),
                Area::new(cx + 14.0 + field_w + 12.0, inp_y, field_w, 32.0),
            ));
            hits.push((
                StudioHit::ToggleShowPw,
                Area::new(cx + cw - 82.0, y + 12.0, 68.0, 24.0),
            ));
            let perm_y = inp_y + 44.0;
            let pw = (cw - 28.0 - 24.0) * 0.25;
            for i in 0..4u8 {
                hits.push((
                    StudioHit::TogglePerm(i),
                    Area::new(cx + 14.0 + i as f32 * (pw + 8.0), perm_y, pw, 28.0),
                ));
            }
            let cta_y = card.y + card.h - 56.0;
            hits.push((StudioHit::EncryptSave, Area::new(cx + cw - 178.0, cta_y, 178.0, 36.0)));
        }
        StudioTab::Optimize => {
            let pw = (cw - 20.0) / 3.0;
            let py = cy + 56.0;
            for (i, preset) in [OptPreset::Lossless, OptPreset::Balanced, OptPreset::Compact].into_iter().enumerate() {
                hits.push((
                    StudioHit::OptPreset(preset),
                    Area::new(cx + i as f32 * (pw + 10.0), py, pw, 74.0),
                ));
            }
            let mut ry = py + 94.0;
            for hit in [
                StudioHit::ToggleOptRecompress,
                StudioHit::ToggleOptDedup,
                StudioHit::ToggleOptStripMeta,
                StudioHit::CycleOptDpi,
            ] {
                hits.push((hit, Area::new(cx, ry, cw, 38.0)));
                ry += 44.0;
            }
            hits.push((
                StudioHit::OptimizeSave,
                Area::new(cx + cw - 178.0, card.y + card.h - 56.0, 178.0, 36.0),
            ));
        }
        StudioTab::Stamp => {
            let prev_w = 148.0;
            let form_w = cw - prev_w - 18.0;
            hits.push((
                StudioHit::Focus(StudioField::WatermarkText),
                Area::new(cx, cy + 36.0, form_w, 32.0),
            ));
            // Angle chips
            let ay = cy + 80.0;
            for i in 0..3 {
                hits.push((StudioHit::WmAngle(i), Area::new(cx + 58.0 + i as f32 * 52.0, ay, 46.0, 26.0)));
            }
            // Opacity chips
            let oy = cy + 114.0;
            for i in 0..3 {
                hits.push((StudioHit::WmOpacity(i), Area::new(cx + 58.0 + i as f32 * 52.0, oy, 46.0, 26.0)));
            }
            // Color swatches
            let col_y = cy + 150.0;
            for i in 0..4 {
                hits.push((StudioHit::WmColor(i), Area::new(cx + 58.0 + i as f32 * 30.0, col_y, 22.0, 22.0)));
            }
            // Header & Footer inputs
            hits.push((
                StudioHit::Focus(StudioField::HeaderText),
                Area::new(cx, cy + 234.0, form_w, 32.0),
            ));
            hits.push((
                StudioHit::Focus(StudioField::FooterText),
                Area::new(cx, cy + 294.0, form_w, 32.0),
            ));
            // Quick token chips
            let chip_y = cy + 334.0;
            let presets: [(&str, f32); 3] = [
                ("Page {page} of {total}", 138.0),
                ("{page}", 54.0),
                ("{title}", 56.0),
            ];
            let mut tx = cx;
            for (tok, tw) in presets {
                hits.push((StudioHit::HfPreset(tok), Area::new(tx, chip_y, tw, 24.0)));
                tx += tw + 8.0;
            }
            hits.push((
                StudioHit::StampSave,
                Area::new(cx + cw - 178.0, card.y + card.h - 56.0, 178.0, 36.0),
            ));
        }
        StudioTab::Convert => {
            if has_md {
                hits.push((
                    StudioHit::ExportMdToPdf,
                    Area::new(cx + 16.0, cy + 132.0, 224.0, 38.0),
                ));
            } else if has_book {
                // Card 1: PDF -> Markdown
                hits.push((
                    StudioHit::PdfToMdOpen,
                    Area::new(cx + 16.0, cy + 114.0, 206.0, 36.0),
                ));
                hits.push((
                    StudioHit::PdfToMdSave,
                    Area::new(cx + 232.0, cy + 114.0, 140.0, 36.0),
                ));
                // Card 2: Visual & Text Diff (PDF only)
                if is_pdf {
                    hits.push((
                        StudioHit::ComparePdf,
                        Area::new(cx + 16.0, cy + 284.0, 220.0, 36.0),
                    ));
                }
            }
        }
    }

    StudioLayout { card, close_btn, tabs, hits }
}

pub fn studio_hit(
    w: f32,
    h: f32,
    state: &StudioState,
    has_book: bool,
    is_pdf: bool,
    has_md: bool,
    x: f32,
    y: f32,
) -> StudioHit {
    let lay = compute_studio_layout(w, h, state, has_book, is_pdf, has_md);
    if !lay.card.has(x, y) {
        return StudioHit::Outside;
    }
    if lay.close_btn.has(x, y) {
        return StudioHit::Close;
    }
    for (t, a) in lay.tabs {
        if a.has(x, y) {
            return StudioHit::Tab(t);
        }
    }
    for (hit, a) in lay.hits {
        if a.has(x, y) {
            return hit;
        }
    }
    StudioHit::Inside
}

// ============================================================ Draw Helpers

fn draw_button(
    p: &mut Painter,
    a: Area,
    label: &str,
    primary: bool,
    danger: bool,
    disabled: bool,
    pointer: Option<(f32, f32)>,
) {
    let hov = !disabled && hovered(pointer, a);
    let (bg, fg, border) = if disabled {
        (BAR, DIM, BORDER_SOFT)
    } else if danger {
        (
            if hov { [0xf0, 0x5c, 0x5c] } else { REDACT_RED },
            [0xff, 0xff, 0xff],
            REDACT_RED,
        )
    } else if primary {
        (
            if hov { [0xf6, 0xb2, 0x69] } else { ACCENT },
            [0x15, 0x16, 0x19],
            ACCENT,
        )
    } else {
        (
            if hov { [0x42, 0x45, 0x4d] } else { RAISED },
            TEXT,
            BORDER_SOFT,
        )
    };
    p.rect(a, 7.0, bg, 1.0);
    if !primary && !danger {
        p.stroke_rect(a, 7.0, 1.0, border, 0.85);
    }
    let style = if primary || danger { Style::Bold } else { Style::Regular };
    let tw = p.fonts.width_styled(style, label, 12.5);
    p.text_styled(style, label, a.x + (a.w - tw) * 0.5, a.y + a.h * 0.5 + 4.3, 12.5, fg);
}

fn draw_input(
    p: &mut Painter,
    a: Area,
    value: &str,
    placeholder: &str,
    masked: bool,
    focused: bool,
) {
    p.rect(a, 6.0, INPUT_BG, 1.0);
    p.stroke_rect(a, 6.0, if focused { 1.4 } else { 1.0 }, if focused { ACCENT } else { BORDER_SOFT }, 1.0);
    let shown: String = if masked && !value.is_empty() {
        "•".repeat(value.chars().count())
    } else {
        value.to_string()
    };
    let y = a.y + a.h * 0.5 + 4.4;
    let room = a.w - 22.0;
    let mut s = shown.as_str();
    while p.fonts.width(s, 12.8) > room {
        let mut ch = s.chars();
        ch.next();
        s = ch.as_str();
    }
    let end = if s.is_empty() {
        p.text(placeholder, a.x + 10.0, y, 12.5, [0x6e, 0x71, 0x7a]);
        a.x + 10.0
    } else {
        p.text(s, a.x + 10.0, y, 12.8, TEXT)
    };
    if focused {
        p.rect(Area::new(end + 1.5, a.y + 7.0, 1.5, a.h - 14.0), 0.0, ACCENT, 1.0);
    }
}

fn draw_switch(p: &mut Painter, x: f32, y: f32, on: bool) {
    let track = Area::new(x, y, 34.0, 19.0);
    p.rect(track, 9.5, if on { ACCENT } else { [0x42, 0x45, 0x4e] }, 1.0);
    let kx = if on { x + 17.5 } else { x + 2.5 };
    p.rect(Area::new(kx, y + 2.5, 14.0, 14.0), 7.0, [0x15, 0x16, 0x19], 1.0);
}

fn draw_pill(p: &mut Painter, x: f32, y: f32, text: &str, bg: Rgb, fg: Rgb) -> f32 {
    let w = p.fonts.width_styled(Style::Bold, text, 10.8) + 16.0;
    let a = Area::new(x, y, w, 20.0);
    p.rect(a, 10.0, bg, 1.0);
    p.text_styled(Style::Bold, text, x + 8.0, y + 13.8, 10.8, fg);
    w
}

// ============================================================ Document Studio Rendering

#[allow(clippy::too_many_arguments)]
pub fn draw_studio(
    p: &mut Painter,
    w: f32,
    h: f32,
    state: &StudioState,
    pending: &PendingStudio,
    has_book: bool,
    is_pdf: bool,
    has_md: bool,
    md_est_pages: usize,
    redact_count: usize,
    redact_pages: usize,
    total_pages: usize,
    doc_title: &str,
    pointer: Option<(f32, f32)>,
) {
    let lay = compute_studio_layout(w, h, state, has_book, is_pdf, has_md);
    let card = lay.card;
    let rail_w = 196.0;

    // Dimmed backdrop
    p.rect(Area::new(0.0, 0.0, w, h), 0.0, EDGE, 0.56);

    // Subtle elevation halo
    p.rect(Area::new(card.x - 1.5, card.y - 1.5, card.w + 3.0, card.h + 4.0), 13.5, EDGE, 0.85);
    p.rect(card, 12.0, SURFACE, 1.0);

    // Left vertical navigation rail
    p.rect(Area::new(card.x, card.y, rail_w, card.h), 12.0, RAIL, 1.0);
    p.rect(Area::new(card.x + rail_w - 12.0, card.y, 12.0, card.h), 0.0, RAIL, 1.0);
    p.rect(Area::new(card.x + rail_w, card.y, 1.0, card.h), 0.0, EDGE, 1.0);

    // Studio brand header in rail
    p.text_styled(Style::Bold, "Document Studio", card.x + 18.0, card.y + 30.0, 14.0, TEXT);
    let short_title = p.fonts.elide(doc_title, 11.2, rail_w - 32.0);
    p.text(&short_title, card.x + 18.0, card.y + 46.5, 11.2, DIM);

    // Nav rail items
    for &(tab, area) in &lay.tabs {
        let active = tab == state.tab;
        let hov = hovered(pointer, area);
        if active {
            p.rect(area, 8.0, CARD_BG, 1.0);
            p.rect(Area::new(area.x, area.y + 9.0, 3.0, area.h - 18.0), 1.5, ACCENT, 1.0);
        } else if hov {
            p.rect(area, 8.0, BAR, 0.75);
        }
        let fg = if active { TEXT } else if hov { TEXT } else { DIM };
        p.text_styled(if active { Style::Bold } else { Style::Regular }, tab.label(), area.x + 12.0, area.y + 18.5, 12.8, fg);
        p.text(tab.subtitle(), area.x + 12.0, area.y + 34.0, 10.4, [0x7a, 0x7d, 0x86]);
        if tab == StudioTab::Redact && redact_count > 0 {
            let badge = redact_count.to_string();
            let bw = p.fonts.width_styled(Style::Bold, &badge, 10.0) + 10.0;
            let ba = Area::new(area.x + area.w - bw - 6.0, area.y + 8.0, bw, 16.0);
            p.rect(ba, 8.0, REDACT_RED, 1.0);
            p.text_styled(Style::Bold, &badge, ba.x + 5.0, ba.y + 11.5, 10.0, [0xff, 0xff, 0xff]);
        }
    }

    // Bottom shortcut hint in rail
    p.text("Esc to close", card.x + 18.0, card.y + card.h - 16.0, 10.8, [0x68, 0x6b, 0x74]);

    // Right pane header + close button
    let cx = card.x + rail_w + 22.0;
    let cw = card.w - rail_w - 44.0;
    let cy = card.y + 56.0;
    p.text_styled(Style::Bold, state.tab.label(), cx, card.y + 31.0, 16.5, TEXT);
    p.rect(Area::new(card.x + rail_w + 1.0, card.y + 46.0, card.w - rail_w - 1.0, 1.0), 0.0, EDGE, 0.85);

    if hovered(pointer, lay.close_btn) {
        p.rect(lay.close_btn, 6.0, RAISED, 1.0);
    }
    p.icon(Icon::Close, lay.close_btn, if hovered(pointer, lay.close_btn) { TEXT } else { DIM });

    match state.tab {
        StudioTab::Redact => {
            // Warning hero card
            let hero = Area::new(cx, cy + 4.0, cw, 92.0);
            p.rect(hero, 9.0, [0x2d, 0x20, 0x22], 1.0);
            p.stroke_rect(hero, 9.0, 1.0, REDACT_RED, 0.45);
            p.text_styled(Style::Bold, "True Permanent Redaction", hero.x + 16.0, hero.y + 26.0, 13.5, [0xff, 0x9b, 0x9b]);
            p.text("Scrubs underlying text glyphs, vector paths, and raster pixels beneath", hero.x + 16.0, hero.y + 49.0, 12.2, TEXT);
            p.text("each marked region. Redacted information cannot be copied or recovered.", hero.x + 16.0, hero.y + 68.0, 12.2, DIM);

            // Staged status card
            let stat = Area::new(cx, cy + 112.0, cw, 114.0);
            p.rect(stat, 9.0, CARD_BG, 1.0);
            p.stroke_rect(stat, 9.0, 1.0, BORDER_SOFT, 0.65);
            p.text_styled(Style::Bold, "Staged Redaction Marks", stat.x + 16.0, stat.y + 26.0, 13.0, TEXT);
            if redact_count == 0 {
                if pending.redacted {
                    draw_pill(p, stat.x + 16.0, stat.y + 40.0, "Permanent redactions applied — use Save As…", [0x45, 0x22, 0x24], [0xff, 0xa8, 0xa8]);
                    p.text("Redacted regions are scrubbed in memory. Click Save → Save As… when ready.", stat.x + 16.0, stat.y + 84.0, 11.8, DIM);
                } else {
                    p.text("No redaction regions staged yet.", stat.x + 16.0, stat.y + 52.0, 12.5, DIM);
                    p.text("Click 'Draw Redactions' to drag boxes on pages or redact selected text.", stat.x + 16.0, stat.y + 74.0, 11.8, [0x88, 0x8b, 0x94]);
                }
            } else {
                let msg = format!(
                    "{redact_count} {} staged across {redact_pages} {}",
                    if redact_count == 1 { "region" } else { "regions" },
                    if redact_pages == 1 { "page" } else { "pages" }
                );
                draw_pill(p, stat.x + 16.0, stat.y + 40.0, &msg, [0x45, 0x22, 0x24], [0xff, 0xa8, 0xa8]);
                p.text("Click 'Apply Redactions' to scrub pages in-place, then Save As… when ready.", stat.x + 16.0, stat.y + 84.0, 11.8, DIM);
            }

            // Workflow steps mini-guide
            let gy = cy + 244.0;
            for (i, step) in [
                "1. Enter Redact Mode and drag crimson boxes over sensitive content.",
                "2. Click 'Apply Redactions' to permanently scrub text, vectors & pixels.",
                "3. Use the header Save menu → Save As… to write the sanitized PDF.",
            ]
            .into_iter()
            .enumerate()
            {
                p.text(step, cx + 6.0, gy + i as f32 * 24.0, 12.0, DIM);
            }

            let btn_y = card.y + card.h - 62.0;
            draw_button(p, Area::new(cx, btn_y, 204.0, 38.0), "Draw Redactions on PDF", true, false, false, pointer);
            draw_button(
                p,
                Area::new(cx + 214.0, btn_y, 174.0, 38.0),
                "Apply Redactions",
                false,
                true,
                redact_count == 0,
                pointer,
            );
            draw_button(
                p,
                Area::new(cx + cw - 78.0, btn_y, 78.0, 38.0),
                "Clear",
                false,
                false,
                redact_count == 0,
                pointer,
            );
        }

        StudioTab::Security => {
            // Card 1: Metadata Inspector & Scrubber
            let meta_h = if state.is_encrypted { 118.0 } else { 142.0 };
            let mc = Area::new(cx, cy + 4.0, cw, meta_h);
            p.rect(mc, 9.0, CARD_BG, 1.0);
            p.stroke_rect(mc, 9.0, 1.0, BORDER_SOFT, 0.65);
            p.text_styled(Style::Bold, "Metadata Inspector", mc.x + 14.0, mc.y + 25.0, 13.2, TEXT);
            let scrub_btn = Area::new(cx + cw - 168.0, cy + 14.0, 154.0, 32.0);
            draw_button(
                p,
                scrub_btn,
                if pending.scrub_metadata { "Scrub Staged ✓" } else { "Scrub Metadata" },
                false,
                false,
                false,
                pointer,
            );

            if pending.scrub_metadata {
                draw_pill(p, mc.x + 14.0, mc.y + 42.0, "Staged — /Info, XMP & EXIF will be stripped on save", [0x1f, 0x35, 0x28], OK);
                p.text("Click 'Scrub Staged ✓' again to cancel before saving.", mc.x + 14.0, mc.y + 82.0, 11.4, DIM);
            } else if let Some(m) = &state.meta {
                let has_any = !m.info.is_empty() || m.xmp_bytes > 0 || m.exif_images > 0;
                if !has_any {
                    draw_pill(p, mc.x + 14.0, mc.y + 42.0, "Clean — No metadata detected", [0x1f, 0x35, 0x28], OK);
                } else {
                    let mut px = mc.x + 14.0;
                    let py = mc.y + 39.0;
                    if !m.info.is_empty() {
                        px += draw_pill(p, px, py, &format!("{} /Info fields", m.info.len()), [0x3b, 0x2e, 0x1e], ACCENT) + 8.0;
                    }
                    if m.xmp_bytes > 0 {
                        px += draw_pill(p, px, py, &format!("XMP {}", format_bytes(m.xmp_bytes as u64)), [0x3b, 0x24, 0x24], ALERT) + 8.0;
                    }
                    if m.exif_images > 0 {
                        draw_pill(p, px, py, &format!("{} EXIF/GPS images", m.exif_images), [0x3b, 0x24, 0x24], ALERT);
                    }
                    let max_rows = if state.is_encrypted { 2 } else { 3 };
                    for (i, (k, v)) in m.info.iter().take(max_rows).enumerate() {
                        let ry = mc.y + 78.0 + i as f32 * 19.0;
                        p.text_styled(Style::Bold, &format!("{k}:"), mc.x + 14.0, ry, 11.4, DIM);
                        let kw = p.fonts.width_styled(Style::Bold, &format!("{k}: "), 11.4);
                        let val = p.fonts.elide(v, 11.4, cw - kw - 32.0);
                        p.text(&val, mc.x + 14.0 + kw, ry, 11.4, TEXT);
                    }
                }
            } else {
                p.text("DjVu / virtual document — saving exports clean metadata-free PDF.", mc.x + 14.0, mc.y + 58.0, 12.0, DIM);
            }

            let mut y = cy + meta_h + 16.0;

            // Optional Unlock banner if source PDF is encrypted
            if state.is_encrypted {
                let uc = Area::new(cx, y, cw, 54.0);
                p.rect(uc, 9.0, [0x1d, 0x2f, 0x25], 1.0);
                p.stroke_rect(uc, 9.0, 1.0, OK, 0.5);
                p.text_styled(Style::Bold, "Encrypted PDF Unlocked", uc.x + 14.0, uc.y + 23.0, 12.8, OK);
                p.text(
                    if pending.unlock {
                        "Password will be removed when you save."
                    } else {
                        "Remove password protection on save."
                    },
                    uc.x + 14.0,
                    uc.y + 41.0,
                    11.5,
                    DIM,
                );
                draw_button(
                    p,
                    Area::new(cx + cw - 196.0, y + 11.0, 182.0, 32.0),
                    if pending.unlock { "Unlock Staged ✓" } else { "Remove Password" },
                    false,
                    false,
                    false,
                    pointer,
                );
                y += 66.0;
            }

            // Card 2: Protect PDF (AES-256 R6)
            let pc_h = (card.y + card.h - 68.0 - y).max(150.0);
            let pc = Area::new(cx, y, cw, pc_h);
            p.rect(pc, 9.0, CARD_BG, 1.0);
            p.stroke_rect(pc, 9.0, 1.0, BORDER_SOFT, 0.65);
            p.text_styled(Style::Bold, "Protect PDF  (AES-256 R6)", pc.x + 14.0, pc.y + 25.0, 13.2, TEXT);

            let show_btn = Area::new(cx + cw - 82.0, y + 12.0, 68.0, 24.0);
            p.rect(show_btn, 5.0, if hovered(pointer, show_btn) { RAISED } else { BAR }, 1.0);
            p.label(if state.show_pw { "Hide" } else { "Show" }, show_btn, 11.2, DIM);

            let field_w = (cw - 28.0 - 12.0) * 0.5;
            p.text("Open password (user)", cx + 14.0, y + 50.0, 11.4, DIM);
            p.text("Owner password (optional)", cx + 14.0 + field_w + 12.0, y + 50.0, 11.4, DIM);

            let inp_y = y + 58.0;
            draw_input(
                p,
                Area::new(cx + 14.0, inp_y, field_w, 32.0),
                &state.user_pw,
                "Enter password…",
                !state.show_pw,
                state.focus == Some(StudioField::UserPw),
            );
            draw_input(
                p,
                Area::new(cx + 14.0 + field_w + 12.0, inp_y, field_w, 32.0),
                &state.owner_pw,
                "Same as user",
                !state.show_pw,
                state.focus == Some(StudioField::OwnerPw),
            );

            // Permissions pills
            let perm_y = inp_y + 44.0;
            let pw = (cw - 28.0 - 24.0) * 0.25;
            let perms = [
                ("Print", state.perm_print),
                ("Copy", state.perm_copy),
                ("Modify", state.perm_modify),
                ("Annotate", state.perm_annotate),
            ];
            for (i, &(lbl, on)) in perms.iter().enumerate() {
                let pa = Area::new(cx + 14.0 + i as f32 * (pw + 8.0), perm_y, pw, 28.0);
                p.rect(pa, 6.0, if on { [0x38, 0x30, 0x24] } else { INPUT_BG }, 1.0);
                p.stroke_rect(pa, 6.0, 1.0, if on { ACCENT } else { BORDER_SOFT }, if on { 0.85 } else { 0.7 });
                let chk = Area::new(pa.x + 8.0, pa.y + 7.0, 14.0, 14.0);
                if on {
                    p.check(chk, ACCENT);
                } else {
                    p.stroke_rect(chk, 3.0, 1.0, DIM, 0.6);
                }
                p.text(lbl, pa.x + 26.0, pa.y + 18.0, 11.8, if on { TEXT } else { DIM });
            }
            if pc_h >= 172.0 {
                p.text(
                    "ISO 32000-2 AES-256-CBC (R6). Blank owner password reuses the open password.",
                    cx + 14.0,
                    perm_y + 48.0,
                    11.0,
                    [0x7c, 0x80, 0x8a],
                );
            }

            let can_enc = !state.user_pw.is_empty() || !state.owner_pw.is_empty() || pending.encrypt.is_some();
            if pending.encrypt.is_some() {
                draw_pill(p, cx, card.y + card.h - 48.0, "AES-256 encryption staged for save", [0x38, 0x30, 0x24], ACCENT);
            }
            draw_button(
                p,
                Area::new(cx + cw - 178.0, card.y + card.h - 56.0, 178.0, 36.0),
                if pending.encrypt.is_some() && state.user_pw.is_empty() && state.owner_pw.is_empty() {
                    "Clear Encryption"
                } else {
                    "Apply Encryption"
                },
                true,
                false,
                !can_enc,
                pointer,
            );
        }

        StudioTab::Optimize => {
            // Current file size bar
            let sz_bar = Area::new(cx, cy + 4.0, cw, 38.0);
            p.rect(sz_bar, 8.0, CARD_BG, 1.0);
            p.text("Current file size:", sz_bar.x + 14.0, sz_bar.y + 23.0, 12.4, DIM);
            let sz_str = if state.file_size > 0 { format_bytes(state.file_size) } else { "In-memory".into() };
            p.text_styled(Style::Bold, &sz_str, sz_bar.x + 126.0, sz_bar.y + 23.0, 13.0, TEXT);
            let pg_str = format!("{total_pages} {}", if total_pages == 1 { "page" } else { "pages" });
            let pw_str = p.fonts.width(&pg_str, 12.0);
            p.text(&pg_str, sz_bar.x + sz_bar.w - pw_str - 14.0, sz_bar.y + 23.0, 12.0, DIM);

            // 3 Preset cards
            let pw = (cw - 20.0) / 3.0;
            let py = cy + 56.0;
            let presets = [
                (OptPreset::Lossless, "Lossless", "Recompress + dedup", "Zero quality loss"),
                (OptPreset::Balanced, "Balanced", "+ Scrub metadata", "Best for sharing"),
                (OptPreset::Compact, "Compact", "+ 150 DPI scans", "Smallest file size"),
            ];
            for (i, (preset, title, sub1, sub2)) in presets.into_iter().enumerate() {
                let pa = Area::new(cx + i as f32 * (pw + 10.0), py, pw, 74.0);
                let sel = state.opt_preset == preset;
                p.rect(pa, 8.0, if sel { [0x33, 0x2d, 0x24] } else { CARD_BG }, 1.0);
                p.stroke_rect(pa, 8.0, if sel { 1.4 } else { 1.0 }, if sel { ACCENT } else { BORDER_SOFT }, 0.9);
                p.text_styled(Style::Bold, title, pa.x + 12.0, pa.y + 24.0, 13.0, if sel { ACCENT } else { TEXT });
                p.text(sub1, pa.x + 12.0, pa.y + 44.0, 11.2, TEXT);
                p.text(sub2, pa.x + 12.0, pa.y + 60.0, 10.6, DIM);
            }

            // Toggle rows
            let mut ry = py + 94.0;
            let dpi_lbl = match state.opt_downsample_dpi {
                None => "Off (keep original)",
                Some(150) => "150 DPI (eBook / screen)",
                Some(d) => if d <= 110 { "110 DPI (compact web)" } else { "150 DPI" },
            };
            let rows = [
                ("Recompress content & font streams", "Best Flate compression", Some(state.opt_recompress), ""),
                ("Deduplicate shared fonts & images", "Merge identical indirect objects", Some(state.opt_dedup), ""),
                ("Strip metadata & image EXIF/GPS", "Remove /Info, XMP & camera tags", Some(state.opt_strip_meta), ""),
                ("Downsample oversized raster scans", "Click to cycle target DPI", None, dpi_lbl),
            ];
            for (title, sub, toggle, badge) in rows {
                let ra = Area::new(cx, ry, cw, 38.0);
                p.rect(ra, 7.0, if hovered(pointer, ra) { [0x2c, 0x2f, 0x36] } else { CARD_BG }, 1.0);
                p.text(title, ra.x + 14.0, ra.y + 17.0, 12.4, TEXT);
                p.text(sub, ra.x + 14.0, ra.y + 31.5, 10.6, DIM);
                if let Some(on) = toggle {
                    draw_switch(p, ra.x + ra.w - 48.0, ra.y + 9.5, on);
                } else {
                    let bw = p.fonts.width_styled(Style::Bold, badge, 11.0) + 18.0;
                    let ba = Area::new(ra.x + ra.w - bw - 12.0, ra.y + 8.0, bw, 22.0);
                    let active = state.opt_downsample_dpi.is_some();
                    p.rect(ba, 6.0, if active { [0x38, 0x30, 0x24] } else { INPUT_BG }, 1.0);
                    p.stroke_rect(ba, 6.0, 1.0, if active { ACCENT } else { BORDER_SOFT }, 0.85);
                    p.label(badge, ba, 11.0, if active { ACCENT } else { DIM });
                }
                ry += 44.0;
            }

            if pending.optimize.is_some() {
                draw_pill(p, cx, card.y + card.h - 48.0, "Optimization staged for save", [0x1f, 0x35, 0x28], OK);
            }
            draw_button(
                p,
                Area::new(cx + cw - 178.0, card.y + card.h - 56.0, 178.0, 36.0),
                "Apply Optimization",
                true,
                false,
                false,
                pointer,
            );
        }

        StudioTab::Stamp => {
            let prev_w = 148.0;
            let form_w = cw - prev_w - 18.0;

            p.text_styled(Style::Bold, "Diagonal Watermark", cx, cy + 22.0, 13.0, TEXT);
            draw_input(
                p,
                Area::new(cx, cy + 36.0, form_w, 32.0),
                &state.wm_text,
                "Leave blank for no watermark…",
                false,
                state.focus == Some(StudioField::WatermarkText),
            );

            // Angle
            let ay = cy + 80.0;
            p.text("Angle", cx, ay + 17.0, 11.8, DIM);
            for (i, &(_, lbl)) in WM_ANGLES.iter().enumerate() {
                let a = Area::new(cx + 58.0 + i as f32 * 52.0, ay, 46.0, 26.0);
                let sel = state.wm_angle_idx == i;
                p.rect(a, 6.0, if sel { [0x38, 0x30, 0x24] } else { CARD_BG }, 1.0);
                p.stroke_rect(a, 6.0, 1.0, if sel { ACCENT } else { BORDER_SOFT }, 0.9);
                p.label(lbl, a, 11.5, if sel { ACCENT } else { TEXT });
            }

            // Opacity
            let oy = cy + 114.0;
            p.text("Opacity", cx, oy + 17.0, 11.8, DIM);
            for (i, &(_, lbl)) in WM_OPACITIES.iter().enumerate() {
                let a = Area::new(cx + 58.0 + i as f32 * 52.0, oy, 46.0, 26.0);
                let sel = state.wm_opacity_idx == i;
                p.rect(a, 6.0, if sel { [0x38, 0x30, 0x24] } else { CARD_BG }, 1.0);
                p.stroke_rect(a, 6.0, 1.0, if sel { ACCENT } else { BORDER_SOFT }, 0.9);
                p.label(lbl, a, 11.5, if sel { ACCENT } else { TEXT });
            }

            // Color swatches
            let col_y = cy + 150.0;
            p.text("Color", cx, col_y + 15.0, 11.8, DIM);
            for (i, &(rgb, _, _)) in WM_COLORS.iter().enumerate() {
                let a = Area::new(cx + 58.0 + i as f32 * 30.0, col_y, 22.0, 22.0);
                p.rect(a, 11.0, rgb, 1.0);
                if state.wm_color_idx == i {
                    p.stroke_rect(Area::new(a.x - 2.5, a.y - 2.5, a.w + 5.0, a.h + 5.0), 13.5, 1.6, TEXT, 1.0);
                }
            }

            // Headers & Footers
            p.text_styled(Style::Bold, "Headers & Page Numbers", cx, cy + 206.0, 13.0, TEXT);
            p.text("Header", cx, cy + 228.0, 11.0, DIM);
            draw_input(
                p,
                Area::new(cx, cy + 234.0, form_w, 32.0),
                &state.hf_header,
                "Optional top header…",
                false,
                state.focus == Some(StudioField::HeaderText),
            );
            p.text("Footer", cx, cy + 288.0, 11.0, DIM);
            draw_input(
                p,
                Area::new(cx, cy + 294.0, form_w, 32.0),
                &state.hf_footer,
                "e.g. Page {page} of {total}",
                false,
                state.focus == Some(StudioField::FooterText),
            );

            // Quick token chips
            let chip_y = cy + 334.0;
            let presets: [(&str, f32); 3] = [
                ("Page {page} of {total}", 138.0),
                ("{page}", 54.0),
                ("{title}", 56.0),
            ];
            let mut tx = cx;
            for (tok, tw) in presets {
                let ca = Area::new(tx, chip_y, tw, 24.0);
                p.rect(ca, 6.0, if hovered(pointer, ca) { RAISED } else { CARD_BG }, 1.0);
                p.stroke_rect(ca, 6.0, 1.0, BORDER_SOFT, 0.8);
                p.label(tok, ca, 10.8, DIM);
                tx += tw + 8.0;
            }

            // Live miniature white-page preview on right!
            let prev = Area::new(cx + form_w + 18.0, cy + 16.0, prev_w, 210.0);
            draw_stamp_preview(p, prev, state, total_pages.max(1), doc_title);
            p.text("Live Preview", prev.x + (prev.w - p.fonts.width("Live Preview", 11.0)) * 0.5, prev.y + prev.h + 18.0, 11.0, DIM);

            let can_stamp = state.watermark_config().is_some() || state.header_footer_config(doc_title).is_some();
            draw_button(
                p,
                Area::new(cx + cw - 178.0, card.y + card.h - 56.0, 178.0, 36.0),
                "Apply Stamp",
                true,
                false,
                !can_stamp,
                pointer,
            );
        }

        StudioTab::Convert => {
            if has_md {
                let c1 = Area::new(cx, cy + 8.0, cw, 182.0);
                p.rect(c1, 10.0, CARD_BG, 1.0);
                p.stroke_rect(c1, 10.0, 1.0, ACCENT, 0.45);
                p.text_styled(Style::Bold, "Export Markdown + LaTeX → PDF", c1.x + 16.0, c1.y + 28.0, 14.0, TEXT);
                draw_pill(
                    p,
                    c1.x + cw - 116.0,
                    c1.y + 14.0,
                    &format!("~{} {}", md_est_pages.max(1), if md_est_pages <= 1 { "page" } else { "pages" }),
                    [0x38, 0x30, 0x24],
                    ACCENT,
                );
                p.text("Renders your full Markdown document with native LaTeX equations,", c1.x + 16.0, c1.y + 56.0, 12.2, DIM);
                p.text("Mermaid diagrams, syntax-highlighted code, tables, searchable text,", c1.x + 16.0, c1.y + 75.0, 12.2, DIM);
                p.text("and clickable links on a clean A4 white-paper print theme.", c1.x + 16.0, c1.y + 94.0, 12.2, DIM);
                draw_button(
                    p,
                    Area::new(cx + 16.0, cy + 132.0, 224.0, 38.0),
                    "Export to PDF…  (Ctrl+Shift+E)",
                    true,
                    false,
                    false,
                    pointer,
                );
            } else if has_book {
                // Card 1: PDF -> Markdown
                let c1 = Area::new(cx, cy + 6.0, cw, 160.0);
                p.rect(c1, 10.0, CARD_BG, 1.0);
                p.stroke_rect(c1, 10.0, 1.0, BORDER_SOFT, 0.7);
                p.text_styled(Style::Bold, "Extract PDF → Markdown", c1.x + 16.0, c1.y + 28.0, 13.8, TEXT);
                p.text("Reconstructs headings, paragraphs, bullet lists, and tables from the", c1.x + 16.0, c1.y + 54.0, 12.1, DIM);
                p.text("document layout while stripping repeating headers and page numbers.", c1.x + 16.0, c1.y + 73.0, 12.1, DIM);
                draw_button(
                    p,
                    Area::new(cx + 16.0, cy + 114.0, 206.0, 36.0),
                    "Open in Markdown Editor",
                    true,
                    false,
                    false,
                    pointer,
                );
                draw_button(
                    p,
                    Area::new(cx + 232.0, cy + 114.0, 140.0, 36.0),
                    "Save as .md…",
                    false,
                    false,
                    false,
                    pointer,
                );

                // Card 2: Visual & Text PDF Diff
                let c2 = Area::new(cx, cy + 184.0, cw, 154.0);
                p.rect(c2, 10.0, CARD_BG, 1.0);
                p.stroke_rect(c2, 10.0, 1.0, BORDER_SOFT, 0.7);
                p.text_styled(Style::Bold, "Visual & Text PDF Diff", c2.x + 16.0, c2.y + 28.0, 13.8, TEXT);
                p.text("Compare this PDF against another revision with pixel-level Red/Green", c2.x + 16.0, c2.y + 54.0, 12.1, DIM);
                p.text("overlays, side-by-side pages, and line-by-line text diffs.", c2.x + 16.0, c2.y + 73.0, 12.1, DIM);
                draw_button(
                    p,
                    Area::new(cx + 16.0, cy + 284.0, 220.0, 36.0),
                    if is_pdf { "Compare with Another PDF…" } else { "PDF files only" },
                    false,
                    false,
                    !is_pdf,
                    pointer,
                );
            }
        }
    }

    p.stroke_rect(card, 12.0, 1.0, BORDER_SOFT, 0.75);
}

fn draw_stamp_preview(p: &mut Painter, a: Area, state: &StudioState, total_pages: usize, doc_title: &str) {
    // Drop shadow + crisp paper sheet
    p.rect(Area::new(a.x + 2.0, a.y + 3.0, a.w, a.h), 5.0, EDGE, 0.7);
    p.rect(a, 4.0, [0xf8, 0xf8, 0xf6], 1.0);

    // Faux printed document lines so watermark contrast is obvious
    for i in 0..10 {
        let ly = a.y + 34.0 + i as f32 * 14.0;
        let lw = if i == 0 { a.w * 0.52 } else if i % 4 == 3 { a.w * 0.65 } else { a.w - 28.0 };
        let lh = if i == 0 { 5.0 } else { 3.0 };
        p.rect(Area::new(a.x + 14.0, ly, lw, lh), 1.5, [0xd8, 0xda, 0xdf], 1.0);
    }

    let expand = |tmpl: &str| {
        tmpl.replace("{page}", "1")
            .replace("{total}", &total_pages.to_string())
            .replace("{title}", doc_title)
    };
    if !state.hf_header.trim().is_empty() {
        let s = p.fonts.elide(&expand(state.hf_header.trim()), 7.8, a.w - 16.0);
        let tw = p.fonts.width(&s, 7.8);
        p.text(&s, a.x + (a.w - tw) * 0.5, a.y + 16.0, 7.8, [0x58, 0x5c, 0x66]);
    }
    if !state.hf_footer.trim().is_empty() {
        let s = p.fonts.elide(&expand(state.hf_footer.trim()), 7.8, a.w - 16.0);
        let tw = p.fonts.width(&s, 7.8);
        p.text(&s, a.x + (a.w - tw) * 0.5, a.y + a.h - 10.0, 7.8, [0x58, 0x5c, 0x66]);
    }

    // Rotated diagonal watermark preview rendered directly onto `p.pix`
    let wm = state.wm_text.trim();
    if !wm.is_empty() {
        let rgb = WM_COLORS[state.wm_color_idx].0;
        let alpha = (WM_OPACITIES[state.wm_opacity_idx].0 as f32 * 1.5).clamp(0.18, 0.72);
        let deg = -(WM_ANGLES[state.wm_angle_idx].0 as f32); // screen Y-down vs PDF Y-up
        let size = (18.0f32).min((a.w * 1.05) / (wm.chars().count().max(4) as f32 * 0.62)).max(9.0);
        let tw = p.fonts.width_styled(Style::Bold, wm, size);
        let cx = a.x + a.w * 0.5;
        let cy = a.y + a.h * 0.5;
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba(rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0, alpha).unwrap());
        paint.anti_alias = true;

        // Build rotated glyph paths clipped inside paper sheet
        let mut cursor_x = -tw * 0.5;
        let rad = deg.to_radians();
        let (sin_a, cos_a) = rad.sin_cos();
        let k = p.pix.width() as f32 / (a.x + a.w).max(1.0);
        let _ = k; // use Painter's exact coordinate system via clip mask? Even simpler: render into tiny Pixmap and composite!
        let mut sub = Painter::new(a, 2.0, p.fonts);
        let sub_to_px = Transform::from_scale(2.0, 2.0)
            .pre_translate(-a.x, -a.y);
        let rot_tf = Transform::from_row(cos_a, sin_a, -sin_a, cos_a, cx, cy);
        for c in wm.chars() {
            if let Some(outline) = p.fonts.outline(Style::Bold, c) {
                let glyph_tf = Transform::from_scale(size, size)
                    .post_translate(cursor_x, size * 0.34)
                    .post_concat(rot_tf)
                    .post_concat(sub_to_px);
                sub.pix.fill_path(&outline, &paint, FillRule::Winding, glyph_tf, None);
            }
            cursor_x += p.fonts.char_width(Style::Bold, c, size);
        }
        p.draw_pixmap(&sub.pix, a);
    }
    p.stroke_rect(a, 4.0, 1.0, BORDER_SOFT, 0.8);
}

// ============================================================ Redact Mode Sub-Bar & Overlays

struct RedactBarLayout {
    sel_btn: Area,
    apply_btn: Area,
    clear_btn: Area,
    done_btn: Area,
}

fn redact_bar_layout(w: f32, bar_y: f32) -> RedactBarLayout {
    let y = bar_y + 5.0;
    let h = SUB_BAR_H - 10.0;
    let done_btn = Area::new(w - 76.0, y, 66.0, h);
    let clear_btn = Area::new(done_btn.x - 68.0, y, 60.0, h);
    let apply_btn = Area::new(clear_btn.x - 146.0, y, 138.0, h);
    let sel_btn = Area::new(apply_btn.x - 142.0, y, 134.0, h);
    RedactBarLayout { sel_btn, apply_btn, clear_btn, done_btn }
}

pub fn redact_bar_hit(
    w: f32,
    bar_y: f32,
    staged_count: usize,
    has_selection: bool,
    x: f32,
    y: f32,
) -> Option<RedactBarHit> {
    if y < bar_y || y >= bar_y + SUB_BAR_H {
        return None;
    }
    let l = redact_bar_layout(w, bar_y);
    if l.done_btn.has(x, y) {
        return Some(RedactBarHit::Done);
    }
    if staged_count > 0 && l.clear_btn.has(x, y) {
        return Some(RedactBarHit::Clear);
    }
    if staged_count > 0 && l.apply_btn.has(x, y) {
        return Some(RedactBarHit::ApplySave);
    }
    if has_selection && l.sel_btn.has(x, y) {
        return Some(RedactBarHit::RedactSelection);
    }
    None
}

pub fn draw_redact_bar(
    p: &mut Painter,
    w: f32,
    bar_y: f32,
    staged_count: usize,
    staged_pages: usize,
    has_selection: bool,
    pointer: Option<(f32, f32)>,
) {
    let bar = Area::new(0.0, bar_y, w, SUB_BAR_H);
    p.rect(bar, 0.0, [0x2a, 0x1e, 0x20], 1.0);
    p.rect(Area::new(0.0, bar_y + SUB_BAR_H - 1.0, w, 1.0), 0.0, REDACT_RED, 0.55);

    let mut x = 14.0;
    x += draw_pill(p, x, bar_y + 10.0, "REDACT MODE", REDACT_RED, [0xff, 0xff, 0xff]) + 12.0;

    let info = if staged_count == 0 {
        "Drag boxes over sensitive content to permanently scrub".to_string()
    } else {
        format!(
            "{staged_count} {} on {staged_pages} {}  •  Click mark + Del to remove",
            if staged_count == 1 { "redaction" } else { "redactions" },
            if staged_pages == 1 { "page" } else { "pages" }
        )
    };
    let l = redact_bar_layout(w, bar_y);
    let max_info = (l.sel_btn.x - x - 12.0).max(40.0);
    let elided = p.fonts.elide(&info, 12.0, max_info);
    p.text(&elided, x, bar_y + 24.5, 12.0, TEXT);

    if has_selection {
        draw_button(p, l.sel_btn, "Redact Selection", false, false, false, pointer);
    }
    draw_button(p, l.apply_btn, "Apply Redactions", false, true, staged_count == 0, pointer);
    draw_button(p, l.clear_btn, "Clear", false, false, staged_count == 0, pointer);
    draw_button(p, l.done_btn, "Done", false, false, false, pointer);
}

#[allow(clippy::too_many_arguments)]
pub fn draw_page_redactions(
    p: &mut Painter,
    placed: &Placed,
    crop: Rect,
    rot: i32,
    pane: [i32; 4],
    k: f32,
    boxes: &[RedactionRect],
    selected: Option<usize>,
    draft: Option<[f64; 4]>,
) {
    let mut draw_one = |r: [f64; 4], is_sel: bool, is_draft: bool| {
        let (x0, y0) = annot_ui::page_pt_to_screen(placed, crop, rot, pane, k, r[0], r[1]);
        let (x1, y1) = annot_ui::page_pt_to_screen(placed, crop, rot, pane, k, r[2], r[3]);
        let a = Area::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs());
        if a.w < 1.0 || a.h < 1.0 {
            return;
        }
        p.rect(a, 2.0, [0x12, 0x10, 0x12], if is_draft { 0.48 } else { 0.74 });
        p.rect(a, 2.0, REDACT_RED, if is_draft { 0.25 } else { 0.22 });
        p.stroke_rect(a, 2.0, if is_sel { 2.2 } else { 1.5 }, if is_sel { ACCENT } else { REDACT_RED }, 0.95);
        if a.w >= 46.0 && a.h >= 16.0 {
            p.label("REDACT", a, 9.8, [0xff, 0xb8, 0xb8]);
        }
    };
    for (i, b) in boxes.iter().enumerate() {
        draw_one([b.rect.x0, b.rect.y0, b.rect.x1, b.rect.y1], selected == Some(i), false);
    }
    if let Some(d) = draft {
        draw_one(d, false, true);
    }
}

// ============================================================ Interactive PDF Diff Mode

struct DiffBarLayout {
    overlay_btn: Area,
    side_btn: Area,
    text_btn: Area,
    prev_pg: Area,
    next_pg: Area,
    prev_chg: Area,
    next_chg: Area,
    close_btn: Area,
}

fn diff_bar_layout(w: f32, bar_y: f32) -> DiffBarLayout {
    let y = bar_y + 6.0;
    let h = SUB_BAR_H - 12.0;
    let overlay_btn = Area::new(14.0, y, 76.0, h);
    let side_btn = Area::new(overlay_btn.x + 76.0, y, 92.0, h);
    let text_btn = Area::new(side_btn.x + 92.0, y, 76.0, h);

    let close_btn = Area::new(w - 92.0, y, 80.0, h);
    let next_chg = Area::new(close_btn.x - 108.0, y, 98.0, h);
    let prev_chg = Area::new(next_chg.x - 102.0, y, 98.0, h);
    let next_pg = Area::new(prev_chg.x - 38.0, y, 28.0, h);
    let prev_pg = Area::new(next_pg.x - 98.0, y, 28.0, h);
    DiffBarLayout { overlay_btn, side_btn, text_btn, prev_pg, next_pg, prev_chg, next_chg, close_btn }
}

pub fn diff_bar_hit(w: f32, bar_y: f32, _diff: &DiffState, x: f32, y: f32) -> Option<DiffBarHit> {
    if y < bar_y || y >= bar_y + SUB_BAR_H {
        return None;
    }
    let l = diff_bar_layout(w, bar_y);
    if l.overlay_btn.has(x, y) {
        return Some(DiffBarHit::Mode(DiffViewMode::Overlay));
    }
    if l.side_btn.has(x, y) {
        return Some(DiffBarHit::Mode(DiffViewMode::SideBySide));
    }
    if l.text_btn.has(x, y) {
        return Some(DiffBarHit::Mode(DiffViewMode::TextDiff));
    }
    if l.prev_pg.has(x, y) {
        return Some(DiffBarHit::PrevPage);
    }
    if l.next_pg.has(x, y) {
        return Some(DiffBarHit::NextPage);
    }
    if l.prev_chg.has(x, y) {
        return Some(DiffBarHit::PrevChange);
    }
    if l.next_chg.has(x, y) {
        return Some(DiffBarHit::NextChange);
    }
    if l.close_btn.has(x, y) {
        return Some(DiffBarHit::Close);
    }
    None
}

pub fn draw_diff_bar(p: &mut Painter, w: f32, bar_y: f32, diff: &DiffState, pointer: Option<(f32, f32)>) {
    let bar = Area::new(0.0, bar_y, w, SUB_BAR_H);
    p.rect(bar, 0.0, [0x20, 0x24, 0x2c], 1.0);
    p.rect(Area::new(0.0, bar_y + SUB_BAR_H - 1.0, w, 1.0), 0.0, BLUE_SOFT, 0.55);

    let l = diff_bar_layout(w, bar_y);

    // Segmented mode pill
    let seg_bg = Area::new(l.overlay_btn.x, l.overlay_btn.y, l.text_btn.x + l.text_btn.w - l.overlay_btn.x, l.overlay_btn.h);
    p.rect(seg_bg, 7.0, CANVAS, 1.0);
    p.stroke_rect(seg_bg, 7.0, 1.0, BORDER_SOFT, 0.85);
    for (mode, a, lbl) in [
        (DiffViewMode::Overlay, l.overlay_btn, "Overlay"),
        (DiffViewMode::SideBySide, l.side_btn, "Side-by-Side"),
        (DiffViewMode::TextDiff, l.text_btn, "Text Diff"),
    ] {
        let on = diff.view_mode == mode;
        let inner = Area::new(a.x + 2.0, a.y + 2.0, a.w - 4.0, a.h - 4.0);
        if on {
            p.rect(inner, 5.5, RAISED, 1.0);
        } else if hovered(pointer, a) {
            p.rect(inner, 5.5, BAR, 0.8);
        }
        p.label(lbl, a, 11.8, if on { ACCENT } else { TEXT });
    }

    // Center summary badge
    let chg = diff.changed_pages_count();
    let other_name = diff
        .other_path
        .file_name()
        .map_or_else(|| "Compare.pdf".into(), |s| s.to_string_lossy().into_owned());
    let summary = format!(
        "vs {other_name}  •  {chg}/{} pages changed  (+{} / -{})",
        diff.total_pages, diff.summary.total_added, diff.summary.total_removed
    );
    let sx = l.text_btn.x + l.text_btn.w + 14.0;
    let avail = (l.prev_pg.x - sx - 12.0).max(0.0);
    if avail > 60.0 {
        let s = p.fonts.elide(&summary, 11.8, avail);
        p.text(&s, sx, bar_y + 24.5, 11.8, DIM);
    }

    // Page switcher
    draw_button(p, l.prev_pg, "◀", false, false, diff.page == 0, pointer);
    let pg_a = Area::new(l.prev_pg.x + l.prev_pg.w + 2.0, l.prev_pg.y, l.next_pg.x - (l.prev_pg.x + l.prev_pg.w) - 4.0, l.prev_pg.h);
    p.label(&format!("{} / {}", diff.page + 1, diff.total_pages), pg_a, 12.0, TEXT);
    draw_button(p, l.next_pg, "▶", false, false, diff.page + 1 >= diff.total_pages, pointer);

    // Jump between changed pages
    draw_button(p, l.prev_chg, "◀ Prev Diff", false, false, chg == 0, pointer);
    draw_button(p, l.next_chg, "Next Diff ▶", false, false, chg == 0, pointer);
    draw_button(p, l.close_btn, "Exit Diff", false, false, false, pointer);
}

fn u32_rgb_to_pixmap(w: u32, h: u32, px: &[u32]) -> Option<Pixmap> {
    let mut pix = Pixmap::new(w, h)?;
    let dst = pix.data_mut();
    for (src_px, dst_px) in px.iter().zip(dst.chunks_exact_mut(4)) {
        dst_px[0] = ((src_px >> 16) & 0xFF) as u8;
        dst_px[1] = ((src_px >> 8) & 0xFF) as u8;
        dst_px[2] = (src_px & 0xFF) as u8;
        dst_px[3] = 255;
    }
    Some(pix)
}

fn render_doc_page_fit(doc: &Arc<Document>, page: usize, max_w: u32, max_h: u32) -> Option<Pixmap> {
    if page >= doc.pages.count() {
        return None;
    }
    let page_obj = doc.pages.page(doc, page).ok()?;
    let (pw, ph) = page_obj.size();
    if pw <= 0.0 || ph <= 0.0 {
        return None;
    }
    let scale = ((max_w as f64 / pw).min(max_h as f64 / ph)).clamp(0.15, 3.0);
    let w = (pw * scale).round().max(1.0) as u32;
    let h = (ph * scale).round().max(1.0) as u32;
    let img = Renderer::new(doc.clone()).render(&page_obj, w, h, &Cancel::default())?;
    let mut pix = Pixmap::new(img.pixmap.width(), img.pixmap.height())?;
    pix.data_mut().copy_from_slice(img.pixmap.data());
    Some(pix)
}

pub fn draw_diff_view(
    f: &mut Frame,
    fonts: &Fonts,
    k: f32,
    area: Area,
    diff: &mut DiffState,
    doc_a: &Arc<Document>,
    title_a: &str,
) {
    let px_area = [
        (area.x * k).round() as i32,
        (area.y * k).round() as i32,
        (area.w * k).round().max(1.0) as i32,
        (area.h * k).round().max(1.0) as i32,
    ];
    f.fill(px_area, pack(CANVAS));

    let page = diff.page;
    let title_b = diff
        .other_path
        .file_name()
        .map_or_else(|| "Compare.pdf".into(), |s| s.to_string_lossy().into_owned());

    match diff.view_mode {
        DiffViewMode::Overlay => {
            let max_w = ((area.w - 48.0).max(160.0) * k).round() as u32;
            let max_h = ((area.h - 74.0).max(160.0) * k).round() as u32;
            let need = diff
                .overlay_cache
                .as_ref()
                .is_none_or(|c| c.page != page || c.max_w != max_w || c.max_h != max_h);
            if need {
                if let Some((dw, dh, px, ratio)) =
                    render_visual_diff(doc_a, &diff.other_doc, page, max_w, max_h, &Cancel::default())
                {
                    if let Some(pix) = u32_rgb_to_pixmap(dw, dh, &px) {
                        diff.overlay_cache = Some(CachedDiffOverlay {
                            page,
                            max_w,
                            max_h,
                            pix,
                            changed_ratio: ratio,
                        });
                    }
                }
            }
            let mut p = Painter::new(area, k, fonts);
            if let Some(cached) = &diff.overlay_cache {
                let lw = cached.pix.width() as f32 / k;
                let lh = cached.pix.height() as f32 / k;
                let dst = Area::new(
                    area.x + (area.w - lw) * 0.5,
                    area.y + 18.0 + ((area.h - 62.0 - lh) * 0.5).max(0.0),
                    lw,
                    lh,
                );
                p.rect(Area::new(dst.x - 1.0, dst.y - 1.0, dst.w + 2.0, dst.h + 2.0), 3.0, EDGE, 0.9);
                p.draw_pixmap(&cached.pix, dst);

                // Floating legend pill at bottom center
                let pct = cached.changed_ratio * 100.0;
                let leg_w = 420.0f32.min(area.w - 32.0);
                let leg = Area::new(area.x + (area.w - leg_w) * 0.5, area.y + area.h - 38.0, leg_w, 28.0);
                p.rect(leg, 14.0, BAR, 0.96);
                p.stroke_rect(leg, 14.0, 1.0, BORDER_SOFT, 0.8);
                let mut lx = leg.x + 16.0;
                for (col, lbl) in [
                    ([0xdc, 0x32, 0x32], "Removed"),
                    ([0x24, 0xa8, 0x52], "Added"),
                    ([0xdc, 0x82, 0x1e], "Changed"),
                ] {
                    p.rect(Area::new(lx, leg.y + 9.0, 10.0, 10.0), 5.0, col, 1.0);
                    lx += 15.0;
                    p.text(lbl, lx, leg.y + 18.0, 11.4, TEXT);
                    lx += fonts.width(lbl, 11.4) + 16.0;
                }
                let stat = format!("{pct:.2}% pixels differ");
                let sw = fonts.width_styled(Style::Bold, &stat, 11.4);
                p.text_styled(
                    Style::Bold,
                    &stat,
                    leg.x + leg.w - sw - 14.0,
                    leg.y + 18.0,
                    11.4,
                    if pct > 0.01 { ACCENT } else { OK },
                );
            }
            f.over(&p.pix, px_area[0], px_area[1]);
        }

        DiffViewMode::SideBySide => {
            let slot_w = ((area.w - 48.0) * 0.5).max(120.0);
            let max_w = (slot_w * k).round() as u32;
            let max_h = ((area.h - 62.0).max(160.0) * k).round() as u32;
            let need = diff
                .side_cache
                .as_ref()
                .is_none_or(|c| c.page != page || c.max_w != max_w || c.max_h != max_h);
            if need {
                let left = render_doc_page_fit(doc_a, page, max_w, max_h);
                let right = render_doc_page_fit(&diff.other_doc, page, max_w, max_h);
                diff.side_cache = Some(CachedSideBySide { page, max_w, max_h, left, right });
            }
            let mut p = Painter::new(area, k, fonts);
            let slots = [
                (area.x + 16.0, format!("Original: {title_a}"), REDACT_RED, true),
                (area.x + 32.0 + slot_w, format!("Compare: {title_b}"), OK, false),
            ];
            for (sx, hdr, accent, is_left) in slots {
                let pill_w = (fonts.width_styled(Style::Bold, &hdr, 11.5) + 20.0).min(slot_w);
                let pa = Area::new(sx + (slot_w - pill_w) * 0.5, area.y + 10.0, pill_w, 22.0);
                p.rect(pa, 11.0, CARD_BG, 1.0);
                p.stroke_rect(pa, 11.0, 1.0, accent, 0.55);
                let el = fonts.elide(&hdr, 11.5, pill_w - 16.0);
                p.label(&el, pa, 11.5, TEXT);

                let pix_opt = diff.side_cache.as_ref().and_then(|c| if is_left { c.left.as_ref() } else { c.right.as_ref() });
                if let Some(pix) = pix_opt {
                    let lw = pix.width() as f32 / k;
                    let lh = pix.height() as f32 / k;
                    let dst = Area::new(sx + (slot_w - lw) * 0.5, area.y + 42.0, lw, lh);
                    p.rect(Area::new(dst.x - 1.0, dst.y - 1.0, dst.w + 2.0, dst.h + 2.0), 3.0, EDGE, 0.9);
                    p.draw_pixmap(pix, dst);
                } else {
                    let empty = Area::new(sx + 20.0, area.y + 48.0, slot_w - 40.0, 120.0);
                    p.rect(empty, 8.0, CARD_BG, 0.8);
                    p.label("Page does not exist in this document", empty, 12.2, DIM);
                }
            }
            f.over(&p.pix, px_area[0], px_area[1]);
        }

        DiffViewMode::TextDiff => {
            let mut p = Painter::new(area, k, fonts);
            let card_w = (area.w - 48.0).clamp(360.0, 960.0);
            let card = Area::new(area.x + (area.w - card_w) * 0.5, area.y + 16.0, card_w, (area.h - 32.0).max(120.0));
            p.rect(card, 10.0, SURFACE, 1.0);
            p.stroke_rect(card, 10.0, 1.0, BORDER_SOFT, 0.75);

            // Header bar inside diff card
            let hdr_h = 36.0;
            p.rect(Area::new(card.x + 1.0, card.y + 1.0, card.w - 2.0, hdr_h), 9.0, BAR, 1.0);
            let pd = diff.summary.per_page.get(page);
            let (added, removed) = pd.map_or((0, 0), |d| (d.added, d.removed));
            p.text_styled(
                Style::Bold,
                &format!("Page {} Text Diff", page + 1),
                card.x + 16.0,
                card.y + 23.0,
                13.0,
                TEXT,
            );
            let stats = format!("+{added} added   -{removed} removed");
            let sw = fonts.width_styled(Style::Bold, &stats, 12.0);
            p.text_styled(
                Style::Bold,
                &stats,
                card.x + card.w - sw - 16.0,
                card.y + 23.0,
                12.0,
                if added > 0 || removed > 0 { ACCENT } else { OK },
            );

            let body_top = card.y + hdr_h + 6.0;
            let body_h = (card.h - hdr_h - 14.0).max(20.0);
            let row_h = 22.0;

            if let Some(pd) = pd {
                if pd.lines.is_empty() {
                    p.label("No extractable text on this page", Area::new(card.x, body_top, card.w, body_h), 13.0, DIM);
                } else {
                    let total_h = pd.lines.len() as f32 * row_h;
                    let max_scroll = (total_h - body_h).max(0.0);
                    diff.text_scroll = diff.text_scroll.clamp(0.0, max_scroll);
                    let first = (diff.text_scroll / row_h).floor() as usize;
                    let count = (body_h / row_h).ceil() as usize + 1;
                    for (i, line) in pd.lines.iter().enumerate().skip(first).take(count) {
                        let ry = body_top + i as f32 * row_h - diff.text_scroll;
                        if ry + row_h < body_top || ry > card.y + card.h - 6.0 {
                            continue;
                        }
                        let (bg, prefix, fg, text) = match line {
                            DiffLine::Same(s) => (None, " ", DIM, s.as_str()),
                            DiffLine::Added(s) => (Some([0x1c, 0x33, 0x24]), "+", OK, s.as_str()),
                            DiffLine::Removed(s) => (Some([0x38, 0x1e, 0x22]), "-", [0xff, 0x8a, 0x8a], s.as_str()),
                        };
                        if let Some(bg) = bg {
                            p.rect(Area::new(card.x + 8.0, ry, card.w - 16.0, row_h - 1.0), 3.0, bg, 1.0);
                        }
                        p.text_styled(Style::Mono, &format!("{:>3}", i + 1), card.x + 14.0, ry + 15.0, 11.2, [0x60, 0x64, 0x6e]);
                        p.text_styled(Style::Bold, prefix, card.x + 48.0, ry + 15.0, 12.2, fg);
                        let el = fonts.elide(text, 12.0, card.w - 80.0);
                        p.text(&el, card.x + 64.0, ry + 15.0, 12.0, if bg.is_some() { TEXT } else { DIM });
                    }
                }
            }
            f.over(&p.pix, px_area[0], px_area[1]);
        }
    }
}


