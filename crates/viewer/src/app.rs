//! The reader: everything it shows and how it answers, without the window.

use crate::annot_ui::{
    self, ActiveFormEdit, ActiveNoteEdit, AnnotDraft, AnnotState, AnnotTool, NoteEditKind, SavedSignature, SignPadHit,
    SignPadState, TextBuf, TextCtxHit, ToolbarHit, ANNOT_BAR, ANNOT_COLORS, TEXT_BG_COLORS, TEXT_COLORS,
};
use crate::djvu::{self, DjvuDoc, DjvuOutline};
use crate::editor::{Editor, EditorFindHit};
use crate::fling::{reach, Fling};
use crate::ipc;
use crate::markdown::{self, Block, FindHit, MdLayout};
use crate::md_media::ImageStore;
use crate::md_pdf;
use crate::paint::*;
use crate::pinch::Pinch;
use crate::platform::{self, Pick};
use crate::pool::{
    classify_dest_name, classify_link_text, extract_ref_hint, Boxes, Key as Part, PageEntry, PageSource, Pool,
    PreviewReq, RefKind, Shot, Thumb,
};
use crate::recent::{Recent, Seen};
use crate::tools_ui::{
    self, DiffBarHit, DiffState, DiffViewMode, PendingOptimize, PendingStudio, RedactBarHit, RedactState, SaveMenuHit,
    StudioField, StudioHit, StudioState, StudioTab, SUB_BAR_H,
};
use crate::view::{Fit, Placed, Spot, Spread, View};
use crate::{djvu_save, djvu_ui, fetch};
use corpeti_core::djvu::{Area as DjvuArea, Notes, Shape, Show, Zoom};
use corpeti_core::annot::{existing_notes, form_fields, Annotation, FormKind, FormUpdate, FormValue};
use corpeti_core::crypt::{EncryptConfig, Permissions};
use corpeti_core::diff::{diff_documents_text, DiffSummary};
use corpeti_core::edit::{
    build_pdf, build_pdf_with_options, format_page_ranges, parse_page_ranges, split_by_outline, PageSpec, WriteOptions,
};
use corpeti_core::geom::Rect as PdfRect;
use corpeti_core::nav::{self, Link, OutlineItem, Target};
use corpeti_core::object::ObjRef;
use corpeti_core::pdf2md::extract_pdf_to_markdown;
use corpeti_core::render::{list_layers, page_matrix, Cancel, LayerItem};
use corpeti_core::security::{inspect_metadata, redact_page_to_pdf_doc, RedactionRect};
use corpeti_core::{Document, Error};
use parking_lot::RwLock;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use winit::keyboard::{Key, NamedKey};
use winit::window::{CursorIcon, ResizeDirection};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolSaveAction {
    MdToPdf,
    PdfToMdSave,
}

pub enum Event {
    /// Something was drawn in the background.
    Wake,
    Opened { seq: u64, path: PathBuf, result: Opened },
    OpenedMd { seq: u64, path: PathBuf, result: Result<String, String> },
    OpenedDjvu { seq: u64, path: PathBuf, result: Result<(Arc<DjvuDoc>, Vec<DjvuOutline>), String> },
    /// A download has ended without anything to show until then.
    Fetched { seq: u64, path: PathBuf, result: Result<(), String> },
    /// More has come of these pages.
    Grown { doc: Arc<DjvuDoc>, pages: Vec<usize> },
    SigFileChosen(PathBuf),
    ToolSaveChosen { path: PathBuf, action: ToolSaveAction },
    DiffChosen(PathBuf),
    DiffReady { path: PathBuf, result: Result<(Arc<Document>, DiffSummary), String> },
    Outline { seq: u64, items: Vec<OutlineItem> },
    /// What is below an entry of it.
    Below { seq: u64, id: ObjRef, items: Vec<OutlineItem> },
    /// A file picked in the dialog.
    Chosen(PathBuf),
    /// One or more PDFs picked to insert/merge into the current document.
    InsertChosen(Vec<PathBuf>),
    /// A save destination picked in the dialog.
    SaveChosen(PathBuf),
    /// A split/extract destination picked in the dialog.
    SplitChosen { kind: SplitKind, range: String, dest: PathBuf },
    /// Subtle status notification from a background save/export.
    Toast(String),
    /// Text pasted from the system clipboard.
    Pasted(String),
    Pinch(Pinch),
    /// Found in these pages, and how many have been looked through.
    Found { seq: u64, hits: Vec<(usize, Vec<Boxes>)>, done: usize },
    /// Selected text, for the clipboard or the middle button.
    Copied { text: String, primary: bool },
}

pub enum Opened {
    Ok(Arc<Document>),
    /// Needs a password; whether one was tried.
    Locked(bool),
    Failed(String),
}

pub type Tell = Arc<dyn Fn(Event) + Send + Sync>;

/// What only the window can do.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ask {
    Quit,
    Minimize,
    Maximize,
    Fullscreen,
    Move,
    Resize(ResizeDirection),
    Paste,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Button {
    Outline,
    Open,
    PageField,
    MdRead,
    MdSplit,
    MdEdit,
    Save,
    Annotate,
    Tools,
    Spread,
    SplitPdf,
    Find,
    Fit,
    ZoomOut,
    Percent,
    ZoomIn,
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SideTab {
    Pages,
    Outline,
    Layers,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SplitKind {
    Range,
    Burst,
    Chapters,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PageAction {
    RotateLeft,
    RotateRight,
    Duplicate,
    Delete,
    Insert,
    Split,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MdView {
    Read,
    Split,
    Edit,
}

#[derive(Clone, PartialEq, Debug)]
enum Mode {
    Read,
    /// Typing a page number.
    Page(String),
    /// Typing what to find.
    Find,
    /// Extract / Split PDF dialog.
    Split { kind: SplitKind, range: String, error: Option<String> },
    Password { path: PathBuf, text: String, wrong: bool },
    Message { title: String, text: String },
}

#[derive(Clone, PartialEq, Debug)]
enum Drag {
    None,
    /// Pressed on the page here; whether it has moved since.
    Pan { x: f32, y: f32, from: (f32, f32), moved: bool },
    /// Scroll bar, held this far below the top of its thumb.
    Bar(f32),
    /// Selecting text.
    Select,
    /// Selecting text in Markdown Read mode.
    MdSelect,
    /// Selecting text in Markdown Edit mode.
    MdEditSelect,
    /// Dragging scrollbar in Markdown mode (grab offset, is_editor).
    MdBar(f32, bool),
    /// Dragging one or more page thumbnails to reorder or drop into another window.
    Thumb { pages: Vec<usize>, start: (f32, f32), moved: bool, drop_slot: usize },
    /// Dragging an annotation (highlight, ink, arrow, shape, move, resize) on a PDF page.
    Annot,
    /// Dragging a permanent redaction rectangle on a PDF page.
    Redact,
    /// Drag-selecting text inside an active Note popup or AcroForm text field.
    InlineText,
    /// Drawing a signature stroke inside the Sign PDF modal pad.
    SignPad,
    /// Dragging the split-document divider in PDF Split view.
    SplitDivider,
}

/// A place in the text: a page and how many of its characters come before.
type Caret = (usize, usize);

struct Find {
    text: String,
    seq: u64,
    cancel: Cancel,
    /// Page it started from.
    from: usize,
    hits: BTreeMap<usize, Vec<Boxes>>,
    total: usize,
    /// Pages looked through.
    done: usize,
    /// The one shown: its page and its place in it.
    at: Option<(usize, usize)>,
}

struct Book {
    path: PathBuf,
    doc: Option<Arc<Document>>,
    pool: Pool,
    view: View,
    /// Optional secondary independent View for Split-Document PDF reading.
    split_view: Option<View>,
    /// Whether the right split pane is the active focus for keyboard/header controls.
    split_active: bool,
    /// Horizontal split ratio (`0.22..=0.78`, default `0.5`).
    split_ratio: f32,
    /// Virtual page list supporting instant reorder, rotate, duplicate, delete & merge.
    pages: Vec<PageEntry>,
    plan_arc: Arc<RwLock<Vec<PageEntry>>>,
    next_doc_id: usize,
    /// Selected pages in the Pages thumbnail organizer.
    selected: HashSet<usize>,
    sel_anchor: Option<usize>,
    undo: Vec<Vec<PageEntry>>,
    redo: Vec<Vec<PageEntry>>,
    dirty: bool,
    outline: Vec<OutlineItem>,
    djvu_outline: Vec<DjvuOutline>,
    /// Outline entries whose children show.
    open: HashSet<usize>,
    /// Optional Content Groups (PDF layers) and their authored defaults.
    layers: Vec<LayerItem>,
    default_layers: Vec<bool>,
    links: HashMap<usize, Vec<Link>>,
    /// The DjVu document that was opened.
    djvu: Option<Arc<DjvuDoc>>,
    /// How it wants to be shown at first is not known yet.
    first_view: bool,
    /// When to look whether more of it has come.
    next_look: Option<Instant>,
    back: Vec<Spot>,
    ahead: Vec<Spot>,
    /// What was last asked for of each page in sight.
    parts: HashMap<usize, Part>,
    /// Where the selection began and where it goes to.
    select: Option<(Caret, Caret)>,
    find: Option<Find>,
    /// Interactive annotations, AcroForms, and signatures state.
    annot: AnnotState,
    /// Document Studio edits staged in memory for the unified Save / Save As… pipeline.
    pending: PendingStudio,
}

impl Book {
    fn active_view(&self) -> &View {
        if self.split_active {
            self.split_view.as_ref().unwrap_or(&self.view)
        } else {
            &self.view
        }
    }

    fn active_view_mut(&mut self) -> &mut View {
        if self.split_active {
            self.split_view.as_mut().unwrap_or(&mut self.view)
        } else {
            &mut self.view
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct XrefHover {
    target_page: usize,
    focus_x_milli: u16,
    focus_y_milli: u16,
    kind: RefKind,
    hint_num: [u8; 12],
    anchor: (f32, f32),
    since: Instant,
}

const MD_WIDTH_READING: f32 = 900.0;
const MD_WIDTH_WIDE: f32 = 1240.0;

struct MdDoc {
    path: Option<PathBuf>,
    editor: Editor,
    view: MdView,
    zoom: f32,
    /// Maximum rendered column width in logical px (`None` = full pane width).
    max_col_w: Option<f32>,
    read_scroll: f32,
    blocks_ver: u64,
    blocks: Vec<Block>,
    layout: Option<MdLayout>,
    read_select: Option<(usize, usize)>,
    find: Option<MdFind>,
    images: Arc<ImageStore>,
    img_ver: u64,
    open_details: HashSet<usize>,
    details_ver: u64,
    layout_details_ver: u64,
}

struct MdFind {
    text: String,
    read_hits: Vec<FindHit>,
    edit_hits: Vec<EditorFindHit>,
    at: Option<usize>,
}

impl MdDoc {
    fn new(path: Option<PathBuf>, text: String, view: MdView, tell: Tell) -> Self {
        let blocks = markdown::parse(&text);
        let editor = Editor::new(text);
        let blocks_ver = editor.version();
        let images = ImageStore::new(Arc::new(move || tell(Event::Wake)));
        MdDoc {
            path,
            editor,
            view,
            zoom: 1.0,
            max_col_w: Some(MD_WIDTH_READING),
            read_scroll: 0.0,
            blocks_ver,
            blocks,
            layout: None,
            read_select: None,
            find: None,
            images,
            img_ver: 0,
            open_details: HashSet::new(),
            details_ver: 0,
            layout_details_ver: 0,
        }
    }

    fn sync_blocks(&mut self) {
        if self.blocks_ver != self.editor.version() {
            self.blocks = markdown::parse(&self.editor.text);
            self.blocks_ver = self.editor.version();
            self.layout = None;
            self.read_select = None;
        }
    }

    fn ensure_layout(&mut self, fonts: &Fonts, pane_w: f32) -> &MdLayout {
        self.sync_blocks();
        let cur_img_ver = self.images.version();
        let need = self.layout.as_ref().is_none_or(|l| {
            (l.width - pane_w).abs() > 0.5
                || l.max_col_w != self.max_col_w
                || (l.zoom - self.zoom).abs() > 0.001
                || self.img_ver != cur_img_ver
                || self.layout_details_ver != self.details_ver
        });
        if need {
            let total_lines = self.editor.line_count();
            let base_dir = self.path.as_deref().and_then(Path::parent);
            self.layout = Some(MdLayout::build_with(
                &self.blocks,
                fonts,
                pane_w,
                self.max_col_w,
                self.zoom,
                total_lines,
                Some(&self.images),
                base_dir,
                &self.open_details,
            ));
            self.img_ver = cur_img_ver;
            self.layout_details_ver = self.details_ver;
        }
        self.layout.as_ref().unwrap()
    }

    fn name(&self) -> String {
        self.path.as_ref().map_or_else(|| "Untitled.md".into(), |p| name(p))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ScrollTarget {
    #[default]
    Main,
    PdfSplit,
    MdEdit,
    Sidebar,
}

#[derive(Default)]
struct Motion {
    /// Pixels left to glide after a key or a wheel step.
    glide: f64,
    /// What fingers on the touchpad do, and what goes on after it.
    fling: Fling,
    /// Which scrollable viewport currently owns active glide/fling inertia.
    target: ScrollTarget,
}

#[derive(PartialEq)]
struct BarLook {
    w: f32,
    k: f32,
    title: String,
    page: String,
    percent: String,
    typing: bool,
    hover: Option<Button>,
    contents: bool,
    layers_only: bool,
    sidebar: bool,
    maximized: bool,
    md_view: Option<MdView>,
    md_dirty: bool,
    annot_open: bool,
    tools_open: bool,
    save_menu: bool,
    spread: Spread,
    split_pdf: bool,
}

#[derive(PartialEq)]
struct SideLook {
    h: f32,
    k: f32,
    scroll: f32,
    hover: Option<usize>,
    open: usize,
    items: usize,
    seq: u64,
    tab: SideTab,
    tab_count: usize,
    layers_hash: u64,
    active_md_heading: Option<usize>,
}

/// A link under the mouse.
struct LinkHit {
    target: Target,
    dest_name: Option<String>,
    /// As it is in a PDF document.
    link: Option<Link>,
}

pub struct App {
    /// The document on screen, if it came from the web, and the next one.
    download: Option<fetch::Download>,
    coming: Option<fetch::Download>,
    tell: Tell,
    book: Option<Book>,
    md: Option<MdDoc>,
    fonts: &'static Fonts,
    /// Window size and scale.
    w: usize,
    h: usize,
    k: f32,
    pointer: Option<(f32, f32)>,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    mode: Mode,
    sidebar: bool,
    side_tab: SideTab,
    side_scroll: f32,
    last_thumb_page: Option<usize>,
    pub fullscreen: bool,
    pub maximized: bool,
    /// The header of a fullscreen window, while the pointer is at the top.
    reveal: bool,
    pub recent: Recent,
    seq: u64,
    opening: Option<(PathBuf, Instant)>,
    motion: Motion,
    drag: Drag,
    /// When and where the last click was, and how many in a row.
    last_press: Option<(Instant, f32, f32, u32)>,
    find_seq: u64,
    /// Text for the window to put in the clipboard.
    pub copied: Option<(String, bool)>,
    bar_until: Option<Instant>,
    zoomed: Option<Instant>,
    /// Since when the pointer rests on a button.
    rest: Option<(Button, Instant)>,
    /// Since when the pointer rests on a Pages organizer toolbar button.
    side_tip: Option<(PageAction, Instant)>,
    /// External file currently being dragged over the window (OS drag-and-drop).
    hovered_file: Option<PathBuf>,
    /// Auto-fading bottom-center toast message.
    toast: Option<(String, Instant)>,
    /// Floating cross-reference hover preview state for internal PDF links.
    xref_hover: Option<XrefHover>,
    /// Corpeti Document Studio modal (Redact, Privacy & AES-256, Optimize, Stamps, Convert & Diff).
    studio: StudioState,
    /// Staged true permanent redactions & interactive Redact Mode state.
    redact: RedactState,
    /// Interactive Visual & Text PDF Diff view state.
    diff: Option<DiffState>,
    /// Whether the header Save / Save As… dropdown menu is open.
    save_menu: bool,
    missing: Option<Instant>,
    last_tick: Option<Instant>,
    bar_cache: Option<(BarLook, tiny_skia::Pixmap)>,
    side_cache: Option<(SideLook, tiny_skia::Pixmap)>,
    pub asks: Vec<Ask>,
    pub dirty: bool,
    /// Until when drawing has to wait for something, if nothing moves.
    pub wake_at: Option<Instant>,
    /// Never wait to draw: for snapshots.
    pub eager: bool,
}

const HEADER: f32 = 44.0;
const STATUS_BAR: f32 = 24.0;
const SIDEBAR: f32 = 288.0;
const SIDE_TABS: f32 = 34.0;
const LAYER_HDR: f32 = 28.0;
const PAGE_HDR: f32 = 32.0;
const ROW: f32 = 30.0;
const THUMB_ROW: f32 = 192.0;
const EDGE_GRAB: f32 = 6.0;
const BAR_GRAB: f32 = 14.0;
/// Pages up to this many pixels are drawn whole.
const WHOLE: i64 = 12 << 20;
/// Size of the tiles of pages that are slow to draw.
const TILE: [i32; 2] = [640, 512];
/// Size of the sample that tells if tiles are any good.
const SAMPLE: [i32; 2] = [320, 256];

/// Pixels of the picture that stands in for a page too large to draw whole.
const SMALL: f64 = 2e6;

/// All of a page of this size at this scale, in about `SMALL` pixels. It is
/// the same at any scale.
fn small(page: usize, scale: f64, (w, h): (i32, i32)) -> (Part, (i32, i32)) {
    let (pw, ph) = (w as f64 / scale, h as f64 / scale);
    // To three digits: sizes come in whole pixels.
    let s = (SMALL / (pw * ph)).sqrt();
    let unit = 10f64.powf(s.log10().floor() - 2.0);
    let s = (s / unit).round() * unit;
    let size = (((pw * s).round() as i32).max(1), ((ph * s).round() as i32).max(1));
    (Part { page, scale: s, part: [0, 0, size.0, size.1] }, size)
}

impl App {
    pub fn new(tell: Tell) -> App {
        App {
            tell,
            book: None,
            md: None,
            fonts: Box::leak(Box::default()),
            w: 1,
            h: 1,
            k: 1.0,
            pointer: None,
            ctrl: false,
            alt: false,
            shift: false,
            mode: Mode::Read,
            sidebar: false,
            side_tab: SideTab::Outline,
            side_scroll: 0.0,
            last_thumb_page: None,
            fullscreen: false,
            maximized: false,
            reveal: false,
            recent: Recent::default(),
            seq: 0,
            opening: None,
            motion: Motion::default(),
            drag: Drag::None,
            last_press: None,
            find_seq: 0,
            copied: None,
            bar_until: None,
            zoomed: None,
            rest: None,
            side_tip: None,
            hovered_file: None,
            toast: None,
            xref_hover: None,
            studio: StudioState::default(),
            redact: RedactState::default(),
            diff: None,
            save_menu: false,
            missing: None,
            last_tick: None,
            bar_cache: None,
            side_cache: None,
            asks: Vec::new(),
            dirty: true,
            wake_at: None,
            download: None,
            coming: None,
            eager: false,
        }
    }

    // ------------------------------------------------------------ documents

    pub fn open(&mut self, path: &Path, password: &str) {
        self.seq += 1;
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        self.opening = Some((path.clone(), Instant::now()));
        self.mode = Mode::Read;
        self.dirty = true;
        let (seq, tell) = (self.seq, self.tell.clone());
        if is_markdown(&path) {
            let spawned = std::thread::Builder::new().name("open-md".into()).spawn(move || {
                let result = std::fs::read_to_string(&path).map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => "The file isn’t there any more.".into(),
                    std::io::ErrorKind::PermissionDenied => "You don’t have permission to read it.".into(),
                    std::io::ErrorKind::InvalidData => "The file isn’t valid UTF-8 text.".into(),
                    _ => format!("Can’t read file: {e}"),
                });
                tell(Event::OpenedMd { seq, path, result });
            });
            if spawned.is_err() {
                self.opening = None;
            }
            return;
        }
        if djvu::is_djvu_file(&path) {
            let spawned = std::thread::Builder::new().name("open-djvu".into()).spawn(move || {
                let result = DjvuDoc::open(&path).map(|d| {
                    let outline = d.outline();
                    (d, outline)
                });
                tell(Event::OpenedDjvu { seq, path, result });
            });
            if spawned.is_err() {
                self.opening = None;
            }
            return;
        }
        let password = password.to_string();
        let spawned = std::thread::Builder::new().name("open".into()).stack_size(64 << 20).spawn(move || {
            let result = std::panic::catch_unwind(|| open(&path, &password)).unwrap_or_else(|_| Opened::Failed(DAMAGED.into()));
            let doc = match &result {
                Opened::Ok(d) => Some(d.clone()),
                _ => None,
            };
            tell(Event::Opened { seq, path, result });
            if let Some(items) = doc.and_then(|d| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nav::outline(&d))).ok()) {
                tell(Event::Outline { seq, items });
            }
        });
        if spawned.is_err() {
            self.opening = None;
        }
    }

    pub fn new_markdown(&mut self) {
        self.remember();
        self.halt();
        self.seq += 1;
        self.opening = None;
        self.book = None;
        self.studio.open = false;
        self.save_menu = false;
        self.redact = RedactState::default();
        self.diff = None;
        self.mode = Mode::Read;
        let view = if self.logical().0 >= 720.0 { MdView::Split } else { MdView::Edit };
        self.md = Some(MdDoc::new(None, String::new(), view, self.tell.clone()));
        self.side_scroll = 0.0;
        self.side_tab = SideTab::Outline;
        self.dirty = true;
    }

    fn show_md(&mut self, path: PathBuf, text: String) {
        self.remember();
        self.halt();
        self.book = None;
        self.studio.open = false;
        self.save_menu = false;
        self.redact = RedactState::default();
        self.diff = None;
        let mut doc = MdDoc::new(Some(path.clone()), text, MdView::Read, self.tell.clone());
        if let Some(s) = self.recent.get(&path) {
            doc.zoom = (s.scale as f32).clamp(0.6, 2.5);
            doc.read_scroll = (s.y as f32).max(0.0);
        }
        self.md = Some(doc);
        self.side_scroll = 0.0;
        self.side_tab = SideTab::Outline;
        self.remember();
        self.dirty = true;
    }

    pub fn save_markdown(&mut self, save_as: bool) {
        let Some(md) = &self.md else { return };
        if !save_as {
            if let Some(path) = md.path.clone() {
                self.write_markdown_to(path);
                return;
            }
        }
        let tell = self.tell.clone();
        let dir = md
            .path
            .clone()
            .or_else(|| self.recent.list.first().map(|s| s.path.clone()))
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let suggested = md.name();
        std::thread::spawn(move || {
            if let Some(path) = platform::choose_one(Pick::Save, "Save Markdown", &["Markdown documents | *.md *.markdown *.mdown *.mkd", "All files | *"], dir.as_deref(), Some(&suggested)) {
                tell(Event::SaveChosen(path));
            }
        });
    }

    fn write_markdown_to(&mut self, path: PathBuf) {
        let Some(md) = &mut self.md else { return };
        let res = platform::write_file(&path, md.editor.text.as_bytes());
        match res {
            Ok(()) => {
                md.path = Some(path);
                md.editor.mark_saved();
                self.remember();
                self.recent.save();
            }
            Err(e) => {
                self.mode = Mode::Message { title: format!("Can’t save {}", name(&path)), text: e.to_string() };
            }
        }
        self.dirty = true;
    }

    pub fn event(&mut self, e: Event) {
        self.dirty = true;
        match e {
            Event::Wake => {}
            Event::Chosen(p) => self.open(&p, ""),
            Event::InsertChosen(paths) => {
                let slot = self
                    .book
                    .as_ref()
                    .map_or(0, |b| self.selected_pages_sorted().last().map_or(b.view.current(), |&p| p) + 1);
                self.org_insert_pdfs(&paths, slot);
            }
            Event::SaveChosen(p) => {
                if self.book.is_some() {
                    self.write_book_to(p);
                } else {
                    self.write_markdown_to(p);
                }
            }
            Event::SplitChosen { kind, range, dest } => self.execute_split(kind, &range, dest),
            Event::ToolSaveChosen { path, action } => self.execute_tool_save(path, action),
            Event::DiffChosen(path) => self.open_diff_path(&path),
            Event::DiffReady { path, result } => match result {
                Ok((other_doc, summary)) => {
                    self.studio.open = false;
                    self.redact.active = false;
                    if let Some(b) = &mut self.book {
                        b.annot.open = false;
                    }
                    self.diff = Some(DiffState::new(path, other_doc, summary));
                    self.toast = None;
                    self.bar_cache = None;
                    self.side_cache = None;
                    self.layout();
                }
                Err(msg) => {
                    self.mode = Mode::Message { title: format!("Can’t compare {}", name(&path)), text: msg };
                }
            },
            Event::Toast(msg) => self.show_toast(msg),
            Event::Fetched { seq, path, result } => {
                if seq != self.seq {
                    return;
                }
                self.opening = None;
                match result {
                    Ok(()) => self.open(&path, ""),
                    Err(text) => self.mode = Mode::Message { title: format!("Can’t download {}", name(&path)), text },
                }
            }
            Event::Grown { doc, pages } => self.grown(doc, pages),
            Event::SigFileChosen(path) => {
                if let Some(img) = annot_ui::import_signature_file(&path, self.fonts) {
                    if let Some(b) = &mut self.book {
                        if let Some(pad) = &mut b.annot.sign_pad {
                            pad.imported = Some(img);
                            pad.strokes.clear();
                            pad.selected_saved = None;
                        }
                    }
                    self.show_toast(format!("Imported {}", name(&path)));
                } else {
                    self.show_toast("Unsupported image (use PNG or SVG)");
                }
            }
            Event::OpenedDjvu { seq, path, result } => {
                if seq != self.seq {
                    return;
                }
                self.opening = None;
                match result {
                    Ok((djvu, outline)) => self.show_djvu(path, djvu, outline),
                    Err(text) => self.mode = Mode::Message { title: format!("Can’t open {}", name(&path)), text },
                }
            }
            Event::Pasted(text) => {
                if self.studio.open {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if let Some(s) = self.studio.focused_string_mut() {
                        s.push_str(&clean);
                    }
                } else if self.book.as_ref().is_some_and(|b| b.annot.note_edit.is_some()) {
                    if let Some(b) = &mut self.book {
                        if let Some(ed) = &mut b.annot.note_edit {
                            ed.buf.insert(&text.replace('\r', ""));
                            let (ep, ei, mirror) = (ed.page, ed.index, ed.buf.text.clone());
                            if let Some(ann) = b.annot.per_page.get_mut(&ep).and_then(|l| l.get_mut(ei)) {
                                match ann {
                                    Annotation::StickyNote { text: t, .. } | Annotation::FreeText { text: t, .. } => {
                                        *t = mirror;
                                    }
                                    Annotation::Highlight { note, .. } => *note = mirror,
                                    _ => {}
                                }
                            }
                            b.dirty = true;
                        }
                    }
                    self.bar_cache = None;
                } else if self.book.as_ref().is_some_and(|b| matches!(b.annot.active_form, Some(ActiveFormEdit::Text { .. }))) {
                    if let Some(b) = &mut self.book {
                        if let Some(ActiveFormEdit::Text { buf, multiline, .. }) = &mut b.annot.active_form {
                            let clean = if *multiline {
                                text.replace('\r', "")
                            } else {
                                text.chars().filter(|c| !c.is_control()).collect()
                            };
                            buf.insert(&clean);
                            b.dirty = true;
                        }
                    }
                    self.bar_cache = None;
                } else if self.mode == Mode::Find {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if self.book.is_some() {
                        let cur = self.book.as_ref().and_then(|b| b.find.as_ref()).map_or(String::new(), |f| f.text.clone());
                        self.look_for(cur + &clean);
                    } else if self.md.is_some() {
                        let cur = self.md.as_ref().and_then(|m| m.find.as_ref()).map_or(String::new(), |f| f.text.clone());
                        self.md_look_for(cur + &clean);
                    }
                } else if let Mode::Split { kind: SplitKind::Range, range, error } = &mut self.mode {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    range.push_str(&clean);
                    *error = None;
                } else if self.md_editor_active() {
                    if let Some(md) = &mut self.md {
                        md.editor.insert(&text);
                        self.md_after_edit();
                    }
                } else if self.book.is_some() {
                    self.org_paste_pages(&text);
                }
            }
            Event::Opened { seq, .. } | Event::OpenedMd { seq, .. } | Event::Outline { seq, .. } | Event::Below { seq, .. } if seq != self.seq => {}
            Event::OpenedMd { path, result, .. } => {
                self.opening = None;
                match result {
                    Ok(text) => self.show_md(path, text),
                    Err(text) => {
                        self.recent.forget(&path);
                        self.mode = Mode::Message { title: format!("Can’t open {}", name(&path)), text };
                    }
                }
            }
            Event::Opened { path, result, .. } => {
                self.opening = None;
                match result {
                    Opened::Ok(doc) => self.show(path, doc),
                    Opened::Locked(wrong) => self.mode = Mode::Password { path, text: String::new(), wrong },
                    Opened::Failed(text) => {
                        self.recent.forget(&path);
                        self.mode = Mode::Message { title: format!("Can’t open {}", name(&path)), text };
                    }
                }
            }
            Event::Outline { items, .. } => {
                if let Some(b) = &mut self.book {
                    b.open = items.iter().enumerate().filter(|(_, i)| i.open).map(|(n, _)| n).collect();
                    b.outline = items;
                    self.side_cache = None;
                }
            }
            Event::Below { id, items, .. } => {
                if let Some(b) = &mut self.book {
                    insert(&mut b.outline, &mut b.open, id, items);
                }
            }
            Event::Copied { text, primary } => self.copied = Some((text, primary)).filter(|t| !t.0.is_empty()),
            Event::Found { seq, hits, done } => {
                let Some(f) = self.book.as_mut().and_then(|b| b.find.as_mut()).filter(|f| f.seq == seq) else { return };
                f.done = done;
                for (page, h) in hits {
                    if f.at.is_none() {
                        f.at = Some((page, 0)); // they come in order
                    }
                    f.total += h.len();
                    f.hits.insert(page, h);
                }
                self.show_hit();
            }
            Event::Pinch(p) => match p {
                Pinch::Begin => self.halt(),
                Pinch::Move { zoom, dx, dy } => {
                    self.zoom(zoom);
                    let in_split = self.pointer_in_split();
                    let k = self.k as f64;
                    if let Some(b) = &mut self.book {
                        if b.split_view.is_some() {
                            b.split_active = in_split;
                        }
                        b.active_view_mut().scroll(-dx * k, -dy * k);
                    }
                }
                Pinch::End => {}
                Pinch::Hold => self.motion.fling.hold(),
            },
        }
    }

    fn show(&mut self, path: PathBuf, doc: Arc<Document>) {
        self.remember();
        self.halt();
        self.md = None;
        let tell = self.tell.clone();
        let pages: Vec<PageEntry> = (0..doc.pages.count())
            .map(|page| PageEntry::pdf(doc.clone(), 0, page, 0))
            .collect();
        let plan_arc = Arc::new(RwLock::new(pages.clone()));
        let sizer = make_plan_sizer(plan_arc.clone());
        let mut view = View::new(pages.len(), sizer);
        let seen = self.recent.get(&path).cloned();
        if let Some(s) = &seen {
            view.fit = s.fit;
        }
        let layers = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| list_layers(&doc))).unwrap_or_default();
        let default_layers = layers.iter().map(|l| l.visible).collect();
        let has_layers = layers.iter().any(|l| l.id.is_some());
        let pool = Pool::new(doc.clone(), Box::new(move || tell(Event::Wake)));
        self.xref_hover = None;
        self.studio.open = false;
        self.save_menu = false;
        self.redact = RedactState::default();
        self.diff = None;
        self.book = Some(Book {
            path,
            doc: Some(doc),
            pool,
            view,
            split_view: None,
            split_active: false,
            split_ratio: 0.5,
            pages,
            plan_arc,
            next_doc_id: 1,
            selected: HashSet::new(),
            sel_anchor: None,
            undo: Vec::new(),
            redo: Vec::new(),
            dirty: false,
            outline: Vec::new(),
            djvu_outline: Vec::new(),
            open: HashSet::new(),
            layers,
            default_layers,
            links: HashMap::new(),
            djvu: None,
            first_view: false,
            next_look: None,
            back: Vec::new(),
            ahead: Vec::new(),
            parts: HashMap::new(),
            select: None,
            find: None,
            annot: AnnotState::default(),
            pending: PendingStudio::default(),
        });
        self.side_scroll = 0.0;
        self.last_thumb_page = None;
        self.side_tab = if has_layers { SideTab::Layers } else { SideTab::Pages };
        self.layout();
        if let (Some(s), Some(b)) = (seen, &mut self.book) {
            if s.fit == Fit::Free {
                b.view.scale = s.scale * self.k as f64;
                b.view.zoom(1.0, 0.0, 0.0);
            }
            b.view.go(Spot { page: s.page, y: s.y });
        }
        self.forget_download();
        self.remember();
    }

    fn show_djvu(&mut self, path: PathBuf, djvu: Arc<DjvuDoc>, djvu_outline: Vec<DjvuOutline>) {
        self.remember();
        self.halt();
        self.md = None;
        self.xref_hover = None;
        self.studio.open = false;
        self.save_menu = false;
        self.redact = RedactState::default();
        self.diff = None;
        let tell = self.tell.clone();
        let pages: Vec<PageEntry> = (0..djvu.page_count())
            .map(|page| PageEntry::djvu(djvu.clone(), 0, page, 0))
            .collect();
        let plan_arc = Arc::new(RwLock::new(pages.clone()));
        let sizer = make_plan_sizer(plan_arc.clone());
        let mut view = View::new(pages.len(), sizer);
        let seen = self.recent.get(&path).cloned();
        if let Some(s) = &seen {
            view.fit = s.fit;
        }
        let has_outline = !djvu_outline.is_empty();
        let layers = if djvu.doc().has_layers() { djvu_layers(djvu.show()) } else { Vec::new() };
        let pool = Pool::new_djvu(djvu.clone(), Box::new(move || tell(Event::Wake)));
        self.book = Some(Book {
            path,
            doc: None,
            pool,
            view,
            split_view: None,
            split_active: false,
            split_ratio: 0.5,
            pages,
            plan_arc,
            next_doc_id: 1,
            selected: HashSet::new(),
            sel_anchor: None,
            undo: Vec::new(),
            redo: Vec::new(),
            dirty: false,
            outline: Vec::new(),
            djvu_outline,
            open: HashSet::new(),
            default_layers: layers.iter().map(|l| l.visible).collect(),
            layers,
            links: HashMap::new(),
            first_view: seen.is_none(),
            djvu: Some(djvu),
            next_look: None,
            back: Vec::new(),
            ahead: Vec::new(),
            parts: HashMap::new(),
            select: None,
            find: None,
            annot: AnnotState::default(),
            pending: PendingStudio::default(),
        });
        self.side_scroll = 0.0;
        self.last_thumb_page = None;
        self.side_tab = if has_outline { SideTab::Outline } else { SideTab::Pages };
        self.layout();
        if let (Some(s), Some(b)) = (seen, &mut self.book) {
            if s.fit == Fit::Free {
                b.view.scale = s.scale * self.k as f64;
                b.view.zoom(1.0, 0.0, 0.0);
            }
            b.view.go(Spot { page: s.page, y: s.y });
        }
        self.first_view();
        self.forget_download();
        self.remember();
    }

    /// Open a document from the web.
    pub fn open_url(&mut self, url: &str) {
        self.seq += 1;
        self.mode = Mode::Read;
        self.dirty = true;
        match fetch::start(url, self.seq, self.tell.clone()) {
            Ok((d, path)) => {
                self.opening = Some((path, Instant::now()));
                self.coming = Some(d);
            }
            Err(text) => self.mode = Mode::Message { title: "Can’t download it".into(), text },
        }
    }

    /// Whether a file will be gone once it is closed.
    fn is_download(&self, path: &Path) -> bool {
        self.download.iter().chain(&self.coming).any(|d| path.starts_with(&d.dir))
    }

    /// Keep the download that is shown, end all others.
    fn forget_download(&mut self) {
        let path = self.book.as_ref().map(|b| b.path.clone()).or_else(|| self.md.as_ref().and_then(|m| m.path.clone())).unwrap_or_default();
        let is = |d: &Option<fetch::Download>| d.as_ref().is_some_and(|d| path.starts_with(&d.dir));
        if is(&self.coming) {
            self.download = self.coming.take();
        } else if !is(&self.download) {
            self.download = None;
        }
    }

    /// What a DjVu document asks for the first time it is opened.
    fn first_view(&mut self) {
        let k = self.k as f64;
        let Some(b) = &mut self.book else { return };
        let Some(d) = b.djvu.clone().filter(|d| b.first_view && !d.is_coming(0)) else { return };
        b.first_view = false;
        let n = d.notes(0);
        b.view.align = n.align.unwrap_or_default();
        let to = |b: &mut Book, scale: f64| {
            b.view.fit = Fit::Free;
            b.view.scale = scale;
            b.view.zoom(1.0, 0.0, 0.0);
            b.view.go_page(0);
        };
        // Unless the reader has chosen something in the meantime.
        match n.zoom.filter(|_| b.view.fit == Fit::Auto) {
            Some(Zoom::Width) => b.view.set_fit(Fit::Width),
            Some(Zoom::Page | Zoom::Stretch) => b.view.set_fit(Fit::Page),
            Some(Zoom::One) => to(b, d.dpi(0) / 72.0),
            Some(Zoom::Percent(n)) => to(b, n as f64 / 75.0 * k),
            None => {}
        }
        b.view.measure();
        if let Some(show) = n.show.filter(|&s| s != d.show()) {
            if !b.layers.is_empty() {
                b.layers = djvu_layers(show);
                self.apply_layers();
            }
        }
    }

    /// Look for more of a document that is still being loaded.
    fn look_for_more(&mut self, now: Instant) {
        let Some(b) = &mut self.book else { return };
        let Some(d) = b.djvu.clone().filter(|d| d.is_partial()) else { return };
        let next = *b.next_look.get_or_insert(now + d.pause());
        if now < next {
            return self.wait(next);
        }
        b.next_look = Some(now + d.pause());
        let tell = self.tell.clone();
        let _ = std::thread::Builder::new().name("more".into()).spawn(move || {
            let pages = d.look_again();
            tell(if pages.is_empty() { Event::Wake } else { Event::Grown { doc: d, pages } });
        });
    }

    fn grown(&mut self, doc: Arc<DjvuDoc>, pages: Vec<usize>) {
        let Some(b) = &mut self.book else { return };
        if !b.djvu.as_ref().is_some_and(|d| Arc::ptr_eq(d, &doc)) {
            return;
        }
        // Without a directory there is no telling how many pages will come.
        let had = b.pages.iter().filter(|e| e.doc_id == 0).count();
        if doc.page_count() > had && b.undo.is_empty() && b.pages.len() == had {
            b.pages.extend((had..doc.page_count()).map(|p| PageEntry::djvu(doc.clone(), 0, p, 0)));
            *b.plan_arc.write() = b.pages.clone();
            b.pool.set_plan(b.pages.clone());
            b.view.count = b.pages.len();
            if let Some(v) = &mut b.split_view {
                v.count = b.pages.len();
            }
        }
        b.pool.grown(0, &pages);
        b.parts.clear();
        b.view.measure();
        if let Some(v) = &mut b.split_view {
            v.measure();
        }
        if b.djvu_outline.is_empty() {
            b.djvu_outline = doc.outline();
        }
        if b.layers.is_empty() && doc.doc().has_layers() {
            b.layers = djvu_layers(doc.show());
            b.default_layers = vec![true; b.layers.len()];
        }
        self.first_view();
        (self.side_cache, self.bar_cache, self.dirty) = (None, None, true);
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_millis(2600)));
        self.dirty = true;
    }

    pub fn hover_file(&mut self, path: Option<PathBuf>) {
        self.hovered_file = path;
        self.dirty = true;
    }

    pub fn drop_file(&mut self, path: PathBuf) {
        self.hovered_file = None;
        let in_pages_sidebar = self.book.is_some()
            && !is_markdown(&path)
            && self.sidebar
            && self.active_side_tab() == SideTab::Pages
            && self.pointer.is_some_and(|(x, _)| x < self.side());
        if in_pages_sidebar {
            let slot = self
                .pointer
                .map(|(_, y)| self.thumb_drop_slot(y))
                .unwrap_or_else(|| self.book.as_ref().map_or(0, |b| b.view.count));
            self.org_insert_pdfs(&[path], slot);
            return;
        }
        if self.book.is_some() && !is_markdown(&path) && self.shift {
            let slot = self.book.as_ref().map_or(0, |b| b.view.current() + 1);
            self.org_insert_pdfs(&[path], slot);
            return;
        }
        self.open(&path, "");
    }

    /// Check if another Corpeti window just released a cross-window thumbnail drag onto us.
    pub fn check_external_drag(&mut self) {
        if self.book.is_none() || matches!(self.drag, Drag::Thumb { .. }) {
            return;
        }
        let Some((pdf_path, _count)) = ipc::claim_cross_window_drag() else { return };
        let in_pages_sidebar = self.sidebar
            && self.active_side_tab() == SideTab::Pages
            && self.pointer.is_some_and(|(x, _)| x < self.side());
        let slot = if in_pages_sidebar {
            self.pointer.map_or(0, |(_, y)| self.thumb_drop_slot(y))
        } else {
            self.book.as_ref().map_or(0, |b| b.view.current() + 1)
        };
        self.org_insert_pdfs(&[pdf_path], slot);
    }

    fn selected_pages_sorted(&self) -> Vec<usize> {
        let Some(b) = &self.book else { return Vec::new() };
        if b.pages.is_empty() {
            return Vec::new();
        }
        let mut sel: Vec<usize> = b.selected.iter().copied().filter(|&p| p < b.pages.len()).collect();
        if sel.is_empty() {
            sel.push(b.view.current().min(b.pages.len() - 1));
        } else {
            sel.sort_unstable();
        }
        sel
    }

    fn apply_page_plan(&mut self, next: Vec<PageEntry>, focus_page: usize, next_sel: HashSet<usize>, push_undo: bool) {
        if next.is_empty() {
            return;
        }
        self.halt();
        let k = self.k as f64;
        let Some(b) = &mut self.book else { return };
        if push_undo {
            b.undo.push(b.pages.clone());
            if b.undo.len() > 64 {
                b.undo.remove(0);
            }
            b.redo.clear();
        }
        b.pages = next.clone();
        *b.plan_arc.write() = next.clone();
        b.pool.set_plan(next);

        let fit = b.view.fit;
        let scale = b.view.scale;
        let spread = b.view.spread;
        let (left_a, right_a) = self.book_panes();
        let Some(b) = &mut self.book else { return };
        let mut view = View::new(b.pages.len(), make_plan_sizer(b.plan_arc.clone()));
        view.fit = fit;
        view.spread = spread;
        view.resize(left_a[2] as f64, left_a[3] as f64, k);
        if fit == Fit::Free {
            view.scale = scale;
            view.zoom(1.0, 0.0, 0.0);
        }
        let focus = focus_page.min(b.pages.len() - 1);
        view.go_page(focus);
        b.view = view;
        if let (Some(old_sv), Some(ra)) = (b.split_view.take(), right_a) {
            let mut sv = View::new(b.pages.len(), make_plan_sizer(b.plan_arc.clone()));
            sv.fit = old_sv.fit;
            sv.spread = old_sv.spread;
            sv.resize(ra[2] as f64, ra[3] as f64, k);
            if old_sv.fit == Fit::Free {
                sv.scale = old_sv.scale;
                sv.zoom(1.0, 0.0, 0.0);
            }
            sv.go_page(old_sv.current().min(b.pages.len() - 1));
            b.split_view = Some(sv);
        }
        b.selected = next_sel.into_iter().filter(|&p| p < b.pages.len()).collect();
        b.sel_anchor = Some(focus);
        b.dirty = true;
        b.parts.clear();
        b.links.clear();
        b.select = None;
        if let Some(f) = b.find.take() {
            f.cancel.set();
        }
        self.last_thumb_page = Some(focus);
        self.side_cache = None;
        self.bar_cache = None;
        self.dirty = true;
    }

    fn org_rotate(&mut self, delta: i32) {
        let sel = self.selected_pages_sorted();
        let Some(b) = &self.book else { return };
        if sel.is_empty() {
            return;
        }
        let mut next = b.pages.clone();
        for &p in &sel {
            next[p].rotate_delta = (next[p].rotate_delta + delta).rem_euclid(360);
        }
        let focus = sel[0];
        let keep_sel: HashSet<usize> = sel.iter().copied().collect();
        self.apply_page_plan(next, focus, keep_sel, true);
        let label = if sel.len() == 1 { format!("Rotated page {}", focus + 1) } else { format!("Rotated {} pages", sel.len()) };
        self.show_toast(label);
    }

    fn org_duplicate(&mut self) {
        let sel = self.selected_pages_sorted();
        let Some(b) = &self.book else { return };
        if sel.is_empty() {
            return;
        }
        let insert_at = *sel.last().unwrap() + 1;
        let clones: Vec<PageEntry> = sel.iter().map(|&p| b.pages[p].clone()).collect();
        let n = clones.len();
        let mut next = b.pages.clone();
        next.splice(insert_at..insert_at, clones);
        let next_sel: HashSet<usize> = (insert_at..insert_at + n).collect();
        self.apply_page_plan(next, insert_at, next_sel, true);
        self.show_toast(if n == 1 { "Duplicated 1 page".into() } else { format!("Duplicated {n} pages") });
    }

    fn org_delete(&mut self) {
        let sel = self.selected_pages_sorted();
        let Some(b) = &self.book else { return };
        if sel.is_empty() {
            return;
        }
        if sel.len() >= b.pages.len() {
            self.show_toast("Can’t delete every page");
            return;
        }
        let remove: HashSet<usize> = sel.iter().copied().collect();
        let next: Vec<PageEntry> = b
            .pages
            .iter()
            .enumerate()
            .filter_map(|(i, e)| (!remove.contains(&i)).then(|| e.clone()))
            .collect();
        let focus = sel[0].min(next.len() - 1);
        let n = sel.len();
        self.apply_page_plan(next, focus, HashSet::from([focus]), true);
        self.show_toast(if n == 1 { "Deleted 1 page  •  Ctrl+Z to undo".into() } else { format!("Deleted {n} pages  •  Ctrl+Z to undo") });
    }

    fn org_reorder(&mut self, mut dragged: Vec<usize>, drop_slot: usize) {
        let Some(b) = &self.book else { return };
        dragged.sort_unstable();
        dragged.dedup();
        dragged.retain(|&p| p < b.pages.len());
        if dragged.is_empty() {
            return;
        }
        let set: HashSet<usize> = dragged.iter().copied().collect();
        let before = dragged.iter().filter(|&&p| p < drop_slot).count();
        let insert_at = drop_slot.saturating_sub(before);
        let mut remaining: Vec<PageEntry> = Vec::with_capacity(b.pages.len());
        let mut moved: Vec<PageEntry> = Vec::with_capacity(dragged.len());
        for (i, e) in b.pages.iter().enumerate() {
            if set.contains(&i) {
                moved.push(e.clone());
            } else {
                remaining.push(e.clone());
            }
        }
        let insert_at = insert_at.min(remaining.len());
        let n = moved.len();
        // Skip no-op drop onto the exact same position
        let same = dragged.len() == n && dragged.iter().enumerate().all(|(k, &p)| p == insert_at + k);
        if same {
            return;
        }
        remaining.splice(insert_at..insert_at, moved);
        let next_sel: HashSet<usize> = (insert_at..insert_at + n).collect();
        self.apply_page_plan(remaining, insert_at, next_sel, true);
        self.show_toast(if n == 1 {
            format!("Moved page to position {}", insert_at + 1)
        } else {
            format!("Moved {n} pages to position {}", insert_at + 1)
        });
    }

    fn org_insert_pdfs(&mut self, paths: &[PathBuf], at_slot: usize) {
        let Some(b) = &mut self.book else { return };
        let mut added: Vec<PageEntry> = Vec::new();
        let mut failed: Option<String> = None;
        for path in paths {
            if djvu::is_djvu_file(path) {
                match DjvuDoc::open(path) {
                    Ok(d) => {
                        let doc_id = b.next_doc_id;
                        b.next_doc_id += 1;
                        added.extend((0..d.page_count()).map(|p| PageEntry::djvu(d.clone(), doc_id, p, 0)));
                    }
                    Err(e) => failed = Some(format!("Can’t read {e}")),
                }
                continue;
            }
            match Document::open(path) {
                Ok(doc) if doc.pages.count() > 0 => {
                    let doc_id = b.next_doc_id;
                    b.next_doc_id += 1;
                    for p in 0..doc.pages.count() {
                        added.push(PageEntry::pdf(doc.clone(), doc_id, p, 0));
                    }
                }
                Ok(_) => failed = Some(format!("{} has no pages", name(path))),
                Err(e) => failed = Some(format!("Can’t read {}: {e}", name(path))),
            }
        }
        if added.is_empty() {
            if let Some(msg) = failed {
                self.show_toast(msg);
            }
            return;
        }
        let n = added.len();
        let slot = at_slot.min(b.pages.len());
        let mut next = b.pages.clone();
        next.splice(slot..slot, added);
        let next_sel: HashSet<usize> = (slot..slot + n).collect();
        self.apply_page_plan(next, slot, next_sel, true);
        self.show_toast(if n == 1 {
            "Inserted 1 page  •  Ctrl+Z to undo".into()
        } else {
            format!("Inserted {n} pages  •  Ctrl+Z to undo")
        });
    }

    fn selected_page_specs(&self) -> Vec<PageSpec> {
        let sel = self.selected_pages_sorted();
        let Some(b) = &self.book else { return Vec::new() };
        sel.into_iter()
            .filter_map(|p| {
                let e = &b.pages[p];
                Some(PageSpec::rotated(e.doc.clone()?, e.page, e.rotate_delta))
            })
            .collect()
    }

    fn org_copy_pages(&mut self) {
        let specs = self.selected_page_specs();
        if specs.is_empty() {
            return;
        }
        let n = specs.len();
        match ipc::write_clipboard_pages(&specs) {
            Ok((_, token)) => {
                self.copied = Some((token, false));
                self.show_toast(if n == 1 {
                    "Copied 1 page — Ctrl+V in any window".into()
                } else {
                    format!("Copied {n} pages — Ctrl+V in any window")
                });
            }
            Err(e) => self.show_toast(format!("Copy failed: {e}")),
        }
    }

    fn org_paste_pages(&mut self, text: &str) -> bool {
        let Some(pdf_path) = ipc::parse_clipboard_pages(text) else { return false };
        let slot = self
            .book
            .as_ref()
            .map_or(0, |b| self.selected_pages_sorted().last().map_or(b.view.current(), |&p| p) + 1);
        self.org_insert_pdfs(&[pdf_path], slot);
        true
    }

    fn org_undo(&mut self) {
        let Some(b) = &mut self.book else { return };
        let Some(prev) = b.undo.pop() else { return };
        b.redo.push(b.pages.clone());
        if b.undo.is_empty() {
            b.pending.stamped = false;
        }
        let cur = b.view.current().min(prev.len().saturating_sub(1));
        self.apply_page_plan(prev, cur, HashSet::from([cur]), false);
        self.refresh_book_dirty();
        self.show_toast("Undone");
    }

    fn org_redo(&mut self) {
        let Some(b) = &mut self.book else { return };
        let Some(next) = b.redo.pop() else { return };
        b.undo.push(b.pages.clone());
        let cur = b.view.current().min(next.len().saturating_sub(1));
        self.apply_page_plan(next, cur, HashSet::from([cur]), false);
        self.refresh_book_dirty();
        self.show_toast("Redone");
    }

    pub fn save_pdf(&mut self, save_as: bool) {
        let (is_djvu, blocked, suggested) = {
            let Some(b) = &self.book else { return };
            let is_djvu = b.doc.is_none();
            let blocked = b.pending.save_disabled_reason(is_djvu);
            let kept = !self.is_download(&b.path);
            if !save_as && blocked.is_none() && kept {
                let path = b.path.clone();
                self.write_book_to(path);
                return;
            }
            let stem = b.path.file_stem().and_then(|s| s.to_str()).unwrap_or("document");
            let suffix = if b.pending.redacted {
                "_redacted"
            } else if b.pending.encrypt.is_some() {
                "_protected"
            } else if b.pending.stamped {
                "_stamped"
            } else if b.pending.optimize.is_some() {
                "_optimized"
            } else if b.pending.scrub_metadata {
                "_scrubbed"
            } else if b.pending.unlock {
                "_unlocked"
            } else {
                ""
            };
            let end = if is_djvu && !b.pending.needs_pdf() { "djvu" } else { "pdf" };
            let suggested = if suffix.is_empty() && !is_djvu {
                b.path.clone()
            } else {
                b.path.with_file_name(format!("{stem}{suffix}.{end}"))
            };
            let suggested = if kept { suggested } else { PathBuf::from(suggested.file_name().unwrap_or_default()) };
            (is_djvu, blocked, suggested)
        };
        if !save_as {
            if let Some(reason) = blocked {
                self.show_toast(reason);
            }
        }
        let tell = self.tell.clone();
        std::thread::spawn(move || {
            let title = if is_djvu { "Save As DjVu or PDF" } else { "Save PDF As" };
            let own = if is_djvu { "DjVu & PDF documents | *.djvu *.DJVU *.djv *.pdf *.PDF" } else { "PDF documents | *.pdf *.PDF" };
            if let Some(path) = platform::choose_save(title, &[own, "DjVu documents | *.djvu *.DJVU *.djv", "All files | *"], &suggested) {
                tell(Event::SaveChosen(path));
            }
        });
    }

    /// Save as what the name says, or else as what it is.
    pub fn write_book_to(&mut self, path: PathBuf) {
        let end = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let is_djvu = self.book.as_ref().is_some_and(|b| b.doc.is_none());
        if end == "djvu" || end == "djv" || is_djvu && end != "pdf" {
            self.write_djvu_to(path);
        } else {
            self.write_pdf_to(path);
        }
    }

    fn write_djvu_to(&mut self, path: PathBuf) {
        let Some(b) = &mut self.book else { return };
        b.annot.commit_note_edit();
        b.annot.commit_form_edit();
        if b.pending.needs_pdf() {
            return self.show_toast("DjVu has no encryption or optimizing — save it as a PDF");
        }
        let missing = b.pages.iter().find_map(|e| match &e.source {
            PageSource::Djvu(d) if d.is_coming(e.page) => Some(d.is_arriving()),
            _ => None,
        });
        match missing {
            Some(true) => return self.show_toast("The document is still loading"),
            Some(false) => return self.show_toast("Part of this file is missing — save what there is as a PDF"),
            None => {}
        }
        let mut forms: HashMap<usize, Vec<FormUpdate>> = HashMap::new();
        for (&(page, annot_index), value) in &b.annot.form_values {
            forms.entry(page).or_default().push(FormUpdate { annot_index, value: value.clone() });
        }
        let annotations = b.annot.per_page.iter().filter(|a| !a.1.is_empty()).map(|(&p, a)| (p, a.clone())).collect();
        let job = djvu_save::Job { pages: b.pages.clone(), annotations, forms };
        let write = move |path: &Path| job.write().and_then(|data| djvu_save::replace(path, &data).map_err(|e| e.to_string()));
        if b.doc.is_some() {
            // Another kind of document made from this one, which takes a while.
            let tell = self.tell.clone();
            self.show_toast(format!("Making {}…", name(&path)));
            std::thread::spawn(move || {
                let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(&path))).unwrap_or_else(|_| Err("it can’t be converted".into()));
                tell(Event::Toast(match done {
                    Ok(()) => format!("Saved {}", name(&path)),
                    Err(e) => format!("Can’t save {}: {e}", name(&path)),
                }));
            });
            return;
        }
        let show = b.djvu.as_ref().map_or(Show::ALL, |d| d.show());
        let opened = write(&path).and_then(|_| DjvuDoc::open(&path));
        let doc = match opened {
            Ok(d) => d,
            Err(text) => {
                self.mode = Mode::Message { title: format!("Can’t save {}", name(&path)), text };
                self.dirty = true;
                return;
            }
        };
        doc.set_show(show);
        let cur = b.view.current();
        // It is document 0 again: links and bookmarks are its own.
        let pages: Vec<PageEntry> = (0..doc.page_count()).map(|p| PageEntry::djvu(doc.clone(), 0, p, 0)).collect();
        b.path = path.clone();
        b.djvu_outline = doc.outline();
        b.djvu = Some(doc);
        b.first_view = false;
        b.pages = pages.clone();
        *b.plan_arc.write() = pages.clone();
        b.pool.reset_after_save(pages);
        b.parts.clear();
        b.undo.clear();
        b.redo.clear();
        b.annot.per_page.clear();
        b.annot.form_values.clear();
        b.annot.form_fields.clear();
        b.annot.existing_notes.clear();
        b.annot.selected = None;
        b.annot.undo.clear();
        b.annot.redo.clear();
        b.pending = PendingStudio::default();
        b.dirty = false;
        b.view.go_page(cur.min(b.pages.len().saturating_sub(1)));
        (self.bar_cache, self.side_cache) = (None, None);
        self.forget_download();
        self.remember();
        self.recent.save();
        self.show_toast(format!("Saved {}", name(&path)));
        self.dirty = true;
    }

    fn write_pdf_to(&mut self, path: PathBuf) {
        let src_size = self.book.as_ref().and_then(|b| std::fs::metadata(&b.path).ok()).map_or(0, |m| m.len());
        let pending = self.book.as_ref().map(|b| b.pending.clone()).unwrap_or_default();
        let specs = match self.collect_book_specs(false) {
            Ok(s) => s,
            Err(text) => {
                self.show_toast(text);
                return;
            }
        };
        let mut opts = WriteOptions::default();
        if pending.redacted || pending.scrub_metadata {
            opts.strip_metadata = true;
            opts.strip_exif = true;
        }
        if pending.scrub_metadata {
            opts.recompress_streams = true;
        }
        if let Some(opt) = pending.optimize {
            opts.recompress_streams = opt.recompress_streams;
            opts.dedup_objects = opt.dedup_objects;
            if opt.strip_metadata {
                opts.strip_metadata = true;
                opts.strip_exif = true;
            }
            opts.downsample_dpi = opt.downsample_dpi;
        }
        let open_pw = pending.encrypt.as_ref().map(|e| {
            if !e.user_password.is_empty() {
                e.user_password.clone()
            } else {
                e.owner_password.clone()
            }
        });
        if let Some(enc) = pending.encrypt.clone() {
            opts.encrypt = Some(enc);
        }

        let (bytes, stats) = match build_pdf_with_options(&specs, &opts) {
            Ok(res) => res,
            Err(e) => {
                self.mode = Mode::Message { title: format!("Can’t save {}", name(&path)), text: e.to_string() };
                return;
            }
        };
        let out_sz = bytes.len() as u64;
        let res = platform::write_file(&path, &bytes);
        match res {
            Ok(()) => {
                let reopened = match &open_pw {
                    Some(pw) => Document::from_bytes_with(bytes, pw),
                    None => Document::open(&path),
                };
                if let Ok(doc) = reopened {
                    let cur = self.book.as_ref().map_or(0, |b| b.view.current());
                    if let Some(b) = &mut self.book {
                        let doc_id = b.next_doc_id;
                        b.next_doc_id += 1;
                        let pages: Vec<PageEntry> = (0..doc.pages.count())
                            .map(|p| PageEntry::pdf(doc.clone(), doc_id, p, 0))
                            .collect();
                        b.path = path.clone();
                        (b.djvu, b.layers, b.default_layers) = (None, Vec::new(), Vec::new());
                        b.djvu_outline.clear();
                        b.doc = Some(doc);
                        b.pages = pages.clone();
                        *b.plan_arc.write() = pages.clone();
                        b.pool.reset_after_save(pages);
                        b.parts.clear();
                        b.undo.clear();
                        b.redo.clear();
                        b.annot.per_page.clear();
                        b.annot.form_values.clear();
                        b.annot.form_fields.clear();
                        b.annot.existing_notes.clear();
                        b.annot.selected = None;
                        b.annot.undo.clear();
                        b.annot.redo.clear();
                        b.pending = PendingStudio::default();
                        b.dirty = false;
                        b.view.go_page(cur.min(b.pages.len().saturating_sub(1)));
                    }
                    self.bar_cache = None;
                    self.side_cache = None;
                    self.forget_download();
                    self.remember();
                    self.recent.save();
                } else if let Some(b) = &mut self.book {
                    b.path = path.clone();
                    b.pending = PendingStudio::default();
                    b.dirty = false;
                    self.bar_cache = None;
                }
                let toast = if pending.encrypt.is_some() {
                    format!("Saved encrypted {} (AES-256 R6)", name(&path))
                } else if pending.redacted {
                    format!("Saved permanently redacted {}", name(&path))
                } else if pending.optimize.is_some() && src_size > 0 && out_sz < src_size {
                    let pct = ((src_size - out_sz) as f64 * 100.0) / src_size as f64;
                    format!(
                        "Saved {} ({:.1} KB → {:.1} KB, -{pct:.0}%)",
                        name(&path),
                        src_size as f64 / 1024.0,
                        out_sz as f64 / 1024.0
                    )
                } else if pending.scrub_metadata {
                    format!("Saved scrubbed {} ({} EXIF stripped)", name(&path), stats.exif_stripped)
                } else if pending.unlock {
                    format!("Saved unlocked {}", name(&path))
                } else {
                    format!("Saved {}", name(&path))
                };
                self.show_toast(toast);
            }
            Err(e) => {
                self.mode = Mode::Message { title: format!("Can’t save {}", name(&path)), text: e.to_string() };
            }
        }
        self.dirty = true;
    }

    fn choose_insert_pdf(&mut self) {
        let tell = self.tell.clone();
        let dir = self
            .book
            .as_ref()
            .and_then(|b| b.path.parent().map(Path::to_path_buf));
        std::thread::spawn(move || {
            let paths = platform::choose(Pick::Several, "Insert / Merge Documents", &["PDF & DjVu documents | *.pdf *.PDF *.Pdf *.djvu *.DJVU *.djv", "All files | *"], dir.as_deref(), None);
            if !paths.is_empty() {
                tell(Event::InsertChosen(paths));
            }
        });
    }

    fn open_split_modal(&mut self) {
        if self.book.is_none() {
            return;
        }
        let sel = self.selected_pages_sorted();
        let range = format_page_ranges(&sel);
        self.mode = Mode::Split { kind: SplitKind::Range, range, error: None };
        self.dirty = true;
    }

    fn run_split_export(&mut self) {
        let Mode::Split { kind, range, .. } = self.mode.clone() else { return };
        let Some(b) = &self.book else { return };
        if kind == SplitKind::Range {
            if let Err(e) = parse_page_ranges(&range, b.pages.len()) {
                self.mode = Mode::Split { kind, range, error: Some(e.to_string()) };
                return;
            }
        } else if kind == SplitKind::Chapters && b.doc.as_ref().is_none_or(|d| split_by_outline(d).is_empty()) {
            self.mode = Mode::Split { kind, range, error: Some("This PDF has no outline chapters.".into()) };
            return;
        }
        self.mode = Mode::Read;
        let tell = self.tell.clone();
        let base_dir = b.path.parent().map(Path::to_path_buf);
        let stem = b.path.file_stem().and_then(|s| s.to_str()).unwrap_or("document").to_string();
        std::thread::spawn(move || {
            let dir = base_dir.as_deref();
            let chosen = match kind {
                SplitKind::Range => platform::choose_one(Pick::Save, "Export Extracted Pages", &["PDF documents | *.pdf *.PDF"], dir, Some(&format!("{stem}_extract.pdf"))),
                SplitKind::Burst => platform::choose_one(Pick::Folder, "Choose Output Folder for Burst Pages", &[], dir, None),
                SplitKind::Chapters => platform::choose_one(Pick::Folder, "Choose Output Folder for Chapters", &[], dir, None),
            };
            if let Some(path) = chosen {
                tell(Event::SplitChosen {
                    kind,
                    range,
                    dest: path,
                });
            }
        });
    }

    fn execute_split(&mut self, kind: SplitKind, range: &str, dest: PathBuf) {
        let Some(b) = &self.book else { return };
        let pages = b.pages.clone();
        let Some(doc) = b.doc.clone() else { return };
        let stem = b.path.file_stem().and_then(|s| s.to_str()).unwrap_or("document").to_string();
        let range = range.to_string();
        let tell = self.tell.clone();
        std::thread::spawn(move || {
            let msg = match kind {
                SplitKind::Range => match parse_page_ranges(&range, pages.len()) {
                    Ok(indices) => {
                        let specs: Vec<PageSpec> = indices
                            .iter()
                            .filter_map(|&i| Some(PageSpec::rotated(pages[i].doc.clone()?, pages[i].page, pages[i].rotate_delta)))
                            .collect();
                        match build_pdf(&specs).and_then(|bytes| platform::export(&dest, &bytes).map_err(Error::from)) {
                            Ok(()) => format!("Exported {} pages → {}", specs.len(), name(&dest)),
                            Err(e) => format!("Export failed: {e}"),
                        }
                    }
                    Err(e) => format!("Invalid range: {e}"),
                },
                SplitKind::Burst => {
                    let width = pages.len().to_string().len().max(3);
                    let mut ok = 0usize;
                    let mut err = None;
                    for (i, e) in pages.iter().enumerate() {
                        let Some(ed) = e.doc.clone() else { continue };
                        let out_p = dest.join(format!("{stem}_p{:0width$}.pdf", i + 1));
                        match build_pdf(&[PageSpec::rotated(ed, e.page, e.rotate_delta)])
                            .and_then(|bytes| platform::export(&out_p, &bytes).map_err(Error::from))
                        {
                            Ok(()) => ok += 1,
                            Err(e) => {
                                err = Some(e.to_string());
                                break;
                            }
                        }
                    }
                    match err {
                        Some(e) => format!("Burst failed: {e}"),
                        None => format!("Burst {ok} pages into {}", name(&dest)),
                    }
                }
                SplitKind::Chapters => {
                    let chunks = split_by_outline(&doc);
                    let mut ok = 0usize;
                    let mut err = None;
                    for (idx, (title, idxs)) in chunks.iter().enumerate() {
                        let specs: Vec<PageSpec> = idxs.iter().map(|&p| PageSpec::new(doc.clone(), p)).collect();
                        let out_p = dest.join(format!("{:02}_{title}.pdf", idx + 1));
                        match build_pdf(&specs).and_then(|bytes| platform::export(&out_p, &bytes).map_err(Error::from)) {
                            Ok(()) => ok += 1,
                            Err(e) => {
                                err = Some(e.to_string());
                                break;
                            }
                        }
                    }
                    match err {
                        Some(e) => format!("Chapter split failed: {e}"),
                        None => format!("Split into {ok} chapters in {}", name(&dest)),
                    }
                }
            };
            tell(Event::Toast(msg));
        });
    }

    /// Note where the reader is, for next time.
    pub fn remember(&mut self) {
        if self.book.as_ref().is_some_and(|b| self.is_download(&b.path)) {
            return;
        }
        if let Some(b) = &self.book {
            let s = b.view.spot();
            self.recent.put(Seen { path: b.path.clone(), page: s.page, y: s.y, fit: b.view.fit, scale: b.view.scale / self.k as f64 });
        } else if let Some(md) = &self.md {
            if let Some(path) = &md.path {
                self.recent.put(Seen { path: path.clone(), page: 0, y: md.read_scroll as f64, fit: Fit::Auto, scale: md.zoom as f64 });
            }
        }
    }

    /// Pages above the top of the screen, for tests.
    pub fn place(&self) -> f64 {
        self.book.as_ref().map_or(0.0, |b| b.view.spot().page as f64 + b.view.spot().y)
    }

    /// How many pages the document has.
    pub fn page_count(&self) -> usize {
        self.book.as_ref().map_or(0, |b| b.view.count)
    }

    /// The zoom, in percent.
    pub fn percent(&self) -> f64 {
        self.book.as_ref().map_or(0.0, |b| b.view.percent())
    }

    /// Which parts of the pages in sight had no picture at all and which one
    /// of another scale, when the window was last drawn: 0 to 1. For
    /// `--session`; it looks at points of a grid, as `draw_pages` paints.
    pub fn lacking(&self) -> (f64, f64) {
        const N: i32 = 12;
        let Some(b) = self.book.as_ref().filter(|_| self.opening.is_none()) else { return (1.0, 0.0) };
        let v = &b.view;
        let (mut all, mut none, mut blurry) = (0.0, 0.0, 0.0);
        for p in v.visible() {
            let (x0, y0) = ((-p.x).max(0), (-p.y).max(0));
            let (w, h) = ((v.w as i32 - p.x).min(p.w) - x0, (v.h as i32 - p.y).min(p.h) - y0);
            if w <= 0 || h <= 0 {
                continue;
            }
            let point = w as f64 * h as f64 / (N * N) as f64;
            let best = b.pool.best(p.page, v.scale, [x0, y0, w, h]);
            let exact = b.pool.exact(p.page, v.scale);
            // One that can't be drawn is as good as it gets.
            let failed = best.as_ref().is_some_and(|s| s.px.is_empty());
            for i in 0..N * N {
                let (x, y) = (x0 as f64 + (i % N) as f64 * w as f64 / N as f64 + w as f64 / (2 * N) as f64, y0 as f64 + (i / N) as f64 * h as f64 / N as f64 + h as f64 / (2 * N) as f64);
                let on = |k: &Part| {
                    let z = v.scale / k.scale;
                    let r = k.part.map(|c| c as f64 * z);
                    x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]
                };
                all += point;
                if failed || exact.iter().any(|s| on(&s.key)) {
                    continue;
                }
                *if best.as_ref().is_some_and(|s| on(&s.key)) { &mut blurry } else { &mut none } += point;
            }
        }
        if all == 0.0 { (0.0, 0.0) } else { (none / all, blurry / all) }
    }

    pub fn title(&self) -> String {
        if let Some(b) = &self.book {
            let dot = if b.dirty { " •" } else { "" };
            format!("{}{dot} — Corpeti PDF", name(&b.path))
        } else if let Some(md) = &self.md {
            let dot = if md.editor.dirty { " •" } else { "" };
            format!("{}{dot} — Corpeti", md.name())
        } else {
            "Corpeti PDF".into()
        }
    }

    /// Show the file dialog.
    pub fn choose(&mut self) {
        let tell = self.tell.clone();
        let dir = self
            .book
            .as_ref()
            .map(|b| b.path.clone())
            .or_else(|| self.md.as_ref().and_then(|m| m.path.clone()))
            .or_else(|| self.recent.list.first().map(|s| s.path.clone()))
            .and_then(|p| p.parent().map(Path::to_path_buf));
        std::thread::spawn(move || {
            let filters = [
                "PDF, DjVu & Markdown | *.pdf *.PDF *.Pdf *.djvu *.DJVU *.djv *.md *.MD *.markdown *.mdown *.mkd",
                "PDF documents | *.pdf *.PDF *.Pdf",
                "DjVu documents | *.djvu *.DJVU *.djv",
                "Markdown documents | *.md *.MD *.markdown *.mdown *.mkd",
                "All files | *",
            ];
            if let Some(path) = platform::choose_one(Pick::Open, "Open Document", &filters, dir.as_deref(), None) {
                tell(Event::Chosen(path));
            }
        });
    }

    // --------------------------------------------------------------- layout

    pub fn resize(&mut self, w: usize, h: usize, k: f64) {
        (self.w, self.h, self.k) = (w.max(1), h.max(1), k as f32);
        self.layout();
        self.dirty = true;
    }

    fn bar_height(&self) -> f32 {
        if self.fullscreen { 0.0 } else { HEADER }
    }

    fn header(&self) -> f32 {
        let base = self.bar_height();
        if self.diff.is_some() || self.redact.active {
            base + SUB_BAR_H
        } else if self.book.as_ref().is_some_and(|b| b.annot.open) {
            base + ANNOT_BAR
        } else {
            base
        }
    }

    fn has_outline(&self) -> bool {
        self.book.as_ref().is_some_and(|b| !b.outline.is_empty() || !b.djvu_outline.is_empty())
            || self.md.as_ref().is_some_and(|m| m.blocks.iter().any(|blk| matches!(blk, Block::Heading { .. })))
    }

    fn has_layers(&self) -> bool {
        self.book.as_ref().is_some_and(|b| b.layers.iter().any(|l| l.id.is_some()))
    }

    fn side_tabs(&self) -> Vec<(SideTab, &'static str)> {
        if self.book.is_some() {
            let mut tabs = vec![(SideTab::Pages, "Pages")];
            if self.has_outline() {
                tabs.push((SideTab::Outline, "Contents"));
            }
            if self.has_layers() {
                tabs.push((SideTab::Layers, "Layers"));
            }
            tabs
        } else if self.has_outline() {
            vec![(SideTab::Outline, "Contents")]
        } else {
            Vec::new()
        }
    }

    fn has_side_content(&self) -> bool {
        self.book.is_some() || self.has_outline()
    }

    fn active_side_tab(&self) -> SideTab {
        let tabs = self.side_tabs();
        if tabs.iter().any(|(t, _)| *t == self.side_tab) {
            self.side_tab
        } else {
            tabs.first().map_or(SideTab::Outline, |&(t, _)| t)
        }
    }

    fn side_content_top(&self) -> f32 {
        let mut y = self.header();
        if self.side_tabs().len() > 1 {
            y += SIDE_TABS;
        }
        match self.active_side_tab() {
            SideTab::Layers => y += LAYER_HDR,
            SideTab::Pages => y += PAGE_HDR,
            SideTab::Outline => {}
        }
        y + 6.0
    }

    fn page_toolbar_y(&self) -> f32 {
        self.header() + if self.side_tabs().len() > 1 { SIDE_TABS } else { 0.0 }
    }

    fn page_action_buttons(&self) -> Vec<(PageAction, Area)> {
        if self.active_side_tab() != SideTab::Pages || self.side() <= 0.0 {
            return Vec::new();
        }
        let w = self.side();
        let y = self.page_toolbar_y() + 3.0;
        let h = PAGE_HDR - 6.0;
        let actions = [
            PageAction::RotateLeft,
            PageAction::RotateRight,
            PageAction::Duplicate,
            PageAction::Delete,
            PageAction::Insert,
            PageAction::Split,
        ];
        let bw = ((w - 16.0 - 4.0 * (actions.len() as f32 - 1.0)) / actions.len() as f32).clamp(24.0, 42.0);
        let total = bw * actions.len() as f32 + 4.0 * (actions.len() as f32 - 1.0);
        let start_x = ((w - total) * 0.5).max(6.0);
        actions
            .into_iter()
            .enumerate()
            .map(|(i, act)| (act, Area::new(start_x + i as f32 * (bw + 4.0), y, bw, h)))
            .collect()
    }

    fn page_action_at(&self, x: f32, y: f32) -> Option<PageAction> {
        self.page_action_buttons().into_iter().find(|(_, a)| a.has(x, y)).map(|(act, _)| act)
    }

    fn thumb_drop_slot(&self, y: f32) -> usize {
        let top = self.side_content_top();
        let count = self.book.as_ref().map_or(0, |b| b.view.count);
        ((y - top + self.side_scroll) / THUMB_ROW).round().clamp(0.0, count as f32) as usize
    }

    fn side_row_height(&self) -> f32 {
        if self.active_side_tab() == SideTab::Pages { THUMB_ROW } else { ROW }
    }

    fn scroll_thumbs_to_current(&mut self) {
        if self.active_side_tab() != SideTab::Pages {
            return;
        }
        let Some(b) = &self.book else { return };
        let view_h = (self.logical().1 - self.side_content_top()).max(THUMB_ROW);
        let most = (b.active_view().count as f32 * THUMB_ROW + 12.0 - view_h).max(0.0);
        let target = b.active_view().current() as f32 * THUMB_ROW - (view_h - THUMB_ROW) * 0.5;
        self.side_scroll = target.clamp(0.0, most);
    }

    fn side(&self) -> f32 {
        let room = self.w as f32 / self.k;
        if self.sidebar && self.has_side_content() { SIDEBAR.min(room * 0.6) } else { 0.0 }
    }

    /// Logical content area for Markdown panes (excludes header, sidebar, and optional status bar).
    fn md_area(&self) -> Area {
        let (w, h) = self.logical();
        let x = self.side();
        let top = self.header();
        let bot = if self.md.as_ref().is_some_and(|m| m.view != MdView::Read) { STATUS_BAR } else { 0.0 };
        Area::new(x, top, (w - x).max(1.0), (h - top - bot).max(1.0))
    }

    /// Returns `(edit_pane, read_pane)` in logical window coordinates.
    fn md_panes(&self) -> (Option<Area>, Option<Area>) {
        let Some(md) = &self.md else { return (None, None) };
        let a = self.md_area();
        match md.view {
            MdView::Read => (None, Some(a)),
            MdView::Edit => (Some(a), None),
            MdView::Split => {
                let half = ((a.w - 1.0) * 0.5).floor().max(1.0);
                (Some(Area::new(a.x, a.y, half, a.h)), Some(Area::new(a.x + half + 1.0, a.y, (a.w - half - 1.0).max(1.0), a.h)))
            }
        }
    }

    fn md_editor_active(&self) -> bool {
        self.md.as_ref().is_some_and(|m| m.view != MdView::Read) && self.mode == Mode::Read
    }

    fn apply_layers(&mut self) {
        if let Some(b) = &mut self.book {
            let overrides: Vec<(ObjRef, bool)> = b.layers.iter().filter_map(|l| l.id.map(|id| (id, l.visible))).collect();
            b.parts.clear();
            let on = |i: usize| b.layers.get(i).is_none_or(|l| l.visible);
            let show = Show { ink: on(0), paper: on(1), colours: on(2) };
            for e in &b.pages {
                if let (PageSource::Djvu(d), true) = (&e.source, b.djvu.is_some()) {
                    d.set_show(show);
                }
            }
            b.pool.set_layers(overrides);
            self.side_cache = None;
            self.dirty = true;
        }
    }

    /// Where pages go, in pixels: x, y, width, height.
    fn area(&self) -> [i32; 4] {
        let (x, y) = ((self.side() * self.k).round() as i32, (self.header() * self.k).round() as i32);
        [x, y, (self.w as i32 - x).max(1), (self.h as i32 - y).max(1)]
    }

    /// Primary and optional secondary (Split-Document) PDF/DjVu viewport rectangles in physical pixels.
    fn book_panes(&self) -> ([i32; 4], Option<[i32; 4]>) {
        let a = self.area();
        let Some(b) = &self.book else { return (a, None) };
        if b.split_view.is_none() || a[2] < 240 {
            return (a, None);
        }
        let div = (2.0 * self.k).round().max(2.0) as i32;
        let lw = ((a[2] as f32 * b.split_ratio.clamp(0.22, 0.78)).round() as i32).clamp(100, (a[2] - 100 - div).max(100));
        let rw = (a[2] - lw - div).max(1);
        ([a[0], a[1], lw, a[3]], Some([a[0] + lw + div, a[1], rw, a[3]]))
    }

    /// Logical `(grab_min_x, grab_max_x, thumb_x)` for the focused PDF pane's scrollbar.
    fn pdf_scrollbar_band(&self) -> Option<(f32, f32, f32)> {
        let b = self.book.as_ref()?;
        let (left, right) = self.book_panes();
        let in_left_of_split = right.is_some() && !b.split_active;
        let pane = if b.split_active { right.unwrap_or(left) } else { left };
        let pane_right = (pane[0] + pane[2]) as f32 / self.k;
        if in_left_of_split {
            // Stay slightly left of the split divider's ±4px grab zone.
            Some((pane_right - BAR_GRAB - 4.0, pane_right - 4.0, pane_right - 12.0))
        } else {
            Some((pane_right - BAR_GRAB, pane_right + 1.0, pane_right - 10.0))
        }
    }

    fn on_pdf_scrollbar(&self, x: f32, y: f32) -> bool {
        if self.md.is_some() || y <= self.header() {
            return false;
        }
        self.pdf_scrollbar_band().is_some_and(|(lo, hi, _)| x >= lo && x <= hi)
    }

    fn pointer_in_split(&self) -> bool {
        let Some((x, y)) = self.pointer else { return false };
        let (_, right) = self.book_panes();
        let Some(r) = right else { return false };
        let (px, py) = ((x * self.k) as i32, (y * self.k) as i32);
        px >= r[0] && py >= r[1] && px < r[0] + r[2] && py < r[1] + r[3]
    }

    fn on_split_divider(&self, x: f32, y: f32) -> bool {
        let (left, Some(right)) = self.book_panes() else { return false };
        let px = (x * self.k) as i32;
        let py = (y * self.k) as i32;
        let mid = (left[0] + left[2] + right[0]) / 2;
        let grab = (4.0 * self.k).round() as i32;
        py >= left[1] && (px - mid).abs() <= grab
    }

    fn toggle_pdf_split(&mut self) {
        let Some(b) = &mut self.book else { return };
        if b.split_view.is_some() {
            b.split_view = None;
            b.split_active = false;
            self.layout();
            self.show_toast("Closed Split View");
        } else {
            let sizer = make_plan_sizer(b.plan_arc.clone());
            let mut sv = View::new(b.pages.len(), sizer);
            sv.fit = b.view.fit;
            sv.spread = Spread::Single;
            let spot = b.view.spot();
            b.split_view = Some(sv);
            b.split_active = false;
            self.layout();
            if let Some(b) = &mut self.book {
                if let Some(sv) = &mut b.split_view {
                    sv.go(spot);
                }
            }
            self.show_toast("Split View — drag divider or scroll either pane independently");
        }
        self.bar_cache = None;
    }

    fn cycle_spread(&mut self) {
        let label = {
            let Some(b) = &mut self.book else { return };
            let v = b.active_view_mut();
            let next = match v.spread {
                Spread::Single => Spread::TwoUp,
                Spread::TwoUp => Spread::BookCover,
                Spread::BookCover => Spread::Single,
            };
            v.set_spread(next);
            match next {
                Spread::Single => "Single Page View",
                Spread::TwoUp => "Two-Page Spread",
                Spread::BookCover => "Book Cover Spread",
            }
        };
        self.bar_cache = None;
        self.show_toast(label);
    }

    fn layout(&mut self) {
        let (left, right) = self.book_panes();
        if let Some(b) = &mut self.book {
            b.view.resize(left[2] as f64, left[3] as f64, self.k as f64);
            if let (Some(sv), Some(ra)) = (&mut b.split_view, right) {
                sv.resize(ra[2] as f64, ra[3] as f64, self.k as f64);
            }
        }
    }

    fn logical(&self) -> (f32, f32) {
        (self.w as f32 / self.k, self.h as f32 / self.k)
    }

    fn page_text(&self) -> String {
        self.book.as_ref().map_or(String::new(), |b| {
            let v = b.active_view();
            format!("{} / {}", v.current() + 1, v.count)
        })
    }

    fn buttons(&self) -> Vec<(Button, Area)> {
        let w = self.logical().0;
        let mut out = Vec::new();
        let mut x = 6.0;
        let mut left = |b, w: f32, gap: f32| {
            out.push((b, Area::new(x, 6.0, w, 32.0)));
            x += w + gap;
        };
        if self.has_side_content() {
            left(Button::Outline, 36.0, 2.0);
        }
        left(Button::Open, 36.0, 8.0);
        if let Some(b) = &self.book {
            let n = b.view.count.to_string().len();
            left(Button::PageField, (self.fonts.width(&format!("{0} / {0}", "0".repeat(n)), 13.0) + 24.0).max(72.0), 6.0);
            left(Button::Save, 34.0, 0.0);
        } else if self.md.is_some() {
            // Compact segmented pill: Read | Split | Edit, plus Save
            left(Button::MdRead, 48.0, 0.0);
            left(Button::MdSplit, 48.0, 0.0);
            left(Button::MdEdit, 48.0, 6.0);
            left(Button::Save, 34.0, 0.0);
        }
        let mut x = w - 6.0;
        let mut right = |b, w: f32, gap: f32| {
            x -= w;
            out.push((b, Area::new(x, 6.0, w, 32.0)));
            x -= gap;
        };
        right(Button::Close, 36.0, 2.0);
        right(Button::Maximize, 36.0, 2.0);
        right(Button::Minimize, 36.0, 14.0);
        if self.book.is_some() {
            if w > 470.0 {
                right(Button::ZoomIn, 32.0, 0.0);
                right(Button::Percent, 54.0, 0.0);
                right(Button::ZoomOut, 32.0, 6.0);
                right(Button::Fit, 36.0, 2.0);
                if w > 640.0 {
                    right(Button::Spread, 34.0, 2.0);
                    right(Button::SplitPdf, 34.0, 2.0);
                    right(Button::Annotate, 34.0, 2.0);
                    right(Button::Tools, 34.0, 4.0);
                } else if w > 540.0 {
                    right(Button::Tools, 34.0, 4.0);
                }
                right(Button::Find, 36.0, 0.0);
            }
        } else if self.md.is_some() && w > 550.0 {
            right(Button::ZoomIn, 32.0, 0.0);
            right(Button::Percent, 54.0, 0.0);
            right(Button::ZoomOut, 32.0, 6.0);
            right(Button::Fit, 36.0, 2.0);
            right(Button::Tools, 34.0, 2.0);
            right(Button::Find, 36.0, 0.0);
        }
        out
    }

    fn header_shown(&self) -> bool {
        !self.fullscreen || self.reveal
    }

    fn button_at(&self, x: f32, y: f32) -> Option<Button> {
        if !self.header_shown() {
            return None;
        }
        self.buttons().into_iter().find(|b| b.1.has(x, y)).map(|b| b.0)
    }

    /// Outline entries on show, in order.
    fn rows(&self) -> Vec<usize> {
        let Some(b) = &self.book else { return Vec::new() };
        let mut out = Vec::new();
        let mut hidden = usize::MAX; // below this level
        for (i, o) in b.outline.iter().enumerate() {
            if o.level > hidden {
                continue;
            }
            hidden = if b.open.contains(&i) { usize::MAX } else { o.level };
            out.push(i);
        }
        out
    }

    fn side_row_count(&self) -> usize {
        if self.md.is_some() {
            return self.md.as_ref().map_or(0, |m| m.blocks.iter().filter(|b| matches!(b, Block::Heading { .. })).count());
        }
        match self.active_side_tab() {
            SideTab::Pages => self.book.as_ref().map_or(0, |b| b.view.count),
            SideTab::Outline => self.book.as_ref().map_or(0, |b| {
                if !b.djvu_outline.is_empty() { b.djvu_outline.len() } else { self.rows().len() }
            }),
            SideTab::Layers => self.book.as_ref().map_or(0, |b| b.layers.len()),
        }
    }

    fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        let top = self.side_content_top();
        let rh = self.side_row_height();
        (x < self.side() && y >= top).then(|| ((y - top + self.side_scroll) / rh) as usize).filter(|&r| r < self.side_row_count())
    }

    /// Start screen action buttons (`Open File`, `New Markdown`) and recent files list.
    fn start_rows(&self) -> (Area, Area, Vec<(Area, &Seen)>) {
        let (w, h) = self.logical();
        let files: Vec<_> = self.recent.list.iter().take(((h - 260.0) / 46.0).clamp(0.0, 8.0) as usize).collect();
        let wide = (w - 48.0).clamp(120.0, 520.0);
        let tall = 44.0 + if files.is_empty() { 0.0 } else { 56.0 + files.len() as f32 * 46.0 };
        let y = HEADER + ((h - HEADER - tall) / 2.0).max(16.0);
        let gap = 12.0;
        let open_w = 148.0;
        let new_w = 156.0;
        let total_bw = open_w + gap + new_w;
        let bx = (w - total_bw) / 2.0;
        let open_btn = Area::new(bx, y, open_w, 40.0);
        let new_btn = Area::new(bx + open_w + gap, y, new_w, 40.0);
        let x = (w - wide) / 2.0;
        let rows = files.into_iter().enumerate().map(|(i, s)| (Area::new(x, y + 96.0 + i as f32 * 46.0, wide, 44.0), s)).collect();
        (open_btn, new_btn, rows)
    }

    fn idle_start(&self) -> bool {
        self.book.is_none() && self.md.is_none() && self.opening.is_none() && !matches!(self.mode, Mode::Password { .. })
    }

    /// Scroll bar thumb for the currently focused PDF pane.
    fn thumb(&self) -> Option<Area> {
        let b = self.book.as_ref()?;
        let v = b.active_view();
        let at = v.progress()? as f32;
        let (_, _, tx) = self.pdf_scrollbar_band()?;
        let (_, h) = self.logical();
        let top = self.header() + 4.0;
        let room = h - top - 4.0;
        let one = v.page_size(v.current()).1 as f32 / self.k;
        let tall = (room * (h - top) / (one * v.count as f32)).clamp(36.0f32.min(room), room);
        Some(Area::new(tx, top + (room - tall) * at, 6.0, tall))
    }

    // ---------------------------------------------------------------- input

    /// Stop all that moves.
    pub fn halt(&mut self) {
        self.motion = Motion::default();
    }

    fn show_bar(&mut self) {
        self.bar_until = Some(Instant::now() + Duration::from_millis(900));
    }

    fn side_scroll_by(&mut self, dy_px: f64) -> [bool; 2] {
        if self.side() <= 0.0 {
            return [true, true];
        }
        let rh = self.side_row_height();
        let most = (self.side_row_count() as f32 * rh + 12.0 - (self.logical().1 - self.side_content_top())).max(0.0);
        let before = self.side_scroll;
        self.side_scroll = (self.side_scroll + dy_px as f32 / self.k).clamp(0.0, most);
        let hit_y = dy_px != 0.0 && (self.side_scroll - before).abs() < 1e-4;
        [true, hit_y]
    }

    pub fn wheel(&mut self, dx: f64, dy: f64, touchpad: bool, ended: bool) {
        self.dirty = true;
        if self.studio.open {
            return;
        }
        if let Some(diff) = &mut self.diff {
            if diff.view_mode == DiffViewMode::TextDiff {
                let delta = if touchpad { -dy / self.k as f64 } else { -dy * 42.0 };
                diff.text_scroll = (diff.text_scroll + delta as f32).max(0.0);
            } else if !touchpad && dy.abs() > 0.1 {
                diff.step_page(if dy < 0.0 { 1 } else { -1 });
            }
            return;
        }
        let k = self.k as f64;
        // Steps of a wheel, or pixels.
        let (px, py) = if touchpad { (dx, dy) } else { (dx * 64.0 * k, dy * 64.0 * k) };
        if let Some((x, y)) = self.pointer {
            if x < self.side() && y > self.header() {
                if self.motion.target != ScrollTarget::Sidebar {
                    self.motion = Motion { target: ScrollTarget::Sidebar, ..Default::default() };
                } else if touchpad {
                    self.motion.fling.hold();
                } else {
                    self.motion.fling = Fling::default();
                }
                if !touchpad {
                    self.motion.glide -= py;
                    return;
                }
                let now = Instant::now();
                if ended && (px, py) == (0.0, 0.0) {
                    return self.motion.fling.lift(now);
                }
                self.motion.glide = 0.0;
                let py = py * reach((self.logical().1 - self.side_content_top()).max(1.0) as f64);
                self.motion.fling.drag(now, [0.0, -py]);
                let hit = self.side_scroll_by(-py);
                self.motion.fling.block(hit);
                return;
            }
        }
        if self.ctrl {
            return self.zoom((if touchpad { dy / k * 0.005 } else { dy * 0.14 }).exp());
        }
        let (px, py) = if self.shift && !touchpad { (py, px) } else { (px, py) };
        self.show_bar();
        if self.md.is_some() {
            let in_edit = self.md_pointer_in_edit();
            let target = if in_edit { ScrollTarget::MdEdit } else { ScrollTarget::Main };
            if self.motion.target != target {
                self.motion = Motion { target, ..Default::default() };
            } else if touchpad {
                self.motion.fling.hold();
            } else {
                self.motion.fling = Fling::default();
            }
            if !touchpad {
                self.motion.glide -= py;
                return;
            }
            let now = Instant::now();
            if ended && (px, py) == (0.0, 0.0) {
                return self.motion.fling.lift(now);
            }
            self.motion.glide = 0.0;
            let py = py * reach(self.md_area().h as f64);
            self.motion.fling.drag(now, [0.0, -py]);
            let hit = self.md_scroll_pane(in_edit, -py);
            self.motion.fling.block(hit);
            return;
        }
        let in_split = self.pointer_in_split();
        if let Some(b) = &mut self.book {
            if b.split_view.is_some() && b.split_active != in_split {
                b.split_active = in_split;
                self.bar_cache = None;
            }
        }
        let target = if in_split { ScrollTarget::PdfSplit } else { ScrollTarget::Main };
        if self.motion.target != target {
            self.motion = Motion { target, ..Default::default() };
        } else if touchpad {
            self.motion.fling.hold();
        } else {
            self.motion.fling = Fling::default();
        }
        if !touchpad {
            self.motion.glide -= py;
            if let Some(b) = &mut self.book {
                let v = if in_split { b.split_view.as_mut().unwrap_or(&mut b.view) } else { &mut b.view };
                v.scroll(-px, 0.0);
            }
            return;
        }
        let now = Instant::now();
        // One direction may end while the other goes on.
        if ended && (px, py) == (0.0, 0.0) {
            return self.motion.fling.lift(now);
        }
        self.motion.glide = 0.0;
        if let Some(b) = &mut self.book {
            let v = if in_split { b.split_view.as_mut().unwrap_or(&mut b.view) } else { &mut b.view };
            let (px, py) = (px * reach(v.w / k), py * reach(v.h / k));
            self.motion.fling.drag(now, [-px, -py]);
            v.scroll(-px, -py);
        }
    }

    /// How far up and down the page goes for each pixel of the touchpad.
    pub fn reach(&self) -> f64 {
        if let Some((x, y)) = self.pointer {
            if x < self.side() && y > self.header() {
                return reach((self.logical().1 - self.side_content_top()).max(1.0) as f64);
            }
        }
        if let Some(b) = &self.book {
            reach(b.active_view().h / self.k as f64)
        } else if self.md.is_some() {
            reach(self.md_area().h as f64)
        } else {
            1.0
        }
    }

    fn glide(&mut self, dy: f64) {
        let target = if self.book.as_ref().is_some_and(|b| b.split_view.is_some() && b.split_active) {
            ScrollTarget::PdfSplit
        } else {
            ScrollTarget::Main
        };
        if self.motion.target != target {
            self.motion = Motion { target, ..Default::default() };
        }
        self.motion.glide += dy;
        self.show_bar();
    }

    fn zoom(&mut self, by: f64) {
        let (left, right) = self.book_panes();
        let ptr_in_left = self.pointer.is_some_and(|(x, y)| {
            let (px, py) = ((x * self.k) as i32, (y * self.k) as i32);
            px >= left[0] && py >= left[1] && px < left[0] + left[2] && py < left[1] + left[3]
        });
        let ptr_in_right = self.pointer_in_split();
        let in_split = if ptr_in_right {
            true
        } else if ptr_in_left {
            false
        } else {
            self.book.as_ref().is_some_and(|b| b.split_view.is_some() && b.split_active)
        };
        if let Some(b) = &mut self.book {
            if b.split_view.is_some() && (ptr_in_left || ptr_in_right) && b.split_active != in_split {
                b.split_active = in_split;
                self.bar_cache = None;
            }
        }
        let a = if in_split { right.unwrap_or(left) } else { left };
        let at = self.pointer.map(|(x, y)| ((x * self.k) as f64 - a[0] as f64, (y * self.k) as f64 - a[1] as f64));
        let at = at.filter(|p| p.0 >= 0.0 && p.1 >= 0.0 && p.0 <= a[2] as f64 && p.1 <= a[3] as f64).unwrap_or((a[2] as f64 / 2.0, a[3] as f64 / 2.0));
        self.zoom_at_pane(by, at, in_split);
    }

    fn zoom_middle(&mut self, by: f64) {
        let in_split = self.book.as_ref().is_some_and(|b| b.split_view.is_some() && b.split_active);
        let (left, right) = self.book_panes();
        let a = if in_split { right.unwrap_or(left) } else { left };
        self.zoom_at_pane(by, (a[2] as f64 / 2.0, a[3] as f64 / 2.0), in_split);
    }

    fn zoom_at_pane(&mut self, by: f64, at: (f64, f64), in_split: bool) {
        self.halt();
        if let Some(b) = &mut self.book {
            let v = if in_split { b.split_view.as_mut().unwrap_or(&mut b.view) } else { &mut b.view };
            v.zoom(by, at.0, at.1);
            self.zoomed = Some(Instant::now());
        } else if let Some(md) = &mut self.md {
            md.zoom = (md.zoom * by as f32).clamp(0.6, 2.5);
            md.layout = None;
        }
    }

    fn md_pointer_in_edit(&self) -> bool {
        let (ep, rp) = self.md_panes();
        let px = self.pointer.map(|p| p.0);
        match (ep, rp, px) {
            (Some(e), Some(_), Some(x)) => x < e.x + e.w,
            (Some(_), None, _) => true,
            _ => false,
        }
    }

    /// Scroll a Markdown pane by `dy_px` physical pixels; returns `[hit_x, hit_y]`.
    /// In Split mode, smoothly syncs the opposite pane in O(log N) (< 0.01 ms).
    fn md_scroll_pane(&mut self, in_edit: bool, dy_px: f64) -> [bool; 2] {
        let (ep, rp) = self.md_panes();
        let fonts = self.fonts;
        let dy = dy_px as f32 / self.k;
        let Some(md) = &mut self.md else { return [true, true] };
        let hit_y;
        if in_edit {
            if let Some(e) = ep {
                let before = md.editor.scroll_y;
                md.editor.scroll_by(dy, fonts, e.w, e.h, md.zoom);
                hit_y = dy != 0.0 && (md.editor.scroll_y - before).abs() < 1e-4;
                if let Some(r) = rp {
                    sync_preview_from_editor(md, fonts, e, r);
                }
                return [true, hit_y];
            }
        } else if let Some(r) = rp {
            let total = md.ensure_layout(fonts, r.w).total_h;
            let max_s = (total - r.h).max(0.0);
            let before = md.read_scroll;
            md.read_scroll = (md.read_scroll + dy).clamp(0.0, max_s);
            hit_y = dy != 0.0 && (md.read_scroll - before).abs() < 1e-4;
            if let Some(e) = ep {
                sync_editor_from_preview(md, fonts, e, r);
            }
            return [true, hit_y];
        }
        [true, true]
    }

    fn md_sync_split_from_editor(&mut self) {
        let (ep, rp) = self.md_panes();
        let fonts = self.fonts;
        if let (Some(md), Some(e), Some(r)) = (&mut self.md, ep, rp) {
            sync_preview_from_editor(md, fonts, e, r);
        }
    }

    fn md_after_edit(&mut self) {
        let (ep, rp) = self.md_panes();
        let fonts = self.fonts;
        if let Some(md) = &mut self.md {
            md.sync_blocks();
            if let Some(e) = ep {
                md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
            }
            if let (Some(e), Some(r)) = (ep, rp) {
                sync_preview_from_editor(md, fonts, e, r);
            }
            // Refresh live search hits if Find is open
            if let Some(q) = md.find.as_ref().map(|f| f.text.clone()) {
                self.md_look_for(q);
            }
        }
    }

    fn md_look_for(&mut self, text: String) {
        let (ep, rp) = self.md_panes();
        let fonts = self.fonts;
        let Some(md) = &mut self.md else { return };
        let read_hits = if let Some(r) = rp {
            md.ensure_layout(fonts, r.w).find(&text)
        } else {
            Vec::new()
        };
        let edit_hits = if let Some(e) = ep {
            md.editor.find(&text, fonts, e.w, md.zoom)
        } else {
            Vec::new()
        };
        let count = if md.view == MdView::Read { read_hits.len() } else { edit_hits.len() };
        let at = (count > 0).then_some(0);
        md.find = Some(MdFind { text, read_hits, edit_hits, at });
        self.md_show_hit();
    }

    fn md_step(&mut self, on: bool) {
        let Some(md) = &mut self.md else { return };
        let Some(f) = &mut md.find else { return };
        let count = if md.view == MdView::Read { f.read_hits.len() } else { f.edit_hits.len() };
        if count == 0 {
            return;
        }
        let cur = f.at.unwrap_or(0);
        f.at = Some(if on { (cur + 1) % count } else { (cur + count - 1) % count });
        self.md_show_hit();
    }

    fn md_show_hit(&mut self) {
        let (ep, rp) = self.md_panes();
        let fonts = self.fonts;
        let Some(md) = &mut self.md else { return };
        let Some(at) = md.find.as_ref().and_then(|f| f.at) else { return };
        if md.view == MdView::Read {
            if let (Some(hit), Some(r)) = (md.find.as_ref().and_then(|f| f.read_hits.get(at).cloned()), rp) {
                let total = md.ensure_layout(fonts, r.w).total_h;
                md.read_scroll = (hit.y - r.h * 0.3).clamp(0.0, (total - r.h).max(0.0));
            }
        } else if let (Some(hit), Some(e)) = (md.find.as_ref().and_then(|f| f.edit_hits.get(at).copied()), ep) {
            md.editor.anchor = hit.start;
            md.editor.caret = hit.end;
            md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
        }
    }

    fn fit(&mut self, f: Fit) {
        self.halt();
        if let Some(b) = &mut self.book {
            b.active_view_mut().set_fit(f);
        }
        self.bar_cache = None;
    }

    fn md_set_width(&mut self, width: Option<f32>, label: impl Into<String>) {
        let (_, rp) = self.md_panes();
        let fonts = self.fonts;
        if let Some(md) = &mut self.md {
            let old_frac = rp.and_then(|r| {
                let lay = md.layout.as_ref()?;
                let max_s = (lay.total_h - r.h).max(0.0);
                (max_s > 1.0).then_some((md.read_scroll / max_s).clamp(0.0, 1.0))
            });
            md.max_col_w = width;
            md.layout = None;
            if let (Some(frac), Some(r)) = (old_frac, rp) {
                let new_total = md.ensure_layout(fonts, r.w).total_h;
                md.read_scroll = frac * (new_total - r.h).max(0.0);
            }
        }
        self.show_toast(label);
    }

    fn md_cycle_width(&mut self) {
        let cur = self.md.as_ref().and_then(|m| m.max_col_w);
        match cur {
            Some(w) if w < MD_WIDTH_WIDE - 1.0 => self.md_set_width(Some(MD_WIDTH_WIDE), "Width: Wide (1240 px)"),
            Some(_) => self.md_set_width(None, "Width: Full"),
            None => self.md_set_width(Some(MD_WIDTH_READING), "Width: Reading (900 px)"),
        }
    }

    fn md_toggle_full_width(&mut self) {
        if self.md.as_ref().is_some_and(|m| m.max_col_w.is_none()) {
            self.md_set_width(Some(MD_WIDTH_READING), "Width: Reading (900 px)");
        } else {
            self.md_set_width(None, "Width: Full");
        }
    }

    fn md_nudge_width(&mut self, delta: f32) {
        let (_, rp) = self.md_panes();
        let pane_cap = rp.map_or(1600.0, |r| (r.w - 64.0).max(560.0));
        let cur = self.md.as_ref().and_then(|m| m.max_col_w).unwrap_or(pane_cap);
        let next = cur + delta;
        if delta > 0.0 && next >= pane_cap {
            self.md_set_width(None, "Width: Full");
        } else {
            let clamped = ((next / 20.0).round() * 20.0).clamp(560.0, pane_cap.max(560.0));
            self.md_set_width(Some(clamped), format!("Width: {} px", clamped as u32));
        }
    }

    // ------------------------------------------------------------ selection

    /// Place in the text nearest to a point, and its distance in points.
    fn caret(&self, x: f32, y: f32) -> Option<(Caret, usize, f32)> {
        let (left, right) = self.book_panes();
        let b = self.book.as_ref()?;
        let (a, v) = match right {
            Some(ra) if (x * self.k) as i32 >= ra[0] => (ra, b.split_view.as_ref().unwrap_or(&b.view)),
            _ => (left, &b.view),
        };
        let (page, u, vv) = v.nearest((x * self.k) as f64 - a[0] as f64, (y * self.k) as f64 - a[1] as f64)?;
        let t = b.pool.text(page)?;
        let (w, h) = v.page_size(page);
        let (px, py) = ((u * w as f64 / v.scale) as f32, (vv * h as f64 / v.scale) as f32);
        let (i, far) = t.nearest(px, py)?;
        let after = t.past_middle(i, px, py);
        Some(((page, i + after as usize), i, far))
    }

    /// Whether the text of the page at a point has been read; asks for it if not.
    fn text_ready(&self, x: f32, y: f32) -> bool {
        let (left, right) = self.book_panes();
        let Some(b) = &self.book else { return true };
        let (a, v) = match right {
            Some(ra) if (x * self.k) as i32 >= ra[0] => (ra, b.split_view.as_ref().unwrap_or(&b.view)),
            _ => (left, &b.view),
        };
        let at = v.nearest((x * self.k) as f64 - a[0] as f64, (y * self.k) as f64 - a[1] as f64);
        at.is_none_or(|(page, ..)| b.pool.text(page).is_some())
    }

    fn on_text(&self, x: f32, y: f32) -> bool {
        self.caret(x, y).is_some_and(|c| c.2 < 3.0)
    }

    /// Both ends of what is selected, in order; None if nothing is.
    fn selected(&self) -> Option<(Caret, Caret)> {
        self.book.as_ref()?.select.map(|(a, b)| (a.min(b), a.max(b))).filter(|(a, b)| a != b)
    }

    fn copy(&self, primary: bool) {
        if let (Some((from, to)), Some(b)) = (self.selected(), &self.book) {
            let tell = self.tell.clone();
            b.pool.copy(from, to, primary, move |text| tell(Event::Copied { text, primary }));
        }
    }

    // ---------------------------------------------------------------- search

    fn look_for(&mut self, text: String) {
        self.find_seq += 1;
        let (seq, tell) = (self.find_seq, self.tell.clone());
        let Some(b) = &mut self.book else { return };
        let from = b.find.as_ref().map_or(b.active_view().current(), |f| f.from);
        if let Some(f) = &b.find {
            f.cancel.set();
        }
        let cancel = if text.trim().is_empty() {
            Cancel::default()
        } else {
            b.pool.search(text.clone(), from, b.view.count, move |hits, done| tell(Event::Found { seq, hits, done }))
        };
        b.find = Some(Find { text, seq, cancel, from, hits: BTreeMap::new(), total: 0, done: 0, at: None });
    }

    fn open_find(&mut self) {
        if let Some(b) = &self.book {
            if b.find.is_none() {
                self.look_for(String::new());
            }
            self.mode = Mode::Find;
        } else if self.md.is_some() {
            if self.md.as_ref().is_some_and(|m| m.find.is_none()) {
                self.md_look_for(String::new());
            }
            self.mode = Mode::Find;
        }
    }

    fn close_find(&mut self) {
        if let Some(f) = self.book.as_mut().and_then(|b| b.find.take()) {
            f.cancel.set();
        }
        if let Some(md) = &mut self.md {
            md.find = None;
        }
        if self.mode == Mode::Find {
            self.mode = Mode::Read;
        }
    }

    /// Go to the next thing found, or the one before.
    fn step(&mut self, on: bool) {
        if self.md.is_some() {
            return self.md_step(on);
        }
        let Some(f) = self.book.as_mut().and_then(|b| b.find.as_mut()) else { return };
        let Some((page, i)) = f.at else { return };
        f.at = if on {
            if i + 1 < f.hits[&page].len() {
                Some((page, i + 1))
            } else {
                f.hits.range(page + 1..).next().or(f.hits.iter().next()).map(|(p, _)| (*p, 0))
            }
        } else if i > 0 {
            Some((page, i - 1))
        } else {
            f.hits.range(..page).next_back().or(f.hits.iter().next_back()).map(|(p, h)| (*p, h.len() - 1))
        };
        self.show_hit();
    }

    fn show_hit(&mut self) {
        self.motion = Motion::default();
        if let Some(b) = &mut self.book {
            let at = b.find.as_ref().and_then(|f| f.at.map(|(p, i)| (p, f.hits[&p][i][0])));
            if let Some((page, r)) = at {
                b.active_view_mut().reveal(page, r);
            }
        }
    }

    /// The search box, and in it the buttons for previous, next and close.
    fn find_areas(&self) -> Option<[Area; 4]> {
        let has_find = self.book.as_ref().is_some_and(|b| b.find.is_some())
            || self.md.as_ref().is_some_and(|m| m.find.is_some());
        if !has_find {
            return None;
        }
        let w = self.logical().0;
        let cw = (w - self.side() - 24.0).clamp(200.0, 400.0);
        let a = Area::new(w - cw - 14.0, if self.header_shown() { HEADER } else { 0.0 } + 8.0, cw, 44.0);
        let at = |i: f32| Area::new(a.x + a.w - 6.0 - 32.0 * i, a.y + 6.0, 32.0, 32.0);
        Some([a, at(3.0), at(2.0), at(1.0)])
    }

    fn jump(&mut self, to: impl FnOnce(&mut View)) {
        self.halt();
        self.show_bar();
        if let Some(b) = &mut self.book {
            let v = b.active_view_mut();
            let from = v.spot();
            to(v);
            if v.spot().page != from.page {
                b.back.push(from);
                b.ahead.clear();
            }
        }
    }

    fn travel(&mut self, back: bool) {
        self.halt();
        if let Some(b) = &mut self.book {
            let spot = b.active_view().spot();
            let next = if back {
                b.back.pop().inspect(|_| b.ahead.push(spot))
            } else {
                b.ahead.pop().inspect(|_| b.back.push(spot))
            };
            if let Some(s) = next {
                b.active_view_mut().go(s);
            }
        }
    }

    fn follow(&mut self, t: Target) {
        self.follow_target(t, None);
    }

    /// Ctrl+Click on an internal link: jump in the opposite split pane (opening Split View if needed).
    fn follow_in_other_pane(&mut self, t: Target, clicked_in_split: bool) {
        self.follow_target(t, Some(!clicked_in_split));
    }

    /// Follow `t`. When `target_split` is `Some(true)`, opens Split View if closed and jumps the
    /// secondary (right) pane; when `Some(false)`, jumps the primary (left) pane; when `None`,
    /// jumps the currently focused pane.
    fn follow_target(&mut self, t: Target, target_split: Option<bool>) {
        match t {
            Target::Uri(u) => browse(&u),
            Target::Page { index, x, y } => {
                let (vpage, norm_y) = {
                    let Some(b) = &self.book else { return };
                    let vpage = b
                        .pages
                        .iter()
                        .position(|e| e.doc_id == 0 && e.page == index)
                        .unwrap_or(index.min(b.pages.len().saturating_sub(1)));
                    let ny = y.and_then(|y| {
                        let e = b.pages.get(vpage)?;
                        let doc = e.doc.as_ref()?;
                        let mut p = doc.pages.page(doc, e.page).ok()?;
                        p.rotate = (p.rotate + e.rotate_delta).rem_euclid(360);
                        let at = page_matrix(&p, 1.0).0.apply(x.unwrap_or(p.crop_box.x0), y).1 / p.size().1;
                        (0.0..=1.0).contains(&at).then_some(at)
                    });
                    (vpage, ny)
                };
                self.jump_to_spot(vpage, norm_y, target_split);
            }
        }
    }

    fn jump_to_spot(&mut self, vpage: usize, norm_y: Option<f64>, target_split: Option<bool>) {
        let above = 24.0 * self.k as f64;
        match target_split {
            None => {
                self.jump(|v| match norm_y {
                    Some(y) => {
                        v.go(Spot { page: vpage, y });
                        v.scroll(0.0, -above);
                    }
                    None => v.go_page(vpage),
                });
            }
            Some(go_right) => {
                self.halt();
                self.show_bar();
                let mut opened_split = false;
                if go_right && self.book.as_ref().is_some_and(|b| b.split_view.is_none()) {
                    if let Some(b) = &mut self.book {
                        let sizer = make_plan_sizer(b.plan_arc.clone());
                        let mut sv = View::new(b.pages.len(), sizer);
                        sv.fit = b.view.fit;
                        sv.spread = Spread::Single;
                        b.split_view = Some(sv);
                        opened_split = true;
                    }
                    self.layout();
                }
                if let Some(b) = &mut self.book {
                    let v = if go_right {
                        b.split_view.as_mut().unwrap_or(&mut b.view)
                    } else {
                        &mut b.view
                    };
                    match norm_y {
                        Some(y) => {
                            v.go(Spot { page: vpage, y });
                            v.scroll(0.0, -above);
                        }
                        None => v.go_page(vpage),
                    }
                }
                if opened_split {
                    self.bar_cache = None;
                }
            }
        }
    }

    fn link_at(&mut self, x: f32, y: f32) -> Option<Target> {
        self.link_hit_at(x, y).map(|(_, l)| l.target)
    }

    /// The marked place of a DjVu page at a point: page, number and where it
    /// leads to.
    fn djvu_area_at(&self, x: f32, y: f32) -> Option<(usize, usize, Arc<Notes>, Option<Target>)> {
        self.book.as_ref()?.djvu.as_ref()?;
        let (vpage, placed, crop, rot, pane, _) = self.pdf_hit_page(x, y)?;
        let e = &self.book.as_ref()?.pages[vpage];
        let PageSource::Djvu(d) = &e.source else { return None };
        let notes = d.notes(e.page);
        if notes.areas.is_empty() {
            return None;
        }
        let spot = djvu_ui::Spot { placed: &placed, crop, rot, pane, k: self.k, dpi: d.dpi(e.page) };
        let i = djvu_ui::at(&spot, &notes.areas, x, y)?;
        let url = &notes.areas[i].url;
        let target = match d.doc().target(url, Some(e.page)) {
            Some(index) => Some(Target::Page { index, x: None, y: None }),
            None if url.contains(':') => Some(Target::Uri(url.clone())),
            None => None,
        };
        Some((vpage, i, notes, target))
    }

    fn link_hit_at(&mut self, x: f32, y: f32) -> Option<(usize, LinkHit)> {
        if let Some((page, _, _, Some(target))) = self.djvu_area_at(x, y) {
            return Some((page, LinkHit { target, dest_name: None, link: None }));
        }
        let (left, right) = self.book_panes();
        let b = self.book.as_mut()?;
        let (a, scale, visible) = match right {
            Some(ra) if (x * self.k) as i32 >= ra[0] => {
                let sv = b.split_view.as_ref().unwrap_or(&b.view);
                (ra, sv.scale, sv.visible())
            }
            _ => (left, b.view.scale, b.view.visible()),
        };
        let (px, py) = ((x * self.k) as i32 - a[0], (y * self.k) as i32 - a[1]);
        if px < 0 || py < 0 {
            return None;
        }
        let at = visible.into_iter().find(|p| px >= p.x && py >= p.y && px < p.x + p.w && py < p.y + p.h)?;
        let entry = b.pages.get(at.page)?.clone();
        let doc = entry.doc.as_ref()?;
        let mut page = doc.pages.page(doc, entry.page).ok()?;
        page.rotate = (page.rotate + entry.rotate_delta).rem_euclid(360);
        if b.links.len() > 64 {
            b.links.clear();
        }
        let links = b.links.entry(at.page).or_insert_with(|| nav::links(doc, &page));
        let m = page_matrix(&page, scale).0;
        let (u, v) = ((px - at.x) as f64, (py - at.y) as f64);
        let link = links
            .iter()
            .rev()
            .find(|l| {
                let r = m.transform_rect(&l.rect);
                u >= r.x0 && u <= r.x1 && v >= r.y0 && v <= r.y1
            })
            .cloned()?;
        let target = link.target(doc)?;
        Some((at.page, LinkHit { target, dest_name: link.dest_name(doc), link: Some(link) }))
    }

    /// Extract text inside a link's bounding rect plus a short prefix on the same line for smart reference typing.
    fn link_source_text(&self, src_page: usize, link: &Link) -> (String, String) {
        let Some(b) = &self.book else { return (String::new(), String::new()) };
        let Some(ptxt) = b.pool.text(src_page) else { return (String::new(), String::new()) };
        let Some(entry) = b.pages.get(src_page) else { return (String::new(), String::new()) };
        let Some(doc) = &entry.doc else { return (String::new(), String::new()) };
        let Ok(mut page) = doc.pages.page(doc, entry.page) else { return (String::new(), String::new()) };
        page.rotate = (page.rotate + entry.rotate_delta).rem_euclid(360);
        let lr = page_matrix(&page, 1.0).0.transform_rect(&link.rect);
        let (x0, y0, x1, y1) = (lr.x0 as f32, lr.y0 as f32, lr.x1 as f32, lr.y1 as f32);
        let mut inside = String::new();
        let mut first_idx = None;
        for (i, ch) in ptxt.chars.iter().enumerate() {
            let [cl, ct, cr, cb] = ch.rect;
            let cx = (cl + cr) * 0.5;
            let cy = (ct + cb) * 0.5;
            if cx >= x0 - 1.5 && cx <= x1 + 1.5 && cy >= y0 - 2.0 && cy <= y1 + 2.0 {
                if first_idx.is_none() {
                    first_idx = Some(i);
                }
                if let Some(c) = ptxt.text.get(ch.at as usize..).and_then(|s| s.chars().next()) {
                    inside.push(c);
                }
            }
        }
        let mut prefix = String::new();
        if let Some(fi) = first_idx {
            let start = fi.saturating_sub(24);
            for ch in &ptxt.chars[start..fi] {
                let [cl, ct, cr, cb] = ch.rect;
                let cy = (ct + cb) * 0.5;
                if cy >= y0 - 4.0 && cy <= y1 + 4.0 && cr <= x0 + 2.0 && x0 - cl < 120.0 {
                    if let Some(c) = ptxt.text.get(ch.at as usize..).and_then(|s| s.chars().next()) {
                        prefix.push(c);
                    }
                }
            }
        }
        (inside, prefix)
    }

    /// Update floating cross-reference hover preview state for internal PDF links.
    fn update_xref_hover(&mut self, x: f32, y: f32) {
        let valid_area = self.book.is_some()
            && self.drag == Drag::None
            && !self.modal()
            && x >= self.side()
            && !(self.header_shown() && y < HEADER)
            && self.book.as_ref().is_none_or(|b| b.annot.sign_pad.is_none() && b.annot.tool == AnnotTool::Select);
        let found = if valid_area {
            self.link_hit_at(x, y).and_then(|(src_page, l)| {
                let b = self.book.as_ref()?;
                let Target::Page { index, x: tx, y: ty } = l.target else { return None };
                let dest_name = l.dest_name;
                let (lt, pref) = l.link.as_ref().map_or_else(Default::default, |l| self.link_source_text(src_page, l));
                let text_kind = classify_link_text(&lt, &pref);
                let dest_kind = dest_name.as_deref().map_or(RefKind::General, classify_dest_name);
                // Prefer link text when it's more specific (e.g. "definition 1.2.3" over generic LaTeX "thm.1.2.3").
                let kind = if text_kind != RefKind::General { text_kind } else { dest_kind };
                let hint_num = extract_ref_hint(dest_name.as_deref(), &lt);
                let vpage = b
                    .pages
                    .iter()
                    .position(|e| e.doc_id == 0 && e.page == index)
                    .unwrap_or(index.min(b.pages.len().saturating_sub(1)));
                let (focus_x_milli, focus_y_milli) = b
                    .pages
                    .get(vpage)
                    .and_then(|e| {
                        let d = e.doc.as_ref()?;
                        let mut p = d.pages.page(d, e.page).ok()?;
                        p.rotate = (p.rotate + e.rotate_delta).rem_euclid(360);
                        let (pw, ph) = p.size();
                        let mat = page_matrix(&p, 1.0).0;
                        let px = tx
                            .map(|xx| {
                                let ax = mat.apply(xx, ty.unwrap_or(p.crop_box.y1)).0 / pw.max(1.0);
                                if (0.0..=1.0).contains(&ax) { (ax * 1000.0).round() as u16 } else { u16::MAX }
                            })
                            .unwrap_or(u16::MAX);
                        let py = ty
                            .map(|yy| {
                                let ay = mat.apply(tx.unwrap_or(p.crop_box.x0), yy).1 / ph.max(1.0);
                                if (0.0..=1.0).contains(&ay) { (ay * 1000.0).round() as u16 } else { 0 }
                            })
                            .unwrap_or(0);
                        Some((px, py))
                    })
                    .unwrap_or((u16::MAX, 0));
                Some((vpage, focus_x_milli, focus_y_milli, kind, hint_num))
            })
        } else {
            None
        };
        match found {
            Some((target_page, focus_x_milli, focus_y_milli, kind, hint_num)) => {
                let same = self.xref_hover.is_some_and(|h| {
                    h.target_page == target_page
                        && h.focus_x_milli == focus_x_milli
                        && h.focus_y_milli == focus_y_milli
                        && h.kind == kind
                        && h.hint_num == hint_num
                });
                if same {
                    if let Some(h) = &mut self.xref_hover {
                        h.anchor = (x, y);
                    }
                } else {
                    self.xref_hover = Some(XrefHover {
                        target_page,
                        focus_x_milli,
                        focus_y_milli,
                        kind,
                        hint_num,
                        anchor: (x, y),
                        since: Instant::now(),
                    });
                }
            }
            None => {
                if self.xref_hover.take().is_some() {
                    if let Some(b) = &self.book {
                        b.pool.want_preview(None);
                    }
                }
            }
        }
    }

    fn xref_preview_req(&self, xh: XrefHover) -> PreviewReq {
        let (w, h) = self.logical();
        let avail_w = (w - self.side() - 28.0).max(260.0);
        let avail_h = (h - self.header() - 56.0).max(160.0);
        let (ideal_w, ideal_h) = match xh.kind {
            RefKind::Figure => (580.0f32, 380.0f32),
            RefKind::Table => (580.0, 320.0),
            RefKind::Equation => (560.0, 230.0),
            RefKind::Citation | RefKind::Footnote => (560.0, 220.0),
            RefKind::Section | RefKind::Definition | RefKind::Theorem | RefKind::General => (560.0, 300.0),
        };
        let lw = ideal_w.min(avail_w * 0.78).clamp(240.0, 620.0);
        let lh = ideal_h.min(avail_h * 0.64).clamp(150.0, 420.0);
        PreviewReq {
            page: xh.target_page,
            focus_x_milli: xh.focus_x_milli,
            focus_y_milli: xh.focus_y_milli,
            kind: xh.kind,
            hint_num: xh.hint_num,
            width: (lw * self.k).round().clamp(180.0, 1400.0) as u32,
            height: (lh * self.k).round().clamp(120.0, 960.0) as u32,
        }
    }

    fn edge_at(&self, x: f32, y: f32) -> Option<ResizeDirection> {
        if self.fullscreen || self.maximized {
            return None;
        }
        let (w, h) = self.logical();
        let (l, r, t, b) = (x < EDGE_GRAB, x >= w - EDGE_GRAB, y < EDGE_GRAB, y >= h - EDGE_GRAB);
        Some(match (l, r, t, b) {
            (true, _, true, _) => ResizeDirection::NorthWest,
            (_, true, true, _) => ResizeDirection::NorthEast,
            (true, _, _, true) => ResizeDirection::SouthWest,
            (_, true, _, true) => ResizeDirection::SouthEast,
            (true, ..) => ResizeDirection::West,
            (_, true, ..) => ResizeDirection::East,
            (_, _, true, _) => ResizeDirection::North,
            (_, _, _, true) => ResizeDirection::South,
            _ => return None,
        })
    }

    pub fn cursor(&mut self) -> CursorIcon {
        let Some((x, y)) = self.pointer else {
            return if matches!(self.drag, Drag::Thumb { moved: true, .. }) { CursorIcon::Copy } else { CursorIcon::Default };
        };
        match &self.drag {
            Drag::Pan { moved: true, .. } => return CursorIcon::Grabbing,
            Drag::Thumb { moved: true, .. } => {
                let (w, h) = self.logical();
                return if x < 0.0 || y < 0.0 || x >= w || y >= h { CursorIcon::Copy } else { CursorIcon::Grabbing };
            }
            Drag::Bar(_) | Drag::MdBar(_, _) => return CursorIcon::Default,
            Drag::Select | Drag::MdSelect | Drag::MdEditSelect | Drag::InlineText => return CursorIcon::Text,
            _ => {}
        }
        if let Some(d) = self.edge_at(x, y) {
            return d.into();
        }
        if self.on_split_divider(x, y) || matches!(self.drag, Drag::SplitDivider) {
            return CursorIcon::EwResize;
        }
        if self.book.as_ref().is_some_and(|b| b.annot.sign_pad.is_some()) {
            let (w, h) = self.logical();
            let saved_len = self.book.as_ref().map_or(0, |b| b.annot.saved_sigs.len());
            return match annot_ui::sign_pad_hit(w, h, x, y, saved_len) {
                Some(SignPadHit::Canvas) => CursorIcon::Crosshair,
                Some(_) => CursorIcon::Pointer,
                None => CursorIcon::Default,
            };
        }
        if self.save_menu {
            if let Some(anchor) = self.save_button_area() {
                let (w, _) = self.logical();
                return match tools_ui::save_menu_hit(anchor, w, x, y) {
                    SaveMenuHit::Save if self.save_disabled_reason().is_some() => CursorIcon::NotAllowed,
                    SaveMenuHit::Save | SaveMenuHit::SaveAs => CursorIcon::Pointer,
                    _ => CursorIcon::Default,
                };
            }
        }
        if self.studio.open {
            let (w, h) = self.logical();
            let hit = tools_ui::studio_hit(
                w,
                h,
                &self.studio,
                self.book.is_some(),
                self.book.as_ref().is_some_and(|b| b.doc.is_some()),
                self.md.is_some(),
                x,
                y,
            );
            return match hit {
                StudioHit::Focus(_) => CursorIcon::Text,
                StudioHit::Outside | StudioHit::Inside => CursorIcon::Default,
                _ => CursorIcon::Pointer,
            };
        }
        if self.diff.is_some() {
            let (w, _) = self.logical();
            if let Some(d) = &self.diff {
                if tools_ui::diff_bar_hit(w, self.bar_height(), d, x, y).is_some() {
                    return CursorIcon::Pointer;
                }
            }
            return CursorIcon::Default;
        }
        if self.redact.active {
            let (w, _) = self.logical();
            let bar_y = self.bar_height();
            if y >= bar_y && y < bar_y + SUB_BAR_H {
                return if tools_ui::redact_bar_hit(
                    w,
                    bar_y,
                    self.redact.total_count(),
                    self.selected().is_some(),
                    x,
                    y,
                )
                .is_some()
                {
                    CursorIcon::Pointer
                } else {
                    CursorIcon::Default
                };
            }
            if y >= self.header() && x >= self.side() {
                return CursorIcon::Crosshair;
            }
        }
        if self.book.as_ref().is_some_and(|b| b.annot.open) {
            let (w, _) = self.logical();
            if annot_ui::toolbar_hit(w, self.bar_height(), x, y).is_some() {
                return CursorIcon::Pointer;
            }
        }
        if self.text_ctx_hit_at(x, y).is_some() {
            return CursorIcon::Pointer;
        }
        if self.button_at(x, y) == Some(Button::PageField) {
            return CursorIcon::Text;
        }
        if self.header_shown() && y < HEADER || x < self.side() || self.modal() {
            if x < self.side() && self.active_side_tab() == SideTab::Pages && self.row_at(x, y).is_some() {
                return CursorIcon::Grab;
            }
            return CursorIcon::Default;
        }
        if self.book.as_ref().is_some_and(|b| b.annot.placing_sig.is_some() || b.annot.tool != AnnotTool::Select) {
            return CursorIcon::Crosshair;
        }
        if let Some(a) = self.find_areas().filter(|a| a[0].has(x, y)) {
            return if x < a[1].x { CursorIcon::Text } else { CursorIcon::Default };
        }
        if self.md.is_some() {
            let (ep, rp) = self.md_panes();
            if ep.is_some_and(|e| e.has(x, y)) {
                return CursorIcon::Text;
            }
            if let Some(r) = rp.filter(|r| r.has(x, y)) {
                if x > r.x + r.w - BAR_GRAB {
                    return CursorIcon::Default;
                }
                let fonts = self.fonts;
                if let Some(md) = &mut self.md {
                    let doc_y = (y - r.y) + md.read_scroll;
                    let lx = x - r.x;
                    let lay = md.ensure_layout(fonts, r.w);
                    if lay.check_at(lx, doc_y).is_some()
                        || lay.copy_at(lx, doc_y).is_some()
                        || lay.details_at(lx, doc_y).is_some()
                        || lay.link_at(lx, doc_y).is_some()
                    {
                        return CursorIcon::Pointer;
                    }
                }
                return CursorIcon::Text;
            }
            return CursorIcon::Default;
        }
        if self.on_pdf_scrollbar(x, y) && self.thumb().is_some() {
            return CursorIcon::Default;
        }
        if self.link_at(x, y).is_some() {
            CursorIcon::Pointer
        } else if self.on_text(x, y) {
            CursorIcon::Text
        } else {
            CursorIcon::Default
        }
    }

    fn modal(&self) -> bool {
        self.studio.open || matches!(self.mode, Mode::Password { .. } | Mode::Message { .. } | Mode::Split { .. })
    }

    /// The pointer moved to a place in pixels, or left.
    pub fn point(&mut self, at: Option<(f64, f64)>) {
        self.pointer = at.map(|(x, y)| (x as f32 / self.k, y as f32 / self.k));
        self.dirty = true;
        let Some((x, y)) = self.pointer else {
            self.reveal = false;
            self.rest = None;
            self.side_tip = None;
            self.xref_hover = None;
            if let Some(b) = &self.book {
                b.pool.want_preview(None);
            }
            return;
        };
        self.reveal = self.fullscreen && y < if self.reveal { HEADER + 12.0 } else { 3.0 };
        let b = self.button_at(x, y);
        if b != self.rest.map(|r| r.0) {
            self.rest = b.map(|b| (b, Instant::now()));
        }
        let act = self.page_action_at(x, y);
        if act != self.side_tip.map(|r| r.0) {
            self.side_tip = act.map(|a| (a, Instant::now()));
        }
        if matches!(self.drag, Drag::Thumb { .. }) {
            let slot = self.thumb_drop_slot(y);
            if let Drag::Thumb { start, moved, drop_slot, .. } = &mut self.drag {
                if *moved || (x - start.0).hypot(y - start.1) > 6.0 {
                    *moved = true;
                    *drop_slot = slot;
                }
            }
            return;
        }
        if matches!(self.drag, Drag::SplitDivider) {
            let a = self.area();
            if a[2] > 240 {
                let frac = ((x * self.k - a[0] as f32) / a[2] as f32).clamp(0.22, 0.78);
                if let Some(b) = &mut self.book {
                    b.split_ratio = frac;
                }
                self.layout();
            }
            return;
        }
        if matches!(self.drag, Drag::SignPad) {
            let (w, h) = self.logical();
            let (_, canvas, _) = annot_ui::sign_pad_layout(w, h);
            if let Some(b) = &mut self.book {
                if let Some(pad) = &mut b.annot.sign_pad {
                    if pad.drawing {
                        let nx = ((x - canvas.x) / canvas.w.max(1.0)).clamp(0.0, 1.0) as f64;
                        let ny = ((y - canvas.y) / canvas.h.max(1.0)).clamp(0.0, 1.0) as f64;
                        if let Some(st) = pad.strokes.last_mut() {
                            if st.last().is_none_or(|&(lx, ly)| (lx - nx).hypot(ly - ny) > 0.004) {
                                st.push((nx, ny));
                            }
                        }
                    }
                }
            }
            return;
        }
        if matches!(self.drag, Drag::InlineText) {
            self.inline_text_drag_to(x, y);
            return;
        }
        if matches!(self.drag, Drag::Annot) {
            self.annot_drag_to(x, y);
            return;
        }
        if matches!(self.drag, Drag::Redact) {
            if let Some((page, _, _, _, _, (ux, uy))) = self.pdf_hit_page(x, y) {
                if let Some((dp, _x0, _y0, x1, y1)) = &mut self.redact.draft {
                    if *dp == page {
                        *x1 = ux;
                        *y1 = uy;
                    }
                }
            }
            return;
        }
        match &mut self.drag {
            Drag::None => {
                if self.on_pdf_scrollbar(x, y) || (self.md.is_some() && x > self.logical().0 - BAR_GRAB) {
                    self.show_bar();
                }
                self.update_xref_hover(x, y);
            }
            Drag::Pan { x: lx, y: ly, from, moved } => {
                if *moved || (x - from.0).hypot(y - from.1) > 4.0 {
                    let (dx, dy) = ((x - *lx) * self.k, (y - *ly) * self.k);
                    (*lx, *ly, *moved) = (x, y, true);
                    let in_split = self.book.as_ref().is_some_and(|b| b.split_view.is_some() && b.split_active);
                    if let Some(b) = &mut self.book {
                        let v = if in_split { b.split_view.as_mut().unwrap_or(&mut b.view) } else { &mut b.view };
                        v.scroll(-dx as f64, -dy as f64);
                    }
                }
            }
            Drag::Select => self.extend(),
            Drag::MdSelect => {
                if let Some(r) = self.md_panes().1 {
                    let fonts = self.fonts;
                    if let Some(md) = &mut self.md {
                        let doc_y = (y - r.y) + md.read_scroll;
                        if let Some(off) = md.ensure_layout(fonts, r.w).char_at(fonts, x - r.x, doc_y) {
                            if let Some(s) = &mut md.read_select {
                                s.1 = off;
                            }
                        }
                    }
                }
            }
            Drag::MdEditSelect => {
                if let Some(e) = self.md_panes().0 {
                    let fonts = self.fonts;
                    if let Some(md) = &mut self.md {
                        md.editor.drag_to(fonts, e, md.zoom, x, y);
                    }
                }
            }
            Drag::MdBar(grab, is_edit) => {
                let (grab, is_edit) = (*grab, *is_edit);
                let (ep, rp) = self.md_panes();
                let fonts = self.fonts;
                if let Some(md) = &mut self.md {
                    if is_edit {
                        if let Some(e) = ep {
                            let total = md.editor.total_height(fonts, e.w, md.zoom);
                            let room = (e.h - 8.0).max(1.0);
                            let th = (room * e.h / total.max(1.0)).clamp(32.0f32.min(room), room);
                            let frac = ((y - grab - (e.y + 4.0)) / (room - th).max(1.0)).clamp(0.0, 1.0);
                            md.editor.scroll_y = frac * (total - e.h).max(0.0);
                            if let Some(r) = rp {
                                sync_preview_from_editor(md, fonts, e, r);
                            }
                        }
                    } else if let Some(r) = rp {
                        let total = md.ensure_layout(fonts, r.w).total_h;
                        let room = (r.h - 8.0).max(1.0);
                        let th = (room * r.h / total.max(1.0)).clamp(32.0f32.min(room), room);
                        let frac = ((y - grab - (r.y + 4.0)) / (room - th).max(1.0)).clamp(0.0, 1.0);
                        md.read_scroll = frac * (total - r.h).max(0.0);
                        if let Some(e) = ep {
                            sync_editor_from_preview(md, fonts, e, r);
                        }
                    }
                }
                self.show_bar();
            }
            Drag::Bar(grab) => {
                let grab = *grab;
                if let Some(t) = self.thumb() {
                    let top = self.header() + 4.0;
                    let room = self.logical().1 - top - 4.0 - t.h;
                    if let Some(b) = &mut self.book {
                        b.active_view_mut().go_progress(((y - grab - top) / room.max(1.0)) as f64);
                    }
                }
                self.show_bar();
            }
            Drag::Thumb { .. } | Drag::Annot | Drag::Redact | Drag::InlineText | Drag::SignPad | Drag::SplitDivider => {}
        }
    }

    /// Take the selection to where the pointer is.
    fn extend(&mut self) {
        let Some((x, y)) = self.pointer else { return };
        if let (Some((c, _, _)), Some(b)) = (self.caret(x, y), &mut self.book) {
            if let Some(s) = &mut b.select {
                s.1 = c;
            }
        }
    }

    pub fn press(&mut self, down: bool, middle: bool) {
        self.dirty = true;
        if !down {
            let drag = std::mem::replace(&mut self.drag, Drag::None);
            if let Drag::Thumb { pages, moved, drop_slot, .. } = drag {
                if moved {
                    let (w, h) = self.logical();
                    let outside = self.pointer.is_none_or(|(x, y)| x < 0.0 || y < 0.0 || x >= w || y >= h);
                    if outside {
                        if let Some(b) = &self.book {
                            let specs: Vec<PageSpec> = pages
                                .iter()
                                .filter_map(|&p| b.pages.get(p))
                                .filter_map(|e| Some(PageSpec::rotated(e.doc.clone()?, e.page, e.rotate_delta)))
                                .collect();
                            if !specs.is_empty() {
                                let n = specs.len();
                                if let Ok((_, token)) = ipc::publish_cross_window_drag(&specs) {
                                    self.copied = Some((token, false));
                                    self.show_toast(if n == 1 {
                                        "Dropped 1 page — hover another Corpeti window or Ctrl+V".into()
                                    } else {
                                        format!("Dropped {n} pages — hover another Corpeti window or Ctrl+V")
                                    });
                                }
                            }
                        }
                    } else if self.pointer.is_some_and(|(x, _)| x < self.side() + 24.0) {
                        self.org_reorder(pages, drop_slot);
                    }
                } else if let Some(&page) = pages.first() {
                    if let Some(b) = &mut self.book {
                        b.selected.clear();
                        b.selected.insert(page);
                        b.sel_anchor = Some(page);
                    }
                    self.jump(|v| v.go_page(page));
                }
                return;
            }
            if matches!(drag, Drag::SplitDivider) {
                return;
            }
            if matches!(drag, Drag::SignPad) {
                if let Some(b) = &mut self.book {
                    if let Some(pad) = &mut b.annot.sign_pad {
                        pad.drawing = false;
                    }
                }
                return;
            }
            if matches!(drag, Drag::InlineText) {
                // Copy selected inline text to primary selection on mouse release
                if let Some(sel) = self.active_inline_selected_text() {
                    self.copied = Some((sel, true));
                }
                return;
            }
            if matches!(drag, Drag::Annot) {
                self.annot_finish_drag();
                return;
            }
            if matches!(drag, Drag::Redact) {
                if let Some((page, x0, y0, x1, y1)) = self.redact.draft.take() {
                    let rx0 = x0.min(x1);
                    let ry0 = y0.min(y1);
                    let rx1 = x0.max(x1);
                    let ry1 = y0.max(y1);
                    if (rx1 - rx0) >= 4.0 && (ry1 - ry0) >= 4.0 {
                        let list = self.redact.boxes.entry(page).or_default();
                        list.push(RedactionRect {
                            rect: PdfRect::new(rx0, ry0, rx1, ry1),
                            color: [0.0, 0.0, 0.0],
                            label: None,
                        });
                        self.redact.selected = Some((page, list.len() - 1));
                    }
                }
                return;
            }
            let Some((x, y)) = self.pointer else { return };
            if drag == Drag::Select {
                self.copy(true);
            } else if drag == Drag::MdSelect {
                if let Some(md) = &self.md {
                    if let Some((a, b)) = md.read_select.map(|(x, y)| (x.min(y), x.max(y))).filter(|(x, y)| x < y) {
                        if let Some(lay) = &md.layout {
                            if lay.plain.is_char_boundary(a) && lay.plain.is_char_boundary(b) {
                                self.copied = Some((lay.plain[a..b].to_string(), true));
                            }
                        }
                    }
                }
            } else if drag == Drag::MdEditSelect {
                if let Some(s) = self.md.as_ref().and_then(|m| m.editor.selected_text()) {
                    self.copied = Some((s, true));
                }
            }
            if matches!(drag, Drag::Pan { moved: false, .. }) || drag == Drag::Select && self.selected().is_none() {
                if let Some(t) = self
                    .link_at(x, y)
                    .filter(|_| !middle)
                {
                    // If the active preview already healed a LaTeX page-break orphan anchor to page N+1,
                    // jump straight to the healed location instead of the blank bottom of page N!
                    let healed_spot = self.xref_hover.and_then(|xh| {
                        let req = self.xref_preview_req(xh);
                        let s = self.book.as_ref()?.pool.preview(req)?;
                        (s.page != req.page).then_some((s.page, s.resolved_y))
                    });
                    self.xref_hover = None;
                    if let Some(b) = &self.book {
                        b.pool.want_preview(None);
                    }
                    let in_split = self.pointer_in_split();
                    if let (Target::Page { .. }, Some((hp, hy))) = (&t, healed_spot) {
                        let target_split = self.ctrl.then_some(!in_split);
                        self.jump_to_spot(hp, Some(hy), target_split);
                    } else if self.ctrl {
                        self.follow_in_other_pane(t, in_split);
                    } else {
                        self.follow(t);
                    }
                }
            }
            return;
        }
        let Some((x, y)) = self.pointer else { return };
        self.halt();
        self.rest = None;
        self.side_tip = None;
        self.xref_hover = None;
        if let Some(b) = &self.book {
            b.pool.want_preview(None);
        }
        // Save / Save As… dropdown menu intercepts clicks before everything else
        if self.save_menu {
            if !middle {
                self.handle_save_menu_click(x, y);
            }
            return;
        }
        // Document Studio modal intercepts clicks before everything else
        if self.studio.open {
            if !middle {
                self.handle_studio_click(x, y);
            }
            return;
        }
        // Signature Pad modal intercepts clicks before everything else
        if self.book.as_ref().is_some_and(|b| b.annot.sign_pad.is_some()) {
            self.sign_pad_press(x, y);
            return;
        }
        if let Some(d) = self.edge_at(x, y).filter(|_| !middle) {
            return self.asks.push(Ask::Resize(d));
        }
        let button = self.button_at(x, y);
        if matches!(self.mode, Mode::Page(_) | Mode::Find) && button != Some(Button::PageField) {
            self.mode = Mode::Read;
        }
        if let Some(b) = button {
            return self.click(b);
        }
        let now = Instant::now();
        let again = self.last_press.filter(|p| now - p.0 < Duration::from_millis(400) && (p.1 - x).abs() + (p.2 - y).abs() < 8.0);
        let times = again.map_or(1, |p| p.3 % 3 + 1);
        self.last_press = Some((now, x, y, times));
        if self.header_shown() && y < HEADER {
            return self.asks.push(if times == 2 { Ask::Maximize } else { Ask::Move });
        }
        // Interactive Diff sub-bar intercepts clicks right below header
        if !middle && self.diff.is_some() {
            let (w, _) = self.logical();
            let bar_y = self.bar_height();
            if y >= bar_y && y < bar_y + SUB_BAR_H {
                if let Some(hit) = self.diff.as_ref().and_then(|d| tools_ui::diff_bar_hit(w, bar_y, d, x, y)) {
                    self.handle_diff_bar_click(hit);
                }
                return;
            }
            return;
        }
        // Interactive Redact Mode sub-bar intercepts clicks right below header
        if !middle && self.redact.active {
            let (w, _) = self.logical();
            let bar_y = self.bar_height();
            if y >= bar_y && y < bar_y + SUB_BAR_H {
                if let Some(hit) = tools_ui::redact_bar_hit(
                    w,
                    bar_y,
                    self.redact.total_count(),
                    self.selected().is_some(),
                    x,
                    y,
                ) {
                    self.handle_redact_bar_click(hit);
                }
                return;
            }
        }
        // Top-bar embedded Annotation strip intercepts clicks right below the 44px header
        if !middle && self.book.as_ref().is_some_and(|b| b.annot.open) {
            let (w, _) = self.logical();
            let bar_y = self.bar_height();
            if y >= bar_y && y < bar_y + ANNOT_BAR {
                if let Some(hit) = annot_ui::toolbar_hit(w, bar_y, x, y) {
                    self.annot_toolbar_click(hit);
                }
                return;
            }
        }
        if let Some([all, before, next, close]) = self.find_areas() {
            if close.has(x, y) {
                return self.close_find();
            } else if before.has(x, y) || next.has(x, y) {
                return self.step(next.has(x, y));
            } else if all.has(x, y) {
                return self.open_find();
            }
        }
        if matches!(self.mode, Mode::Split { .. }) {
            let (card, tabs, cancel_btn, export_btn) = self.split_modal_areas();
            if !card.has(x, y) || cancel_btn.has(x, y) {
                self.mode = Mode::Read;
            } else if export_btn.has(x, y) {
                self.run_split_export();
            } else {
                for (k, a) in tabs {
                    if a.has(x, y) {
                        if let Mode::Split { kind, error, .. } = &mut self.mode {
                            *kind = k;
                            *error = None;
                        }
                        break;
                    }
                }
            }
            return;
        }
        if matches!(self.mode, Mode::Message { .. }) && (self.book.is_some() || self.md.is_some()) {
            self.mode = Mode::Read;
            return;
        }
        if self.idle_start() {
            let (open, new_md, rows) = self.start_rows();
            let path = rows.iter().find(|r| r.0.has(x, y)).map(|r| r.1.path.clone());
            if open.has(x, y) {
                self.choose();
            } else if new_md.has(x, y) {
                self.new_markdown();
            } else if let Some(p) = path {
                self.open(&p, "");
            }
            return;
        }
        if self.modal() {
            return;
        }
        if x < self.side() {
            let side_w = self.side();
            let tabs = self.side_tabs();
            // Sidebar tab strip click when 2+ tabs exist (Pages / Contents / Layers)
            if tabs.len() > 1 && y >= self.header() && y < self.header() + SIDE_TABS {
                let idx = (((x - 6.0) / (side_w - 12.0).max(1.0)) * tabs.len() as f32)
                    .floor()
                    .clamp(0.0, (tabs.len() - 1) as f32) as usize;
                let next = tabs[idx].0;
                if next != self.side_tab {
                    self.side_tab = next;
                    self.side_scroll = 0.0;
                    self.side_cache = None;
                    if next == SideTab::Pages {
                        self.scroll_thumbs_to_current();
                    }
                }
                return;
            }
            // Page organizer toolbar & thumbnail multi-select / drag-to-reorder
            if self.active_side_tab() == SideTab::Pages {
                if let Some(act) = self.page_action_at(x, y) {
                    match act {
                        PageAction::RotateLeft => self.org_rotate(-90),
                        PageAction::RotateRight => self.org_rotate(90),
                        PageAction::Duplicate => self.org_duplicate(),
                        PageAction::Delete => self.org_delete(),
                        PageAction::Insert => self.choose_insert_pdf(),
                        PageAction::Split => self.open_split_modal(),
                    }
                    return;
                }
                if let Some(page) = self.row_at(x, y) {
                    if self.ctrl {
                        if let Some(b) = &mut self.book {
                            if !b.selected.remove(&page) {
                                b.selected.insert(page);
                            }
                            b.sel_anchor = Some(page);
                        }
                        self.jump(|v| v.go_page(page));
                        return;
                    }
                    if self.shift {
                        if let Some(b) = &mut self.book {
                            let anchor = b.sel_anchor.unwrap_or(b.view.current());
                            let (lo, hi) = (anchor.min(page), anchor.max(page));
                            b.selected.clear();
                            for p in lo..=hi {
                                b.selected.insert(p);
                            }
                        }
                        self.jump(|v| v.go_page(page));
                        return;
                    }
                    let drag_pages = if let Some(b) = &self.book {
                        if b.selected.contains(&page) && b.selected.len() > 1 {
                            let mut v: Vec<usize> = b.selected.iter().copied().collect();
                            v.sort_unstable();
                            v
                        } else {
                            vec![page]
                        }
                    } else {
                        vec![page]
                    };
                    let slot = self.thumb_drop_slot(y);
                    self.drag = Drag::Thumb { pages: drag_pages, start: (x, y), moved: false, drop_slot: slot };
                }
                return;
            }
            // Layers sub-header ("All" / "Reset") click
            if self.active_side_tab() == SideTab::Layers {
                let hdr_y = self.header() + if tabs.len() > 1 { SIDE_TABS } else { 0.0 };
                if y >= hdr_y && y < hdr_y + LAYER_HDR {
                    let reset_a = Area::new(side_w - 50.0, hdr_y + 3.0, 42.0, LAYER_HDR - 6.0);
                    let all_a = Area::new(side_w - 86.0, hdr_y + 3.0, 32.0, LAYER_HDR - 6.0);
                    if all_a.has(x, y) {
                        if let Some(b) = &mut self.book {
                            for l in &mut b.layers {
                                if l.id.is_some() && !l.locked {
                                    l.visible = true;
                                }
                            }
                        }
                        self.apply_layers();
                    } else if reset_a.has(x, y) {
                        if let Some(b) = &mut self.book {
                            for (l, &def) in b.layers.iter_mut().zip(&b.default_layers) {
                                l.visible = def;
                            }
                        }
                        self.apply_layers();
                    }
                    return;
                }
                if let Some(r) = self.row_at(x, y) {
                    if let Some(b) = &mut self.book {
                        if let Some(item) = b.layers.get(r).cloned() {
                            if item.id.is_some() {
                                if !item.locked {
                                    b.layers[r].visible = !b.layers[r].visible;
                                    self.apply_layers();
                                }
                            } else {
                                // Group heading: toggle all unlocked descendant layers
                                let mut end = r + 1;
                                while end < b.layers.len() && b.layers[end].level > item.level {
                                    end += 1;
                                }
                                let any_off = b.layers[r + 1..end].iter().any(|l| l.id.is_some() && !l.locked && !l.visible);
                                for l in &mut b.layers[r + 1..end] {
                                    if l.id.is_some() && !l.locked {
                                        l.visible = any_off;
                                    }
                                }
                                self.apply_layers();
                            }
                        }
                    }
                }
                return;
            }
            // Markdown headings outline click
            if self.md.is_some() {
                if let Some(r) = self.row_at(x, y) {
                    let (ep, rp) = self.md_panes();
                    let fonts = self.fonts;
                    if let Some(md) = &mut self.md {
                        let headings: Vec<(usize, String)> = md
                            .blocks
                            .iter()
                            .filter_map(|b| match b {
                                Block::Heading { line_idx, slug, .. } => Some((*line_idx, slug.clone())),
                                _ => None,
                            })
                            .collect();
                        if let Some((line_idx, _)) = headings.get(r).cloned() {
                            if let Some(rp_a) = rp {
                                let lay = md.ensure_layout(fonts, rp_a.w);
                                let y_pos = lay.y_for_line(line_idx);
                                let total = lay.total_h;
                                md.read_scroll = (y_pos - 16.0).clamp(0.0, (total - rp_a.h).max(0.0));
                            }
                            if let Some(ep_a) = ep {
                                md.editor.goto_line(line_idx, fonts, ep_a.w, ep_a.h, md.zoom);
                            }
                        }
                    }
                }
                return;
            }
            // PDF / DjVu Outline click
            if let Some(r) = self.row_at(x, y) {
                let mark = self.book.as_ref().and_then(|b| b.djvu_outline.get(r)).map(|o| (o.page, o.url.clone()));
                if let Some((page, url)) = mark {
                    let of = |p| self.book.as_ref()?.pages.iter().position(|e| e.doc_id == 0 && e.page == p);
                    match page.map(of) {
                        Some(Some(p)) => self.jump(|v| v.go_page(p)),
                        Some(None) => {}
                        None => browse(&url),
                    }
                    return;
                }
                if let Some(&i) = self.rows().get(r) {
                    let Some(b) = &mut self.book else { return };
                    let Some(doc) = b.doc.clone() else { return };
                    let item = &b.outline[i];
                    let parent = item.parent;
                    let target = item.target(&doc);
                    let fold = 10.0 + indent(item.level) + 18.0;
                    if parent && (x < fold || target.is_none()) {
                        if !b.open.remove(&i) {
                            b.open.insert(i);
                            if let (Some(id), false) = (item.id, b.outline.get(i + 1).is_some_and(|n| n.level > item.level)) {
                                let (seq, tell, item) = (self.seq, self.tell.clone(), item.clone());
                                let _ = std::thread::Builder::new().name("outline".into()).stack_size(64 << 20).spawn(move || {
                                    let items = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nav::below(&doc, &item)));
                                    tell(Event::Below { seq, id, items: items.unwrap_or_default() });
                                });
                            }
                        }
                    } else if let Some(t) = target {
                        let in_split = self.pointer_in_split();
                    if self.ctrl {
                        self.follow_in_other_pane(t, in_split);
                    } else {
                        self.follow(t);
                    }
                    }
                }
            }
            return;
        }
        // Markdown pane clicks (Edit, Read, Split)
        if self.md.is_some() {
            let (ep, rp) = self.md_panes();
            let fonts = self.fonts;
            // Right-edge scrollbar drag in Markdown
            if x > self.logical().0 - BAR_GRAB {
                let is_edit = rp.is_none();
                if let Some(t) = self.md_thumb() {
                    let on = y >= t.y && y < t.y + t.h;
                    self.drag = Drag::MdBar(if on { y - t.y } else { t.h / 2.0 }, is_edit);
                    return self.point(Some(((x * self.k) as f64, (y * self.k) as f64)));
                }
            }
            if let Some(e) = ep.filter(|e| e.has(x, y)) {
                if !middle {
                    if let Some(md) = &mut self.md {
                        md.editor.click(fonts, e, md.zoom, x, y, times, self.shift);
                        self.drag = Drag::MdEditSelect;
                    }
                }
                return;
            }
            if let Some(r) = rp.filter(|r| r.has(x, y)) {
                if !middle {
                    let mut open_rel: Option<PathBuf> = None;
                    let mut open_uri: Option<String> = None;
                    let mut copied_code: Option<String> = None;
                    let mut jumped_slug = false;
                    let mut toggled = false;
                    if let Some(md) = &mut self.md {
                        let doc_y = (y - r.y) + md.read_scroll;
                        let lx = x - r.x;
                        let lay = md.ensure_layout(fonts, r.w);
                        if let Some(code) = lay.copy_at(lx, doc_y).map(str::to_string) {
                            copied_code = Some(code);
                        } else if let Some(det_id) = lay.details_at(lx, doc_y) {
                            if !md.open_details.remove(&det_id) {
                                md.open_details.insert(det_id);
                            }
                            md.details_ver = md.details_ver.wrapping_add(1);
                            md.layout = None;
                            toggled = true;
                        } else if let Some(line_idx) = lay.check_at(lx, doc_y) {
                            let mut src = md.editor.text.clone();
                            if markdown::toggle_task_line(&mut src, line_idx) {
                                md.editor.replace_all(src);
                                md.sync_blocks();
                                md.layout = None;
                                toggled = true;
                            }
                        } else if let Some(target) = lay.link_at(lx, doc_y).map(str::to_string) {
                            if let Some(slug) = target.strip_prefix('#') {
                                let target_y = lay
                                    .headings
                                    .iter()
                                    .find(|h| h.slug.eq_ignore_ascii_case(slug))
                                    .map(|h| h.y)
                                    .or_else(|| lay.fn_targets.get(slug).copied());
                                if let Some(ty) = target_y {
                                    let total = lay.total_h;
                                    md.read_scroll = ty.clamp(0.0, (total - r.h).max(0.0));
                                    jumped_slug = true;
                                }
                            } else if target.starts_with("http://") || target.starts_with("https://") || target.starts_with("mailto:") {
                                open_uri = Some(target);
                            } else if let Some(base) = md.path.as_ref().and_then(|p| p.parent()) {
                                let cand = base.join(&target);
                                if cand.exists() {
                                    open_rel = Some(cand);
                                }
                            }
                        } else if let Some(off) = lay.char_at(fonts, lx, doc_y) {
                            md.read_select = Some((off, off));
                            self.drag = Drag::MdSelect;
                        } else {
                            md.read_select = None;
                        }
                    }
                    if let Some(code) = copied_code {
                        self.copied = Some((code, false));
                        self.show_toast("Copied code");
                    } else if let Some(u) = open_uri {
                        browse(&u);
                    } else if let Some(p) = open_rel {
                        self.open(&p, "");
                    }
                    let _ = (jumped_slug, toggled);
                }
                return;
            }
            return;
        }
        if !middle {
            // Split-Document divider drag
            if self.on_split_divider(x, y) {
                self.drag = Drag::SplitDivider;
                return;
            }
            // Scrollbar of the currently focused PDF pane (checked before pane clicks/annotations)
            if self.on_pdf_scrollbar(x, y) {
                if let Some(t) = self.thumb() {
                    let on = y >= t.y && y < t.y + t.h;
                    self.drag = Drag::Bar(if on { y - t.y } else { t.h / 2.0 });
                    return self.point(Some(((x * self.k) as f64, (y * self.k) as f64)));
                }
            }
            // Track active split pane when clicking inside either pane
            let in_split = self.pointer_in_split();
            if let Some(b) = &mut self.book {
                if b.split_view.is_some() && b.split_active != in_split {
                    b.split_active = in_split;
                    self.bar_cache = None;
                    self.show_bar();
                }
            }
            // Contextual Free-Text styling menu (Font / Size / Color / Background)
            if self.try_click_text_ctx_menu(x, y) {
                return;
            }
            // Active AcroForm Choice dropdown menu click
            if self.try_click_choice_dropdown(x, y) {
                return;
            }
            // Interactive Redact Mode page clicks & drag-to-mark
            if self.redact.active {
                if let Some((page, _, _, _, _, (ux, uy))) = self.pdf_hit_page(x, y) {
                    // Check if clicking an existing redaction mark to select it
                    if let Some(list) = self.redact.boxes.get(&page) {
                        if let Some(idx) = list.iter().rposition(|r| {
                            ux >= r.rect.x0 - 3.0 && ux <= r.rect.x1 + 3.0 && uy >= r.rect.y0 - 3.0 && uy <= r.rect.y1 + 3.0
                        }) {
                            self.redact.selected = Some((page, idx));
                            return;
                        }
                    }
                    self.redact.selected = None;
                    self.redact.draft = Some((page, ux, uy, ux, uy));
                    self.drag = Drag::Redact;
                    return;
                }
            }
            // Interactive PDF Annotations, Signatures, Notes & AcroForm widgets
            if self.try_annot_or_form_press(x, y) {
                return;
            }
        }
        if self.on_pdf_scrollbar(x, y) {
            if let Some(t) = self.thumb() {
                let on = y >= t.y && y < t.y + t.h;
                self.drag = Drag::Bar(if on { y - t.y } else { t.h / 2.0 });
                return self.point(Some(((x * self.k) as f64, (y * self.k) as f64)));
            }
        }
        // The text may not have been read yet: that takes about a millisecond,
        // and pages that need much longer are dragged instead.
        let wait = Instant::now();
        while !middle && !self.text_ready(x, y) && wait.elapsed() < Duration::from_millis(40) {
            std::thread::sleep(Duration::from_micros(500));
        }
        if let Some(((page, at), i, _)) = self.caret(x, y).filter(|c| !middle && c.2 < 3.0) {
            let Some(b) = &mut self.book else { return };
            let Some(t) = b.pool.text(page) else { return };
            let r = match times {
                2 => t.word(i),
                3 => t.line(i),
                _ => at..at,
            };
            let from = b.select.map(|s| s.0).filter(|_| self.shift);
            b.select = Some((from.unwrap_or((page, r.start)), (page, r.end)));
            self.drag = Drag::Select;
            return;
        }
        if let Some(b) = self.book.as_mut().filter(|_| !middle) {
            b.select = None;
        }
        self.drag = Drag::Pan { x, y, from: (x, y), moved: false };
    }

    fn click(&mut self, b: Button) {
        match b {
            Button::Outline => {
                if self.motion.target == ScrollTarget::Sidebar {
                    self.halt();
                }
                self.sidebar = !self.sidebar;
                if self.sidebar && self.active_side_tab() == SideTab::Pages {
                    self.scroll_thumbs_to_current();
                }
                self.layout();
            }
            Button::Open => self.choose(),
            Button::PageField => self.mode = Mode::Page(String::new()),
            Button::MdRead => {
                if let Some(md) = &mut self.md {
                    md.view = MdView::Read;
                    md.layout = None;
                }
            }
            Button::MdSplit => {
                let was_read = self.md.as_ref().is_some_and(|m| m.view == MdView::Read);
                if let Some(md) = &mut self.md {
                    md.view = MdView::Split;
                    md.layout = None;
                }
                let (ep, rp) = self.md_panes();
                let fonts = self.fonts;
                if let (Some(md), Some(e), Some(r)) = (&mut self.md, ep, rp) {
                    if was_read {
                        sync_editor_from_preview(md, fonts, e, r);
                    } else {
                        sync_preview_from_editor(md, fonts, e, r);
                    }
                }
            }
            Button::MdEdit => {
                if let Some(md) = &mut self.md {
                    md.view = MdView::Edit;
                    md.layout = None;
                }
            }
            Button::Save => {
                self.studio.open = false;
                self.save_menu = !self.save_menu;
                self.bar_cache = None;
            }
            Button::Annotate => {
                self.redact.active = false;
                self.diff = None;
                let toggled = if let Some(b) = &mut self.book {
                    b.annot.open = !b.annot.open;
                    if !b.annot.open {
                        b.annot.tool = AnnotTool::Select;
                        b.annot.placing_sig = None;
                        b.annot.commit_note_edit();
                        b.annot.commit_form_edit();
                    }
                    true
                } else {
                    false
                };
                if toggled {
                    self.bar_cache = None;
                    self.side_cache = None;
                    self.layout();
                }
            }
            Button::Tools => self.toggle_studio(),
            Button::Spread => self.cycle_spread(),
            Button::SplitPdf => self.toggle_pdf_split(),
            Button::Find => {
                let has = self.book.as_ref().is_some_and(|b| b.find.is_some())
                    || self.md.as_ref().is_some_and(|m| m.find.is_some());
                if has {
                    self.close_find();
                } else {
                    self.open_find();
                }
            }
            Button::Fit => {
                if self.md.is_some() {
                    self.md_cycle_width();
                } else {
                    let wide = self.book.as_ref().is_some_and(|b| b.active_view().fit == Fit::Width);
                    self.fit(if wide { Fit::Page } else { Fit::Width });
                }
            }
            Button::Percent => {
                if self.md.is_some() {
                    if let Some(md) = &mut self.md {
                        md.zoom = 1.0;
                        md.layout = None;
                    }
                } else {
                    self.fit(Fit::Auto);
                }
            }
            Button::ZoomIn => self.zoom_middle(1.2),
            Button::ZoomOut => self.zoom_middle(1.0 / 1.2),
            Button::Minimize => self.asks.push(Ask::Minimize),
            Button::Maximize => self.asks.push(Ask::Maximize),
            Button::Close => self.asks.push(Ask::Quit),
        }
    }

    pub fn key(&mut self, key: &Key, text: Option<&str>) {
        self.dirty = true;
        self.rest = None;
        self.motion.fling = Fling::default();
        let named = if let Key::Named(n) = key { Some(*n) } else { None };
        let typed = text.filter(|_| !self.ctrl && !self.alt).unwrap_or("");
        if self.save_menu {
            if named == Some(NamedKey::Escape) {
                self.save_menu = false;
                self.bar_cache = None;
                return;
            }
            self.save_menu = false;
            self.bar_cache = None;
        }
        if self.studio.open {
            self.handle_studio_key(key, named, typed);
            return;
        }
        if self.diff.is_some() {
            if self.handle_diff_key(key, named) {
                return;
            }
        }
        if self.redact.active && !self.ctrl && !self.alt {
            if named == Some(NamedKey::Escape) {
                if self.redact.draft.is_some() {
                    self.redact.draft = None;
                    self.drag = Drag::None;
                } else {
                    self.redact.active = false;
                    self.bar_cache = None;
                    self.side_cache = None;
                    self.layout();
                }
                return;
            }
            if matches!(named, Some(NamedKey::Delete | NamedKey::Backspace)) {
                if let Some((page, idx)) = self.redact.selected.take() {
                    if let Some(list) = self.redact.boxes.get_mut(&page) {
                        if idx < list.len() {
                            list.remove(idx);
                            if list.is_empty() {
                                self.redact.boxes.remove(&page);
                            }
                            self.show_toast("Removed redaction mark");
                            return;
                        }
                    }
                }
            }
        }
        match &mut self.mode {
            Mode::Page(t) => match named {
                Some(NamedKey::Escape) => return self.mode = Mode::Read,
                Some(NamedKey::Backspace) => {
                    let _ = t.pop();
                    return;
                }
                Some(NamedKey::Enter) => {
                    let n = t.parse::<usize>();
                    self.mode = Mode::Read;
                    if let Ok(n) = n {
                        self.jump(|v| v.go_page(n.saturating_sub(1)));
                    }
                    return;
                }
                _ if !typed.is_empty() && typed.chars().all(|c| c.is_ascii_digit()) && t.len() < 12 => return t.push_str(typed),
                _ if !typed.is_empty() => return,
                _ => {}
            },
            Mode::Find => {
                let mut t = self
                    .book
                    .as_ref()
                    .and_then(|b| b.find.as_ref())
                    .map(|f| f.text.clone())
                    .or_else(|| self.md.as_ref().and_then(|m| m.find.as_ref()).map(|f| f.text.clone()))
                    .unwrap_or_default();
                let is_md = self.md.is_some();
                match named {
                    Some(NamedKey::Escape) => return self.close_find(),
                    Some(NamedKey::Enter) => return self.step(!self.shift),
                    Some(NamedKey::Backspace) => {
                        if self.ctrl {
                            t.clear();
                        }
                        t.pop();
                        return if is_md { self.md_look_for(t) } else { self.look_for(t) };
                    }
                    _ if self.ctrl && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("v")) => {
                        return self.asks.push(Ask::Paste);
                    }
                    _ if !typed.is_empty() && !typed.chars().any(|c| c.is_control()) => {
                        return if is_md { self.md_look_for(t + typed) } else { self.look_for(t + typed) };
                    }
                    _ => {}
                }
            }
            Mode::Split { kind, range, error } => match named {
                Some(NamedKey::Escape) => return self.mode = Mode::Read,
                Some(NamedKey::Enter) => return self.run_split_export(),
                Some(NamedKey::Tab) => {
                    *kind = match *kind {
                        SplitKind::Range => SplitKind::Burst,
                        SplitKind::Burst => SplitKind::Chapters,
                        SplitKind::Chapters => SplitKind::Range,
                    };
                    *error = None;
                    return;
                }
                Some(NamedKey::Backspace) if *kind == SplitKind::Range => {
                    if self.ctrl {
                        range.clear();
                    } else {
                        let _ = range.pop();
                    }
                    *error = None;
                    return;
                }
                _ if self.ctrl && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("v")) && *kind == SplitKind::Range => {
                    return self.asks.push(Ask::Paste);
                }
                _ if *kind == SplitKind::Range && !typed.is_empty() && !typed.chars().any(|c| c.is_control()) => {
                    range.push_str(typed);
                    *error = None;
                    return;
                }
                _ => return,
            },
            Mode::Password { path, text: t, .. } => match named {
                Some(NamedKey::Escape) => return self.mode = Mode::Read,
                Some(NamedKey::Backspace) => {
                    let _ = t.pop();
                    return;
                }
                Some(NamedKey::Enter) => {
                    let (p, t) = (path.clone(), t.clone());
                    return self.open(&p, &t);
                }
                _ if !typed.is_empty() && !typed.chars().any(|c| c.is_control()) => return t.push_str(typed),
                _ => {}
            },
            Mode::Message { .. } => {
                if let Some(NamedKey::Escape | NamedKey::Enter) = named {
                    return self.mode = Mode::Read;
                }
            }
            Mode::Read => {
                // Inline keyboard capture for Signature Pad modal, Sticky Note/FreeText editor, or AcroForm text field
                if self.handle_annot_or_form_key(key, text) {
                    return;
                }
            }
        }
        let ch = if let Key::Character(c) = key { c.to_lowercase() } else { String::new() };
        if self.ctrl {
            match ch.as_str() {
                "o" => return self.choose(),
                "n" => return self.new_markdown(),
                "q" | "w" => return self.asks.push(Ask::Quit),
                "f" => return self.open_find(),
                "s" if self.md.is_some() => return self.save_markdown(self.shift),
                "s" if self.book.is_some() => return self.save_pdf(self.shift),
                "a" if self.shift && self.book.is_some() => {
                    return self.click(Button::Annotate);
                }
                "t" if self.shift && (self.book.is_some() || self.md.is_some()) => {
                    return self.toggle_studio();
                }
                "e" if self.shift && self.md.is_some() => {
                    self.prompt_tool_save(ToolSaveAction::MdToPdf);
                    return;
                }
                "2" if self.shift && self.book.is_some() => return self.cycle_spread(),
                "\\" if self.book.is_some() => return self.toggle_pdf_split(),
                "z" if self.book.is_some() => {
                    let annot_undid = if let Some(b) = &mut self.book {
                        if self.shift { b.annot.redo() } else { b.annot.undo() }
                    } else {
                        false
                    };
                    if annot_undid {
                        if let Some(b) = &mut self.book {
                            b.dirty = b.annot.has_changes() || !b.undo.is_empty();
                        }
                        self.bar_cache = None;
                        self.show_toast(if self.shift { "Redone" } else { "Undone" });
                        return;
                    }
                    if self.shift {
                        self.org_redo();
                    } else {
                        self.org_undo();
                    }
                    return;
                }
                "y" if self.book.is_some() => {
                    if self.book.as_mut().is_some_and(|b| b.annot.redo()) {
                        if let Some(b) = &mut self.book {
                            b.dirty = b.annot.has_changes() || !b.undo.is_empty();
                        }
                        self.bar_cache = None;
                        self.show_toast("Redone");
                        return;
                    }
                    return self.org_redo();
                }
                "v" if self.book.is_some() => return self.asks.push(Ask::Paste),
                "d" if self.book.is_some() && self.sidebar && self.active_side_tab() == SideTab::Pages => return self.org_duplicate(),
                "e" if self.md.is_some() => {
                    if let Some(md) = &mut self.md {
                        md.view = if md.view == MdView::Read { MdView::Edit } else { MdView::Read };
                        md.layout = None;
                    }
                    return;
                }
                "\\" if self.md.is_some() => {
                    let was_read = self.md.as_ref().is_some_and(|m| m.view == MdView::Read);
                    if let Some(md) = &mut self.md {
                        md.view = if md.view == MdView::Split { MdView::Read } else { MdView::Split };
                        md.layout = None;
                    }
                    if self.md.as_ref().is_some_and(|m| m.view == MdView::Split) {
                        let (ep, rp) = self.md_panes();
                        let fonts = self.fonts;
                        if let (Some(md), Some(e), Some(r)) = (&mut self.md, ep, rp) {
                            if was_read {
                                sync_editor_from_preview(md, fonts, e, r);
                            } else {
                                sync_preview_from_editor(md, fonts, e, r);
                            }
                        }
                    }
                    return;
                }
                "0" if self.md.is_some() => {
                    if let Some(md) = &mut self.md {
                        md.zoom = 1.0;
                        md.layout = None;
                    }
                    return;
                }
                "1" if self.md.is_some() => {
                    self.md_toggle_full_width();
                    return;
                }
                "2" if self.md.is_some() => {
                    self.md_set_width(Some(MD_WIDTH_READING), "Width: Reading");
                    return;
                }
                "]" if self.md.is_some() => {
                    self.md_nudge_width(80.0);
                    return;
                }
                "[" if self.md.is_some() => {
                    self.md_nudge_width(-80.0);
                    return;
                }
                "+" | "=" if self.md.is_some() => return self.zoom_middle(1.15),
                "-" | "_" if self.md.is_some() => return self.zoom_middle(1.0 / 1.15),
                "c" if self.book.is_some() => {
                    if self.selected().is_some() {
                        self.copy(false);
                    } else if self.sidebar && self.active_side_tab() == SideTab::Pages {
                        self.org_copy_pages();
                    } else {
                        self.copy(false);
                    }
                    return;
                }
                "a" if self.book.is_some() => {
                    let over_pages = self.sidebar
                        && self.active_side_tab() == SideTab::Pages
                        && self.pointer.is_some_and(|(x, _)| x < self.side());
                    let b = self.book.as_mut().unwrap();
                    if over_pages {
                        b.selected = (0..b.pages.len()).collect();
                    } else {
                        b.select = Some(((0, 0), (b.view.count - 1, usize::MAX)));
                    }
                    return;
                }
                "g" | "l" if self.book.is_some() => return self.mode = Mode::Page(String::new()),
                _ => {}
            }
        }
        match named {
            Some(NamedKey::F11) => return self.asks.push(Ask::Fullscreen),
            Some(NamedKey::F9) if self.has_side_content() => return self.click(Button::Outline),
            Some(NamedKey::Escape) if self.book.as_ref().is_some_and(|b| b.find.is_some()) || self.md.as_ref().is_some_and(|m| m.find.is_some()) => return self.close_find(),
            Some(NamedKey::Escape) if self.selected().is_some() => return self.book.as_mut().unwrap().select = None,
            Some(NamedKey::F3) => return self.step(!self.shift),
            Some(NamedKey::Escape) if self.fullscreen => return self.asks.push(Ask::Fullscreen),
            _ => {}
        }
        // Markdown keyboard handling (Edit, Split, and Read)
        if self.md.is_some() && !self.modal() {
            if self.md_editor_active() {
                if self.ctrl {
                    match ch.as_str() {
                        "z" => {
                            if let Some(md) = &mut self.md {
                                let changed = if self.shift { md.editor.redo() } else { md.editor.undo() };
                                if changed {
                                    self.md_after_edit();
                                }
                            }
                            return;
                        }
                        "y" => {
                            if let Some(md) = &mut self.md {
                                if md.editor.redo() {
                                    self.md_after_edit();
                                }
                            }
                            return;
                        }
                        "a" => {
                            if let Some(md) = &mut self.md {
                                md.editor.select_all();
                            }
                            return;
                        }
                        "c" => {
                            if let Some(s) = self.md.as_ref().and_then(|m| m.editor.selected_text()) {
                                self.copied = Some((s, false));
                            }
                            return;
                        }
                        "x" => {
                            if let Some(md) = &mut self.md {
                                if let Some(s) = md.editor.cut() {
                                    self.copied = Some((s, false));
                                    self.md_after_edit();
                                }
                            }
                            return;
                        }
                        "v" => return self.asks.push(Ask::Paste),
                        "b" => {
                            if let Some(md) = &mut self.md {
                                md.editor.wrap_selection("**");
                                self.md_after_edit();
                            }
                            return;
                        }
                        "i" => {
                            if let Some(md) = &mut self.md {
                                md.editor.wrap_selection("*");
                                self.md_after_edit();
                            }
                            return;
                        }
                        "k" => {
                            if let Some(md) = &mut self.md {
                                md.editor.wrap_selection("`");
                                self.md_after_edit();
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                let ep = self.md_panes().0;
                let fonts = self.fonts;
                match named {
                    Some(NamedKey::Enter) => {
                        if let Some(md) = &mut self.md {
                            md.editor.newline();
                            self.md_after_edit();
                        }
                    }
                    Some(NamedKey::Backspace) => {
                        if let Some(md) = &mut self.md {
                            md.editor.backspace(self.ctrl);
                            self.md_after_edit();
                        }
                    }
                    Some(NamedKey::Delete) => {
                        if let Some(md) = &mut self.md {
                            md.editor.delete(self.ctrl);
                            self.md_after_edit();
                        }
                    }
                    Some(NamedKey::Tab) => {
                        if let Some(md) = &mut self.md {
                            md.editor.indent(self.shift);
                            self.md_after_edit();
                        }
                    }
                    Some(NamedKey::ArrowLeft) => {
                        if let Some(md) = &mut self.md {
                            md.editor.move_left(self.ctrl, self.shift);
                            if let Some(e) = ep {
                                md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
                            }
                        }
                    }
                    Some(NamedKey::ArrowRight) => {
                        if let Some(md) = &mut self.md {
                            md.editor.move_right(self.ctrl, self.shift);
                            if let Some(e) = ep {
                                md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
                            }
                        }
                    }
                    Some(NamedKey::ArrowUp) => {
                        if let Some(md) = &mut self.md {
                            if let Some(e) = ep {
                                md.editor.move_vertical(-1, self.shift, fonts, e.w, md.zoom);
                                md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
                            }
                        }
                        self.md_sync_split_from_editor();
                    }
                    Some(NamedKey::ArrowDown) => {
                        if let Some(md) = &mut self.md {
                            if let Some(e) = ep {
                                md.editor.move_vertical(1, self.shift, fonts, e.w, md.zoom);
                                md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
                            }
                        }
                        self.md_sync_split_from_editor();
                    }
                    Some(NamedKey::PageUp) => {
                        if let Some(md) = &mut self.md {
                            if let Some(e) = ep {
                                let lines = (e.h / (22.0 * md.zoom)).max(4.0) as isize;
                                md.editor.move_vertical(-lines, self.shift, fonts, e.w, md.zoom);
                                md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
                            }
                        }
                        self.md_sync_split_from_editor();
                    }
                    Some(NamedKey::PageDown) => {
                        if let Some(md) = &mut self.md {
                            if let Some(e) = ep {
                                let lines = (e.h / (22.0 * md.zoom)).max(4.0) as isize;
                                md.editor.move_vertical(lines, self.shift, fonts, e.w, md.zoom);
                                md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
                            }
                        }
                        self.md_sync_split_from_editor();
                    }
                    Some(NamedKey::Home) => {
                        if let Some(md) = &mut self.md {
                            md.editor.move_home(self.ctrl, self.shift);
                            if let Some(e) = ep {
                                md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
                            }
                        }
                        self.md_sync_split_from_editor();
                    }
                    Some(NamedKey::End) => {
                        if let Some(md) = &mut self.md {
                            md.editor.move_end(self.ctrl, self.shift);
                            if let Some(e) = ep {
                                md.editor.scroll_to_caret(fonts, e.w, e.h, md.zoom);
                            }
                        }
                        self.md_sync_split_from_editor();
                    }
                    Some(NamedKey::Space) if !self.ctrl && !self.alt => {
                        if let Some(md) = &mut self.md {
                            md.editor.insert(" ");
                            self.md_after_edit();
                        }
                    }
                    _ if !typed.is_empty() && !typed.chars().any(|c| c.is_control()) => {
                        if let Some(md) = &mut self.md {
                            md.editor.insert(typed);
                            self.md_after_edit();
                        }
                    }
                    _ => {}
                }
                return;
            }
            // Markdown Read mode navigation & copy
            if self.ctrl && ch == "c" {
                if let Some(md) = &self.md {
                    if let Some((a, b)) = md.read_select.map(|(x, y)| (x.min(y), x.max(y))).filter(|(x, y)| x < y) {
                        if let Some(lay) = &md.layout {
                            if lay.plain.is_char_boundary(a) && lay.plain.is_char_boundary(b) {
                                self.copied = Some((lay.plain[a..b].to_string(), false));
                            }
                        }
                    }
                }
                return;
            }
            if self.ctrl && ch == "a" {
                if let Some(md) = &mut self.md {
                    if let Some(lay) = &md.layout {
                        md.read_select = Some((0, lay.plain.len()));
                    }
                }
                return;
            }
            let step = 72.0 * self.k as f64;
            let page = self.md_area().h as f64 * self.k as f64 * 0.9;
            match named {
                Some(NamedKey::ArrowDown) => self.glide(step),
                Some(NamedKey::ArrowUp) => self.glide(-step),
                Some(NamedKey::Space) if self.shift => self.glide(-page),
                Some(NamedKey::PageDown | NamedKey::Space) => self.glide(page),
                Some(NamedKey::PageUp) => self.glide(-page),
                Some(NamedKey::Home) => {
                    self.halt();
                    if let Some(md) = &mut self.md {
                        md.read_scroll = 0.0;
                    }
                }
                Some(NamedKey::End) => {
                    self.halt();
                    if let Some(r) = self.md_panes().1 {
                        let fonts = self.fonts;
                        if let Some(md) = &mut self.md {
                            let total = md.ensure_layout(fonts, r.w).total_h;
                            md.read_scroll = (total - r.h).max(0.0);
                        }
                    }
                }
                Some(NamedKey::Escape) => {
                    if let Some(md) = &mut self.md {
                        md.read_select = None;
                    }
                }
                _ => match ch.as_str() {
                    "j" => self.glide(step),
                    "k" => self.glide(-step),
                    "+" | "=" => self.zoom_middle(1.15),
                    "-" | "_" => self.zoom_middle(1.0 / 1.15),
                    "/" => self.open_find(),
                    "f" => self.asks.push(Ask::Fullscreen),
                    _ => {}
                },
            }
            self.show_bar();
            return;
        }
        if self.book.is_none() || self.modal() {
            return;
        }
        let line = 72.0 * self.k as f64;
        let screen = self.area()[3] as f64 * 0.9;
        match named {
            Some(NamedKey::ArrowLeft) if self.alt => self.travel(true),
            Some(NamedKey::ArrowRight) if self.alt => self.travel(false),
            Some(NamedKey::ArrowDown) => self.glide(line),
            Some(NamedKey::ArrowUp) => self.glide(-line),
            Some(NamedKey::Space) if self.shift => self.glide(-screen),
            Some(NamedKey::PageDown | NamedKey::Space) => self.glide(screen),
            Some(NamedKey::PageUp) => self.glide(-screen),
            Some(NamedKey::Home) => self.jump(|v| v.go_progress(0.0)),
            Some(NamedKey::End) => self.jump(|v| v.go_progress(1.0)),
            Some(n @ (NamedKey::ArrowLeft | NamedKey::ArrowRight)) => {
                let on = n == NamedKey::ArrowRight;
                let v = self.book.as_mut().unwrap().active_view_mut();
                if v.visible().iter().any(|p| p.w as f64 > v.w) {
                    v.scroll(if on { line } else { -line }, 0.0);
                } else {
                    let p = v.current();
                    self.halt();
                    self.book
                        .as_mut()
                        .unwrap()
                        .active_view_mut()
                        .go_page(if on { p + 1 } else { p.saturating_sub(1) });
                    self.show_bar();
                }
            }
            Some(NamedKey::F9) => self.click(Button::Outline),
            Some(NamedKey::Delete | NamedKey::Backspace)
                if self.sidebar
                    && self.active_side_tab() == SideTab::Pages
                    && (self.pointer.is_some_and(|(x, _)| x < self.side())
                        || self.book.as_ref().is_some_and(|b| !b.selected.is_empty())) =>
            {
                self.org_delete();
            }
            _ => match ch.as_str() {
                "r" if !self.ctrl && !self.alt && self.sidebar && self.active_side_tab() == SideTab::Pages => {
                    self.org_rotate(if self.shift { -90 } else { 90 });
                }
                "+" | "=" => self.zoom_middle(1.2),
                "-" | "_" => self.zoom_middle(1.0 / 1.2),
                "0" if self.ctrl => self.fit(Fit::Auto),
                "1" if self.ctrl => self.fit(Fit::Width),
                "2" if self.ctrl => self.fit(Fit::Page),
                "j" => self.glide(line),
                "k" => self.glide(-line),
                "f" => self.asks.push(Ask::Fullscreen),
                "/" => self.open_find(),
                c if !self.ctrl && c.len() == 1 && c.as_bytes()[0].is_ascii_digit() => self.mode = Mode::Page(c.to_string()),
                _ => {}
            },
        }
    }

    // -------------------------------------------------------------- drawing

    /// Move what is moving. Returns whether it still is.
    fn tick(&mut self, now: Instant) -> bool {
        let dt = self.last_tick.map_or(0.008, |t| (now - t).as_secs_f64());
        self.last_tick = None;
        let flung = self.motion.fling.step(now);
        if self.motion.glide == 0.0 && flung.is_none() {
            return false;
        }
        if self.book.is_none() && self.md.is_none() {
            return false;
        }
        let mut step = self.motion.glide * (1.0 - (-dt / 0.045).exp());
        if self.motion.glide.abs() < 1.0 {
            step = self.motion.glide;
        }
        self.motion.glide -= step;
        let [dx, dy] = flung.unwrap_or_default();
        let hit = match self.motion.target {
            ScrollTarget::Sidebar => self.side_scroll_by(dy + step),
            ScrollTarget::MdEdit => self.md_scroll_pane(true, dy + step),
            ScrollTarget::PdfSplit => {
                if let Some(b) = &mut self.book {
                    b.split_view.as_mut().unwrap_or(&mut b.view).scroll(dx, dy + step)
                } else {
                    [true, true]
                }
            }
            ScrollTarget::Main => {
                if let Some(b) = &mut self.book {
                    b.view.scroll(dx, dy + step)
                } else {
                    self.md_scroll_pane(false, dy + step)
                }
            }
        };
        if hit[1] {
            self.motion.glide = 0.0;
        }
        self.motion.fling.block(hit);
        let moving = self.motion.glide != 0.0 || self.motion.fling.moving();
        self.last_tick = moving.then_some(now);
        if self.motion.target != ScrollTarget::Sidebar {
            self.show_bar();
        }
        moving
    }

    fn wait(&mut self, until: Instant) {
        self.wake_at = Some(self.wake_at.map_or(until, |w| w.min(until)));
    }

    /// Ask for the pages in sight, then for the ones next to them.
    fn want(&mut self, now: Instant) {
        if let Some(b) = &self.book {
            b.pool.stir();
        }
        if let Some(z) = self.zoomed.filter(|_| !self.eager) {
            let until = z + Duration::from_millis(70);
            if now < until {
                return self.wait(until); // stretch what there is meanwhile
            }
            self.zoomed = None;
        }
        let Some(b) = &mut self.book else { return };
        let mut wants = Vec::new();
        let mut parts = HashMap::new();
        let mut border_ahead = Vec::new();
        let collect_view = |v: &View,
                            b_pool: &Pool,
                            old_parts: &HashMap<usize, Part>,
                            wants: &mut Vec<(Part, (i32, i32))>,
                            border: &mut Vec<(Part, (i32, i32))>,
                            parts: &mut HashMap<usize, Part>| {
            let seen = v.visible();
            let middle = (v.h / 2.0) as i32;
            let mut order = seen.clone();
            order.sort_by_key(|p| (p.y.max(middle) - (p.y + p.h).min(middle)).max(0));
            for p in &order {
                let (vw, vh) = (v.w as i32, v.h as i32);
                let grow = |mx: i32, my: i32| {
                    let (x0, y0) = ((-p.x - mx).max(0), (-p.y - my).max(0));
                    let (x1, y1) = ((-p.x + vw + mx).min(p.w), (-p.y + vh + my).min(p.h));
                    [x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)]
                };
                let (near, all) = (grow(vw / 16, vh / 8), p.w as i64 * p.h as i64);
                let old = old_parts
                    .get(&p.page)
                    .filter(|o| o.scale == v.scale)
                    .map(|o| o.part)
                    .filter(|o| o[0] <= near[0] && o[1] <= near[1] && o[0] + o[2] >= near[0] + near[2] && o[1] + o[3] >= near[1] + near[3])
                    .or_else(|| b_pool.covering(p.page, v.scale, near).map(|k| k.part));
                let [x, y, w, h] = grow(0, 0);
                let tile = |i: i32, j: i32, [tw, th]: [i32; 2]| [i * tw, j * th, tw.min(p.w - i * tw), th.min(p.h - j * th)];
                let key = |part| Part { page: p.page, scale: v.scale, part };

                // If an existing whole-page or covering shot already satisfies the viewport, keep it!
                if let Some(o) = old.filter(|o| b_pool.has(&key(*o))) {
                    let k = key(o);
                    parts.insert(p.page, k);
                    wants.push((k, (p.w, p.h)));
                    continue;
                }

                // Whenever zoomed beyond WHOLE, OR on a pixel-bound slow page, ALWAYS use a
                // deterministic fixed tile grid (never floating scroll-aligned crops!) so panning
                // back and forth gets 100% cache hits. Vector-bound pages batch missing grid tiles
                // into a single display-list walk inside Pool::work().
                let tiled_mode = b_pool.tiled(p.page, all, SAMPLE[0] as i64 * SAMPLE[1] as i64);
                let use_grid = all > WHOLE || tiled_mode == Some(true);
                if use_grid {
                    let i0 = x / TILE[0];
                    let i1 = (x + w - 1) / TILE[0];
                    let j0 = y / TILE[1];
                    let j1 = (y + h - 1) / TILE[1];
                    // Scrolling may be faster than tiles are drawn: a small picture
                    // of all of the page shows until they are there. Smaller
                    // pages that are slow get theirs from the pool.
                    if all > WHOLE {
                        let (k, size) = small(p.page, v.scale, (p.w, p.h));
                        if !b_pool.stand_in(&k) {
                            wants.push((k, size));
                        }
                    }
                    let mut tiles = Vec::new();
                    for j in j0..=j1 {
                        for i in i0..=i1 {
                            let off = ((i * 2 + 1) * TILE[0] / 2 - x - w / 2, (j * 2 + 1) * TILE[1] / 2 - y - h / 2);
                            tiles.push((off.0.abs() + off.1.abs(), tile(i, j, TILE)));
                        }
                    }
                    tiles.sort_by_key(|t| t.0);
                    wants.extend(tiles.into_iter().map(|(_, part)| (key(part), (p.w, p.h))));

                    // 1-tile pan buffer ring around the viewport (queued in low-priority `ahead`
                    // so vector-bound macro-batches include it for free & panning feels instant!).
                    let max_i = (p.w - 1) / TILE[0];
                    let max_j = (p.h - 1) / TILE[1];
                    let mut ring = Vec::new();
                    for j in (j0 - 1).max(0)..=(j1 + 1).min(max_j) {
                        for i in (i0 - 1).max(0)..=(i1 + 1).min(max_i) {
                            if i >= i0 && i <= i1 && j >= j0 && j <= j1 {
                                continue;
                            }
                            let off = ((i * 2 + 1) * TILE[0] / 2 - x - w / 2, (j * 2 + 1) * TILE[1] / 2 - y - h / 2);
                            ring.push((off.0.abs() + off.1.abs(), tile(i, j, TILE)));
                        }
                    }
                    ring.sort_by_key(|t| t.0);
                    border.extend(ring.into_iter().map(|(_, part)| (key(part), (p.w, p.h))));
                    continue;
                }
                if tiled_mode.is_none() {
                    wants.push((key(tile((x + w / 2) / SAMPLE[0], (y + h / 2) / SAMPLE[1], SAMPLE)), (p.w, p.h)));
                    continue;
                }

                // Whole page fits within WHOLE (<= 12M px) and is NOT pixel-bound: render the
                // whole page ONCE so panning anywhere on the page is 100% cache-hit with 0 reloads!
                let k = key([0, 0, p.w, p.h]);
                parts.insert(p.page, k);
                wants.push((k, (p.w, p.h)));
            }
            seen
        };
        let seen_left = collect_view(&b.view, &b.pool, &b.parts, &mut wants, &mut border_ahead, &mut parts);
        let seen_right = b
            .split_view
            .as_ref()
            .map(|sv| collect_view(sv, &b.pool, &b.parts, &mut wants, &mut border_ahead, &mut parts));
        let in_sight = wants.len();
        wants.extend(border_ahead);
        let active_v = b.active_view();
        let seen = if b.split_active { seen_right.as_deref().unwrap_or(&seen_left) } else { &seen_left };
        if let (Some(first), Some(last)) = (seen.first(), seen.last()) {
            let left = self.motion.glide + self.motion.fling.left()[1];
            let (mut next, mut other) = (last.page + 1, first.page.wrapping_sub(1));
            if left < 0.0 {
                (next, other) = (other, next);
            }
            let stop = Some(active_v.page_after(left)).filter(|p| ![next, other].contains(p) && !(first.page..=last.page).contains(p));
            for page in [Some(next), stop, Some(other)].into_iter().flatten() {
                if page < active_v.count {
                    let (w, h) = active_v.page_size(page);
                    if w as i64 * h as i64 <= WHOLE {
                        wants.push((Part { page, scale: active_v.scale, part: [0, 0, w, h] }, (w, h)));
                    }
                }
            }
        }
        b.parts = parts;
        b.pool.want(wants, in_sight);

        // Request floating cross-reference hover preview after short debounce (instant in --snapshot eager mode).
        if let Some(xh) = self.xref_hover {
            let delay = if self.eager { Duration::ZERO } else { Duration::from_millis(200) };
            let until = xh.since + delay;
            if now >= until {
                let req = self.xref_preview_req(xh);
                if let Some(b) = &self.book {
                    b.pool.want_preview(Some(req));
                }
            } else {
                self.wait(until);
            }
        } else if let Some(b) = &self.book {
            b.pool.want_preview(None);
        }

        // Request sidebar page thumbnails ONLY when the sidebar is open on the Pages tab.
        let want_pages = self.sidebar && self.active_side_tab() == SideTab::Pages;
        if want_pages {
            if let Some(cur) = self.book.as_ref().map(|b| b.active_view().current()) {
                let in_side = self.pointer.is_some_and(|(x, _)| x < self.side());
                if self.last_thumb_page != Some(cur) {
                    self.last_thumb_page = Some(cur);
                    if !in_side {
                        let view_h = (self.logical().1 - self.side_content_top()).max(THUMB_ROW);
                        let count = self.book.as_ref().map_or(0, |b| b.view.count);
                        let most = (count as f32 * THUMB_ROW + 12.0 - view_h).max(0.0);
                        let slot_top = cur as f32 * THUMB_ROW;
                        let slot_bot = slot_top + THUMB_ROW;
                        if slot_top < self.side_scroll {
                            self.side_scroll = slot_top.clamp(0.0, most);
                        } else if slot_bot > self.side_scroll + view_h {
                            self.side_scroll = (slot_bot - view_h).clamp(0.0, most);
                        }
                    }
                }
            }
        }
        let side_w = self.side();
        let list_top = self.side_content_top();
        let log_h = self.logical().1;
        let k = self.k;
        let side_scroll = self.side_scroll;
        if let Some(b) = &self.book {
            if want_pages && side_w > 0.0 && b.view.count > 0 {
                let (_, _, mw_px, mh_px) = thumb_box(side_w, k);
                let view_h = (log_h - list_top).max(THUMB_ROW);
                let first = (side_scroll / THUMB_ROW).floor().max(0.0) as usize;
                let last = (((side_scroll + view_h) / THUMB_ROW).ceil() as usize).min(b.view.count.saturating_sub(1));
                let mut pages = Vec::with_capacity((last.saturating_sub(first) + 8).min(b.view.count));
                for p in first..=last {
                    pages.push(p);
                }
                for p in (last + 1)..=(last + 3).min(b.view.count.saturating_sub(1)) {
                    pages.push(p);
                }
                for p in first.saturating_sub(2)..first {
                    pages.push(p);
                }
                b.pool.want_thumbs(pages, mw_px, mh_px);
            } else {
                b.pool.want_thumbs(Vec::new(), 0, 0);
            }
        }
    }

    /// Whether the pages on screen are there at their best.
    pub fn settled(&self) -> bool {
        let thumbs_ok = !self.sidebar
            || self.active_side_tab() != SideTab::Pages
            || self.book.as_ref().is_none_or(|b| b.pool.thumbs_idle());
        let prev_ok = self.xref_hover.is_none() || self.book.as_ref().is_none_or(|b| b.pool.preview_idle());
        let md_ok = self.md.as_ref().is_none_or(|m| m.images.is_idle());
        self.opening.is_none()
            && self.motion.glide == 0.0
            && self.book.as_ref().is_none_or(|b| b.pool.idle())
            && thumbs_ok
            && prev_ok
            && md_ok
    }

    /// Draw the window. Returns whether to go on right away.
    pub fn draw(&mut self, px: &mut [u32]) -> bool {
        let now = Instant::now();
        self.dirty = false;
        self.wake_at = None;
        let mut moving = self.tick(now);
        if let (Drag::Select, Some((_, y))) = (&self.drag, self.pointer) {
            // Past the edges, the page goes along.
            let (top, bottom) = (self.header() + 12.0, self.logical().1 - 12.0);
            let past = (y - bottom).max(0.0) + (y - top).min(0.0);
            if past != 0.0 {
                if let Some(b) = &mut self.book {
                    b.active_view_mut().scroll(0.0, (past.clamp(-80.0, 80.0) * 0.25 * self.k) as f64);
                }
                self.extend();
                moving = true;
            }
        }
        // Smooth auto-scroll while dragging thumbnails near the top/bottom of the sidebar.
        if let (Drag::Thumb { moved: true, .. }, Some((x, y))) = (&self.drag, self.pointer) {
            if x < self.side() + 24.0 {
                let top = self.side_content_top() + 28.0;
                let bottom = self.logical().1 - 28.0;
                let past = (y - bottom).max(0.0) + (y - top).min(0.0);
                if past != 0.0 {
                    self.side_scroll_by((past.clamp(-48.0, 48.0) * 0.35 * self.k) as f64);
                    let slot = self.thumb_drop_slot(y);
                    if let Drag::Thumb { drop_slot, .. } = &mut self.drag {
                        *drop_slot = slot;
                    }
                    moving = true;
                }
            }
        }
        self.look_for_more(now);
        self.want(now);
        let mut f = Frame { px, w: self.w, h: self.h };
        let a = self.area();
        // DjVu documents may say what is around their pages.
        let around = self.book.as_ref().filter(|_| self.diff.is_none()).and_then(|b| match &b.pages.get(b.active_view().current())?.source {
            PageSource::Djvu(d) => d.notes(b.pages[b.active_view().current()].page).background,
            PageSource::Pdf(_) => None,
        });
        f.fill([a[0], a[1], a[2], a[3]], pack(around.unwrap_or(CANVAS)));
        if self.diff.is_some() {
            let area = Area::new(
                a[0] as f32 / self.k,
                a[1] as f32 / self.k,
                a[2] as f32 / self.k,
                a[3] as f32 / self.k,
            );
            let doc_a = self.book.as_ref().and_then(|b| b.doc.clone());
            let title_a = self.book.as_ref().map_or_else(|| "Document.pdf".into(), |b| name(&b.path));
            if let (Some(diff), Some(doc_a)) = (&mut self.diff, doc_a) {
                tools_ui::draw_diff_view(&mut f, self.fonts, self.k, area, diff, &doc_a, &title_a);
            }
        } else if self.md.is_some() {
            self.draw_markdown(&mut f);
        } else {
            self.draw_pages(&mut f, now);
            self.draw_marks(&mut f);
        }
        self.draw_bar(&mut f, now);
        if self.side() > 0.0 {
            self.draw_side(&mut f);
        }
        self.draw_find(&mut f);
        self.draw_panels(&mut f, now);
        if self.header_shown() {
            self.draw_header(&mut f);
            self.draw_tip(&mut f, now);
        }
        if !self.fullscreen && !self.maximized {
            let (w, h, t, c) = (self.w as i32, self.h as i32, self.k.round().max(1.0) as i32, pack(EDGE));
            for r in [[0, 0, w, t], [0, h - t, w, t], [0, 0, t, h], [w - t, 0, t, h]] {
                f.fill(r, c);
            }
        }
        moving
    }

    fn md_thumb(&mut self) -> Option<Area> {
        let (ep, rp) = self.md_panes();
        let fonts = self.fonts;
        let md = self.md.as_mut()?;
        let (pane, scroll, total) = if let Some(r) = rp {
            let total = md.ensure_layout(fonts, r.w).total_h;
            (r, md.read_scroll, total)
        } else if let Some(e) = ep {
            let total = md.editor.total_height(fonts, e.w, md.zoom);
            (e, md.editor.scroll_y, total)
        } else {
            return None;
        };
        if total <= pane.h + 1.0 {
            return None;
        }
        let room = (pane.h - 8.0).max(1.0);
        let tall = (room * pane.h / total).clamp(32.0f32.min(room), room);
        let frac = (scroll / (total - pane.h).max(1.0)).clamp(0.0, 1.0);
        Some(Area::new(pane.x + pane.w - 10.0, pane.y + 4.0 + (room - tall) * frac, 6.0, tall))
    }

    fn draw_markdown(&mut self, f: &mut Frame) {
        let (ep, rp) = self.md_panes();
        let (w, h) = self.logical();
        let side = self.side();
        let k = self.k;
        let fonts = self.fonts;
        let focused = self.md_editor_active();
        let Some(md) = &mut self.md else { return };

        if let Some(e) = ep {
            let (hits, active) = match &md.find {
                Some(mf) => (mf.edit_hits.as_slice(), mf.at),
                None => (&[][..], None),
            };
            md.editor.draw(f, fonts, e, k, md.zoom, focused, hits, active);
        }
        if let Some(r) = rp {
            let zoom_scroll = md.read_scroll;
            let sel = md.read_select;
            // Ensure layout before borrowing find hits
            let _ = md.ensure_layout(fonts, r.w);
            let total = md.layout.as_ref().unwrap().total_h;
            md.read_scroll = zoom_scroll.clamp(0.0, (total - r.h).max(0.0));
            let scroll = md.read_scroll;
            let (hits, active) = match &md.find {
                Some(mf) => (mf.read_hits.as_slice(), if md.view == MdView::Read { mf.at } else { None }),
                None => (&[][..], None),
            };
            md.layout.as_ref().unwrap().draw(f, fonts, r, k, scroll, sel, hits, active);
        }
        // Crisp 1px divider in Split mode
        if let (Some(e), Some(_)) = (ep, rp) {
            let x_px = ((e.x + e.w) * k).round() as i32;
            let y_px = (e.y * k).round() as i32;
            let h_px = (e.h * k).round() as i32;
            f.fill([x_px, y_px, k.round().max(1.0) as i32, h_px], pack(EDGE));
        }
        // Subtle status bar in Edit / Split modes
        if md.view != MdView::Read {
            let bar = Area::new(side, h - STATUS_BAR, (w - side).max(1.0), STATUS_BAR);
            md.editor.draw_status(f, fonts, bar, k);
        }
    }

    fn draw_pages(&mut self, f: &mut Frame, now: Instant) {
        let (left_a, right_a) = self.book_panes();
        let k = self.k;
        let pointer = self.pointer;
        let fonts = self.fonts;
        let Some(b) = &mut self.book else { return };
        let mut missing = None;
        let mut broken = None;

        // Collect visible pages across primary pane and optional split pane
        let mut panes: Vec<([i32; 4], f64, Vec<Placed>, bool)> = vec![(left_a, b.view.scale, b.view.visible(), !b.split_active)];
        if let (Some(ra), Some(sv)) = (right_a, &b.split_view) {
            panes.push((ra, sv.scale, sv.visible(), b.split_active));
        }

        // Lazily inspect AcroForm widgets & existing sticky notes on visible PDF pages
        for (_, _, vis, _) in &panes {
            for p in vis {
                if !b.annot.form_fields.contains_key(&p.page) {
                    if let Some(entry) = b.pages.get(p.page) {
                        if let Some(doc) = &entry.doc {
                            if let Ok(page_obj) = doc.pages.page(doc, entry.page) {
                                b.annot.form_fields.insert(p.page, form_fields(doc, &page_obj));
                                b.annot.existing_notes.insert(p.page, existing_notes(doc, &page_obj));
                            } else {
                                b.annot.form_fields.insert(p.page, Vec::new());
                                b.annot.existing_notes.insert(p.page, Vec::new());
                            }
                        }
                    }
                }
            }
        }

        for (a, scale, vis, is_focused) in &panes {
            for p in vis {
                let at = Placed { x: p.x + a[0], y: p.y + a[1], ..*p };
                let (x0, y0) = (at.x.max(a[0]), at.y.max(a[1]));
                let (x1, y1) = ((at.x + at.w).min(a[0] + a[2]), (at.y + at.h).min(a[1] + a[3]));
                if x0 >= x1 || y0 >= y1 {
                    continue;
                }
                let on = [x0, y0, x1 - x0, y1 - y0];
                let shot = b.pool.best(p.page, *scale, [x0 - at.x, y0 - at.y, on[2], on[3]]);
                match shot {
                    Some(s) if s.px.is_empty() => {
                        f.fill(on, 0xffffff);
                        let missing = b.pages.get(p.page).and_then(|e| match &e.source {
                            PageSource::Djvu(d) if d.is_coming(e.page) => Some(d.is_arriving()),
                            _ => None,
                        });
                        broken = Some((on, match missing {
                            Some(true) => "Still loading…",
                            Some(false) => "This page is missing from the file",
                            None => "This page can’t be drawn",
                        }));
                    }
                    Some(s) => {
                        let exact = b.pool.exact(p.page, *scale);
                        // Not where it would be painted over.
                        for [y, h] in uncovered(&exact, &at, on) {
                            picture(f, &s, &at, [on[0], y, on[2], h], *scale);
                        }
                        for t in exact {
                            copy(f, &t, &at, on);
                        }
                    }
                    None => {
                        f.fill(on, 0xffffff);
                        missing = missing.or(Some(on));
                    }
                }

                // Paint live annotations & interactive AcroForm overlays clipped to the visible page rect
                let has_anns = b.annot.per_page.get(&p.page).is_some_and(|v| !v.is_empty());
                let has_draft = b.annot.draft.as_ref().is_some_and(|d| match d {
                    AnnotDraft::TextMarkup { page, .. }
                    | AnnotDraft::Ink { page, .. }
                    | AnnotDraft::Shape { page, .. }
                    | AnnotDraft::MoveAnnot { page, .. }
                    | AnnotDraft::ResizeRect { page, .. } => *page == p.page,
                });
                let has_forms = b.annot.form_fields.get(&p.page).is_some_and(|v| !v.is_empty());
                let has_redacts = self.redact.boxes.get(&p.page).is_some_and(|v| !v.is_empty())
                    || self.redact.draft.is_some_and(|d| d.0 == p.page);
                let djvu = b.pages.get(p.page).and_then(|e| if let PageSource::Djvu(d) = &e.source { Some((d.clone(), e.page)) } else { None });
                let marks = djvu.map(|(d, page)| (d.notes(page), d.dpi(page))).filter(|n| !n.0.areas.is_empty());
                if has_anns || has_draft || has_forms || has_redacts || marks.is_some() {
                    if let Some((crop_box, rot)) = b.pages.get(p.page).and_then(|e| e.page_box_and_rot()) {
                        let clip_area = Area::new(
                            on[0] as f32 / k,
                            on[1] as f32 / k,
                            on[2] as f32 / k,
                            on[3] as f32 / k,
                        );
                        let mut painter = Painter::new(clip_area, k, fonts);
                        if let Some((notes, dpi)) = &marks {
                            let spot = djvu_ui::Spot { placed: p, crop: crop_box, rot, pane: *a, k, dpi: *dpi };
                            let over = pointer.filter(|&(x, y)| clip_area.has(x, y)).and_then(|(x, y)| djvu_ui::at(&spot, &notes.areas, x, y));
                            djvu_ui::draw(&mut painter, &spot, &notes.areas, over);
                        }
                        if has_forms {
                            let fields = &b.annot.form_fields[&p.page];
                            annot_ui::draw_page_forms(
                                &mut painter,
                                p.page,
                                p,
                                crop_box,
                                rot,
                                *a,
                                k,
                                fields,
                                &b.annot.form_values,
                                b.annot.active_form.as_ref(),
                                pointer,
                            );
                        }
                        if has_anns || has_draft {
                            let anns = b.annot.per_page.get(&p.page).map_or(&[][..], Vec::as_slice);
                            let sel_idx = b.annot.selected.filter(|(sp, _)| *sp == p.page).map(|(_, i)| i);
                            let edit_ft = b
                                .annot
                                .note_edit
                                .as_ref()
                                .filter(|e| e.kind == NoteEditKind::FreeText && e.page == p.page)
                                .map(|e| (e.index, &e.buf));
                            let page_draft = if has_draft { b.annot.draft.as_ref() } else { None };
                            annot_ui::draw_page_annotations(
                                &mut painter,
                                p,
                                crop_box,
                                rot,
                                *a,
                                k,
                                (*scale as f32) / k,
                                anns,
                                sel_idx,
                                edit_ft,
                                page_draft,
                                b.annot.tool,
                                b.annot.color(),
                                b.annot.stroke_width,
                            );
                        }
                        if has_redacts {
                            let boxes = self.redact.boxes.get(&p.page).map_or(&[][..], Vec::as_slice);
                            let sel_r = self.redact.selected.filter(|(sp, _)| *sp == p.page).map(|(_, i)| i);
                            let draft_r = self.redact.draft.filter(|d| d.0 == p.page).map(|d| [d.1, d.2, d.3, d.4]);
                            tools_ui::draw_page_redactions(
                                &mut painter,
                                p,
                                crop_box,
                                rot,
                                *a,
                                k,
                                boxes,
                                sel_r,
                                draft_r,
                            );
                        }
                        f.over(&painter.pix, on[0], on[1]);
                    }
                }
            }
            // Subtle top active-pane bar when Split-Document View is open
            if panes.len() > 1 && *is_focused {
                f.fill([a[0], a[1], a[2], (2.0 * k).round().max(2.0) as i32], pack(ACCENT));
            }
        }
        // Crisp vertical divider between split PDF panes
        if let Some(ra) = right_a {
            let div_x = left_a[0] + left_a[2];
            let div_w = (ra[0] - div_x).max(2);
            f.fill([div_x, left_a[1], div_w, left_a[3]], pack(EDGE));
        }

        let mut note = |text: &str, on: [i32; 4]| {
            let r = on.map(|v| v as f32 / k);
            let w = self.fonts.width(text, 14.0) + 32.0;
            let area = Area::new(r[0] + (r[2] - w) / 2.0, r[1] + r[3] / 2.0 - 18.0, w, 36.0);
            let mut p = Painter::new(area, k, self.fonts);
            p.label(text, area, 14.0, [0x77, 0x77, 0x7c]);
            f.over(&p.pix, (area.x * k) as i32, (area.y * k) as i32);
        };
        if let Some((on, text)) = broken {
            note(text, on);
        }
        match missing {
            None => self.missing = None,
            Some(on) => {
                let until = *self.missing.get_or_insert(now) + Duration::from_millis(400);
                if now >= until {
                    note("Drawing the page…", on);
                } else {
                    self.wait(until);
                }
            }
        }
    }

    /// What is selected and what has been found.
    fn draw_marks(&self, f: &mut Frame) {
        let (left_a, right_a) = self.book_panes();
        let Some(b) = &self.book else { return };
        let select = self.selected();
        let mut views: Vec<([i32; 4], &View)> = vec![(left_a, &b.view)];
        if let (Some(ra), Some(sv)) = (right_a, &b.split_view) {
            views.push((ra, sv));
        }
        for (a, v) in views {
            for p in v.visible() {
                let k = v.scale as f32;
                let mut mark = |r: &[f32; 4], c: Rgb, grow: f32| {
                    let (x0, y0) = ((r[0] * k - grow).floor() as i32 + p.x + a[0], (r[1] * k - grow).floor() as i32 + p.y + a[1]);
                    let (x1, y1) = ((r[2] * k + grow).ceil() as i32 + p.x + a[0], (r[3] * k + grow).ceil() as i32 + p.y + a[1]);
                    let (x0, y0) = (x0.max(a[0]), y0.max(a[1]));
                    f.mark([x0, y0, x1.min(a[0] + a[2]) - x0, y1.min(a[1] + a[3]) - y0], c);
                };
                if let Some(find) = &b.find {
                    for (i, h) in find.hits.get(&p.page).into_iter().flatten().enumerate() {
                        let on = find.at == Some((p.page, i));
                        for r in h {
                            mark(r, if on { [0xff, 0xa8, 0x4d] } else { [0xff, 0xe8, 0x80] }, self.k);
                        }
                    }
                }
                if let Some((from, to)) = select.filter(|s| (s.0 .0..=s.1 .0).contains(&p.page)) {
                    let Some(t) = b.pool.text(p.page) else { continue };
                    let from = if from.0 == p.page { from.1 } else { 0 };
                    let to = if to.0 == p.page { to.1.min(t.chars.len()) } else { t.chars.len() };
                    for r in t.boxes(from..to.max(from)) {
                        mark(&r, [0xa9, 0xcd, 0xff], 0.0);
                    }
                }
            }
        }
    }

    fn draw_find(&mut self, f: &mut Frame) {
        let Some([all, before, next, close]) = self.find_areas() else { return };
        let typing = self.mode == Mode::Find;
        let (query, count, total) = if let Some((b, find)) = self.book.as_ref().and_then(|b| Some((b, b.find.as_ref()?))) {
            let searching = !find.text.trim().is_empty() && find.done < b.view.count;
            let count = match find.at {
                Some((p, i)) => format!("{} of {}{}", find.hits.range(..p).map(|h| h.1.len()).sum::<usize>() + i + 1, find.total, if searching { "+" } else { "" }),
                None if find.text.trim().is_empty() => String::new(),
                None if searching => format!("Searching… {}%", find.done * 100 / b.view.count),
                None => "Not found".into(),
            };
            (find.text.clone(), count, find.total)
        } else if let Some((md, find)) = self.md.as_ref().and_then(|m| Some((m, m.find.as_ref()?))) {
            let total = if md.view == MdView::Read { find.read_hits.len() } else { find.edit_hits.len() };
            let count = match find.at {
                Some(i) if total > 0 => format!("{} of {}", i + 1, total),
                _ if find.text.trim().is_empty() => String::new(),
                _ => "Not found".into(),
            };
            (find.text.clone(), count, total)
        } else {
            return;
        };
        self.card(f, all, |p, a| {
            let r = Area::new(a.x + 6.0, a.y + 6.0, before.x - a.x - 10.0, a.h - 12.0);
            p.rect(r, 6.0, if typing { ACCENT } else { EDGE }, 1.0);
            p.rect(Area::new(r.x + 1.5, r.y + 1.5, r.w - 3.0, r.h - 3.0), 4.5, CANVAS, 1.0);
            let y = r.y + r.h / 2.0 + 4.8;
            let cw = p.fonts.width(&count, 12.0);
            p.text(&count, r.x + r.w - cw - 10.0, y, 12.0, if count == "Not found" { ALERT } else { DIM });
            // The end of the text is what matters while typing.
            let room = r.w - cw - 34.0;
            let mut t = query.as_str();
            while p.fonts.width(t, 13.5) > room {
                let mut c = t.chars();
                c.next();
                t = c.as_str();
            }
            let end = if query.is_empty() { p.text("Find in document", r.x + 12.0, y, 13.5, DIM); r.x + 11.0 } else { p.text(t, r.x + 12.0, y, 13.5, TEXT) };
            if typing {
                p.rect(Area::new(end + 1.0, r.y + 7.0, 1.5, r.h - 14.0), 0.0, ACCENT, 1.0);
            }
            for (i, at) in [(Icon::Up, before), (Icon::Down, next), (Icon::Close, close)] {
                if self.pointer.is_some_and(|(x, y)| at.has(x, y)) {
                    p.rect(Area::new(at.x + 1.0, at.y + 1.0, at.w - 2.0, at.h - 2.0), 6.0, BAR, 1.0);
                }
                p.icon(i, at, if total > 0 || i == Icon::Close { TEXT } else { DIM });
            }
        });
    }

    fn draw_bar(&mut self, f: &mut Frame, now: Instant) {
        let held = matches!(self.drag, Drag::Bar(_) | Drag::MdBar(_, _));
        let near = self.pointer.is_some_and(|(x, y)| {
            if self.md.is_some() {
                x > self.logical().0 - BAR_GRAB && y > self.header()
            } else {
                self.on_pdf_scrollbar(x, y)
            }
        });
        match self.bar_until {
            Some(t) if now < t && !near && !held => self.wait(t),
            _ if near || held => {}
            _ => return,
        }
        let Some(t) = (if self.md.is_some() { self.md_thumb() } else { self.thumb() }) else { return };
        let t = if near || held { Area::new(t.x - 2.0, t.y, t.w + 2.0, t.h) } else { t };
        let mut p = Painter::new(t, self.k, self.fonts);
        p.rect(t, 4.0, EDGE, 0.35);
        p.rect(Area::new(t.x + 0.75, t.y + 0.75, t.w - 1.5, t.h - 1.5), 4.0, if held { ACCENT } else { DIM }, 0.9);
        f.over(&p.pix, (t.x * self.k) as i32, (t.y * self.k) as i32);
        if matches!(self.drag, Drag::Bar(_)) {
            let text = self.page_text();
            let w = self.fonts.width(&text, 13.0) + 24.0;
            let y = (t.y + t.h / 2.0 - 16.0).max(self.header() + 4.0);
            self.card(f, Area::new(t.x - w - 12.0, y, w, 32.0), |p, a| p.label(&text, a, 13.0, TEXT));
        }
    }

    /// A raised box with something in it.
    fn card(&self, f: &mut Frame, a: Area, inside: impl FnOnce(&mut Painter, Area)) {
        let mut p = Painter::new(a, self.k, self.fonts);
        p.rect(a, 8.0, EDGE, 1.0);
        p.rect(Area::new(a.x + 1.0, a.y + 1.0, a.w - 2.0, a.h - 2.0), 7.0, RAISED, 1.0);
        inside(&mut p, a);
        f.over(&p.pix, (a.x * self.k).round() as i32, (a.y * self.k).round() as i32);
    }

    fn draw_header(&mut self, f: &mut Frame) {
        let hover = self.pointer.and_then(|(x, y)| self.button_at(x, y));
        let typing = matches!(self.mode, Mode::Page(_));
        let md_view = self.md.as_ref().map(|m| m.view);
        let md_dirty = self.md.as_ref().is_some_and(|m| m.editor.dirty)
            || self.book.as_ref().is_some_and(|b| b.dirty);
        let title = if let Some(b) = &self.book {
            if b.dirty { format!("{} •", name(&b.path)) } else { name(&b.path) }
        } else if let Some(md) = &self.md {
            if md.editor.dirty { format!("{} •", md.name()) } else { md.name() }
        } else {
            "Corpeti PDF".into()
        };
        let percent = if let Some(b) = &self.book {
            format!("{:.0}%", b.active_view().percent())
        } else if let Some(md) = &self.md {
            format!("{:.0}%", md.zoom * 100.0)
        } else {
            String::new()
        };
        let layers_only = !self.has_outline() && self.has_layers();
        let look = BarLook {
            w: self.logical().0,
            k: self.k,
            title,
            page: if let Mode::Page(t) = &self.mode { t.clone() } else { self.page_text() },
            percent,
            typing,
            hover,
            contents: self.has_side_content(),
            layers_only,
            sidebar: self.side() > 0.0,
            maximized: self.maximized,
            md_view,
            md_dirty,
            annot_open: self.book.as_ref().is_some_and(|b| b.annot.open),
            tools_open: self.studio.open || self.redact.active || self.diff.is_some(),
            save_menu: self.save_menu,
            spread: self.book.as_ref().map_or(Spread::Single, |b| b.active_view().spread),
            split_pdf: self.book.as_ref().is_some_and(|b| b.split_view.is_some()),
        };
        if self.bar_cache.as_ref().is_none_or(|c| c.0 != look) {
            let all = Area::new(0.0, 0.0, look.w, HEADER);
            let mut p = Painter::new(all, self.k, self.fonts);
            p.rect(all, 0.0, BAR, 1.0);
            p.rect(Area::new(0.0, HEADER - 1.0, look.w, 1.0), 0.0, EDGE, 1.0);
            let buttons = self.buttons();
            // Draw unified backdrop behind the Markdown Read|Split|Edit segmented pill
            if let (Some((_, a0)), Some((_, a2))) = (
                buttons.iter().find(|x| x.0 == Button::MdRead),
                buttons.iter().find(|x| x.0 == Button::MdEdit),
            ) {
                let pill = Area::new(a0.x, a0.y + 1.0, (a2.x + a2.w) - a0.x, a0.h - 2.0);
                p.rect(pill, 7.0, CANVAS, 1.0);
                p.stroke_rect(pill, 7.0, 1.0, RAISED, 0.9);
            }
            let (mut from, mut to) = (0.0f32, look.w);
            for &(b, a) in &buttons {
                if a.x < look.w / 2.0 && matches!(b, Button::Outline | Button::Open | Button::PageField | Button::MdRead | Button::MdSplit | Button::MdEdit | Button::Save) {
                    from = from.max(a.x + a.w);
                } else {
                    to = to.min(a.x);
                }
                let lit = hover == Some(b);
                let on = (b == Button::Outline && look.sidebar)
                    || (b == Button::Annotate && look.annot_open)
                    || (b == Button::Tools && look.tools_open)
                    || (b == Button::Save && look.save_menu)
                    || (b == Button::Spread && look.spread != Spread::Single)
                    || (b == Button::SplitPdf && look.split_pdf);
                if b == Button::PageField {
                    p.rect(a, 7.0, if typing { ACCENT } else { RAISED }, 1.0);
                    if typing {
                        p.rect(Area::new(a.x + 1.5, a.y + 1.5, a.w - 3.0, a.h - 3.0), 5.5, CANVAS, 1.0);
                        if look.page.is_empty() {
                            p.label("Page", a, 13.0, DIM);
                        } else {
                            p.label(&look.page, a, 13.0, TEXT);
                            let end = a.x + (a.w + self.fonts.width(&look.page, 13.0)) / 2.0;
                            p.rect(Area::new(end + 1.5, a.y + 8.0, 1.5, a.h - 16.0), 0.0, ACCENT, 1.0);
                        }
                    } else {
                        p.label(&look.page, a, 13.0, TEXT);
                    }
                    continue;
                }
                if matches!(b, Button::MdRead | Button::MdSplit | Button::MdEdit) {
                    let (label, target) = match b {
                        Button::MdRead => ("Read", MdView::Read),
                        Button::MdSplit => ("Split", MdView::Split),
                        _ => ("Edit", MdView::Edit),
                    };
                    let active = look.md_view == Some(target);
                    let seg = Area::new(a.x + 2.0, a.y + 3.0, a.w - 4.0, a.h - 6.0);
                    if active {
                        p.rect(seg, 5.5, RAISED, 1.0);
                    } else if lit {
                        p.rect(seg, 5.5, BAR, 0.9);
                    }
                    p.label(label, a, 12.2, if active { ACCENT } else if lit { TEXT } else { DIM });
                    continue;
                }
                if lit || on {
                    p.rect(a, 7.0, RAISED, 1.0);
                }
                let color = if b == Button::Save {
                    if look.md_dirty || look.save_menu { ACCENT } else { DIM }
                } else if on {
                    ACCENT
                } else {
                    TEXT
                };
                let icon = match b {
                    Button::Outline => if look.layers_only { Icon::Layers } else { Icon::Outline },
                    Button::Open => Icon::Folder,
                    Button::Save => Icon::Save,
                    Button::Annotate => Icon::Annotate,
                    Button::Tools => Icon::Tools,
                    Button::Spread => Icon::Spread,
                    Button::SplitPdf => Icon::SplitPane,
                    Button::Fit => Icon::Fit,
                    Button::Find => Icon::Find,
                    Button::ZoomOut => Icon::Minus,
                    Button::ZoomIn => Icon::Plus,
                    Button::Minimize => Icon::Minimize,
                    Button::Maximize => if look.maximized { Icon::Restore } else { Icon::Maximize },
                    Button::Close => Icon::Close,
                    Button::Percent | Button::PageField | Button::MdRead | Button::MdSplit | Button::MdEdit => {
                        p.label(&look.percent, a, 13.0, TEXT);
                        continue;
                    }
                };
                p.icon(icon, a, color);
            }
            let room = to - from - 24.0;
            if room > 60.0 {
                let t = self.fonts.elide(&look.title, 13.5, room);
                let w = self.fonts.width(&t, 13.5);
                let x = ((look.w - w) / 2.0).clamp(from + 12.0, to - 12.0 - w);
                p.text(&t, x, HEADER / 2.0 + 4.5, 13.5, if look.md_dirty { TEXT } else { DIM });
            }
            let pix = p.pix;
            self.bar_cache = Some((look, pix));
        }
        f.over(&self.bar_cache.as_ref().unwrap().1, 0, 0);
    }

    fn draw_tip(&mut self, f: &mut Frame, now: Instant) {
        if let Some((act, since)) = self.side_tip {
            let until = since + Duration::from_millis(450);
            if now < until {
                self.wait(until);
            } else if let Some((_, a)) = self.page_action_buttons().into_iter().find(|x| x.0 == act) {
                let text = match act {
                    PageAction::RotateLeft => "Rotate left  Shift+R",
                    PageAction::RotateRight => "Rotate right  R",
                    PageAction::Duplicate => "Duplicate page  Ctrl+D",
                    PageAction::Delete => "Delete page  Del",
                    PageAction::Insert => "Insert / Merge PDFs",
                    PageAction::Split => "Extract / Split PDF",
                };
                let w = self.fonts.width(text, 12.2) + 18.0;
                let x = (a.x + (a.w - w) * 0.5).clamp(6.0, (self.logical().0 - w - 6.0).max(6.0));
                self.card(f, Area::new(x, a.y + a.h + 5.0, w, 26.0), |p, a| p.label(text, a, 12.2, TEXT));
                return;
            }
        }
        let Some((b, since)) = self.rest else { return };
        let until = since + Duration::from_millis(500);
        if now < until {
            return self.wait(until);
        }
        let text = match b {
            Button::Outline if self.book.is_some() && self.has_outline() && self.has_layers() => "Pages, Contents & Layers  F9",
            Button::Outline if self.book.is_some() && self.has_layers() => "Pages & Layers  F9",
            Button::Outline if self.book.is_some() && self.has_outline() => "Pages & Contents  F9",
            Button::Outline if self.book.is_some() => "Pages  F9",
            Button::Outline => "Contents  F9",
            Button::Open => "Open  Ctrl+O",
            Button::MdRead => "Read view  Ctrl+E",
            Button::MdSplit => "Split preview  Ctrl+\\",
            Button::MdEdit => "Edit Markdown  Ctrl+E",
            Button::Save => "Save  Ctrl+S",
            Button::Annotate => "Annotate, Forms & Sign  Ctrl+Shift+A",
            Button::Tools if self.md.is_some() => "Export PDF & Tools  Ctrl+Shift+T",
            Button::Tools => "Document Studio  Ctrl+Shift+T",
            Button::Spread if self.book.as_ref().is_some_and(|b| b.active_view().spread == Spread::TwoUp) => "Book Cover Spread  Ctrl+Shift+2",
            Button::Spread if self.book.as_ref().is_some_and(|b| b.active_view().spread == Spread::BookCover) => "Single Page  Ctrl+Shift+2",
            Button::Spread => "Two-Page Spread  Ctrl+Shift+2",
            Button::SplitPdf if self.book.as_ref().is_some_and(|b| b.split_view.is_some()) => "Close Split View  Ctrl+\\",
            Button::SplitPdf => "Split Document View  Ctrl+\\",
            Button::Find => "Find  Ctrl+F",
            Button::PageField => "Go to page  Ctrl+G",
            Button::Fit if self.md.as_ref().is_some_and(|m| m.max_col_w.is_none()) => "Reading width  Ctrl+2",
            Button::Fit if self.md.as_ref().is_some_and(|m| m.max_col_w.is_some_and(|w| w >= MD_WIDTH_WIDE - 1.0)) => {
                "Full width  Ctrl+1"
            }
            Button::Fit if self.md.is_some() => "Wider column  Ctrl+] / Ctrl+1",
            Button::Fit if self.book.as_ref().is_some_and(|b| b.active_view().fit == Fit::Width) => "Fit page  Ctrl+2",
            Button::Fit => "Fit width  Ctrl+1",
            Button::ZoomOut => "Zoom out  Ctrl+−",
            Button::ZoomIn => "Zoom in  Ctrl++",
            Button::Percent if self.md.is_some() => "Reset text size  Ctrl+0",
            Button::Percent => "Reading width  Ctrl+0",
            _ => return,
        };
        let Some((_, a)) = self.buttons().into_iter().find(|x| x.0 == b) else { return };
        let w = self.fonts.width(text, 12.5) + 20.0;
        let x = (a.x + (a.w - w) / 2.0).clamp(6.0, (self.logical().0 - w - 6.0).max(6.0));
        self.card(f, Area::new(x, HEADER + 5.0, w, 28.0), |p, a| p.label(text, a, 12.5, TEXT));
    }

    fn draw_side(&mut self, f: &mut Frame) {
        let w = self.side();
        let (top, h) = (self.header(), self.logical().1);
        let tab = self.active_side_tab();
        let tabs = self.side_tabs();
        if tab == SideTab::Pages {
            self.draw_side_pages(f, w, top, h, &tabs);
            return;
        }
        let layers_hash = self.book.as_ref().map_or(0u64, |b| {
            b.layers.iter().enumerate().fold(b.layers.len() as u64, |acc, (i, l)| {
                acc.wrapping_mul(1315423911).wrapping_add((l.visible as u64) << (i % 56))
            })
        });
        let (open_hash, item_count) = if let Some(b) = &self.book {
            (
                b.open.iter().fold(b.open.len(), |a, i| a.wrapping_add(i.wrapping_mul(2654435761))),
                if tab == SideTab::Layers {
                    b.layers.len()
                } else if !b.djvu_outline.is_empty() {
                    b.djvu_outline.len()
                } else {
                    b.outline.len()
                },
            )
        } else if let Some(md) = &self.md {
            (md.blocks_ver as usize, md.blocks.iter().filter(|b| matches!(b, Block::Heading { .. })).count())
        } else {
            return;
        };
        let active_md_heading = self
            .md
            .as_ref()
            .and_then(|md| md.layout.as_ref().and_then(|l| l.active_heading(md.read_scroll)));
        let look = SideLook {
            h: h - top,
            k: self.k,
            scroll: self.side_scroll,
            hover: self.pointer.and_then(|(x, y)| self.row_at(x, y)),
            open: open_hash,
            items: item_count,
            seq: self.seq ^ (w as u64) << 32,
            tab,
            tab_count: tabs.len(),
            layers_hash,
            active_md_heading,
        };
        if self.side_cache.as_ref().is_none_or(|c| c.0 != look) {
            let all = Area::new(0.0, top, w, h - top);
            let mut p = Painter::new(all, self.k, self.fonts);
            p.rect(all, 0.0, BAR, 1.0);

            let mut cur_y = top;
            // Clean adaptive multi-tab strip (Pages | Contents | Layers)
            if tabs.len() > 1 {
                draw_side_tab_strip(&mut p, w, cur_y, tab, &tabs);
                cur_y += SIDE_TABS;
            }

            // Layers panel sub-header ("Layers" + "All" / "Reset")
            if tab == SideTab::Layers {
                let on_cnt = self.book.as_ref().map_or(0, |b| b.layers.iter().filter(|l| l.id.is_some() && l.visible).count());
                let tot_cnt = self.book.as_ref().map_or(0, |b| b.layers.iter().filter(|l| l.id.is_some()).count());
                p.text(&format!("Layers ({on_cnt}/{tot_cnt})"), 12.0, cur_y + LAYER_HDR / 2.0 + 4.0, 11.8, DIM);
                let all_a = Area::new(w - 86.0, cur_y + 3.0, 32.0, LAYER_HDR - 6.0);
                let reset_a = Area::new(w - 50.0, cur_y + 3.0, 42.0, LAYER_HDR - 6.0);
                p.label("All", all_a, 11.5, ACCENT);
                p.label("Reset", reset_a, 11.5, DIM);
                cur_y += LAYER_HDR;
                p.rect(Area::new(0.0, cur_y - 1.0, w - 1.0, 1.0), 0.0, EDGE, 0.7);
            }

            let list_top = cur_y + 6.0;
            let first = (self.side_scroll / ROW) as usize;

            if tab == SideTab::Layers {
                if let Some(b) = &self.book {
                    // Track ancestor visibility so children of a hidden parent render subtly dimmed.
                    let mut hidden_below: Option<usize> = None;
                    let mut eff_vis = Vec::with_capacity(b.layers.len());
                    for item in &b.layers {
                        if hidden_below.is_some_and(|lvl| item.level <= lvl) {
                            hidden_below = None;
                        }
                        let parent_hidden = hidden_below.is_some();
                        eff_vis.push(!parent_hidden);
                        if !parent_hidden && item.id.is_some() && !item.visible {
                            hidden_below = Some(item.level);
                        }
                    }
                    for (r, item) in b.layers.iter().enumerate().skip(first) {
                        let y = list_top + r as f32 * ROW - self.side_scroll;
                        if y > h {
                            break;
                        }
                        if look.hover == Some(r) {
                            p.rect(Area::new(6.0, y, w - 12.0, ROW), 6.0, RAISED, 1.0);
                        }
                        let x = 12.0 + indent(item.level);
                        let parent_on = eff_vis[r];
                        if item.id.is_some() {
                            let cbox = Area::new(x, y + (ROW - 14.0) / 2.0, 14.0, 14.0);
                            if item.visible {
                                let fill = if item.locked || !parent_on { DIM } else { ACCENT };
                                p.rect(cbox, 3.5, fill, if parent_on { 0.95 } else { 0.55 });
                                p.check(cbox, EDGE);
                            } else {
                                p.rect(cbox, 3.5, CANVAS, 1.0);
                                p.stroke_rect(cbox, 3.5, 1.3, DIM, if parent_on { 0.85 } else { 0.45 });
                            }
                            let t = self.fonts.elide(&item.name, 12.8, (w - x - 34.0).max(20.0));
                            let col = if !item.visible || !parent_on { DIM } else if item.level == 0 { TEXT } else { [0xcf, 0xce, 0xca] };
                            p.text(&t, x + 21.0, y + ROW / 2.0 + 4.3, 12.8, col);
                        } else {
                            let t = self.fonts.elide(&item.name, 12.2, (w - x - 16.0).max(20.0));
                            p.text_styled(Style::Bold, &t, x, y + ROW / 2.0 + 4.2, 12.2, DIM);
                        }
                    }
                }
            } else if let Some(md) = &self.md {
                let headings: Vec<(u8, &str)> = md
                    .blocks
                    .iter()
                    .filter_map(|b| match b {
                        Block::Heading { level, plain, .. } => Some((*level, plain.as_str())),
                        _ => None,
                    })
                    .collect();
                for (r, &(lvl, title)) in headings.iter().enumerate().skip(first) {
                    let y = list_top + r as f32 * ROW - self.side_scroll;
                    if y > h {
                        break;
                    }
                    let is_active = look.active_md_heading == Some(r);
                    if is_active {
                        p.rect(Area::new(6.0, y, w - 12.0, ROW), 6.0, RAISED, 0.72);
                        p.rect(Area::new(6.0, y + 5.0, 2.5, ROW - 10.0), 1.5, ACCENT, 1.0);
                    } else if look.hover == Some(r) {
                        p.rect(Area::new(6.0, y, w - 12.0, ROW), 6.0, RAISED, 1.0);
                    }
                    let x = 14.0 + indent(lvl.saturating_sub(1) as usize);
                    let t = self.fonts.elide(title, 13.0, (w - x - 18.0).max(20.0));
                    let col = if is_active {
                        ACCENT
                    } else if lvl <= 1 {
                        TEXT
                    } else {
                        [0xc9, 0xc8, 0xc6]
                    };
                    p.text_styled(if is_active { Style::Bold } else { Style::Regular }, &t, x, y + ROW / 2.0 + 4.5, 13.0, col);
                }
            } else if let Some(b) = &self.book {
                if !b.djvu_outline.is_empty() {
                    for (r, item) in b.djvu_outline.iter().enumerate().skip(first) {
                        let y = list_top + r as f32 * ROW - self.side_scroll;
                        if y > h {
                            break;
                        }
                        if look.hover == Some(r) {
                            p.rect(Area::new(6.0, y, w - 12.0, ROW), 6.0, RAISED, 1.0);
                        }
                        let x = 14.0 + indent(item.level);
                        let t = self.fonts.elide(&item.title, 13.0, (w - x - 18.0).max(20.0));
                        p.text(&t, x, y + ROW / 2.0 + 4.5, 13.0, if item.level == 0 { TEXT } else { [0xc9, 0xc8, 0xc6] });
                    }
                } else {
                    for (r, &i) in self.rows().iter().enumerate().skip(first) {
                        let y = list_top + r as f32 * ROW - self.side_scroll;
                        if y > h {
                            break;
                        }
                        let item = &b.outline[i];
                        if look.hover == Some(r) {
                            p.rect(Area::new(6.0, y, w - 12.0, ROW), 6.0, RAISED, 1.0);
                        }
                        let x = 10.0 + indent(item.level);
                        if item.parent {
                            p.icon(if b.open.contains(&i) { Icon::Down } else { Icon::Right }, Area::new(x, y, 18.0, ROW), DIM);
                        }
                        let t = self.fonts.elide(&item.title, 13.0, w - x - 34.0);
                        p.text(&t, x + 20.0, y + ROW / 2.0 + 4.5, 13.0, if item.level == 0 { TEXT } else { [0xc9, 0xc8, 0xc6] });
                    }
                }
            }
            p.rect(Area::new(w - 1.0, top, 1.0, h - top), 0.0, EDGE, 1.0);
            let pix = p.pix;
            self.side_cache = Some((look, pix));
        }
        f.over(&self.side_cache.as_ref().unwrap().1, 0, (top * self.k).round() as i32);
    }

    fn draw_side_pages(&mut self, f: &mut Frame, w: f32, top: f32, h: f32, tabs: &[(SideTab, &'static str)]) {
        let page_btns = self.page_action_buttons();
        let hover_act = self.pointer.and_then(|(x, y)| self.page_action_at(x, y));
        let hover_row = self.pointer.and_then(|(x, y)| self.row_at(x, y));
        let drag_state = match &self.drag {
            Drag::Thumb { pages, moved: true, drop_slot, .. } => Some((pages.clone(), *drop_slot)),
            _ => None,
        };
        let ext_drop_slot = self
            .hovered_file
            .as_ref()
            .filter(|p| !is_markdown(p))
            .and_then(|_| self.pointer.filter(|&(x, _)| x < w).map(|(_, y)| self.thumb_drop_slot(y)));

        let Some(b) = &self.book else { return };
        let k = self.k;
        let cur_page = b.active_view().current();
        let (max_w, max_h, mw_px, mh_px) = thumb_box(w, k);

        let all = Area::new(0.0, top, w, h - top);
        let mut p = Painter::new(all, k, self.fonts);
        p.rect(all, 0.0, BAR, 1.0);

        let mut cur_y = top;
        if tabs.len() > 1 {
            cur_y += SIDE_TABS;
        }
        let hdr_top = cur_y;
        cur_y += PAGE_HDR;
        let list_top = cur_y + 6.0;
        let first = (self.side_scroll / THUMB_ROW).floor().max(0.0) as usize;
        let mut blits: Vec<(Arc<Thumb>, [i32; 4])> = Vec::new();
        let multi_sel = b.selected.len() > 1;

        for page in first..b.view.count {
            let slot_y = list_top + page as f32 * THUMB_ROW - self.side_scroll;
            if slot_y > h {
                break;
            }
            if slot_y + THUMB_ROW < cur_y {
                continue;
            }
            let active = page == cur_page;
            let selected = b.selected.contains(&page);
            let being_dragged = drag_state.as_ref().is_some_and(|(pgs, _)| pgs.contains(&page));
            if selected && multi_sel {
                p.rect(Area::new(10.0, slot_y + 3.0, w - 20.0, THUMB_ROW - 6.0), 8.0, ACCENT, 0.14);
            } else if hover_row == Some(page) && drag_state.is_none() {
                p.rect(Area::new(10.0, slot_y + 3.0, w - 20.0, THUMB_ROW - 6.0), 8.0, RAISED, 0.85);
            }
            let thumb = b.pool.thumb(page, mw_px, mh_px);
            let (pw, ph) = match &thumb {
                Some(t) if !t.px.is_empty() => (t.w as f32 / k, t.h as f32 / k),
                _ => {
                    let (sw, sh) = b.view.page_size(page);
                    let ratio = (max_w / sw.max(1) as f32).min(max_h / sh.max(1) as f32);
                    ((sw as f32 * ratio).clamp(24.0, max_w), (sh as f32 * ratio).clamp(24.0, max_h))
                }
            };
            let card_x = ((w - pw) * 0.5).round();
            let card_y = (slot_y + 10.0 + (max_h - ph) * 0.5).round();
            if active || selected {
                p.rect(Area::new(card_x - 3.0, card_y - 3.0, pw + 6.0, ph + 6.0), 3.5, ACCENT, if active { 1.0 } else { 0.72 });
            } else {
                p.rect(Area::new(card_x - 1.0, card_y - 1.0, pw + 2.0, ph + 2.0), 1.5, EDGE, 0.9);
            }
            p.rect(Area::new(card_x, card_y, pw, ph), 0.0, if being_dragged { [0xbd, 0xbd, 0xba] } else { [0xf8, 0xf8, 0xf6] }, 1.0);
            if let Some(t) = thumb.filter(|t| !t.px.is_empty() && !being_dragged) {
                let dst = [
                    (card_x * k).round() as i32,
                    (card_y * k).round() as i32,
                    (pw * k).round().max(1.0) as i32,
                    (ph * k).round().max(1.0) as i32,
                ];
                blits.push((t, dst));
            }
            let lbl = (page + 1).to_string();
            let lw = self.fonts.width(&lbl, 11.8);
            p.text(&lbl, (w - lw) * 0.5, slot_y + 10.0 + max_h + 19.0, 11.8, if active || selected { ACCENT } else { DIM });
        }

        // Crisp amber insertion bar when dragging thumbnails or hovering an external PDF file
        let drop_slot = drag_state
            .as_ref()
            .filter(|_| self.pointer.is_some_and(|(x, _)| x < w + 24.0))
            .map(|(_, slot)| *slot)
            .or(ext_drop_slot);
        if let Some(slot) = drop_slot {
            let line_y = (list_top + slot as f32 * THUMB_ROW - self.side_scroll).clamp(cur_y + 2.0, h - 4.0);
            p.rect(Area::new(14.0, line_y - 1.5, w - 28.0, 3.0), 1.5, ACCENT, 1.0);
            p.rect(Area::new(11.0, line_y - 4.0, 8.0, 8.0), 4.0, ACCENT, 1.0);
            p.rect(Area::new(w - 19.0, line_y - 4.0, 8.0, 8.0), 4.0, ACCENT, 1.0);
        }

        // Paint top tab strip + compact Page Organizer toolbar over any scrolled card peeking up
        p.rect(Area::new(0.0, top, w, cur_y - top), 0.0, BAR, 1.0);
        if tabs.len() > 1 {
            draw_side_tab_strip(&mut p, w, top, SideTab::Pages, tabs);
        }
        let can_del = b.view.count > 1 && b.selected.len() < b.view.count;
        for &(act, a) in &page_btns {
            if hover_act == Some(act) {
                p.rect(a, 6.0, RAISED, 1.0);
            }
            let (icon, col) = match act {
                PageAction::RotateLeft => (Icon::RotateLeft, TEXT),
                PageAction::RotateRight => (Icon::RotateRight, TEXT),
                PageAction::Duplicate => (Icon::Duplicate, TEXT),
                PageAction::Delete => (Icon::Trash, if can_del { TEXT } else { [0x58, 0x59, 0x60] }),
                PageAction::Insert => (Icon::Insert, ACCENT),
                PageAction::Split => (Icon::Split, TEXT),
            };
            p.icon(icon, a, col);
        }
        p.rect(Area::new(0.0, hdr_top + PAGE_HDR - 1.0, w - 1.0, 1.0), 0.0, EDGE, 0.8);

        // Subtle scrollbar indicator when the page list overflows vertically
        let view_h = (h - list_top).max(1.0);
        let total_h = b.view.count as f32 * THUMB_ROW + 12.0;
        if total_h > view_h + 1.0 {
            let track = (view_h - 8.0).max(1.0);
            let th = (track * view_h / total_h).clamp(24.0f32.min(track), track);
            let frac = (self.side_scroll / (total_h - view_h).max(1.0)).clamp(0.0, 1.0);
            p.rect(Area::new(w - 6.0, list_top + 4.0 + (track - th) * frac, 3.5, th), 2.0, DIM, 0.45);
        }

        p.rect(Area::new(w - 1.0, top, 1.0, h - top), 0.0, EDGE, 1.0);
        f.over(&p.pix, 0, (top * k).round() as i32);

        // Blit rendered thumbnail bitmaps directly onto the framebuffer, clipped below toolbar.
        let clip_top = (cur_y * k).round() as i32;
        let clip_w = ((w - 1.0) * k).round().max(0.0) as i32;
        let clip_h = ((h * k).round() as i32 - clip_top).max(0);
        let clip = [0, clip_top, clip_w, clip_h];
        for (thumb, dst) in blits {
            blit_thumb(f, &thumb, dst, clip);
        }
    }

    fn split_modal_areas(&self) -> (Area, [(SplitKind, Area); 3], Area, Area) {
        let (w, h) = self.logical();
        let cw = (w - 32.0).clamp(280.0, 440.0);
        let ch = 224.0;
        let card = Area::new((w - cw) * 0.5, (h - ch) * 0.5, cw, ch);
        let tw = (cw - 48.0 - 8.0) / 3.0;
        let ty = card.y + 54.0;
        let tabs = [
            (SplitKind::Range, Area::new(card.x + 24.0, ty, tw, 30.0)),
            (SplitKind::Burst, Area::new(card.x + 24.0 + tw + 4.0, ty, tw, 30.0)),
            (SplitKind::Chapters, Area::new(card.x + 24.0 + (tw + 4.0) * 2.0, ty, tw, 30.0)),
        ];
        let export_btn = Area::new(card.x + card.w - 24.0 - 96.0, card.y + card.h - 48.0, 96.0, 32.0);
        let cancel_btn = Area::new(export_btn.x - 84.0, card.y + card.h - 48.0, 76.0, 32.0);
        (card, tabs, cancel_btn, export_btn)
    }

    fn draw_panels(&mut self, f: &mut Frame, now: Instant) {
        let (w, h) = self.logical();
        if let Some((path, since)) = self.opening.clone() {
            let until = since + Duration::from_millis(250);
            if now < until && !self.eager {
                self.wait(until);
            } else {
                let t = self.fonts.elide(&format!("Opening {}…", name(&path)), 14.0, w - 80.0);
                let cw = self.fonts.width(&t, 14.0) + 40.0;
                self.card(f, Area::new((w - cw) / 2.0, h / 2.0 - 22.0, cw, 44.0), |p, a| p.label(&t, a, 14.0, TEXT));
            }
            return;
        }
        match self.mode.clone() {
            Mode::Split { kind, range, error } => {
                let (card, tabs, cancel_btn, export_btn) = self.split_modal_areas();
                let count = self.book.as_ref().map_or(0, |b| b.pages.len());
                let ch_count = self.book.as_ref().and_then(|b| b.doc.as_ref()).map_or(0, |d| split_by_outline(d).len());
                self.card(f, card, |p, a| {
                    p.text("Extract & Split PDF", a.x + 24.0, a.y + 36.0, 15.0, TEXT);
                    for (k, ta) in tabs {
                        let active = k == kind;
                        p.rect(ta, 6.0, if active { ACCENT } else { BAR }, if active { 0.95 } else { 1.0 });
                        let lbl = match k {
                            SplitKind::Range => "Range",
                            SplitKind::Burst => "Burst All",
                            SplitKind::Chapters => "Chapters",
                        };
                        p.label(lbl, ta, 12.2, if active { EDGE } else { DIM });
                    }
                    let y_body = a.y + 102.0;
                    match kind {
                        SplitKind::Range => {
                            let r = Area::new(a.x + 24.0, y_body, a.w - 48.0, 38.0);
                            p.rect(r, 7.0, ACCENT, 1.0);
                            p.rect(Area::new(r.x + 1.5, r.y + 1.5, r.w - 3.0, r.h - 3.0), 5.5, CANVAS, 1.0);
                            let ty = r.y + r.h * 0.5 + 4.8;
                            let end = if range.is_empty() {
                                p.text(&format!("e.g. 1-3, 7, 10-{count}  (or odd / even)"), r.x + 12.0, ty, 13.0, DIM);
                                r.x + 11.0
                            } else {
                                p.text(&range, r.x + 12.0, ty, 13.5, TEXT)
                            };
                            p.rect(Area::new(end + 1.5, r.y + 8.0, 1.5, r.h - 16.0), 0.0, ACCENT, 1.0);
                            let note = error.as_deref().unwrap_or("1-based ranges, comma-separated. Enter to export.");
                            p.text(note, a.x + 24.0, y_body + 56.0, 12.0, if error.is_some() { ALERT } else { DIM });
                        }
                        SplitKind::Burst => {
                            p.text(&format!("Export all {count} pages as individual PDF files"), a.x + 24.0, y_body + 20.0, 13.5, TEXT);
                            p.text("You’ll pick a destination folder next.", a.x + 24.0, y_body + 44.0, 12.2, DIM);
                        }
                        SplitKind::Chapters => {
                            if ch_count > 0 {
                                p.text(&format!("Split into {ch_count} PDFs by top-level outline chapters"), a.x + 24.0, y_body + 20.0, 13.5, TEXT);
                                p.text("You’ll pick a destination folder next.", a.x + 24.0, y_body + 44.0, 12.2, DIM);
                            } else {
                                p.text("This PDF has no outline chapters.", a.x + 24.0, y_body + 20.0, 13.5, ALERT);
                                p.text("Switch to Range or Burst All instead.", a.x + 24.0, y_body + 44.0, 12.2, DIM);
                            }
                        }
                    }
                    p.rect(cancel_btn, 6.0, BAR, 1.0);
                    p.label("Cancel", cancel_btn, 12.8, DIM);
                    p.rect(export_btn, 6.0, ACCENT, 0.95);
                    p.label("Export…", export_btn, 12.8, EDGE);
                });
            }
            Mode::Password { path, text, wrong } => {
                let cw = (w - 32.0).min(400.0);
                let a = Area::new((w - cw) / 2.0, (h - 170.0) / 2.0, cw, 170.0);
                self.card(f, a, |p, a| {
                    let t = p.fonts.elide(&format!("{} is locked", name(&path)), 15.0, a.w - 48.0);
                    p.text(&t, a.x + 24.0, a.y + 38.0, 15.0, TEXT);
                    let (t, c) = if wrong { ("That password doesn’t open it. Try again.", ALERT) } else { ("Type its password and press Enter.", DIM) };
                    p.text(t, a.x + 24.0, a.y + 62.0, 13.0, c);
                    let r = Area::new(a.x + 24.0, a.y + 84.0, a.w - 48.0, 40.0);
                    p.rect(r, 7.0, ACCENT, 1.0);
                    p.rect(Area::new(r.x + 1.5, r.y + 1.5, r.w - 3.0, r.h - 3.0), 5.5, CANVAS, 1.0);
                    let shown = text.chars().count().min(((r.w - 30.0) / 11.0) as usize);
                    for i in 0..shown {
                        p.rect(Area::new(r.x + 14.0 + i as f32 * 11.0, r.y + 16.5, 7.0, 7.0), 3.5, TEXT, 1.0);
                    }
                    p.rect(Area::new(r.x + 14.0 + shown as f32 * 11.0, r.y + 11.0, 1.5, 18.0), 0.0, ACCENT, 1.0);
                    p.text("Esc to cancel", a.x + 24.0, a.y + 150.0, 12.0, DIM);
                });
            }
            Mode::Message { title, text } if self.book.is_some() || self.md.is_some() => {
                let (t, u) = (self.fonts.elide(&title, 15.0, w - 96.0), self.fonts.elide(&text, 13.0, w - 96.0));
                let cw = self.fonts.width(&t, 15.0).max(self.fonts.width(&u, 13.0)) + 48.0;
                self.card(f, Area::new((w - cw) / 2.0, h / 2.0 - 45.0, cw, 90.0), |p, a| {
                    p.text(&t, a.x + 24.0, a.y + 38.0, 15.0, TEXT);
                    p.text(&u, a.x + 24.0, a.y + 63.0, 13.0, DIM);
                });
            }
            _ if self.book.is_none() && self.md.is_none() => self.draw_start(f),
            _ => {
                if let Some((x, y)) = self.pointer.filter(|_| self.drag == Drag::None) {
                    if x >= self.side() && !(self.header_shown() && y < HEADER) {
                        let uri = if self.book.is_some() {
                            // Marks may have something to say, links or not.
                            let said = self.djvu_area_at(x, y).filter(|a| !matches!(&a.2.areas[a.1].shape, Shape::Text(_)));
                            let said = said.map(|a| a.2.areas[a.1].comment.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty());
                            let uri = self.link_at(x, y).and_then(|t| if let Target::Uri(u) = t { Some(u) } else { None });
                            match (said, uri) {
                                (Some(s), Some(u)) => Some(format!("{s} — {u}")),
                                (s, u) => s.or(u),
                            }
                        } else if let Some(r) = self.md_panes().1.filter(|r| r.has(x, y)) {
                            let fonts = self.fonts;
                            self.md.as_mut().and_then(|md| {
                                let doc_y = (y - r.y) + md.read_scroll;
                                md.ensure_layout(fonts, r.w).link_at(x - r.x, doc_y).map(str::to_string)
                            })
                        } else {
                            None
                        };
                        if let Some(u) = uri {
                            let t = self.fonts.elide(&u, 12.5, (w - self.side()) * 0.7);
                            let cw = self.fonts.width(&t, 12.5) + 20.0;
                            let bot = if self.md.as_ref().is_some_and(|m| m.view != MdView::Read) { STATUS_BAR } else { 0.0 };
                            let side = if y > h - 60.0 - bot && x < self.side() + cw + 20.0 { w - cw - 8.0 } else { self.side() + 8.0 };
                            self.card(f, Area::new(side, h - 36.0 - bot, cw, 28.0), |p, a| p.label(&t, a, 12.5, TEXT));
                        }
                    }
                }
            }
        }
        // Floating badge while dragging page thumbnails or hovering an external PDF to insert
        if let (Drag::Thumb { pages, moved: true, .. }, Some((x, y))) = (&self.drag, self.pointer) {
            let label = if x > self.side() + 24.0 {
                format!("Drag to another Corpeti window ({} {})", pages.len(), if pages.len() == 1 { "page" } else { "pages" })
            } else if pages.len() == 1 {
                format!("Move Page {}", pages[0] + 1)
            } else {
                format!("Move {} pages", pages.len())
            };
            let cw = self.fonts.width(&label, 12.5) + 22.0;
            let gx = (x + 14.0).clamp(6.0, (w - cw - 6.0).max(6.0));
            let gy = (y - 14.0).clamp(HEADER + 6.0, (h - 36.0).max(HEADER + 6.0));
            self.card(f, Area::new(gx, gy, cw, 28.0), |p, a| p.label(&label, a, 12.5, ACCENT));
        } else if let (Some(hp), Some((x, y))) = (self.hovered_file.as_ref().filter(|p| !is_markdown(p)), self.pointer) {
            if self.book.is_some() && self.sidebar && self.active_side_tab() == SideTab::Pages && x < self.side() {
                let label = format!("Drop to insert {}", name(hp));
                let cw = self.fonts.width(&label, 12.5) + 22.0;
                let gx = (x + 12.0).clamp(6.0, (w - cw - 6.0).max(6.0));
                let gy = (y - 14.0).clamp(HEADER + 6.0, (h - 36.0).max(HEADER + 6.0));
                self.card(f, Area::new(gx, gy, cw, 28.0), |p, a| p.label(&label, a, 12.5, ACCENT));
            }
        }
        // Floating Cross-Reference Hover Preview card for internal PDF links
        self.draw_xref_preview(f, now);
        // Interactive Annotation overlays: Note popups, Choice dropdown, Floating Toolbar & Signature Pad modal
        self.draw_annot_overlays(f);
        // Interactive Diff & Redact sub-bars + Corpeti Document Studio modal
        self.draw_tools_overlays(f);
        // Calm bottom-center auto-fading toast (lifted cleanly above Diff Overlay legend pill)
        if let Some((msg, until)) = self.toast.clone() {
            if now < until {
                self.wait(until);
                let cw = (self.fonts.width(&msg, 12.8) + 28.0).min((w - 32.0).max(120.0));
                let tx = self.side() + ((w - self.side()) - cw) * 0.5;
                let ty = if self.diff.is_some() { h - 82.0 } else { h - 46.0 };
                self.card(f, Area::new(tx.max(8.0), ty, cw, 32.0), |p, a| p.label(&msg, a, 12.8, TEXT));
            } else {
                self.toast = None;
            }
        }
    }

    fn draw_start(&mut self, f: &mut Frame) {
        let (w, h) = self.logical();
        let (open, new_md, rows) = self.start_rows();
        let over = |a: &Area| self.pointer.is_some_and(|(x, y)| a.has(x, y));
        let mut p = Painter::new(Area::new(0.0, HEADER, w, h - HEADER), self.k, self.fonts);
        if let Mode::Message { title, text } = &self.mode {
            for (s, size, y, c) in [(title, 16.0, open.y - 62.0, TEXT), (text, 13.5, open.y - 34.0, DIM)] {
                let t = self.fonts.elide(s, size, w - 48.0);
                p.text(&t, (w - self.fonts.width(&t, size)) / 2.0, y, size, c);
            }
        }
        p.rect(open, 9.0, ACCENT, if over(&open) { 1.0 } else { 0.92 });
        p.label("Open File", open, 14.0, EDGE);
        p.rect(new_md, 9.0, if over(&new_md) { RAISED } else { BAR }, 1.0);
        p.stroke_rect(new_md, 9.0, 1.0, RAISED, 1.0);
        p.label("New Markdown", new_md, 14.0, TEXT);
        if let Some((first, _)) = rows.first() {
            p.text("Recent", first.x + 12.0, first.y - 12.0, 12.5, DIM);
        }
        for (a, s) in &rows {
            if over(a) {
                p.rect(*a, 8.0, BAR, 1.0);
            }
            let is_djvu = djvu::is_djvu_file(&s.path);
            let badge_w = if is_markdown(&s.path) { 30.0 } else if is_djvu { 40.0 } else { 0.0 };
            let t = self.fonts.elide(&name(&s.path), 14.0, a.w - 24.0 - badge_w);
            p.text(&t, a.x + 12.0, a.y + 19.0, 14.0, TEXT);
            if is_markdown(&s.path) {
                let pill = Area::new(a.x + a.w - 38.0, a.y + 8.0, 26.0, 16.0);
                p.rect(pill, 4.0, RAISED, 1.0);
                p.label("MD", pill, 10.0, ACCENT);
            } else if is_djvu {
                let pill = Area::new(a.x + a.w - 48.0, a.y + 8.0, 36.0, 16.0);
                p.rect(pill, 4.0, RAISED, 1.0);
                p.label("DJVU", pill, 9.8, ACCENT);
            }
            let dir = s.path.parent().map_or(String::new(), |d| d.display().to_string());
            let dir = match platform::home() {
                Some(home) if dir.starts_with(&home) => format!("~{}", &dir[home.len()..]),
                _ => dir,
            };
            let t = self.fonts.elide(&dir, 12.0, a.w - 24.0);
            p.text(&t, a.x + 12.0, a.y + 35.5, 12.0, DIM);
        }
        f.over(&p.pix, 0, (HEADER * self.k).round() as i32);
    }

    // ----------------------------------- Annotations, Forms, Signing & Xref Preview

    /// Map a logical window point `(x, y)` onto a visible PDF page in either primary or split pane.
    fn pdf_hit_page(&self, x: f32, y: f32) -> Option<(usize, Placed, corpeti_core::geom::Rect, i32, [i32; 4], (f64, f64))> {
        let (left_a, right_a) = self.book_panes();
        let b = self.book.as_ref()?;
        let (pane, vis) = match right_a {
            Some(ra) if (x * self.k) as i32 >= ra[0] => (ra, b.split_view.as_ref().unwrap_or(&b.view).visible()),
            _ => (left_a, b.view.visible()),
        };
        let (px, py) = ((x * self.k) as i32 - pane[0], (y * self.k) as i32 - pane[1]);
        if px < 0 || py < 0 || px >= pane[2] || py >= pane[3] {
            return None;
        }
        let placed = vis.into_iter().find(|p| px >= p.x && py >= p.y && px < p.x + p.w && py < p.y + p.h)?;
        let (crop_box, rot) = b.pages.get(placed.page)?.page_box_and_rot()?;
        let pt = annot_ui::screen_to_page_pt(&placed, crop_box, rot, pane, self.k, x, y);
        Some((placed.page, placed, crop_box, rot, pane, pt))
    }

    fn pdf_page_screen_info(&self, target_page: usize) -> Option<(Placed, corpeti_core::geom::Rect, i32, [i32; 4])> {
        let (left_a, right_a) = self.book_panes();
        let b = self.book.as_ref()?;
        let mut candidates: Vec<([i32; 4], Vec<Placed>)> = Vec::with_capacity(2);
        if b.split_active {
            if let (Some(ra), Some(sv)) = (right_a, &b.split_view) {
                candidates.push((ra, sv.visible()));
            }
            candidates.push((left_a, b.view.visible()));
        } else {
            candidates.push((left_a, b.view.visible()));
            if let (Some(ra), Some(sv)) = (right_a, &b.split_view) {
                candidates.push((ra, sv.visible()));
            }
        }
        for (pane, vis) in candidates {
            if let Some(placed) = vis.into_iter().find(|p| p.page == target_page) {
                let (crop_box, rot) = b.pages.get(placed.page)?.page_box_and_rot()?;
                return Some((placed, crop_box, rot, pane));
            }
        }
        None
    }

    /// Apply Highlight / Underline / StrikeOut directly onto the currently selected PDF/DjVu text.
    /// Returns `true` if text was selected and marked up.
    fn apply_selection_markup(&mut self, tool: AnnotTool) -> bool {
        let Some((from, to)) = self.selected() else { return false };
        let Some(b) = &mut self.book else { return false };
        let color = b.annot.color();
        let mut created_any = false;
        let mut last_created = None;
        b.annot.push_undo();
        for page in from.0..=to.0 {
            let (Some(ptxt), Some((crop_box, rot))) =
                (b.pool.text(page), b.pages.get(page).and_then(|e| e.page_box_and_rot()))
            else {
                continue;
            };
            let a = if page == from.0 { from.1 } else { 0 };
            let z = if page == to.0 { to.1.min(ptxt.chars.len()) } else { ptxt.chars.len() };
            if a >= z {
                continue;
            }
            let boxes = ptxt.boxes(a..z);
            let quads = annot_ui::text_boxes_to_quads(&boxes, crop_box, rot);
            if quads.is_empty() {
                continue;
            }
            let ann = match tool {
                AnnotTool::Underline => Annotation::Underline { quads, color, note: String::new() },
                AnnotTool::StrikeOut => Annotation::StrikeOut { quads, color, note: String::new() },
                _ => Annotation::Highlight { quads, color, opacity: 0.42, note: String::new() },
            };
            let list = b.annot.per_page.entry(page).or_default();
            let idx = list.len();
            list.push(ann);
            last_created = Some((page, idx));
            created_any = true;
        }
        if created_any {
            b.select = None;
            b.annot.selected = last_created;
            b.annot.tool = AnnotTool::Select;
            b.dirty = true;
            self.bar_cache = None;
            let msg = match tool {
                AnnotTool::Underline => "Underlined selection",
                AnnotTool::StrikeOut => "Struck out selection",
                _ => "Highlighted selection — click it anytime to attach a note",
            };
            self.show_toast(msg);
            true
        } else {
            let _ = b.annot.undo.pop();
            false
        }
    }

    fn annot_toolbar_click(&mut self, hit: ToolbarHit) {
        let mut toast: Option<String> = None;
        let mut closed_bar = false;
        // Selection-first Highlight / Underline / StrikeOut
        if let ToolbarHit::Tool(t @ (AnnotTool::Highlight | AnnotTool::Underline | AnnotTool::StrikeOut)) = hit {
            if self.apply_selection_markup(t) {
                return;
            }
        }
        if let Some(b) = &mut self.book {
            b.annot.commit_note_edit();
            b.annot.commit_form_edit();
            match hit {
                ToolbarHit::Tool(t) => {
                    b.annot.tool = t;
                    b.annot.placing_sig = None;
                    if t == AnnotTool::Sign {
                        b.annot.ensure_sigs_loaded();
                        b.annot.sign_pad = Some(SignPadState::default());
                    } else if matches!(t, AnnotTool::Highlight | AnnotTool::Underline | AnnotTool::StrikeOut) {
                        toast = Some("Select text first, then click icon — or drag across text".into());
                    } else {
                        toast = Some(t.tip().to_string());
                    }
                }
                ToolbarHit::Color(ci) => {
                    b.annot.color_idx = ci;
                }
                ToolbarHit::Delete => {
                    if b.annot.delete_selected() {
                        b.dirty = b.annot.has_changes() || !b.undo.is_empty();
                        toast = Some("Deleted annotation".into());
                    }
                }
                ToolbarHit::Undo => {
                    if b.annot.undo() {
                        b.dirty = b.annot.has_changes() || !b.undo.is_empty();
                        toast = Some("Undone".into());
                    }
                }
                ToolbarHit::Close => {
                    b.annot.open = false;
                    b.annot.tool = AnnotTool::Select;
                    b.annot.placing_sig = None;
                    b.annot.selected = None;
                    closed_bar = true;
                }
            }
        }
        self.bar_cache = None;
        if closed_bar {
            self.side_cache = None;
            self.layout();
        }
        if let Some(m) = toast {
            self.show_toast(m);
        }
    }

    fn active_freetext_area(&self) -> Option<(usize, usize, Area)> {
        let (page, idx) = self.book.as_ref()?.annot.active_freetext_target()?;
        let rect = match self.book.as_ref()?.annot.per_page.get(&page)?.get(idx)? {
            Annotation::FreeText { rect, .. } => *rect,
            _ => return None,
        };
        let (placed, crop, rot, pane) = self.pdf_page_screen_info(page)?;
        Some((page, idx, annot_ui::page_rect_to_area(&placed, crop, rot, pane, self.k, rect)))
    }

    fn text_ctx_hit_at(&self, x: f32, y: f32) -> Option<TextCtxHit> {
        if self.book.as_ref().is_some_and(|b| b.annot.sign_pad.is_some()) {
            return None;
        }
        if matches!(self.drag, Drag::Annot) {
            return None;
        }
        let (_, _, area) = self.active_freetext_area()?;
        let (w, h) = self.logical();
        annot_ui::text_ctx_hit(area, self.header(), w, h, x, y)
    }

    fn try_click_text_ctx_menu(&mut self, x: f32, y: f32) -> bool {
        let Some((page, idx, area)) = self.active_freetext_area() else { return false };
        let (w, h) = self.logical();
        let Some(hit) = annot_ui::text_ctx_hit(area, self.header(), w, h, x, y) else { return false };
        if let Some(b) = &mut self.book {
            b.annot.push_undo();
            if let Some(Annotation::FreeText { font, font_size, color, bg_color, .. }) =
                b.annot.per_page.get_mut(&page).and_then(|l| l.get_mut(idx))
            {
                match hit {
                    TextCtxHit::Font(f) => {
                        *font = f;
                        b.annot.text_font = f;
                    }
                    TextCtxHit::SizeDown => {
                        *font_size = (*font_size - 2.0).clamp(8.0, 48.0);
                        b.annot.text_size = *font_size;
                    }
                    TextCtxHit::SizeUp => {
                        *font_size = (*font_size + 2.0).clamp(8.0, 48.0);
                        b.annot.text_size = *font_size;
                    }
                    TextCtxHit::TextColor(i) => {
                        let c = TEXT_COLORS[i.min(TEXT_COLORS.len() - 1)].0;
                        *color = c;
                        b.annot.text_color = c;
                    }
                    TextCtxHit::BgColor(i) => {
                        let bg = TEXT_BG_COLORS[i.min(TEXT_BG_COLORS.len() - 1)].0;
                        *bg_color = bg;
                        b.annot.text_bg = bg;
                    }
                }
                b.dirty = true;
            }
        }
        self.bar_cache = None;
        true
    }

    fn choose_signature_file(&self) {
        let tell = self.tell.clone();
        std::thread::spawn(move || {
            if let Some(path) = platform::choose_one(Pick::Open, "Import Signature Image", &["Signature images (PNG, SVG) | *.png *.PNG *.svg *.SVG", "All files | *"], None, None) {
                tell(Event::SigFileChosen(path));
            }
        });
    }

    fn sign_pad_press(&mut self, x: f32, y: f32) {
        let (w, h) = self.logical();
        let (card, canvas, _) = annot_ui::sign_pad_layout(w, h);
        let saved_len = self.book.as_ref().map_or(0, |b| b.annot.saved_sigs.len());
        if !card.has(x, y) {
            if let Some(b) = &mut self.book {
                b.annot.sign_pad = None;
                b.annot.tool = AnnotTool::Select;
            }
            return;
        }
        let Some(hit) = annot_ui::sign_pad_hit(w, h, x, y, saved_len) else { return };
        match hit {
            SignPadHit::Canvas => {
                if let Some(b) = &mut self.book {
                    if let Some(pad) = &mut b.annot.sign_pad {
                        let nx = ((x - canvas.x) / canvas.w.max(1.0)).clamp(0.0, 1.0) as f64;
                        let ny = ((y - canvas.y) / canvas.h.max(1.0)).clamp(0.0, 1.0) as f64;
                        pad.imported = None;
                        pad.selected_saved = None;
                        pad.strokes.push(vec![(nx, ny)]);
                        pad.drawing = true;
                        self.drag = Drag::SignPad;
                    }
                }
            }
            SignPadHit::Color(ci) => {
                if let Some(b) = &mut self.book {
                    if let Some(pad) = &mut b.annot.sign_pad {
                        pad.color_idx = ci;
                    }
                }
            }
            SignPadHit::Clear => {
                if let Some(b) = &mut self.book {
                    if let Some(pad) = &mut b.annot.sign_pad {
                        pad.strokes.clear();
                        pad.imported = None;
                        pad.selected_saved = None;
                    }
                }
            }
            SignPadHit::Import => self.choose_signature_file(),
            SignPadHit::FlattenToggle => {
                if let Some(b) = &mut self.book {
                    if let Some(pad) = &mut b.annot.sign_pad {
                        pad.flatten = !pad.flatten;
                    }
                }
            }
            SignPadHit::SavedSlot(i) => {
                if let Some(b) = &mut self.book {
                    let picked = b.annot.saved_sigs.get(i).cloned();
                    if let (Some(sig), Some(pad)) = (picked, &mut b.annot.sign_pad) {
                        pad.selected_saved = Some(i);
                        pad.strokes = sig.strokes;
                        pad.imported = sig.image_rgba.and_then(|(iw, ih, rgba)| {
                            Some((iw, ih, rgba, sig.pixmap?))
                        });
                    }
                }
            }
            SignPadHit::DeleteSaved(i) => {
                if let Some(b) = &mut self.book {
                    if i < b.annot.saved_sigs.len() {
                        let removed = b.annot.saved_sigs.remove(i);
                        annot_ui::delete_saved_signature(&removed);
                        if let Some(pad) = &mut b.annot.sign_pad {
                            if pad.selected_saved == Some(i) {
                                pad.selected_saved = None;
                            }
                        }
                    }
                }
            }
            SignPadHit::Cancel => {
                if let Some(b) = &mut self.book {
                    b.annot.sign_pad = None;
                    b.annot.tool = AnnotTool::Select;
                }
            }
            SignPadHit::SaveAndPlace => {
                let mut placed_msg = false;
                if let Some(b) = &mut self.book {
                    if let Some(pad) = b.annot.sign_pad.take() {
                        let flatten = pad.flatten;
                        let sig = if let Some(si) = pad.selected_saved.and_then(|i| b.annot.saved_sigs.get(i).cloned()) {
                            Some(si)
                        } else if !pad.strokes.is_empty() || pad.imported.is_some() {
                            let ts = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0, |d| d.as_millis());
                            let color = ANNOT_COLORS[pad.color_idx.min(ANNOT_COLORS.len() - 1)].0;
                            let (image_rgba, pixmap) = match pad.imported {
                                Some((iw, ih, rgba, pix)) => (Some((iw, ih, rgba)), Some(pix)),
                                None => (None, None),
                            };
                            let s = SavedSignature {
                                id: format!("sig_{ts}"),
                                strokes: pad.strokes,
                                image_rgba,
                                pixmap,
                                color,
                            };
                            annot_ui::save_signature_to_disk(&s);
                            b.annot.saved_sigs.insert(0, s.clone());
                            Some(s)
                        } else {
                            None
                        };
                        if let Some(sig) = sig {
                            b.annot.placing_sig = Some((sig, flatten));
                            placed_msg = true;
                        } else {
                            b.annot.tool = AnnotTool::Select;
                        }
                    }
                }
                if placed_msg {
                    self.show_toast("Click anywhere on the PDF to place your signature");
                }
            }
        }
    }

    fn try_click_choice_dropdown(&mut self, x: f32, y: f32) -> bool {
        let Some(ActiveFormEdit::Choice { page, annot_index, options, .. }) =
            self.book.as_ref().and_then(|b| b.annot.active_form.clone())
        else {
            return false;
        };
        let field_rect = self
            .book
            .as_ref()
            .and_then(|b| b.annot.form_fields.get(&page))
            .and_then(|fs| fs.iter().find(|f| f.annot_index == annot_index))
            .map(|f| f.rect);
        let Some((rect, (placed, crop, rot, pane))) = field_rect.zip(self.pdf_page_screen_info(page)) else {
            if let Some(b) = &mut self.book {
                b.annot.active_form = None;
            }
            return false;
        };
        let fa = annot_ui::page_rect_to_area(&placed, crop, rot, pane, self.k, rect);
        let (w, h) = self.logical();
        let menu = annot_ui::choice_dropdown_rect(fa, options.len(), w, h);
        if menu.has(x, y) {
            let idx = (((y - (menu.y + 4.0)) / 26.0).floor() as usize).min(options.len().saturating_sub(1));
            if let Some(chosen) = options.get(idx).cloned() {
                if let Some(b) = &mut self.book {
                    b.annot.push_undo();
                    b.annot.form_values.insert((page, annot_index), FormValue::Choice(chosen));
                    b.annot.active_form = None;
                    b.dirty = true;
                }
                self.bar_cache = None;
            }
            return true;
        }
        if let Some(b) = &mut self.book {
            b.annot.active_form = None;
        }
        false
    }

    fn try_annot_or_form_press(&mut self, x: f32, y: f32) -> bool {
        if self.book.as_ref().is_none_or(|b| b.pages.is_empty()) {
            return false;
        }
        // If clicking inside an active Note/Highlight-Note popup or active AcroForm text box,
        // place caret / start mouse drag-selection instead of closing the editor!
        if self.try_press_active_inline_text(x, y) {
            return true;
        }
        // Commit any open inline note/form edit first
        if let Some(b) = &mut self.book {
            b.annot.commit_note_edit();
            b.annot.commit_form_edit();
            b.annot.viewing_note = None;
        }
        let Some((page, placed, crop, rot, pane, pt)) = self.pdf_hit_page(x, y) else {
            if let Some(b) = &mut self.book {
                b.annot.selected = None;
            }
            return false;
        };

        // 1) Placing a signature on click
        if let Some((sig, flatten)) = self.book.as_mut().and_then(|b| b.annot.placing_sig.take()) {
            let (sw, sh) = (168.0, 56.0);
            let rect = corpeti_core::geom::Rect::new(pt.0 - sw * 0.5, pt.1 - sh * 0.5, pt.0 + sw * 0.5, pt.1 + sh * 0.5);
            if let Some(b) = &mut self.book {
                b.annot.push_undo();
                let list = b.annot.per_page.entry(page).or_default();
                let idx = list.len();
                list.push(Annotation::Signature {
                    rect,
                    strokes: sig.strokes,
                    image_rgba: sig.image_rgba,
                    color: sig.color,
                    stroke_width: 2.0,
                    flatten,
                });
                b.annot.selected = Some((page, idx));
                b.annot.tool = AnnotTool::Select;
                b.dirty = true;
            }
            self.bar_cache = None;
            self.show_toast(if flatten {
                "Placed signature (flattens on save) — drag to move or resize corner"
            } else {
                "Placed signature — drag to move or resize corner"
            });
            return true;
        }

        let tool = self.book.as_ref().map_or(AnnotTool::Select, |b| b.annot.tool);
        match tool {
            AnnotTool::Highlight | AnnotTool::Underline | AnnotTool::StrikeOut => {
                if let Some(b) = &mut self.book {
                    b.annot.draft = Some(AnnotDraft::TextMarkup { page, start: pt, end: pt });
                    b.annot.selected = None;
                }
                self.drag = Drag::Annot;
                return true;
            }
            AnnotTool::Note => {
                if let Some(b) = &mut self.book {
                    let color = b.annot.color();
                    b.annot.push_undo();
                    let list = b.annot.per_page.entry(page).or_default();
                    let idx = list.len();
                    list.push(Annotation::StickyNote { x: pt.0, y: pt.1, color, text: String::new() });
                    b.annot.selected = Some((page, idx));
                    b.annot.note_edit = Some(ActiveNoteEdit {
                        page,
                        index: idx,
                        buf: TextBuf::default(),
                        kind: NoteEditKind::StickyNote,
                    });
                    b.annot.tool = AnnotTool::Select;
                    b.dirty = true;
                }
                self.bar_cache = None;
                return true;
            }
            AnnotTool::FreeText => {
                if let Some(b) = &mut self.book {
                    let font = b.annot.text_font;
                    let font_size = b.annot.text_size;
                    let color = b.annot.text_color;
                    let bg_color = b.annot.text_bg;
                    b.annot.push_undo();
                    let rect = corpeti_core::geom::Rect::new(pt.0, pt.1 - 38.0, pt.0 + 220.0, pt.1 + 4.0);
                    let list = b.annot.per_page.entry(page).or_default();
                    let idx = list.len();
                    list.push(Annotation::FreeText { rect, text: String::new(), font_size, color, font, bg_color });
                    b.annot.selected = Some((page, idx));
                    b.annot.note_edit = Some(ActiveNoteEdit {
                        page,
                        index: idx,
                        buf: TextBuf::default(),
                        kind: NoteEditKind::FreeText,
                    });
                    b.annot.tool = AnnotTool::Select;
                    b.dirty = true;
                }
                self.bar_cache = None;
                return true;
            }
            AnnotTool::Ink => {
                if let Some(b) = &mut self.book {
                    b.annot.draft = Some(AnnotDraft::Ink { page, pts: vec![pt] });
                    b.annot.selected = None;
                }
                self.drag = Drag::Annot;
                return true;
            }
            AnnotTool::Arrow | AnnotTool::Rect | AnnotTool::Circle => {
                if let Some(b) = &mut self.book {
                    b.annot.draft = Some(AnnotDraft::Shape { page, from: pt, to: pt });
                    b.annot.selected = None;
                }
                self.drag = Drag::Annot;
                return true;
            }
            AnnotTool::Sign => {
                if let Some(b) = &mut self.book {
                    b.annot.ensure_sigs_loaded();
                    b.annot.sign_pad = Some(SignPadState::default());
                }
                return true;
            }
            AnnotTool::Select => {}
        }

        // 2) Select mode: check resize handle on currently selected resizable annotation
        if let Some((sp, sidx)) = self.book.as_ref().and_then(|b| b.annot.selected) {
            if sp == page {
                let resize_hit = self.book.as_ref().and_then(|b| b.annot.per_page.get(&sp)?.get(sidx)).and_then(|ann| {
                    if !matches!(
                        ann,
                        Annotation::Signature { .. }
                            | Annotation::RectShape { .. }
                            | Annotation::CircleShape { .. }
                            | Annotation::FreeText { .. }
                    ) {
                        return None;
                    }
                    let bounds = ann.bounds();
                    let a = annot_ui::page_rect_to_area(&placed, crop, rot, pane, self.k, bounds);
                    let handle = Area::new(a.x + a.w - 6.0, a.y + a.h - 6.0, 14.0, 14.0);
                    handle
                        .has(x, y)
                        .then_some(((bounds.x0, bounds.y1), (bounds.width().max(1.0), bounds.height().max(1.0))))
                });
                if let Some((anchor, orig_size)) = resize_hit {
                    if let Some(b) = &mut self.book {
                        b.annot.push_undo();
                        b.annot.draft = Some(AnnotDraft::ResizeRect { page, index: sidx, anchor, orig_size });
                    }
                    self.drag = Drag::Annot;
                    return true;
                }
            }
        }

        // 3) True geometry hit-test on user-added annotations (topmost first)
        let tol_pt = (10.0 * self.k as f64 / (placed.w.max(1) as f64 / crop.width().max(1.0))).clamp(6.0, 22.0);
        let hit_ann = self.book.as_ref().and_then(|b| {
            let list = b.annot.per_page.get(&page)?;
            list.iter()
                .enumerate()
                .rev()
                .find_map(|(i, ann)| annot_ui::hit_test_annotation(ann, pt, tol_pt).then_some(i))
        });
        if let Some(idx) = hit_ann {
            if let Some(b) = &mut self.book {
                b.annot.selected = Some((page, idx));
                // Always enter drag-ready MoveAnnot (even if already selected!) so FreeText/Ink/Shapes
                // can ALWAYS be moved by dragging, while clicking without dragging opens editing/notes.
                b.annot.draft = Some(AnnotDraft::MoveAnnot {
                    page,
                    index: idx,
                    start: pt,
                    last: pt,
                    moved: false,
                    pushed_undo: false,
                });
            }
            self.drag = Drag::Annot;
            return true;
        }

        // 4) Hit-test interactive AcroForm widgets on this page
        let hit_form = self.book.as_ref().and_then(|b| {
            let fields = b.annot.form_fields.get(&page)?;
            fields.iter().rev().find(|f| {
                !f.read_only && annot_ui::page_rect_to_area(&placed, crop, rot, pane, self.k, f.rect).has(x, y)
            }).cloned()
        });
        if let Some(field) = hit_form {
            let mut dirty = false;
            if let Some(b) = &mut self.book {
                b.annot.selected = None;
                match &field.kind {
                    FormKind::Text { value, multiline, .. } => {
                        let already_same = matches!(
                            &b.annot.active_form,
                            Some(ActiveFormEdit::Text { page: fp, annot_index, .. })
                                if *fp == page && *annot_index == field.annot_index
                        );
                        let dbl = self.last_press.is_some_and(|p| p.3 >= 2);
                        if already_same {
                            if let Some(ActiveFormEdit::Text { buf, .. }) = &mut b.annot.active_form {
                                if dbl {
                                    buf.select_all();
                                } else {
                                    buf.move_end(false);
                                }
                            }
                        } else {
                            let cur = match b.annot.form_values.get(&(page, field.annot_index)) {
                                Some(FormValue::Text(t)) => t.clone(),
                                _ => value.clone(),
                            };
                            let mut buf = TextBuf::new(cur);
                            if dbl {
                                buf.select_all();
                            }
                            b.annot.active_form = Some(ActiveFormEdit::Text {
                                page,
                                annot_index: field.annot_index,
                                buf,
                                multiline: *multiline,
                            });
                        }
                    }
                    FormKind::CheckBox { checked, on_state } => {
                        let cur = match b.annot.form_values.get(&(page, field.annot_index)) {
                            Some(FormValue::CheckBox { checked: c, .. }) => *c,
                            _ => *checked,
                        };
                        b.annot.push_undo();
                        b.annot.form_values.insert(
                            (page, field.annot_index),
                            FormValue::CheckBox { checked: !cur, on_state: on_state.clone() },
                        );
                        dirty = true;
                    }
                    FormKind::Radio { group, state_name, .. } => {
                        b.annot.push_undo();
                        let siblings: Vec<(usize, String)> = b
                            .annot
                            .form_fields
                            .get(&page)
                            .map(|fs| {
                                fs.iter()
                                    .filter_map(|other| match &other.kind {
                                        FormKind::Radio { group: g, state_name: sn, .. } if g == group => {
                                            Some((other.annot_index, sn.clone()))
                                        }
                                        _ => None,
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        for (aidx, sn) in siblings {
                            b.annot.form_values.insert(
                                (page, aidx),
                                FormValue::Radio { selected: aidx == field.annot_index, state_name: sn },
                            );
                        }
                        b.annot.form_values.insert(
                            (page, field.annot_index),
                            FormValue::Radio { selected: true, state_name: state_name.clone() },
                        );
                        dirty = true;
                    }
                    FormKind::Choice { options, value, .. } => {
                        let cur = match b.annot.form_values.get(&(page, field.annot_index)) {
                            Some(FormValue::Choice(s)) => s.clone(),
                            _ => value.clone(),
                        };
                        if options.is_empty() {
                            b.annot.active_form = Some(ActiveFormEdit::Text {
                                page,
                                annot_index: field.annot_index,
                                buf: TextBuf::new(cur),
                                multiline: false,
                            });
                        } else {
                            b.annot.active_form = Some(ActiveFormEdit::Choice {
                                page,
                                annot_index: field.annot_index,
                                options: options.clone(),
                                selected: cur,
                            });
                        }
                    }
                }
                if dirty {
                    b.dirty = true;
                }
            }
            if dirty {
                self.bar_cache = None;
            }
            return true;
        }

        // Pins of DjVu documents open the same way.
        let pin = self.djvu_area_at(x, y).filter(|a| a.0 == page).and_then(|(_, i, notes, _)| {
            let a: &DjvuArea = &notes.areas[i];
            let Shape::Text([_, _, r, t]) = a.shape else { return None };
            let k = 72.0 / self.book.as_ref()?.pages.get(page).and_then(|e| if let PageSource::Djvu(d) = &e.source { Some(d.dpi(e.page)) } else { None })?;
            let left = a.shape.bounds()[0] as f64 * k;
            let rect = corpeti_core::geom::Rect::new(left, t as f64 * k - 18.0, (left + 20.0).min(r as f64 * k), t as f64 * k);
            a.pin.then(|| corpeti_core::annot::ExistingNote { rect, text: a.comment.clone(), author: String::new() })
        });
        if let (Some(note), Some(b)) = (pin, &mut self.book) {
            b.annot.viewing_note = Some((page, note));
            return true;
        }

        // 5) Hit-test existing PDF sticky notes so clicking them shows their contents popup
        let hit_existing_note = self.book.as_ref().and_then(|b| {
            let notes = b.annot.existing_notes.get(&page)?;
            notes.iter().rev().find(|n| {
                annot_ui::page_rect_to_area(&placed, crop, rot, pane, self.k, n.rect).has(x, y)
            }).cloned()
        });
        if let Some(note) = hit_existing_note {
            if let Some(b) = &mut self.book {
                b.annot.viewing_note = Some((page, note));
            }
            return true;
        }

        if let Some(b) = &mut self.book {
            b.annot.selected = None;
        }
        false
    }

    fn active_inline_selected_text(&self) -> Option<String> {
        let b = self.book.as_ref()?;
        if let Some(ed) = &b.annot.note_edit {
            return ed.buf.selected_text().map(str::to_string);
        }
        if let Some(ActiveFormEdit::Text { buf, .. }) = &b.annot.active_form {
            return buf.selected_text().map(str::to_string);
        }
        None
    }

    fn note_popup_anchor(&self, page: usize, index: usize) -> (f32, f32) {
        let (w, h) = self.logical();
        if let Some((placed, crop, rot, pane)) = self.pdf_page_screen_info(page) {
            if let Some(ann) = self.book.as_ref().and_then(|b| b.annot.per_page.get(&page)?.get(index)) {
                let r = ann.bounds();
                return annot_ui::page_pt_to_screen(&placed, crop, rot, pane, self.k, r.x1, r.y1);
            }
        }
        (w * 0.5, h * 0.4)
    }

    fn try_press_active_inline_text(&mut self, x: f32, y: f32) -> bool {
        let (w, h) = self.logical();
        let dbl = self.last_press.is_some_and(|p| p.3 >= 2);
        let shift = self.shift;

        // 1) Active Sticky Note or Highlight Note popup
        let note_info = self
            .book
            .as_ref()
            .and_then(|b| b.annot.note_edit.as_ref())
            .filter(|e| e.kind != NoteEditKind::FreeText)
            .map(|e| (e.page, e.index, e.buf.text.clone()));
        if let Some((page, index, text)) = note_info {
            let anchor = self.note_popup_anchor(page, index);
            let (card, box_a, skip) =
                annot_ui::note_popup_layout(self.fonts, anchor, self.header(), w, h, &text, true);
            if card.has(x, y) {
                if box_a.has(x, y) {
                    let off = annot_ui::wrapped_char_offset_at(
                        self.fonts,
                        Style::Regular,
                        &text,
                        12.5,
                        17.5,
                        box_a.x + 8.0,
                        box_a.y + 4.0,
                        (card.w - 36.0).max(80.0),
                        skip,
                        x,
                        y,
                    );
                    if let Some(ed) = self.book.as_mut().and_then(|b| b.annot.note_edit.as_mut()) {
                        if dbl {
                            ed.buf.select_all();
                        } else {
                            ed.buf.cursor = off;
                            if !shift {
                                ed.buf.anchor = off;
                            }
                            self.drag = Drag::InlineText;
                        }
                    }
                }
                return true;
            }
        }

        // 2) Active AcroForm Text field
        let form_info = self.book.as_ref().and_then(|b| match &b.annot.active_form {
            Some(ActiveFormEdit::Text { page, annot_index, buf, multiline }) => {
                let rect = b
                    .annot
                    .form_fields
                    .get(page)?
                    .iter()
                    .find(|f| f.annot_index == *annot_index)?
                    .rect;
                Some((*page, rect, buf.text.clone(), buf.cursor, *multiline))
            }
            _ => None,
        });
        if let Some((page, rect, text, cursor, multiline)) = form_info {
            if let Some((placed, crop, rot, pane)) = self.pdf_page_screen_info(page) {
                let a = annot_ui::page_rect_to_area(&placed, crop, rot, pane, self.k, rect);
                if a.has(x, y) {
                    let fs = if multiline { 12.0f32.min(a.h * 0.35).max(9.0) } else { (a.h * 0.62).clamp(9.0, 15.0) };
                    let off = if multiline {
                        annot_ui::wrapped_char_offset_at(
                            self.fonts,
                            Style::Regular,
                            &text,
                            fs,
                            fs * 1.28,
                            a.x + 4.0,
                            a.y + 2.0,
                            (a.w - 8.0).max(24.0),
                            0,
                            x,
                            y,
                        )
                    } else {
                        annot_ui::single_line_char_offset_at(
                            self.fonts,
                            &text,
                            fs,
                            cursor,
                            a.x + 4.0,
                            (a.w - 8.0).max(16.0),
                            x,
                        )
                    };
                    if let Some(ActiveFormEdit::Text { buf, .. }) =
                        self.book.as_mut().and_then(|b| b.annot.active_form.as_mut())
                    {
                        if dbl {
                            buf.select_all();
                        } else {
                            buf.cursor = off;
                            if !shift {
                                buf.anchor = off;
                            }
                            self.drag = Drag::InlineText;
                        }
                    }
                    return true;
                }
            }
        }
        false
    }

    fn inline_text_drag_to(&mut self, x: f32, y: f32) {
        let (w, h) = self.logical();
        let note_info = self
            .book
            .as_ref()
            .and_then(|b| b.annot.note_edit.as_ref())
            .filter(|e| e.kind != NoteEditKind::FreeText)
            .map(|e| (e.page, e.index, e.buf.text.clone()));
        if let Some((page, index, text)) = note_info {
            let anchor = self.note_popup_anchor(page, index);
            let (card, box_a, skip) =
                annot_ui::note_popup_layout(self.fonts, anchor, self.header(), w, h, &text, true);
            let off = annot_ui::wrapped_char_offset_at(
                self.fonts,
                Style::Regular,
                &text,
                12.5,
                17.5,
                box_a.x + 8.0,
                box_a.y + 4.0,
                (card.w - 36.0).max(80.0),
                skip,
                x,
                y,
            );
            if let Some(ed) = self.book.as_mut().and_then(|b| b.annot.note_edit.as_mut()) {
                ed.buf.cursor = off;
            }
            return;
        }
        let form_info = self.book.as_ref().and_then(|b| match &b.annot.active_form {
            Some(ActiveFormEdit::Text { page, annot_index, buf, multiline }) => {
                let rect = b
                    .annot
                    .form_fields
                    .get(page)?
                    .iter()
                    .find(|f| f.annot_index == *annot_index)?
                    .rect;
                Some((*page, rect, buf.text.clone(), buf.cursor, *multiline))
            }
            _ => None,
        });
        if let Some((page, rect, text, cursor, multiline)) = form_info {
            if let Some((placed, crop, rot, pane)) = self.pdf_page_screen_info(page) {
                let a = annot_ui::page_rect_to_area(&placed, crop, rot, pane, self.k, rect);
                let fs = if multiline { 12.0f32.min(a.h * 0.35).max(9.0) } else { (a.h * 0.62).clamp(9.0, 15.0) };
                let off = if multiline {
                    annot_ui::wrapped_char_offset_at(
                        self.fonts,
                        Style::Regular,
                        &text,
                        fs,
                        fs * 1.28,
                        a.x + 4.0,
                        a.y + 2.0,
                        (a.w - 8.0).max(24.0),
                        0,
                        x,
                        y,
                    )
                } else {
                    annot_ui::single_line_char_offset_at(
                        self.fonts,
                        &text,
                        fs,
                        cursor,
                        a.x + 4.0,
                        (a.w - 8.0).max(16.0),
                        x,
                    )
                };
                if let Some(ActiveFormEdit::Text { buf, .. }) =
                    self.book.as_mut().and_then(|b| b.annot.active_form.as_mut())
                {
                    buf.cursor = off;
                }
            }
        }
    }

    pub fn set_modifiers(&mut self, ctrl: bool, alt: bool, shift: bool) {
        let shift_changed = self.shift != shift;
        (self.ctrl, self.alt, self.shift) = (ctrl, alt, shift);
        if shift_changed && matches!(self.drag, Drag::Annot) {
            if let Some((x, y)) = self.pointer {
                self.annot_drag_to(x, y);
                self.dirty = true;
            }
        }
    }

    fn annot_drag_to(&mut self, x: f32, y: f32) {
        let shift = self.shift;
        let Some((page, _, _, _, _, pt)) = self.pdf_hit_page(x, y) else { return };
        let Some(b) = &mut self.book else { return };
        let tool = b.annot.tool;
        let Some(draft) = &mut b.annot.draft else { return };
        match draft {
            AnnotDraft::TextMarkup { page: dp, end, .. } if *dp == page => *end = pt,
            AnnotDraft::Ink { page: dp, pts } if *dp == page => {
                if pts.last().is_none_or(|&(lx, ly)| (lx - pt.0).hypot(ly - pt.1) > 1.2) {
                    pts.push(pt);
                }
            }
            AnnotDraft::Shape { page: dp, from, to } if *dp == page => {
                *to = annot_ui::constrain_shape_end(tool, *from, pt, shift);
            }
            AnnotDraft::MoveAnnot { page: dp, index, start, last, moved, pushed_undo } if *dp == page => {
                if !*moved && (pt.0 - start.0).hypot(pt.1 - start.1) > 3.0 {
                    *moved = true;
                }
                if *moved {
                    let idx = *index;
                    let (dx, dy) = (pt.0 - last.0, pt.1 - last.1);
                    *last = pt;
                    let need_undo = !*pushed_undo;
                    *pushed_undo = true;
                    // Borrow split: drop `draft` mutable borrow before `push_undo()`
                    if need_undo {
                        let d_clone = b.annot.draft.clone();
                        b.annot.draft = None;
                        b.annot.push_undo();
                        b.annot.draft = d_clone;
                    }
                    b.annot.note_edit = None;
                    if let Some(ann) = b.annot.per_page.get_mut(&page).and_then(|l| l.get_mut(idx)) {
                        ann.translate(dx, dy);
                        b.dirty = true;
                    }
                }
            }
            AnnotDraft::ResizeRect { page: dp, index, anchor, orig_size } if *dp == page => {
                let new_r = annot_ui::constrain_resize_rect(*anchor, pt, *orig_size, shift);
                if let Some(ann) = b.annot.per_page.get_mut(&page).and_then(|l| l.get_mut(*index)) {
                    match ann {
                        Annotation::Signature { rect, .. }
                        | Annotation::RectShape { rect, .. }
                        | Annotation::CircleShape { rect, .. }
                        | Annotation::FreeText { rect, .. } => {
                            *rect = new_r;
                            b.dirty = true;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn annot_finish_drag(&mut self) {
        let mut changed = false;
        if let Some(b) = &mut self.book {
            let Some(draft) = b.annot.draft.take() else { return };
            let color = b.annot.color();
            let width = b.annot.stroke_width;
            let tool = b.annot.tool;
            match draft {
                AnnotDraft::TextMarkup { page, start, end } => {
                    let r = corpeti_core::geom::Rect::new(
                        start.0.min(end.0),
                        start.1.min(end.1),
                        start.0.max(end.0),
                        start.1.max(end.1),
                    );
                    if r.width() > 3.0 || r.height() > 3.0 {
                        // Snap to real PDF/DjVu PageText glyph quads inside the drag region when available
                        let mut quads = Vec::new();
                        if let (Some(ptxt), Some((crop, rot))) =
                            (b.pool.text(page), b.pages.get(page).and_then(|e| e.page_box_and_rot()))
                        {
                            let (pw, ph) = if rot.rem_euclid(180) == 90 {
                                (crop.height(), crop.width())
                            } else {
                                (crop.width(), crop.height())
                            };
                            let to_disp = |ux: f64, uy: f64| -> (f32, f32) {
                                let u = (ux - crop.x0) / crop.width().max(1e-3);
                                let v = (uy - crop.y0) / crop.height().max(1e-3);
                                let (nx, ny) = match rot.rem_euclid(360) {
                                    90 => (1.0 - v, 1.0 - u),
                                    180 => (1.0 - u, v),
                                    270 => (v, u),
                                    _ => (u, 1.0 - v),
                                };
                                ((nx * pw) as f32, (ny * ph) as f32)
                            };
                            let (p0x, p0y) = to_disp(r.x0, r.y0);
                            let (p1x, p1y) = to_disp(r.x1, r.y1);
                            let (dl, dt, dr, db) = (p0x.min(p1x), p0y.min(p1y), p0x.max(p1x), p0y.max(p1y));
                            let mut first = None;
                            let mut last = None;
                            for (i, ch) in ptxt.chars.iter().enumerate() {
                                let [cl, ct, cr, cb] = ch.rect;
                                if cr >= dl && cl <= dr && cb >= dt && ct <= db {
                                    if first.is_none() {
                                        first = Some(i);
                                    }
                                    last = Some(i + 1);
                                }
                            }
                            if let (Some(a), Some(z)) = (first, last) {
                                let boxes = ptxt.boxes(a..z);
                                quads = annot_ui::text_boxes_to_quads(&boxes, crop, rot);
                            }
                        }
                        if quads.is_empty() {
                            let h = r.height().max(12.0);
                            let y0 = if r.height() < 12.0 { r.y0 - (h - r.height()) * 0.5 } else { r.y0 };
                            let y1 = y0 + h;
                            quads.push([r.x0, y1, r.x1, y1, r.x0, y0, r.x1, y0]);
                        }
                        b.annot.push_undo();
                        let ann = match tool {
                            AnnotTool::Underline => Annotation::Underline { quads, color, note: String::new() },
                            AnnotTool::StrikeOut => Annotation::StrikeOut { quads, color, note: String::new() },
                            _ => Annotation::Highlight { quads, color, opacity: 0.42, note: String::new() },
                        };
                        let list = b.annot.per_page.entry(page).or_default();
                        let idx = list.len();
                        list.push(ann);
                        b.annot.selected = Some((page, idx));
                        b.dirty = true;
                        changed = true;
                    }
                }
                AnnotDraft::Ink { page, pts } => {
                    if pts.len() >= 2 {
                        b.annot.push_undo();
                        let list = b.annot.per_page.entry(page).or_default();
                        let idx = list.len();
                        list.push(Annotation::Ink { strokes: vec![pts], color, width, opacity: 1.0 });
                        b.annot.selected = Some((page, idx));
                        b.dirty = true;
                        changed = true;
                    }
                }
                AnnotDraft::Shape { page, from, to } => {
                    if (to.0 - from.0).hypot(to.1 - from.1) > 4.0 {
                        let r = corpeti_core::geom::Rect::new(
                            from.0.min(to.0),
                            from.1.min(to.1),
                            from.0.max(to.0),
                            from.1.max(to.1),
                        );
                        b.annot.push_undo();
                        let ann = match tool {
                            AnnotTool::Arrow => Annotation::Arrow { from, to, color, width },
                            AnnotTool::Circle => Annotation::CircleShape { rect: r, color, width, fill: None },
                            _ => Annotation::RectShape { rect: r, color, width, fill: None },
                        };
                        let list = b.annot.per_page.entry(page).or_default();
                        let idx = list.len();
                        list.push(ann);
                        b.annot.selected = Some((page, idx));
                        b.dirty = true;
                        changed = true;
                    }
                }
                AnnotDraft::MoveAnnot { page, index, moved, .. } => {
                    if moved {
                        changed = true;
                    } else if let Some(ann) = b.annot.per_page.get(&page).and_then(|l| l.get(index)) {
                        // Clicking without dragging opens editing for FreeText, StickyNote, or Highlight Note
                        // (Underline & StrikeOut do NOT attach notes).
                        let dbl = self.last_press.is_some_and(|p| p.3 >= 2);
                        match ann {
                            Annotation::FreeText { text, .. } => {
                                let mut buf = TextBuf::new(text.clone());
                                if dbl {
                                    buf.select_all();
                                }
                                b.annot.note_edit = Some(ActiveNoteEdit {
                                    page,
                                    index,
                                    buf,
                                    kind: NoteEditKind::FreeText,
                                });
                            }
                            Annotation::StickyNote { text, .. } => {
                                b.annot.note_edit = Some(ActiveNoteEdit {
                                    page,
                                    index,
                                    buf: TextBuf::new(text.clone()),
                                    kind: NoteEditKind::StickyNote,
                                });
                            }
                            Annotation::Highlight { note, .. } => {
                                b.annot.note_edit = Some(ActiveNoteEdit {
                                    page,
                                    index,
                                    buf: TextBuf::new(note.clone()),
                                    kind: NoteEditKind::HighlightNote,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                AnnotDraft::ResizeRect { .. } => {
                    changed = true;
                }
            }
        }
        if changed {
            self.bar_cache = None;
        }
    }

    fn handle_annot_or_form_key(&mut self, key: &Key, text: Option<&str>) -> bool {
        let Some(b) = &mut self.book else { return false };
        let named = match key {
            Key::Named(n) => Some(*n),
            _ => None,
        };
        let typed = text.filter(|_| !self.ctrl && !self.alt).unwrap_or("");

        // 1) Signature Pad modal open
        if b.annot.sign_pad.is_some() {
            if named == Some(NamedKey::Escape) {
                b.annot.sign_pad = None;
                b.annot.tool = AnnotTool::Select;
            }
            return true;
        }

        // 2) Active Sticky Note, Highlight Note, or FreeText editor
        if let Some(ed) = &mut b.annot.note_edit {
            let ch = if let Key::Character(c) = key { c.to_lowercase() } else { String::new() };
            if self.ctrl {
                match ch.as_str() {
                    "a" => {
                        ed.buf.select_all();
                        return true;
                    }
                    "c" => {
                        if let Some(sel) = ed.buf.selected_text() {
                            self.copied = Some((sel.to_string(), false));
                        }
                        return true;
                    }
                    "x" => {
                        if let Some(sel) = ed.buf.selected_text() {
                            self.copied = Some((sel.to_string(), false));
                        }
                        ed.buf.delete_selection();
                    }
                    "v" => {
                        self.asks.push(Ask::Paste);
                        return true;
                    }
                    _ => match named {
                        Some(NamedKey::Backspace) => ed.buf.backspace(true),
                        Some(NamedKey::Delete) => ed.buf.delete_forward(true),
                        Some(NamedKey::ArrowLeft) => {
                            ed.buf.move_left(self.shift, true);
                            return true;
                        }
                        Some(NamedKey::ArrowRight) => {
                            ed.buf.move_right(self.shift, true);
                            return true;
                        }
                        _ => return false,
                    },
                }
            } else {
                match named {
                    Some(NamedKey::Escape) => {
                        b.annot.commit_note_edit();
                        return true;
                    }
                    Some(NamedKey::Enter) if !self.shift => {
                        b.annot.commit_note_edit();
                        b.dirty = true;
                        self.bar_cache = None;
                        return true;
                    }
                    Some(NamedKey::Enter) => ed.buf.insert("\n"),
                    Some(NamedKey::Backspace) => ed.buf.backspace(false),
                    Some(NamedKey::Delete) => ed.buf.delete_forward(false),
                    Some(NamedKey::ArrowLeft) => {
                        ed.buf.move_left(self.shift, false);
                        return true;
                    }
                    Some(NamedKey::ArrowRight) => {
                        ed.buf.move_right(self.shift, false);
                        return true;
                    }
                    Some(NamedKey::Home) => {
                        ed.buf.move_home(self.shift);
                        return true;
                    }
                    Some(NamedKey::End) => {
                        ed.buf.move_end(self.shift);
                        return true;
                    }
                    _ if !typed.is_empty() && !typed.chars().any(|c| c.is_control()) => ed.buf.insert(typed),
                    _ => return false,
                }
            }
            // Live mirror text into the annotation (StickyNote, Highlight Note, or FreeText)
            if let Some(ed) = &b.annot.note_edit {
                if let Some(ann) = b.annot.per_page.get_mut(&ed.page).and_then(|l| l.get_mut(ed.index)) {
                    match ann {
                        Annotation::StickyNote { text: t, .. } | Annotation::FreeText { text: t, .. } => {
                            *t = ed.buf.text.clone();
                        }
                        Annotation::Highlight { note, .. } => {
                            *note = ed.buf.text.clone();
                        }
                        _ => {}
                    }
                }
            }
            b.dirty = true;
            return true;
        }

        // 3) Active AcroForm text editor or Choice dropdown
        if let Some(af) = &mut b.annot.active_form {
            let ch = if let Key::Character(c) = key { c.to_lowercase() } else { String::new() };
            match af {
                ActiveFormEdit::Text { buf, multiline, .. } => {
                    if self.ctrl {
                        match ch.as_str() {
                            "a" => buf.select_all(),
                            "c" => {
                                if let Some(sel) = buf.selected_text() {
                                    self.copied = Some((sel.to_string(), false));
                                }
                            }
                            "x" => {
                                if let Some(sel) = buf.selected_text() {
                                    self.copied = Some((sel.to_string(), false));
                                }
                                buf.delete_selection();
                            }
                            "v" => self.asks.push(Ask::Paste),
                            _ => match named {
                                Some(NamedKey::Backspace) => buf.backspace(true),
                                Some(NamedKey::Delete) => buf.delete_forward(true),
                                Some(NamedKey::ArrowLeft) => buf.move_left(self.shift, true),
                                Some(NamedKey::ArrowRight) => buf.move_right(self.shift, true),
                                _ => return false,
                            },
                        }
                    } else {
                        match named {
                            Some(NamedKey::Escape) => b.annot.active_form = None,
                            Some(NamedKey::Enter) if !*multiline || !self.shift => {
                                b.annot.commit_form_edit();
                                b.dirty = true;
                                self.bar_cache = None;
                            }
                            Some(NamedKey::Enter) => buf.insert("\n"),
                            Some(NamedKey::Backspace) => buf.backspace(false),
                            Some(NamedKey::Delete) => buf.delete_forward(false),
                            Some(NamedKey::ArrowLeft) => buf.move_left(self.shift, false),
                            Some(NamedKey::ArrowRight) => buf.move_right(self.shift, false),
                            Some(NamedKey::Home) => buf.move_home(self.shift),
                            Some(NamedKey::End) => buf.move_end(self.shift),
                            _ if !typed.is_empty() && !typed.chars().any(|c| c.is_control()) => buf.insert(typed),
                            _ => return false,
                        }
                    }
                }
                ActiveFormEdit::Choice { .. } => {
                    if named == Some(NamedKey::Escape) {
                        b.annot.active_form = None;
                        return true;
                    }
                    return false;
                }
            }
            return true;
        }

        // 4) Cancel any in-progress annotation drag (shape, arrow, ink, markup, move, resize) on Escape
        if named == Some(NamedKey::Escape) && b.annot.draft.is_some() {
            let draft = b.annot.draft.take();
            self.drag = Drag::None;
            if let Some(AnnotDraft::ResizeRect { .. } | AnnotDraft::MoveAnnot { pushed_undo: true, .. }) = draft {
                let _ = b.annot.undo();
                b.dirty = b.annot.has_changes() || !b.undo.is_empty();
            }
            return true;
        }
        // 5) Annotation shortcuts when Annotation toolbar is open (or an annotation is selected)
        if b.annot.viewing_note.is_some() && named == Some(NamedKey::Escape) {
            b.annot.viewing_note = None;
            return true;
        }
        if b.annot.selected.is_some() && matches!(named, Some(NamedKey::Delete | NamedKey::Backspace)) {
            if b.annot.delete_selected() {
                b.dirty = b.annot.has_changes() || !b.undo.is_empty();
                self.bar_cache = None;
                self.show_toast("Deleted annotation");
                return true;
            }
        }
        if b.annot.open && !self.ctrl && !self.alt {
            if named == Some(NamedKey::Escape) {
                if b.annot.placing_sig.is_some() || b.annot.tool != AnnotTool::Select {
                    b.annot.placing_sig = None;
                    b.annot.tool = AnnotTool::Select;
                } else {
                    b.annot.open = false;
                    b.annot.selected = None;
                    self.bar_cache = None;
                    self.side_cache = None;
                    self.layout();
                }
                return true;
            }
            if let Key::Character(c) = key {
                let picked = match c.to_lowercase().as_str() {
                    "h" => Some(AnnotTool::Highlight),
                    "u" => Some(AnnotTool::Underline),
                    "s" => Some(AnnotTool::StrikeOut),
                    "n" => Some(AnnotTool::Note),
                    "t" => Some(AnnotTool::FreeText),
                    "p" => Some(AnnotTool::Ink),
                    "a" => Some(AnnotTool::Arrow),
                    "r" => Some(AnnotTool::Rect),
                    "o" => Some(AnnotTool::Circle),
                    "g" => Some(AnnotTool::Sign),
                    _ => None,
                };
                if let Some(t) = picked {
                    if matches!(t, AnnotTool::Highlight | AnnotTool::Underline | AnnotTool::StrikeOut) {
                        if self.apply_selection_markup(t) {
                            return true;
                        }
                    }
                    if let Some(b) = &mut self.book {
                        b.annot.tool = t;
                        b.annot.placing_sig = None;
                        if t == AnnotTool::Sign {
                            b.annot.ensure_sigs_loaded();
                            b.annot.sign_pad = Some(SignPadState::default());
                        }
                    }
                    return true;
                }
            }
        }
        false
    }

    fn draw_xref_preview(&mut self, f: &mut Frame, now: Instant) {
        let Some(xh) = self.xref_hover else { return };
        let delay = if self.eager { Duration::ZERO } else { Duration::from_millis(200) };
        if now < xh.since + delay {
            return;
        }
        let req = self.xref_preview_req(xh);
        let shot = self.book.as_ref().and_then(|b| b.pool.preview(req));
        let (w, h) = self.logical();
        let hdr_h = 26.0f32;
        let card_w = shot.as_ref().map_or(req.width as f32 / self.k, |s| s.w as f32 / self.k).clamp(240.0, 640.0) + 2.0;
        let body_h = shot.as_ref().map_or(req.height as f32 / self.k, |s| s.h as f32 / self.k).clamp(120.0, 440.0);
        let card_h = hdr_h + body_h + 2.0;

        // Place neatly above or below the hovered link without clipping off the window
        let x = (xh.anchor.0 - card_w * 0.35).clamp(self.side() + 10.0, (w - card_w - 10.0).max(10.0));
        let above = xh.anchor.1 - card_h - 18.0;
        let below = xh.anchor.1 + 20.0;
        let y = if below + card_h <= h - 14.0 {
            below
        } else if above >= self.header() + 8.0 {
            above
        } else {
            (h - card_h - 14.0).max(self.header() + 8.0)
        };
        let card = Area::new(x, y, card_w, card_h);

        let kind = shot.as_ref().map_or(xh.kind, |s| s.kind);
        let shown_page = shot.as_ref().map_or(xh.target_page, |s| s.page);
        let title = match kind.label() {
            Some(lbl) => format!("{lbl}  •  Page {}", shown_page + 1),
            None => format!("Page {}", shown_page + 1),
        };
        let hint = "Click: jump  •  Ctrl+Click: split";
        let hint_w = self.fonts.width(hint, 10.8);

        let mut p = Painter::new(card, self.k, self.fonts);
        p.rect(card, 9.0, EDGE, 0.98);
        p.rect(Area::new(card.x + 1.0, card.y + 1.0, card.w - 2.0, hdr_h), 8.0, BAR, 1.0);
        p.text_styled(Style::Bold, &title, card.x + 10.0, card.y + 17.5, 11.8, ACCENT);
        if card.w - hint_w - 20.0 > self.fonts.width(&title, 11.8) + 18.0 {
            p.text(hint, card.x + card.w - hint_w - 10.0, card.y + 17.5, 10.8, DIM);
        }
        p.rect(Area::new(card.x + 1.0, card.y + hdr_h, card.w - 2.0, 1.0), 0.0, RAISED, 0.95);
        if shot.is_none() {
            let body = Area::new(card.x + 1.0, card.y + 1.0 + hdr_h, card.w - 2.0, body_h);
            p.rect(body, 0.0, [0xf6, 0xf6, 0xf4], 1.0);
            p.label("Loading preview…", body, 12.0, [0x66, 0x67, 0x6c]);
        }
        p.stroke_rect(card, 9.0, 1.2, ACCENT, 0.72);
        f.over(&p.pix, (card.x * self.k).round() as i32, (card.y * self.k).round() as i32);

        if let Some(s) = shot {
            let dst_x = ((card.x + 1.0) * self.k).round() as i32;
            let dst_y = ((card.y + 1.0 + hdr_h) * self.k).round() as i32;
            let dst_w = s.w as i32;
            let dst_h = s.h as i32;
            if let Some([x0, y0, x1, y1]) = f.clip([dst_x, dst_y, dst_w, dst_h]) {
                for py in y0..y1 {
                    let sy = (py as i32 - dst_y) as usize;
                    let src_row = sy * s.w as usize;
                    let dst_row = py * f.w;
                    let sx0 = (x0 as i32 - dst_x) as usize;
                    let n = x1 - x0;
                    f.px[dst_row + x0..dst_row + x1].copy_from_slice(&s.px[src_row + sx0..src_row + sx0 + n]);
                }
            }
            // Subtle amber indicator bar on the left edge showing the exact anchor y-line
            let mark_y = dst_y + (s.marker_y * dst_h as f32).round() as i32;
            let bar_h = (18.0 * self.k).round() as i32;
            f.fill([dst_x, (mark_y - bar_h / 2).max(dst_y), (3.0 * self.k).round().max(3.0) as i32, bar_h.min(dst_h)], pack(ACCENT));
        }
    }

    fn draw_annot_overlays(&mut self, f: &mut Frame) {
        let (w, h) = self.logical();
        let k = self.k;
        let pointer = self.pointer;

        // 1) Active Sticky Note OR Highlight Note popup editor
        let note_edit = self.book.as_ref().and_then(|b| b.annot.note_edit.clone());
        if let Some(ed) = note_edit.filter(|e| e.kind != NoteEditKind::FreeText) {
            if let Some((placed, crop, rot, pane)) = self.pdf_page_screen_info(ed.page) {
                let anchor = self
                    .book
                    .as_ref()
                    .and_then(|b| b.annot.per_page.get(&ed.page)?.get(ed.index))
                    .map(|ann| {
                        let r = ann.bounds();
                        annot_ui::page_pt_to_screen(&placed, crop, rot, pane, k, r.x1, r.y1)
                    })
                    .unwrap_or((w * 0.5, h * 0.4));
                let title = match ed.kind {
                    NoteEditKind::HighlightNote => "Highlight Note",
                    _ => "Sticky Note",
                };
                let full = Area::new(0.0, 0.0, w, h);
                let mut p = Painter::new(full, k, self.fonts);
                annot_ui::draw_note_popup(&mut p, anchor, self.header(), w, h, title, &ed.buf.text, Some(&ed.buf));
                f.over(&p.pix, 0, 0);
            }
        }

        // 2) Contextual Free-Text styling menu (Font / Size / Color / Background)
        if !matches!(self.drag, Drag::Annot) && self.book.as_ref().is_none_or(|b| b.annot.sign_pad.is_none()) {
            if let Some((page, idx, area)) = self.active_freetext_area() {
                if let Some(Annotation::FreeText { font, font_size, color, bg_color, .. }) =
                    self.book.as_ref().and_then(|b| b.annot.per_page.get(&page)?.get(idx)).cloned()
                {
                    let full = Area::new(0.0, 0.0, w, h);
                    let mut p = Painter::new(full, k, self.fonts);
                    annot_ui::draw_text_ctx_menu(
                        &mut p,
                        area,
                        self.header(),
                        w,
                        h,
                        font,
                        font_size,
                        color,
                        bg_color,
                        pointer,
                    );
                    f.over(&p.pix, 0, 0);
                }
            }
        }

        // 3) Existing PDF Sticky Note read-only popup
        let viewing = self.book.as_ref().and_then(|b| b.annot.viewing_note.clone());
        if let Some((page, note)) = viewing {
            if let Some((placed, crop, rot, pane)) = self.pdf_page_screen_info(page) {
                let anchor = annot_ui::page_pt_to_screen(&placed, crop, rot, pane, k, note.rect.x1, note.rect.y1);
                let title = if note.author.is_empty() { "Note".to_string() } else { format!("Note — {}", note.author) };
                let full = Area::new(0.0, 0.0, w, h);
                let mut p = Painter::new(full, k, self.fonts);
                annot_ui::draw_note_popup(&mut p, anchor, self.header(), w, h, &title, &note.text, None);
                f.over(&p.pix, 0, 0);
            }
        }

        // 4) Active AcroForm Choice dropdown menu
        let active_choice = self.book.as_ref().and_then(|b| match &b.annot.active_form {
            Some(ActiveFormEdit::Choice { page, annot_index, options, selected }) => {
                Some((*page, *annot_index, options.clone(), selected.clone()))
            }
            _ => None,
        });
        if let Some((page, aidx, options, selected)) = active_choice {
            let frect = self
                .book
                .as_ref()
                .and_then(|b| b.annot.form_fields.get(&page)?.iter().find(|f| f.annot_index == aidx).map(|f| f.rect));
            if let (Some(rect), Some((placed, crop, rot, pane))) = (frect, self.pdf_page_screen_info(page)) {
                let fa = annot_ui::page_rect_to_area(&placed, crop, rot, pane, k, rect);
                let full = Area::new(0.0, 0.0, w, h);
                let mut p = Painter::new(full, k, self.fonts);
                annot_ui::draw_choice_dropdown(&mut p, fa, &options, &selected, pointer, w, h);
                f.over(&p.pix, 0, 0);
            }
        }

        // 5) Top-Bar Embedded Icon-Only Annotation Sub-Bar
        if let Some(b) = &self.book {
            if b.annot.open && b.annot.sign_pad.is_none() {
                let bar_y = self.bar_height();
                let hover = pointer.and_then(|(mx, my)| annot_ui::toolbar_hit(w, bar_y, mx, my));
                let strip = Area::new(0.0, bar_y, w, ANNOT_BAR + 36.0);
                let mut p = Painter::new(strip, k, self.fonts);
                annot_ui::draw_toolbar(&mut p, w, bar_y, &b.annot, hover);
                f.over(&p.pix, 0, (bar_y * k).round() as i32);
            }
        }

        // 6) Signature Pad modal
        if let Some(b) = &self.book {
            if let Some(pad) = &b.annot.sign_pad {
                let full = Area::new(0.0, 0.0, w, h);
                let mut p = Painter::new(full, k, self.fonts);
                annot_ui::draw_sign_pad(&mut p, w, h, pad, &b.annot.saved_sigs, pointer);
                f.over(&p.pix, 0, 0);
            }
        }
    }

    // ----------------------------------- Document Studio, Redact & PDF Diff

    fn toggle_studio(&mut self) {
        if self.book.is_none() && self.md.is_none() {
            return;
        }
        if self.studio.open {
            self.studio.open = false;
            self.studio.focus = None;
            self.bar_cache = None;
            return;
        }
        self.refresh_studio_metadata();
        if self.md.is_some() {
            self.studio.tab = StudioTab::Convert;
        } else if self.redact.active {
            self.studio.tab = StudioTab::Redact;
        }
        self.studio.open = true;
        self.studio.focus = None;
        self.bar_cache = None;
    }

    fn refresh_studio_metadata(&mut self) {
        if let Some(b) = &self.book {
            self.studio.file_size = std::fs::metadata(&b.path).map_or(0, |m| m.len());
            if let Some(doc) = &b.doc {
                self.studio.meta = Some(inspect_metadata(doc));
                self.studio.is_encrypted = doc.is_encrypted();
            } else {
                self.studio.meta = None;
                self.studio.is_encrypted = false;
            }
        } else {
            self.studio.meta = None;
            self.studio.is_encrypted = false;
            self.studio.file_size = 0;
        }
    }

    /// Snapshot helper: open Document Studio directly on a named tab (`redact`, `security`, `optimize`, `stamp`, `convert`).
    pub fn open_tools_tab(&mut self, tab: &str) {
        if self.book.is_none() && self.md.is_none() {
            return;
        }
        self.refresh_studio_metadata();
        self.studio.tab = match tab {
            "redact" => StudioTab::Redact,
            "security" | "privacy" => StudioTab::Security,
            "optimize" | "compress" => StudioTab::Optimize,
            "stamp" | "watermark" => StudioTab::Stamp,
            "convert" | "diff" => StudioTab::Convert,
            _ if self.md.is_some() => StudioTab::Convert,
            _ => StudioTab::Security,
        };
        self.studio.open = true;
        self.studio.focus = None;
        self.bar_cache = None;
        self.dirty = true;
    }

    /// Enter Interactive Redact Mode (and close Studio/Annotate/Diff bars).
    pub fn enter_redact_mode(&mut self) {
        let Some(b) = &mut self.book else { return };
        b.annot.open = false;
        self.diff = None;
        self.studio.open = false;
        self.redact.active = true;
        self.bar_cache = None;
        self.side_cache = None;
        self.layout();
        self.dirty = true;
        self.show_toast("Redact Mode — drag boxes over content to permanently remove");
    }

    /// Compare the currently open PDF against `other_path` in background.
    pub fn open_diff_path(&mut self, other_path: &Path) {
        let Some(doc_a) = self.book.as_ref().and_then(|b| b.doc.clone()) else {
            self.show_toast("Diff is only available for PDF documents");
            return;
        };
        let path = std::path::absolute(other_path).unwrap_or_else(|_| other_path.to_path_buf());
        let tell = self.tell.clone();
        self.show_toast(format!("Comparing with {}…", name(&path)));
        std::thread::Builder::new()
            .name("pdf-diff".into())
            .stack_size(32 << 20)
            .spawn(move || {
                let res = Document::open(&path)
                    .map_err(|e| format!("Could not open {}: {e}", name(&path)))
                    .map(|doc_b| {
                        let summary = diff_documents_text(&doc_a, &doc_b, &Cancel::default());
                        (doc_b, summary)
                    });
                tell(Event::DiffReady { path, result: res });
            })
            .ok();
    }

    /// Snapshot helper: switch active PDF Diff view mode (`overlay`, `side`, `text`).
    pub fn set_diff_mode(&mut self, mode: &str) {
        if let Some(d) = &mut self.diff {
            d.view_mode = match mode {
                "side" | "side-by-side" => DiffViewMode::SideBySide,
                "text" => DiffViewMode::TextDiff,
                _ => DiffViewMode::Overlay,
            };
            d.text_scroll = 0.0;
            self.dirty = true;
        }
    }

    fn draw_tools_overlays(&mut self, f: &mut Frame) {
        let (w, h) = self.logical();
        let k = self.k;
        let pointer = self.pointer;

        if let Some(diff) = &self.diff {
            let bar_y = self.bar_height();
            let strip = Area::new(0.0, bar_y, w, SUB_BAR_H);
            let mut p = Painter::new(strip, k, self.fonts);
            tools_ui::draw_diff_bar(&mut p, w, bar_y, diff, pointer);
            f.over(&p.pix, 0, (bar_y * k).round() as i32);
        } else if self.redact.active {
            let bar_y = self.bar_height();
            let strip = Area::new(0.0, bar_y, w, SUB_BAR_H);
            let mut p = Painter::new(strip, k, self.fonts);
            tools_ui::draw_redact_bar(
                &mut p,
                w,
                bar_y,
                self.redact.total_count(),
                self.redact.page_count(),
                self.selected().is_some(),
                pointer,
            );
            f.over(&p.pix, 0, (bar_y * k).round() as i32);
        }

        if self.studio.open {
            let has_book = self.book.is_some();
            let is_pdf = self.book.as_ref().is_some_and(|b| b.doc.is_some());
            let has_md = self.md.is_some();
            let md_est_pages = self
                .md
                .as_ref()
                .map_or(1, |m| ((m.editor.line_count() / 42) + 1).max(1));
            let total_pages = self.book.as_ref().map_or(0, |b| b.pages.len());
            let doc_title = if let Some(b) = &self.book {
                name(&b.path)
            } else if let Some(m) = &self.md {
                m.name()
            } else {
                "Document".into()
            };
            let pending = self.book.as_ref().map(|b| b.pending.clone()).unwrap_or_default();
            let full = Area::new(0.0, 0.0, w, h);
            let mut p = Painter::new(full, k, self.fonts);
            tools_ui::draw_studio(
                &mut p,
                w,
                h,
                &self.studio,
                &pending,
                has_book,
                is_pdf,
                has_md,
                md_est_pages,
                self.redact.total_count(),
                self.redact.page_count(),
                total_pages,
                &doc_title,
                pointer,
            );
            f.over(&p.pix, 0, 0);
        }

        if self.save_menu {
            if let Some(anchor) = self.save_button_area() {
                let reason = self.save_disabled_reason();
                let full = Area::new(0.0, 0.0, w, h);
                let mut p = Painter::new(full, k, self.fonts);
                tools_ui::draw_save_menu(&mut p, anchor, w, reason, pointer);
                f.over(&p.pix, 0, 0);
            }
        }
    }

    fn save_button_area(&self) -> Option<Area> {
        self.buttons().into_iter().find(|x| x.0 == Button::Save).map(|x| x.1)
    }

    pub fn save_disabled_reason(&self) -> Option<&'static str> {
        let b = self.book.as_ref()?;
        b.pending.save_disabled_reason(b.doc.is_none())
    }

    pub fn open_save_menu(&mut self) {
        if self.book.is_some() || self.md.is_some() {
            self.studio.open = false;
            self.save_menu = true;
            self.bar_cache = None;
            self.dirty = true;
        }
    }

    fn handle_save_menu_click(&mut self, x: f32, y: f32) {
        let Some(anchor) = self.save_button_area() else {
            self.save_menu = false;
            self.bar_cache = None;
            return;
        };
        let (w, _) = self.logical();
        match tools_ui::save_menu_hit(anchor, w, x, y) {
            SaveMenuHit::Save => {
                if let Some(reason) = self.save_disabled_reason() {
                    self.show_toast(reason);
                } else {
                    self.save_menu = false;
                    self.bar_cache = None;
                    if self.book.is_some() {
                        self.save_pdf(false);
                    } else {
                        self.save_markdown(false);
                    }
                }
            }
            SaveMenuHit::SaveAs => {
                self.save_menu = false;
                self.bar_cache = None;
                if self.book.is_some() {
                    self.save_pdf(true);
                } else {
                    self.save_markdown(true);
                }
            }
            SaveMenuHit::Inside => {}
            SaveMenuHit::Outside => {
                self.save_menu = false;
                self.bar_cache = None;
            }
        }
    }

    fn handle_studio_click(&mut self, x: f32, y: f32) {
        let (w, h) = self.logical();
        let has_book = self.book.is_some();
        let is_pdf = self.book.as_ref().is_some_and(|b| b.doc.is_some());
        let has_md = self.md.is_some();
        let hit = tools_ui::studio_hit(w, h, &self.studio, has_book, is_pdf, has_md, x, y);
        match hit {
            StudioHit::Outside | StudioHit::Close => {
                self.studio.open = false;
                self.studio.focus = None;
                self.bar_cache = None;
            }
            StudioHit::Inside => {
                self.studio.focus = None;
            }
            StudioHit::Tab(t) => {
                self.studio.tab = t;
                self.studio.focus = None;
            }
            StudioHit::Focus(field) => {
                self.studio.focus = Some(field);
            }
            StudioHit::StartRedactMode => self.enter_redact_mode(),
            StudioHit::ApplyRedactions => self.apply_redactions_in_memory(),
            StudioHit::ClearRedactions => {
                self.redact.boxes.clear();
                self.redact.selected = None;
                self.show_toast("Cleared staged redactions");
            }
            StudioHit::ScrubMetadata => self.toggle_scrub_metadata_in_memory(),
            StudioHit::ToggleShowPw => self.studio.show_pw = !self.studio.show_pw,
            StudioHit::TogglePerm(i) => match i {
                0 => self.studio.perm_print = !self.studio.perm_print,
                1 => self.studio.perm_copy = !self.studio.perm_copy,
                2 => self.studio.perm_modify = !self.studio.perm_modify,
                3 => self.studio.perm_annotate = !self.studio.perm_annotate,
                _ => {}
            },
            StudioHit::EncryptSave => self.apply_encrypt_in_memory(),
            StudioHit::UnlockSave => self.toggle_unlock_in_memory(),
            StudioHit::OptPreset(p) => self.studio.apply_preset(p),
            StudioHit::ToggleOptRecompress => self.studio.opt_recompress = !self.studio.opt_recompress,
            StudioHit::ToggleOptDedup => self.studio.opt_dedup = !self.studio.opt_dedup,
            StudioHit::ToggleOptStripMeta => self.studio.opt_strip_meta = !self.studio.opt_strip_meta,
            StudioHit::CycleOptDpi => {
                self.studio.opt_downsample_dpi = match self.studio.opt_downsample_dpi {
                    None => Some(150),
                    Some(150) => Some(110),
                    _ => None,
                };
            }
            StudioHit::OptimizeSave => self.apply_optimize_in_memory(),
            StudioHit::WmAngle(i) => self.studio.wm_angle_idx = i.min(2),
            StudioHit::WmOpacity(i) => self.studio.wm_opacity_idx = i.min(2),
            StudioHit::WmColor(i) => self.studio.wm_color_idx = i.min(3),
            StudioHit::HfPreset(tok) => {
                let target = if self.studio.focus == Some(StudioField::HeaderText) {
                    &mut self.studio.hf_header
                } else {
                    &mut self.studio.hf_footer
                };
                *target = tok.to_string();
            }
            StudioHit::StampSave => self.apply_stamp_in_memory(),
            StudioHit::ExportMdToPdf => self.prompt_tool_save(ToolSaveAction::MdToPdf),
            StudioHit::PdfToMdOpen => self.convert_pdf_to_markdown_open(),
            StudioHit::PdfToMdSave => self.prompt_tool_save(ToolSaveAction::PdfToMdSave),
            StudioHit::ComparePdf => self.choose_diff_pdf(),
        }
    }

    fn handle_studio_key(&mut self, key: &Key, named: Option<NamedKey>, typed: &str) {
        if named == Some(NamedKey::Escape) {
            self.studio.open = false;
            self.studio.focus = None;
            self.bar_cache = None;
            return;
        }
        if self.ctrl && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("v")) {
            if self.studio.focus.is_some() {
                self.asks.push(Ask::Paste);
            }
            return;
        }
        if named == Some(NamedKey::Tab) {
            self.studio.focus = match (self.studio.tab, self.studio.focus) {
                (StudioTab::Security, Some(StudioField::UserPw)) => Some(StudioField::OwnerPw),
                (StudioTab::Security, _) => Some(StudioField::UserPw),
                (StudioTab::Stamp, Some(StudioField::WatermarkText)) => Some(StudioField::HeaderText),
                (StudioTab::Stamp, Some(StudioField::HeaderText)) => Some(StudioField::FooterText),
                (StudioTab::Stamp, _) => Some(StudioField::WatermarkText),
                _ => None,
            };
            return;
        }
        if let Some(buf) = self.studio.focused_string_mut() {
            match named {
                Some(NamedKey::Backspace) => {
                    if self.ctrl {
                        buf.clear();
                    } else {
                        let _ = buf.pop();
                    }
                }
                _ if !typed.is_empty() && !typed.chars().any(|c| c.is_control()) => {
                    buf.push_str(typed);
                }
                _ => {}
            }
        }
    }

    fn handle_redact_bar_click(&mut self, hit: RedactBarHit) {
        match hit {
            RedactBarHit::RedactSelection => self.stage_selection_as_redaction(),
            RedactBarHit::ApplySave => self.apply_redactions_in_memory(),
            RedactBarHit::Clear => {
                self.redact.boxes.clear();
                self.redact.selected = None;
                self.show_toast("Cleared all redactions");
            }
            RedactBarHit::Done => {
                self.redact.active = false;
                self.redact.draft = None;
                self.bar_cache = None;
                self.side_cache = None;
                self.layout();
            }
        }
    }

    fn stage_selection_as_redaction(&mut self) {
        let Some((from, to)) = self.selected() else { return };
        let mut added = 0usize;
        if let Some(b) = &mut self.book {
            for page in from.0..=to.0 {
                let Some(text) = b.pool.text(page) else { continue };
                let Some((crop_box, rot)) = b.pages.get(page).and_then(|e| e.page_box_and_rot()) else {
                    continue;
                };
                let s = if page == from.0 { from.1 } else { 0 };
                let e = if page == to.0 { to.1.min(text.chars.len()) } else { text.chars.len() };
                if s >= e {
                    continue;
                }
                let page_rot = rot.rem_euclid(360);
                let (pw, ph) = b.pages[page].size_pt();
                let list = self.redact.boxes.entry(page).or_default();
                for r in text.boxes(s..e) {
                    // Convert screen-oriented page boxes (origin top-left) to PDF user-space crop_box coords
                    let u0 = r[0] as f64 / pw.max(1.0);
                    let v0 = r[1] as f64 / ph.max(1.0);
                    let u1 = r[2] as f64 / pw.max(1.0);
                    let v1 = r[3] as f64 / ph.max(1.0);
                    let map = |nx: f64, ny: f64| -> (f64, f64) {
                        let (cu, cv) = match page_rot {
                            90 => (1.0 - ny, 1.0 - nx),
                            180 => (1.0 - nx, ny),
                            270 => (ny, nx),
                            _ => (nx, 1.0 - ny),
                        };
                        (crop_box.x0 + cu * crop_box.width(), crop_box.y0 + cv * crop_box.height())
                    };
                    let (ax, ay) = map(u0, v0);
                    let (bx, by) = map(u1, v1);
                    list.push(RedactionRect {
                        rect: PdfRect::new(ax.min(bx) - 1.5, ay.min(by) - 1.5, ax.max(bx) + 1.5, ay.max(by) + 1.5),
                        color: [0.0, 0.0, 0.0],
                        label: None,
                    });
                    added += 1;
                }
            }
            b.select = None;
        }
        if added > 0 {
            self.show_toast(format!("Staged {added} redaction {}", if added == 1 { "box" } else { "boxes" }));
        }
    }

    fn handle_diff_bar_click(&mut self, hit: DiffBarHit) {
        match hit {
            DiffBarHit::Mode(m) => {
                if let Some(d) = &mut self.diff {
                    d.view_mode = m;
                    d.text_scroll = 0.0;
                }
            }
            DiffBarHit::PrevPage => {
                if let Some(d) = &mut self.diff {
                    d.step_page(-1);
                }
            }
            DiffBarHit::NextPage => {
                if let Some(d) = &mut self.diff {
                    d.step_page(1);
                }
            }
            DiffBarHit::PrevChange => {
                if let Some(d) = &mut self.diff {
                    d.jump_change(false);
                }
            }
            DiffBarHit::NextChange => {
                if let Some(d) = &mut self.diff {
                    d.jump_change(true);
                }
            }
            DiffBarHit::Close => {
                self.diff = None;
                self.bar_cache = None;
                self.side_cache = None;
                self.layout();
            }
        }
    }

    fn handle_diff_key(&mut self, key: &Key, named: Option<NamedKey>) -> bool {
        let Some(d) = &mut self.diff else { return false };
        match named {
            Some(NamedKey::Escape) => {
                self.diff = None;
                self.bar_cache = None;
                self.side_cache = None;
                self.layout();
                return true;
            }
            Some(NamedKey::ArrowLeft | NamedKey::PageUp) => {
                d.step_page(-1);
                return true;
            }
            Some(NamedKey::ArrowRight | NamedKey::PageDown | NamedKey::Space) => {
                d.step_page(1);
                return true;
            }
            Some(NamedKey::ArrowUp) if d.view_mode == DiffViewMode::TextDiff => {
                d.text_scroll = (d.text_scroll - 44.0).max(0.0);
                return true;
            }
            Some(NamedKey::ArrowDown) if d.view_mode == DiffViewMode::TextDiff => {
                d.text_scroll += 44.0;
                return true;
            }
            _ => {}
        }
        if !self.ctrl && !self.alt {
            if let Key::Character(c) = key {
                match c.as_str() {
                    "1" => {
                        d.view_mode = DiffViewMode::Overlay;
                        return true;
                    }
                    "2" => {
                        d.view_mode = DiffViewMode::SideBySide;
                        return true;
                    }
                    "3" => {
                        d.view_mode = DiffViewMode::TextDiff;
                        return true;
                    }
                    "n" | "N" => {
                        d.jump_change(true);
                        return true;
                    }
                    "p" | "P" => {
                        d.jump_change(false);
                        return true;
                    }
                    _ => {}
                }
            }
        }
        false
    }

    fn choose_diff_pdf(&mut self) {
        let tell = self.tell.clone();
        let dir = self.book.as_ref().and_then(|b| b.path.parent().map(Path::to_path_buf));
        std::thread::spawn(move || {
            if let Some(path) = platform::choose_one(Pick::Open, "Compare with PDF", &["PDF documents | *.pdf *.PDF", "All files | *"], dir.as_deref(), None) {
                tell(Event::DiffChosen(path));
            }
        });
    }

    fn refresh_book_dirty(&mut self) {
        if let Some(b) = &mut self.book {
            b.dirty = !b.undo.is_empty() || b.annot.has_changes() || b.pending.has_any();
        }
        self.bar_cache = None;
    }

    /// Permanently scrub all staged redaction boxes into the open document in memory (no disk write yet).
    pub fn apply_redactions_in_memory(&mut self) {
        let count = self.redact.total_count();
        if count == 0 {
            return;
        }
        let specs = match self.collect_book_specs(true) {
            Ok(s) => s,
            Err(text) => {
                self.mode = Mode::Message { title: "Redaction failed".into(), text };
                return;
            }
        };
        let redacted_pages: HashSet<usize> = self
            .redact
            .boxes
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(&p, _)| p)
            .collect();
        if let Some(b) = &mut self.book {
            let mut next_pages = b.pages.clone();
            for &p in &redacted_pages {
                if let Some(spec) = specs.get(p) {
                    let doc_id = b.next_doc_id;
                    b.next_doc_id += 1;
                    next_pages[p] = PageEntry::pdf(spec.doc.clone(), doc_id, spec.page, spec.rotate_delta);
                    b.annot.per_page.remove(&p);
                    b.annot.form_values.retain(|&(fp, _), _| fp != p);
                    b.annot.form_fields.remove(&p);
                    b.annot.existing_notes.remove(&p);
                }
            }
            b.pages = next_pages.clone();
            *b.plan_arc.write() = next_pages.clone();
            b.pool.set_plan(next_pages);
            b.parts.clear();
            b.select = None;
            // Redaction permanently destroys text/vectors on affected pages (not undoable).
            b.undo.clear();
            b.redo.clear();
            b.pending.redacted = true;
            b.dirty = true;
        }
        self.redact = RedactState::default();
        self.studio.open = false;
        self.studio.focus = None;
        self.bar_cache = None;
        self.side_cache = None;
        self.layout();
        self.show_toast(format!(
            "Applied {count} permanent {} — use Save → Save As…",
            if count == 1 { "redaction" } else { "redactions" }
        ));
    }

    /// Apply vector watermark and/or headers & page numbers directly onto live pages in memory (undoable via Ctrl+Z).
    fn apply_stamp_in_memory(&mut self) {
        let doc_title = self.book.as_ref().map_or_else(|| "Document".into(), |b| name(&b.path));
        let wm = self.studio.watermark_config();
        let hf = self.studio.header_footer_config(&doc_title);
        if wm.is_none() && hf.is_none() {
            return;
        }
        let specs = match self.collect_book_specs(false) {
            Ok(s) => s,
            Err(text) => {
                self.mode = Mode::Message { title: "Stamp failed".into(), text };
                return;
            }
        };
        let opts = WriteOptions { watermark: wm, header_footer: hf, ..Default::default() };
        let (bytes, _) = match build_pdf_with_options(&specs, &opts) {
            Ok(res) => res,
            Err(e) => {
                self.mode = Mode::Message { title: "Stamp failed".into(), text: e.to_string() };
                return;
            }
        };
        let Ok(stamped_doc) = Document::from_bytes(bytes) else {
            self.show_toast("Failed to load stamped pages");
            return;
        };
        let page_count = stamped_doc.pages.count();
        if let Some(b) = &mut self.book {
            b.undo.push(b.pages.clone());
            b.redo.clear();
            let doc_id = b.next_doc_id;
            b.next_doc_id += 1;
            let next_pages: Vec<PageEntry> = (0..page_count)
                .map(|p| PageEntry::pdf(stamped_doc.clone(), doc_id, p, 0))
                .collect();
            b.pages = next_pages.clone();
            *b.plan_arc.write() = next_pages.clone();
            b.pool.set_plan(next_pages);
            b.parts.clear();
            b.pending.stamped = true;
            b.dirty = true;
        }
        self.studio.open = false;
        self.studio.focus = None;
        self.bar_cache = None;
        self.side_cache = None;
        self.show_toast(format!("Applied stamp to {page_count} pages — use Save → Save As…"));
    }

    fn toggle_scrub_metadata_in_memory(&mut self) {
        let now_on = if let Some(b) = &mut self.book {
            b.pending.scrub_metadata = !b.pending.scrub_metadata;
            b.pending.scrub_metadata
        } else {
            return;
        };
        self.refresh_book_dirty();
        self.show_toast(if now_on {
            "Metadata & EXIF scrub staged — use Save → Save As…"
        } else {
            "Cancelled metadata scrub"
        });
    }

    fn apply_encrypt_in_memory(&mut self) {
        let has_pw = !self.studio.user_pw.is_empty() || !self.studio.owner_pw.is_empty();
        if !has_pw {
            if let Some(b) = &mut self.book {
                if b.pending.encrypt.take().is_some() {
                    self.refresh_book_dirty();
                    self.show_toast("Cleared staged encryption");
                }
            }
            return;
        }
        let cfg = EncryptConfig {
            user_password: self.studio.user_pw.clone(),
            owner_password: self.studio.owner_pw.clone(),
            perms: Permissions {
                print: self.studio.perm_print,
                modify: self.studio.perm_modify,
                copy: self.studio.perm_copy,
                annotate: self.studio.perm_annotate,
            },
        };
        if let Some(b) = &mut self.book {
            b.pending.encrypt = Some(cfg);
            b.pending.unlock = false;
        }
        self.studio.user_pw.clear();
        self.studio.owner_pw.clear();
        self.studio.open = false;
        self.studio.focus = None;
        self.refresh_book_dirty();
        self.show_toast("AES-256 encryption staged — use Save → Save As…");
    }

    fn toggle_unlock_in_memory(&mut self) {
        let now_on = if let Some(b) = &mut self.book {
            b.pending.unlock = !b.pending.unlock;
            if b.pending.unlock {
                b.pending.encrypt = None;
            }
            b.pending.unlock
        } else {
            return;
        };
        self.refresh_book_dirty();
        self.show_toast(if now_on {
            "Password removal staged — click Save when ready"
        } else {
            "Cancelled password removal"
        });
    }

    fn apply_optimize_in_memory(&mut self) {
        let opt = PendingOptimize {
            recompress_streams: self.studio.opt_recompress,
            dedup_objects: self.studio.opt_dedup,
            strip_metadata: self.studio.opt_strip_meta,
            downsample_dpi: self.studio.opt_downsample_dpi,
        };
        let irreversible = opt.downsample_dpi.is_some() || opt.strip_metadata;
        if let Some(b) = &mut self.book {
            b.pending.optimize = Some(opt);
        }
        self.studio.open = false;
        self.studio.focus = None;
        self.refresh_book_dirty();
        self.show_toast(if irreversible {
            "Optimization staged — use Save → Save As… to preserve original"
        } else {
            "Lossless optimization staged — click Save when ready"
        });
    }

    fn prompt_tool_save(&mut self, action: ToolSaveAction) {
        let (title, ext, filter) = match action {
            ToolSaveAction::MdToPdf => ("Export Markdown + LaTeX to PDF", "pdf", "PDF documents | *.pdf *.PDF"),
            ToolSaveAction::PdfToMdSave => ("Export PDF to Markdown", "md", "Markdown documents | *.md *.markdown"),
        };
        let base_path = self
            .book
            .as_ref()
            .map(|b| b.path.clone())
            .or_else(|| self.md.as_ref().and_then(|m| m.path.clone()))
            .unwrap_or_else(|| PathBuf::from("document.pdf"));
        let stem = base_path.file_stem().and_then(|s| s.to_str()).unwrap_or("document");
        let suggested = base_path.with_file_name(format!("{stem}.{ext}"));
        let tell = self.tell.clone();
        std::thread::spawn(move || {
            if let Some(path) = platform::choose_save(title, &[filter, "All files | *"], &suggested) {
                tell(Event::ToolSaveChosen {
                    path,
                    action,
                });
            }
        });
    }

    fn collect_book_specs(&mut self, apply_redactions: bool) -> Result<Vec<PageSpec>, String> {
        if let Some(b) = &mut self.book {
            b.annot.commit_note_edit();
            b.annot.commit_form_edit();
        }
        let Some(b) = &self.book else {
            return Err("No PDF or DjVu document open".into());
        };
        let mut specs = Vec::with_capacity(b.pages.len());
        for (vpage, e) in b.pages.iter().enumerate() {
            // Those that came with a DjVu document.
            let mut marks = Vec::new();
            let base_doc = match &e.source {
                PageSource::Pdf(doc) => (doc.clone(), e.page),
                PageSource::Djvu(dj) => {
                    if dj.is_coming(e.page) && dj.is_arriving() {
                        return Err("The document is still loading".into());
                    }
                    let (own, links) = djvu_ui::to_annotations(&dj.notes(e.page).areas, dj.dpi(e.page));
                    // One that can't be drawn stays as an empty page, or those
                    // after it would be taken for others.
                    let Some(pdf) = dj.page_as_pdf_doc(e.page, 150.0, &links).or_else(|| dj.empty_pdf_doc(e.page)) else {
                        return Err(format!("Page {} can’t be drawn", vpage + 1));
                    };
                    marks = own;
                    (pdf, 0)
                }
            };
            let mut spec = if apply_redactions {
                if let Some(rects) = self.redact.boxes.get(&vpage).filter(|v| !v.is_empty()) {
                    let mut base_doc = base_doc;
                    if !marks.is_empty() {
                        // As a part of the picture, where the boxes cover them.
                        let mut spec = PageSpec::new(base_doc.0, base_doc.1);
                        spec.annotations = std::mem::take(&mut marks);
                        let flat = build_pdf(&[spec]).and_then(Document::from_bytes);
                        base_doc = (flat.map_err(|err| format!("Redacting page {}: {err}", vpage + 1))?, 0);
                    }
                    let red_doc = redact_page_to_pdf_doc(&base_doc.0, base_doc.1, e.rotate_delta, rects)
                        .map_err(|err| format!("Redacting page {}: {err}", vpage + 1))?;
                    PageSpec::new(red_doc, 0)
                } else {
                    PageSpec::rotated(base_doc.0, base_doc.1, e.rotate_delta)
                }
            } else {
                PageSpec::rotated(base_doc.0, base_doc.1, e.rotate_delta)
            };
            if !apply_redactions || self.redact.boxes.get(&vpage).is_none_or(Vec::is_empty) {
                if let Some(anns) = b.annot.per_page.get(&vpage) {
                    marks.extend(anns.iter().cloned());
                }
                spec.annotations = marks;
                for (&(fp, aidx), val) in &b.annot.form_values {
                    if fp == vpage {
                        spec.form_updates.push(FormUpdate { annot_index: aidx, value: val.clone() });
                    }
                }
            }
            specs.push(spec);
        }
        if specs.is_empty() {
            return Err("Document has no pages".into());
        }
        Ok(specs)
    }

    fn execute_tool_save(&mut self, path: PathBuf, action: ToolSaveAction) {
        self.studio.open = false;
        self.studio.focus = None;
        self.bar_cache = None;

        match action {
            ToolSaveAction::MdToPdf => {
                let Some(md) = &self.md else { return };
                let src = md.editor.text.clone();
                let base_dir = md.path.as_deref().and_then(Path::parent).map(Path::to_path_buf);
                let images = md.images.clone();
                let open_details = md.open_details.clone();
                let fonts = self.fonts;
                match md_pdf::export_markdown_to_pdf(&src, fonts, Some(&images), base_dir.as_deref(), &open_details) {
                    Ok((bytes, pages)) => match platform::export(&path, &bytes) {
                        Ok(()) => self.show_toast(format!(
                            "Exported {} ({pages} {}, {:.1} KB)",
                            name(&path),
                            if pages == 1 { "page" } else { "pages" },
                            bytes.len() as f64 / 1024.0
                        )),
                        Err(e) => self.mode = Mode::Message { title: format!("Can’t save {}", name(&path)), text: e.to_string() },
                    },
                    Err(e) => self.mode = Mode::Message { title: "Export failed".into(), text: e },
                }
            }
            ToolSaveAction::PdfToMdSave => {
                let md_text = self.extract_current_book_to_md();
                match platform::export(&path, md_text.as_bytes()) {
                    Ok(()) => self.show_toast(format!("Saved Markdown to {}", name(&path))),
                    Err(e) => self.mode = Mode::Message { title: format!("Can’t save {}", name(&path)), text: e.to_string() },
                }
            }
        }
    }

    fn extract_current_book_to_md(&self) -> String {
        let Some(b) = &self.book else { return String::new() };
        if let Some(doc) = &b.doc {
            return extract_pdf_to_markdown(doc, &Cancel::default());
        }
        // Fallback for DjVu documents: extract text per page
        let mut out = String::new();
        for (i, entry) in b.pages.iter().enumerate() {
            if let PageSource::Djvu(dj) = &entry.source {
                let t = dj.page_text(entry.page);
                if i > 0 {
                    out.push_str("\n\n---\n\n");
                }
                out.push_str(&t.text);
            }
        }
        out
    }

    fn convert_pdf_to_markdown_open(&mut self) {
        let md_text = self.extract_current_book_to_md();
        let suggested_path = self.book.as_ref().map(|b| b.path.with_extension("md"));
        self.remember();
        self.halt();
        self.studio.open = false;
        self.save_menu = false;
        self.redact = RedactState::default();
        self.diff = None;
        self.book = None;
        let view = if self.logical().0 >= 760.0 { MdView::Split } else { MdView::Read };
        let mut md = MdDoc::new(suggested_path, md_text, view, self.tell.clone());
        md.editor.dirty = true;
        self.md = Some(md);
        self.side_scroll = 0.0;
        self.side_tab = SideTab::Outline;
        self.bar_cache = None;
        self.side_cache = None;
        self.show_toast("Extracted to Markdown — Ctrl+S to save");
    }
}

/// What can be switched on and off in a DjVu document.
fn djvu_layers(show: Show) -> Vec<LayerItem> {
    let one = |n: u32, name: &str, visible| LayerItem { id: Some(ObjRef::new(n, 0)), name: name.into(), level: 0, visible, locked: false };
    vec![one(1, "Text and drawings", show.ink), one(2, "Paper and pictures", show.paper), one(3, "Colours of the text", show.colours)]
}

fn make_plan_sizer(plan: Arc<RwLock<Vec<PageEntry>>>) -> Box<dyn Fn(usize) -> (f64, f64)> {
    Box::new(move |idx| {
        let entry = plan.read().get(idx).cloned();
        let (w, h) = entry.map_or((612.0, 792.0), |e| e.size_pt());
        let ok = |v: f64| if v.is_finite() { v.clamp(1.0, 1e6) } else { 612.0 };
        (ok(w), ok(h))
    })
}

/// Logical & physical max bounding box `(max_w, max_h, max_w_px, max_h_px)` for sidebar page thumbnails.
fn thumb_box(side_w: f32, k: f32) -> (f32, f32, u32, u32) {
    let max_w = (side_w - 56.0).clamp(96.0, 210.0);
    let max_h = 152.0;
    let mw_px = (max_w * k).round().clamp(32.0, 420.0) as u32;
    let mh_px = (max_h * k).round().clamp(32.0, 320.0) as u32;
    (max_w, max_h, mw_px, mh_px)
}

/// Equal-width pill tab strip for the sidebar (`Pages | Contents | Layers`).
fn draw_side_tab_strip(p: &mut Painter, w: f32, y: f32, active_tab: SideTab, tabs: &[(SideTab, &'static str)]) {
    let n = tabs.len().max(1) as f32;
    let gap = 2.0;
    let tw = ((w - 12.0) - gap * (n - 1.0)) / n;
    for (i, &(st, lbl)) in tabs.iter().enumerate() {
        let area = Area::new(6.0 + i as f32 * (tw + gap), y + 4.0, tw, SIDE_TABS - 8.0);
        let active = active_tab == st;
        if active {
            p.rect(area, 6.0, RAISED, 1.0);
        }
        p.label(lbl, area, 12.0, if active { ACCENT } else { DIM });
    }
    p.rect(Area::new(0.0, y + SIDE_TABS - 1.0, w - 1.0, 1.0), 0.0, EDGE, 0.9);
}

/// Fast clipped blit of a `0x00RRGGBB` thumbnail bitmap directly into `Frame`.
fn blit_thumb(f: &mut Frame, t: &Thumb, dst: [i32; 4], clip: [i32; 4]) {
    let (sw, sh) = (t.w as i32, t.h as i32);
    if sw <= 0 || sh <= 0 || t.px.len() < (sw as usize * sh as usize) || dst[2] <= 0 || dst[3] <= 0 {
        return;
    }
    let x0 = dst[0].max(clip[0]).max(0);
    let y0 = dst[1].max(clip[1]).max(0);
    let x1 = (dst[0] + dst[2]).min(clip[0] + clip[2]).min(f.w as i32);
    let y1 = (dst[1] + dst[3]).min(clip[1] + clip[3]).min(f.h as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    if sw == dst[2] && sh == dst[3] {
        let n = (x1 - x0) as usize;
        let sx = (x0 - dst[0]) as usize;
        for y in y0..y1 {
            let sy = (y - dst[1]) as usize;
            let src_i = sy * sw as usize + sx;
            let dst_i = y as usize * f.w + x0 as usize;
            f.px[dst_i..dst_i + n].copy_from_slice(&t.px[src_i..src_i + n]);
        }
    } else {
        for y in y0..y1 {
            let sy = (((y - dst[1]) as i64 * sh as i64) / dst[3] as i64).clamp(0, sh as i64 - 1) as usize;
            let srow = &t.px[sy * sw as usize..(sy + 1) * sw as usize];
            let drow = &mut f.px[y as usize * f.w..];
            for x in x0..x1 {
                let sx = (((x - dst[0]) as i64 * sw as i64) / dst[2] as i64).clamp(0, sw as i64 - 1) as usize;
                drow[x as usize] = srow[sx];
            }
        }
    }
}

fn is_markdown(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdown" | "mkd"))
}

/// Sub-millisecond O(log N) bidirectional Split-view scroll sync: Editor -> Preview.
/// Uses exact `(source_line, preview_y)` block anchors with smooth end-of-document convergence
/// so top, middle headings/blocks, and bottom of file always align cleanly.
fn sync_preview_from_editor(md: &mut MdDoc, fonts: &Fonts, e: Area, r: Area) {
    let edit_total = md.editor.total_height(fonts, e.w, md.zoom);
    let max_e = (edit_total - e.h).max(0.0);
    let lf = md.editor.scroll_to_line_frac(md.editor.scroll_y, fonts, e.w, md.zoom);
    let lay = md.ensure_layout(fonts, r.w);
    let max_r = (lay.total_h - r.h).max(0.0);
    if max_e <= 0.5 || max_r <= 0.5 {
        md.read_scroll = 0.0;
        return;
    }
    let y_anchor = lay.line_to_y(lf);
    // Smoothly blend to exact bottom during the final 20% of editor scroll so reaching the bottom
    // of the editor always lands cleanly at the bottom of the preview (even if the last block is tall).
    let frac = (md.editor.scroll_y / max_e).clamp(0.0, 1.0);
    let target = if frac > 0.80 {
        let t = (frac - 0.80) / 0.20;
        let s = t * t * (3.0 - 2.0 * t); // smoothstep
        y_anchor * (1.0 - s) + max_r * s
    } else {
        y_anchor
    };
    md.read_scroll = target.clamp(0.0, max_r);
}

/// Sub-millisecond O(log N) bidirectional Split-view scroll sync: Preview -> Editor.
fn sync_editor_from_preview(md: &mut MdDoc, fonts: &Fonts, e: Area, r: Area) {
    let cur_r = md.read_scroll;
    let lay = md.ensure_layout(fonts, r.w);
    let max_r = (lay.total_h - r.h).max(0.0);
    let lf = lay.y_to_line(cur_r);
    let edit_total = md.editor.total_height(fonts, e.w, md.zoom);
    let max_e = (edit_total - e.h).max(0.0);
    if max_e <= 0.5 || max_r <= 0.5 {
        md.editor.scroll_y = 0.0;
        return;
    }
    let y_anchor = md.editor.line_frac_to_scroll(lf, fonts, e.w, md.zoom);
    let frac = (cur_r / max_r).clamp(0.0, 1.0);
    let target = if frac > 0.80 {
        let t = (frac - 0.80) / 0.20;
        let s = t * t * (3.0 - 2.0 * t);
        y_anchor * (1.0 - s) + max_e * s
    } else {
        y_anchor
    };
    md.editor.scroll_y = target.clamp(0.0, max_e);
}

fn indent(level: usize) -> f32 {
    level.min(8) as f32 * 14.0
}

fn name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

const DAMAGED: &str = "It isn’t a PDF, or it’s too damaged to read.";

fn open(path: &Path, password: &str) -> Opened {
    let doc = match Document::open_with(path, password) {
        Ok(d) if d.needs_password() => return Opened::Locked(!password.is_empty()),
        Ok(d) => d,
        Err(Error::Encrypted("password required")) => return Opened::Locked(!password.is_empty()),
        Err(Error::Encrypted(_)) => return Opened::Failed("It’s protected in a way this reader doesn’t know.".into()),
        Err(Error::Io(_)) => {
            return Opened::Failed(match std::fs::File::open(path).map_err(|e| e.kind()) {
                Err(std::io::ErrorKind::NotFound) => "The file isn’t there any more.".into(),
                Err(std::io::ErrorKind::PermissionDenied) => "You don’t have permission to read it.".into(),
                _ => "The file can’t be read.".into(),
            })
        }
        Err(_) => return Opened::Failed(DAMAGED.into()),
    };
    // Lying page trees are found out now rather than while scrolling.
    let _ = doc.pages.page(&doc, 0);
    let _ = doc.pages.page(&doc, doc.pages.count().saturating_sub(1));
    if doc.pages.count() == 0 {
        if !doc.data()[..doc.data().len().min(4096)].windows(5).any(|w| w == b"%PDF-") {
            return Opened::Failed(DAMAGED.into());
        }
        return Opened::Failed("It has no pages.".into());
    }
    Opened::Ok(doc)
}

/// Open a link of the document in the browser. Only kinds that are for that.
fn browse(uri: &str) {
    let kind = uri.split(':').next().unwrap_or("").to_ascii_lowercase();
    if !["http", "https", "mailto"].contains(&kind.as_str()) {
        return;
    }
    platform::open_uri(uri);
}

/// The bands of `on` (top and height) that these parts of a page do not cover
/// from side to side.
fn uncovered(parts: &[Arc<Shot>], at: &Placed, on: [i32; 4]) -> Vec<[i32; 2]> {
    let (left, right, bottom) = (on[0] - at.x, on[0] - at.x + on[2], on[1] + on[3]);
    let mut boxes: Vec<[i32; 4]> = parts.iter().map(|s| s.key.part).filter(|b| b[0] < right && b[0] + b[2] > left).collect();
    boxes.sort_unstable();
    let mut edges = vec![on[1], bottom];
    edges.extend(boxes.iter().flat_map(|b| [at.y + b[1], at.y + b[1] + b[3]]).filter(|y| (on[1]..bottom).contains(y)));
    edges.sort_unstable();
    edges.dedup();
    let mut out: Vec<[i32; 2]> = Vec::new();
    for e in edges.windows(2) {
        // From left to right, how far they reach without a gap.
        let mut x = left;
        for b in boxes.iter().filter(|b| at.y + b[1] <= e[0] && at.y + b[1] + b[3] >= e[1]) {
            if b[0] <= x {
                x = x.max(b[0] + b[2]);
            }
        }
        if x < right {
            match out.last_mut().filter(|l| l[0] + l[1] == e[0]) {
                Some(l) => l[1] += e[1] - e[0],
                None => out.push([e[0], e[1] - e[0]]),
            }
        }
    }
    out
}

/// Put what there is of a picture where it goes, as it is.
fn copy(f: &mut Frame, s: &Shot, at: &Placed, on: [i32; 4]) {
    let [px, py, pw, ph] = s.key.part;
    let have = [at.x + px, at.y + py];
    let (x0, y0) = (on[0].max(have[0]), on[1].max(have[1]));
    let (x1, y1) = ((on[0] + on[2]).min(have[0] + pw), (on[1] + on[3]).min(have[1] + ph));
    if x0 >= x1 {
        return;
    }
    let n = (x1 - x0) as usize;
    for y in y0..y1 {
        let a = ((y - have[1]) * pw + x0 - have[0]) as usize;
        let d = y as usize * f.w + x0 as usize;
        f.px[d..d + n].copy_from_slice(&s.px[a..a + n]);
    }
}

/// Put the picture of a page where it goes, stretched if it is of another size.
fn picture(f: &mut Frame, s: &Shot, at: &Placed, on: [i32; 4], scale: f64) {
    let [px, py, pw, ph] = s.key.part;
    if s.key.scale == scale {
        let have = [at.x + px, at.y + py, pw, ph];
        let (x0, y0) = (on[0].max(have[0]), on[1].max(have[1]));
        let (x1, y1) = ((on[0] + on[2]).min(have[0] + pw), (on[1] + on[3]).min(have[1] + ph));
        if [x0, y0, x1 - x0, y1 - y0] != on {
            f.fill(on, 0xffffff);
        }
        return copy(f, s, at, on);
    }
    let (kx, ky) = (s.full.0 as f64 / at.w as f64, s.full.1 as f64 / at.h as f64);
    // Source column and weight for each column on screen.
    let place = |v: f64, from: i32, n: i32| {
        let v = v - from as f64;
        if v < -1.0 || v > n as f64 {
            return None;
        }
        let v = v.clamp(0.0, (n - 1) as f64);
        Some((v as u32, ((v.fract() * 256.0) as u32).min(255)))
    };
    let cols: Vec<_> = (0..on[2]).map(|i| place(((on[0] - at.x + i) as f64 + 0.5) * kx - 0.5, px, pw)).collect();
    let mix = |a: u32, b: u32, t: u32| {
        let rb = ((a & 0xff00ff) * (256 - t) + (b & 0xff00ff) * t) >> 8 & 0xff00ff;
        let g = ((a & 0xff00) * (256 - t) + (b & 0xff00) * t) >> 8 & 0xff00;
        rb | g
    };
    const BAND: usize = 64;
    let (w, rows) = (f.w, on[1] as usize..(on[1] + on[3]) as usize);
    // A row of the picture, as wide as on screen.
    let widen = |y: usize, to: &mut Vec<u32>| {
        let a = &s.px[y * pw as usize..][..pw as usize];
        to.clear();
        to.extend(cols.iter().map(|c| match *c {
            None => 0xffffff,
            Some((x, t)) => mix(a[x as usize], a[(x as usize + 1).min(pw as usize - 1)], t),
        }));
    };
    // Some rows on screen. Many lie between the same two of the picture.
    let band = |(n, band): (usize, &mut [u32])| {
        let (mut above, mut below) = ((usize::MAX, Vec::new()), (usize::MAX, Vec::new()));
        for (i, row) in band.chunks_exact_mut(w).enumerate() {
            let row = &mut row[on[0] as usize..(on[0] + on[2]) as usize];
            let Some((y, t)) = place(((on[1] - at.y + (n * BAND + i) as i32) as f64 + 0.5) * ky - 0.5, py, ph) else {
                row.fill(0xffffff);
                continue;
            };
            let (y, next) = (y as usize, (y as usize + 1).min(ph as usize - 1));
            if above.0 != y {
                std::mem::swap(&mut above, &mut below);
                if above.0 != y {
                    widen(y, &mut above.1);
                    above.0 = y;
                }
            }
            if below.0 != next {
                widen(next, &mut below.1);
                below.0 = next;
            }
            for ((d, &a), &b) in row.iter_mut().zip(&above.1).zip(&below.1) {
                *d = mix(a, b, t);
            }
        }
    };
    let px = &mut f.px[rows.start * w..rows.end * w];
    // Never on the threads that draw pages: they may be busy for seconds, and
    // the window would stand still.
    static WINDOW: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    match WINDOW.get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(4).thread_name(|_| "window".into()).build().ok()) {
        Some(p) => p.install(|| px.par_chunks_mut(w * BAND).enumerate().for_each(band)),
        None => px.chunks_mut(w * BAND).enumerate().for_each(band),
    }
}

/// Put `items` below the entry `id`; `open` are places in the list.
fn insert(list: &mut Vec<OutlineItem>, open: &mut HashSet<usize>, id: ObjRef, items: Vec<OutlineItem>) {
    let Some(at) = list.iter().position(|i| i.id == Some(id)) else { return };
    if list.get(at + 1).is_some_and(|n| n.level > list[at].level) {
        return; // opened twice before they were there
    }
    let n = items.len();
    *open = open.iter().map(|&i| if i > at { i + n } else { i }).collect();
    open.extend(items.iter().enumerate().filter(|(_, i)| i.open).map(|(k, _)| at + 1 + k));
    list.splice(at + 1..at + 1, items);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_stretched_picture_is_mixed_from_its_four_nearest() {
        let (sw, sh) = (7usize, 5usize);
        let px: Vec<u32> = (0..sw * sh).map(|i| (i as u32 * 0x2b4d1f) & 0xffffff).collect();
        let shot = Shot { key: Part { page: 0, scale: 1.0, part: [0, 0, 7, 5] }, full: (7, 5), px: px.clone() };
        for (w, h, y) in [(200, 150, -20), (4, 3, 0), (300, 40, 3)] {
            let at = Placed { page: 0, x: -3, y, w, h };
            let (fw, fh) = (190usize, 140usize);
            let on = [0, y.max(0), (w - 3).min(190), (y + h).min(140) - y.max(0)];
            let mut got = vec![1u32; fw * fh];
            picture(&mut Frame { px: &mut got, w: fw, h: fh }, &shot, &at, on, 9.0);
            for (i, &g) in got.iter().enumerate() {
                let (x, yy) = ((i % fw) as i32, (i / fw) as i32);
                if x >= on[2] || yy < on[1] || yy >= on[1] + on[3] {
                    assert_eq!(g, 1);
                    continue;
                }
                let spot = |v: i32, n: usize, all: i32| {
                    let v = ((v as f64 + 0.5) * (n as f64 / all as f64) - 0.5).clamp(0.0, (n - 1) as f64);
                    (v as usize, (v as usize + 1).min(n - 1), v.fract())
                };
                let ((a, b, t), (c, d, u)) = (spot(x - at.x, sw, w), spot(yy - at.y, sh, h));
                for bit in [0, 8, 16] {
                    let p = |x: usize, y: usize| (px[y * sw + x] >> bit & 255) as f64;
                    let want = (p(a, c) * (1.0 - t) + p(b, c) * t) * (1.0 - u) + (p(a, d) * (1.0 - t) + p(b, d) * t) * u;
                    assert!((want - (g >> bit & 255) as f64).abs() <= 3.0, "{x} {yy}: {want} {g:x}");
                }
            }
        }
    }

    #[test]
    fn only_what_no_tile_covers_is_painted_below() {
        let shot = |part: [i32; 4]| Arc::new(Shot { key: Part { page: 0, scale: 2.0, part }, full: (1000, 5000), px: Vec::new() });
        let at = Placed { page: 0, x: 10, y: -500, w: 1000, h: 5000 };
        let on = [10, 0, 1000, 1500];
        let row = |y| [shot([0, y, 640, 512]), shot([640, y, 360, 512])];
        // None, all, and one row of three.
        assert_eq!(uncovered(&[], &at, on), [[0, 1500]]);
        let all: Vec<_> = [0, 512, 1024, 1536].into_iter().flat_map(row).collect();
        assert!(uncovered(&all, &at, on).is_empty());
        assert_eq!(uncovered(&row(512), &at, on), [[0, 12], [524, 976]]);
        // Half a row is as good as none; one shot of all is enough.
        assert_eq!(uncovered(&row(512)[1..], &at, on), [[0, 1500]]);
        assert!(uncovered(&[shot([0, 0, 1000, 5000])], &at, on).is_empty());
    }

    #[test]
    fn the_small_picture_is_the_same_at_any_zoom() {
        let (pw, ph) = (612.0, 9000.0);
        let one = small(3, 2.0, (1224, 18000));
        for z in [2.3f64, 4.7, 9.1, 33.3] {
            assert_eq!(small(3, z, ((pw * z) as i32, (ph * z) as i32)), one);
        }
        let (k, (w, h)) = one;
        assert_eq!(k.part, [0, 0, w, h]);
        assert!((1.9e6..2.1e6).contains(&(w as f64 * h as f64)));
    }

    #[test]
    fn entries_go_below_theirs() {
        let doc = Document::from_bytes(b"%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R /Outlines 3 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [9 0 R] >> endobj
9 0 obj << /Type /Page /MediaBox [0 0 8 8] >> endobj
3 0 obj << /First 4 0 R >> endobj
4 0 obj << /Title (A) /First 5 0 R /Count -2 /Next 7 0 R >> endobj
5 0 obj << /Title (A1) /First 8 0 R /Count 1 /Next 6 0 R >> endobj
6 0 obj << /Title (A2) >> endobj
7 0 obj << /Title (B) /Count 1 /First 10 0 R >> endobj
8 0 obj << /Title (A11) >> endobj
10 0 obj << /Title (B1) >> endobj".to_vec()).unwrap();
        let mut list = nav::outline(&doc);
        let mut open: HashSet<usize> = list.iter().enumerate().filter(|(_, i)| i.open).map(|(n, _)| n).collect();
        let items = nav::below(&doc, &list[0]);
        for _ in 0..2 {
            insert(&mut list, &mut open, ObjRef::new(4, 0), items.clone());
        }
        let names: Vec<_> = list.iter().map(|i| (i.title.as_str(), i.level)).collect();
        assert_eq!(names, [("A", 0), ("A1", 1), ("A11", 2), ("A2", 1), ("B", 0), ("B1", 1)]);
        assert_eq!(open, HashSet::from([1, 4]));
    }

    /// Zooming and scrolling go on however much there is to draw.
    #[test]
    fn the_window_does_not_wait_for_pages() {
        let (free, shown) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        for _ in 0..rayon::current_num_threads() {
            let free = free.clone();
            rayon::spawn(move || {
                while !free.load(Ordering::Relaxed) {
                    std::thread::yield_now();
                }
            });
        }
        let done = shown.clone();
        let window = std::thread::spawn(move || {
            let key = Part { page: 0, scale: 1.0, part: [0, 0, 100, 100] };
            let shot = Shot { key, full: (100, 100), px: vec![0x123456; 10_000] };
            let mut px = vec![0; 400 * 400];
            let at = Placed { page: 0, x: 0, y: 0, w: 400, h: 400 };
            picture(&mut Frame { px: &mut px, w: 400, h: 400 }, &shot, &at, [0, 0, 400, 400], 4.0);
            done.store(true, Ordering::Relaxed);
            assert!(px.iter().all(|&p| p == 0x123456));
        });
        let start = Instant::now();
        while !shown.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let in_time = shown.load(Ordering::Relaxed);
        free.store(true, Ordering::Relaxed);
        window.join().unwrap();
        assert!(in_time, "it waited for the pages");
    }

    #[test]
    fn sidebar_has_kinetic_scroll() {
        // Minimal 12-page PDF so the thumbnail sidebar overflows and scrolls.
        let mut kids = String::new();
        let mut objs = String::new();
        for i in 0..12 {
            let id = 3 + i;
            kids.push_str(&format!("{id} 0 R "));
            objs.push_str(&format!("{id} 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >> endobj\n"));
        }
        let pdf = format!(
            "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count 12 /Kids [{kids}] >> endobj\n{objs}"
        );
        let doc = Document::from_bytes(pdf.into_bytes()).unwrap();
        let mut app = App::new(Arc::new(|_| {}));
        app.resize(1000, 600, 1.0);
        app.show(PathBuf::from("test.pdf"), doc);
        app.sidebar = true;
        app.layout();
        let initial_place = app.place();
        app.point(Some((120.0, 200.0)));

        // 1) Mouse wheel triggers smooth glide on the sidebar without leaking to the main PDF.
        app.wheel(0.0, -3.0, false, false);
        assert_eq!(app.side_scroll, 0.0, "wheel should glide across ticks rather than jump instantly");
        assert!(app.motion.glide > 0.0);
        let mut t = Instant::now();
        let moving = app.tick(t);
        assert!(moving && app.side_scroll > 0.0);
        for _ in 0..40 {
            t += Duration::from_millis(16);
            app.tick(t);
        }
        assert!(app.side_scroll > 100.0);
        assert_eq!(app.place(), initial_place, "sidebar scroll must not move main document");

        // 2) Touchpad flick + lift coasts kinetically via Fling.
        let start_s = app.side_scroll;
        for _ in 0..5 {
            app.wheel(0.0, -24.0, true, false);
            std::thread::sleep(Duration::from_millis(8));
        }
        app.wheel(0.0, 0.0, true, true);
        let at_lift = app.side_scroll;
        assert!(at_lift > start_s);
        let mut now = Instant::now();
        for _ in 0..20 {
            now += Duration::from_millis(16);
            app.tick(now);
        }
        assert!(app.side_scroll > at_lift + 10.0, "touchpad flick should coast kinetically after lift");
        assert_eq!(app.place(), initial_place);
    }

    #[test]
    fn page_organizer_reorder_rotate_duplicate_delete_undo_and_copy_paste() {
        let make_pdf = |n: usize| {
            let mut kids = String::new();
            let mut objs = String::new();
            for i in 0..n {
                let id = 3 + i;
                kids.push_str(&format!("{id} 0 R "));
                let h = 600 + i * 50;
                objs.push_str(&format!("{id} 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 500 {h}] >> endobj\n"));
            }
            let pdf = format!(
                "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count {n} /Kids [{kids}] >> endobj\n{objs}"
            );
            Document::from_bytes(pdf.into_bytes()).unwrap()
        };

        // Window A
        let mut a = App::new(Arc::new(|_| {}));
        a.resize(1000, 700, 1.0);
        a.show(PathBuf::from("a.pdf"), make_pdf(4));
        a.sidebar = true;
        a.layout();
        assert_eq!(a.book.as_ref().unwrap().pages.len(), 4);

        // Rotate page 1 (index 0) +90°
        a.org_rotate(90);
        assert_eq!(a.book.as_ref().unwrap().pages[0].rotate_delta, 90);
        assert!(a.book.as_ref().unwrap().dirty);

        // Duplicate page 1 -> 5 pages
        a.org_duplicate();
        assert_eq!(a.book.as_ref().unwrap().pages.len(), 5);
        assert_eq!(a.book.as_ref().unwrap().pages[1].rotate_delta, 90);

        // Reorder page 4 (last) to slot 0
        a.org_reorder(vec![4], 0);
        assert_eq!(a.book.as_ref().unwrap().pages[0].page, 3);

        // Delete page 0 -> back to 4 pages
        a.org_delete();
        assert_eq!(a.book.as_ref().unwrap().pages.len(), 4);

        // Undo brings page back -> 5 pages
        a.org_undo();
        assert_eq!(a.book.as_ref().unwrap().pages.len(), 5);

        // Copy selected page(s) from Window A and paste into Window B
        a.org_copy_pages();
        let token = a.copied.take().expect("clipboard token").0;
        assert!(token.starts_with(ipc::CLIP_PREFIX));

        let mut b = App::new(Arc::new(|_| {}));
        b.resize(1000, 700, 1.0);
        b.show(PathBuf::from("b.pdf"), make_pdf(2));
        assert!(b.org_paste_pages(&token));
        assert_eq!(b.book.as_ref().unwrap().pages.len(), 3);
        assert!(b.book.as_ref().unwrap().dirty);
    }

    #[test]
    fn annot_ux_ink_select_delete_freetext_move_and_highlight_notes() {
        let pdf = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n\
            4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
            5 0 obj << /Length 48 >> stream\nBT /F1 18 Tf 72 700 Td (Hello Corpeti PDF) Tj ET\nendstream endobj\n";
        let doc = Document::from_bytes(pdf.to_vec()).unwrap();
        let mut app = App::new(Arc::new(|_| {}));
        app.resize(1200, 800, 1.0);
        app.show(PathBuf::from("annot.pdf"), doc);
        app.book.as_mut().unwrap().annot.open = true;
        app.layout();

        // 1) Draw a short 3px arrow (must NOT panic) and a normal arrow
        app.book.as_mut().unwrap().annot.tool = AnnotTool::Arrow;
        app.point(Some((400.0, 400.0)));
        app.press(true, false);
        app.point(Some((403.0, 401.0)));
        app.press(false, false);

        // 2) Draw a Freehand Ink stroke from (500, 350) to (660, 430)
        app.book.as_mut().unwrap().annot.tool = AnnotTool::Ink;
        app.point(Some((500.0, 350.0)));
        app.press(true, false);
        app.point(Some((660.0, 430.0)));
        app.press(false, false);
        assert_eq!(app.book.as_ref().unwrap().annot.per_page.get(&0).map_or(0, Vec::len), 1);
        let ink_bounds = app.book.as_ref().unwrap().annot.per_page[&0][0].bounds();
        assert!(
            ink_bounds.width() > 50.0 && ink_bounds.height() > 20.0,
            "Ink::bounds() must return actual stroke bbox, got {ink_bounds:?}"
        );

        // Deselect, switch to Select tool, then click midpoint (580, 390) to select Ink stroke!
        app.book.as_mut().unwrap().annot.tool = AnnotTool::Select;
        app.book.as_mut().unwrap().annot.selected = None;
        app.point(Some((580.0, 390.0)));
        app.press(true, false);
        app.press(false, false);
        assert_eq!(
            app.book.as_ref().unwrap().annot.selected,
            Some((0, 0)),
            "clicking midpoint of freehand ink stroke must select it"
        );

        // Delete selected Ink stroke via toolbar Delete
        app.annot_toolbar_click(ToolbarHit::Delete);
        assert_eq!(app.book.as_ref().unwrap().annot.per_page.get(&0).map_or(0, Vec::len), 0);

        // 3) Create FreeText, keep it SELECTED, then drag it to move!
        app.book.as_mut().unwrap().annot.tool = AnnotTool::FreeText;
        app.point(Some((400.0, 300.0)));
        app.press(true, false);
        app.press(false, false);
        // Type text while editing
        app.key(&Key::Character("A".into()), Some("A"));
        assert_eq!(app.book.as_ref().unwrap().annot.selected, Some((0, 0)));
        let r0 = app.book.as_ref().unwrap().annot.per_page[&0][0].bounds();
        // Drag while ALREADY SELECTED!
        app.point(Some((430.0, 310.0)));
        app.press(true, false);
        app.point(Some((530.0, 360.0)));
        app.press(false, false);
        let r1 = app.book.as_ref().unwrap().annot.per_page[&0][0].bounds();
        assert!(
            (r1.x0 - r0.x0).abs() > 40.0 && (r1.y0 - r0.y0).abs() > 20.0,
            "dragging an already-selected FreeText must move it: r0={r0:?} r1={r1:?}"
        );

        // 4) Clicking Highlight opens HighlightNote; clicking Underline/StrikeOut does NOT
        let q = [100.0, 500.0, 260.0, 500.0, 100.0, 480.0, 260.0, 480.0];
        {
            let b = app.book.as_mut().unwrap();
            let list = b.annot.per_page.entry(0).or_default();
            list.push(Annotation::Highlight { quads: vec![q], color: [1.0, 0.9, 0.2], opacity: 0.42, note: String::new() });
            list.push(Annotation::Underline { quads: vec![[100.0, 450.0, 260.0, 450.0, 100.0, 430.0, 260.0, 430.0]], color: [0.2, 0.8, 0.4], note: String::new() });
            list.push(Annotation::StrikeOut { quads: vec![[100.0, 400.0, 260.0, 400.0, 100.0, 380.0, 260.0, 380.0]], color: [0.9, 0.2, 0.2], note: String::new() });
        }
        let (placed, crop, rot, pane) = app.pdf_page_screen_info(0).unwrap();
        let (hx, hy) = annot_ui::page_pt_to_screen(&placed, crop, rot, pane, app.k, 180.0, 490.0);
        app.point(Some((hx as f64, hy as f64)));
        app.press(true, false);
        app.press(false, false);
        assert_eq!(
            app.book.as_ref().unwrap().annot.note_edit.as_ref().map(|e| e.kind),
            Some(NoteEditKind::HighlightNote),
            "clicking Highlight must open HighlightNote"
        );
        let (ux, uy) = annot_ui::page_pt_to_screen(&placed, crop, rot, pane, app.k, 180.0, 440.0);
        app.point(Some((ux as f64, uy as f64)));
        app.press(true, false);
        app.press(false, false);
        assert!(
            app.book.as_ref().unwrap().annot.note_edit.is_none(),
            "clicking Underline must NOT open a note editor"
        );
        let (sx, sy) = annot_ui::page_pt_to_screen(&placed, crop, rot, pane, app.k, 180.0, 390.0);
        app.point(Some((sx as f64, sy as f64)));
        app.press(true, false);
        app.press(false, false);
        assert!(
            app.book.as_ref().unwrap().annot.note_edit.is_none(),
            "clicking StrikeOut must NOT open a note editor"
        );
    }

    #[test]
    fn shift_constrains_annotation_shapes_arrows_and_aspect_ratio_resizes() {
        let pdf = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >> endobj\n";
        let doc = Document::from_bytes(pdf.to_vec()).unwrap();
        let mut app = App::new(Arc::new(|_| {}));
        app.resize(1200, 800, 1.0);
        app.show(PathBuf::from("shift.pdf"), doc);
        app.book.as_mut().unwrap().annot.open = true;
        app.layout();

        // 1) Shift + Rect -> perfect square (even with non-square drag)
        app.book.as_mut().unwrap().annot.tool = AnnotTool::Rect;
        app.set_modifiers(false, false, true);
        app.point(Some((350.0, 220.0)));
        app.press(true, false);
        app.point(Some((500.0, 290.0)));
        app.press(false, false);
        let sq = app.book.as_ref().unwrap().annot.per_page[&0][0].bounds();
        assert!((sq.width() - sq.height()).abs() < 1e-4, "Shift+Rect must be a perfect square: {sq:?}");

        // 2) Shift + Circle -> perfect circumference (width == height)
        app.book.as_mut().unwrap().annot.tool = AnnotTool::Circle;
        app.point(Some((550.0, 220.0)));
        app.press(true, false);
        app.point(Some((620.0, 360.0)));
        app.press(false, false);
        let ci = app.book.as_ref().unwrap().annot.per_page[&0][1].bounds();
        assert!((ci.width() - ci.height()).abs() < 1e-4, "Shift+Circle must be a perfect circle: {ci:?}");

        // 3) Shift + Arrow -> snaps to multiple of 45° (test ~40° drag -> exact 45°)
        app.book.as_mut().unwrap().annot.tool = AnnotTool::Arrow;
        app.point(Some((350.0, 450.0)));
        app.press(true, false);
        app.point(Some((490.0, 560.0)));
        app.press(false, false);
        match &app.book.as_ref().unwrap().annot.per_page[&0][2] {
            Annotation::Arrow { from, to, .. } => {
                let dx = (to.0 - from.0).abs();
                let dy = (to.1 - from.1).abs();
                assert!((dx - dy).abs() < 1e-4, "Shift+Arrow diagonal must snap to 45°: dx={dx} dy={dy}");
            }
            other => panic!("expected Arrow, got {other:?}"),
        }

        // 4) Draw a non-square 2:1 rectangle (without Shift), then resize its handle WITH Shift -> preserves exact ratio!
        app.set_modifiers(false, false, false);
        app.book.as_mut().unwrap().annot.tool = AnnotTool::Rect;
        app.point(Some((400.0, 520.0)));
        app.press(true, false);
        app.point(Some((600.0, 620.0)));
        app.press(false, false);
        let orig = app.book.as_ref().unwrap().annot.per_page[&0][3].bounds();
        let orig_ratio = orig.width() / orig.height();
        assert!((orig_ratio - 2.0).abs() < 0.05, "expected ~2:1 rect, got {orig_ratio}");

        // Grab bottom-right resize handle of selected rect #3 and drag with Shift held
        app.book.as_mut().unwrap().annot.tool = AnnotTool::Select;
        app.book.as_mut().unwrap().annot.selected = Some((0, 3));
        let (placed, crop, rot, pane) = app.pdf_page_screen_info(0).unwrap();
        let a = annot_ui::page_rect_to_area(&placed, crop, rot, pane, app.k, orig);
        app.point(Some(((a.x + a.w) as f64, (a.y + a.h) as f64)));
        app.press(true, false);
        app.point(Some(((a.x + a.w + 100.0) as f64, (a.y + a.h + 15.0) as f64)));
        // Press Shift mid-drag -> must immediately snap to preserve orig_ratio!
        app.set_modifiers(false, false, true);
        app.press(false, false);
        let resized = app.book.as_ref().unwrap().annot.per_page[&0][3].bounds();
        let new_ratio = resized.width() / resized.height();
        assert!(
            (new_ratio - orig_ratio).abs() < 1e-4,
            "Shift+Resize must preserve aspect ratio: orig={orig_ratio} new={new_ratio}"
        );

        // 5) Pressing Esc while dragging a shape/arrow/ink discards it instead of placing it
        let before = app.book.as_ref().unwrap().annot.per_page[&0].len();
        for tool in [AnnotTool::Rect, AnnotTool::Circle, AnnotTool::Arrow, AnnotTool::Ink] {
            app.book.as_mut().unwrap().annot.tool = tool;
            app.point(Some((350.0, 250.0)));
            app.press(true, false);
            app.point(Some((500.0, 380.0)));
            app.key(&Key::Named(NamedKey::Escape), None);
            app.press(false, false);
            assert_eq!(
                app.book.as_ref().unwrap().annot.per_page[&0].len(),
                before,
                "pressing Esc while drawing {tool:?} must discard it"
            );
            assert!(app.book.as_ref().unwrap().annot.draft.is_none());
        }
    }

    #[test]
    fn split_view_controls_and_scrollbar_apply_to_focused_pane() {
        let mut kids = String::new();
        let mut objs = String::new();
        for i in 0..6 {
            let id = 3 + i;
            kids.push_str(&format!("{id} 0 R "));
            objs.push_str(&format!("{id} 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >> endobj\n"));
        }
        let pdf = format!(
            "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count 6 /Kids [{kids}] >> endobj\n{objs}"
        );
        let doc = Document::from_bytes(pdf.into_bytes()).unwrap();
        let mut app = App::new(Arc::new(|_| {}));
        app.resize(1200, 800, 1.0);
        app.show(PathBuf::from("split.pdf"), doc);
        app.toggle_pdf_split();
        assert!(app.book.as_ref().unwrap().split_view.is_some());
        assert!(!app.book.as_ref().unwrap().split_active);

        // Left pane focused: scrollbar is near left pane right edge (~588), NOT window right edge (~1190)
        let lt = app.thumb().expect("left pane thumb");
        assert!(lt.x < 610.0 && lt.x > 560.0, "left pane thumb should sit on left pane edge, got x={}", lt.x);

        // Click right pane -> focuses right pane and moves scrollbar to right edge (~1190)
        app.point(Some((900.0, 400.0)));
        app.press(true, false);
        app.press(false, false);
        assert!(app.book.as_ref().unwrap().split_active);
        let rt = app.thumb().expect("right pane thumb");
        assert!(rt.x > 1170.0, "right pane thumb should sit on right window edge, got x={}", rt.x);

        // Drag right pane scrollbar to bottom -> moves ONLY right pane, left stays on page 0
        app.point(Some(((rt.x + 2.0) as f64, (rt.y + 4.0) as f64)));
        app.press(true, false);
        app.point(Some(((rt.x + 2.0) as f64, 780.0)));
        app.press(false, false);
        assert_eq!(app.book.as_ref().unwrap().view.current(), 0, "left pane must stay on page 0");
        assert_eq!(
            app.book.as_ref().unwrap().split_view.as_ref().unwrap().current(),
            5,
            "right pane must scroll to last page"
        );
        assert_eq!(app.page_text(), "6 / 6");

        // Header tools (ZoomIn, Fit, Spread) apply ONLY to right focused pane
        let left_scale = app.book.as_ref().unwrap().view.scale;
        let right_scale0 = app.book.as_ref().unwrap().split_view.as_ref().unwrap().scale;
        app.click(Button::ZoomIn);
        assert!((app.book.as_ref().unwrap().view.scale - left_scale).abs() < 1e-6);
        assert!(app.book.as_ref().unwrap().split_view.as_ref().unwrap().scale > right_scale0);

        app.click(Button::Spread);
        assert_eq!(app.book.as_ref().unwrap().view.spread, Spread::Single);
        assert_eq!(app.book.as_ref().unwrap().split_view.as_ref().unwrap().spread, Spread::TwoUp);

        app.click(Button::Fit);
        assert_eq!(app.book.as_ref().unwrap().view.fit, Fit::Auto);
        assert_eq!(app.book.as_ref().unwrap().split_view.as_ref().unwrap().fit, Fit::Width);

        // Keyboard Home jumps ONLY right pane back to page 0; then End on left pane moves ONLY left pane
        app.key(&Key::Named(NamedKey::Home), None);
        assert_eq!(app.book.as_ref().unwrap().split_view.as_ref().unwrap().current(), 0);
        assert_eq!(app.page_text(), "1 / 6");

        // Focus left pane and press End -> moves ONLY left pane
        app.point(Some((250.0, 400.0)));
        app.press(true, false);
        app.press(false, false);
        assert!(!app.book.as_ref().unwrap().split_active);
        app.key(&Key::Named(NamedKey::End), None);
        assert_eq!(app.book.as_ref().unwrap().view.current(), 5);
        assert_eq!(app.book.as_ref().unwrap().split_view.as_ref().unwrap().current(), 0);
        assert_eq!(app.page_text(), "6 / 6");
    }

    #[test]
    fn ctrl_click_reference_jumps_in_opposite_split_pane() {
        // Page 0 has a Link to Page 2; Page 2 has a Link back to Page 1.
        let pdf = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Count 3 /Kids [3 0 R 4 0 R 5 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Annots [6 0 R] >> endobj\n\
            4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >> endobj\n\
            5 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Annots [7 0 R] >> endobj\n\
            6 0 obj << /Type /Annot /Subtype /Link /Rect [50 400 550 750] /Dest [5 0 R /XYZ 100 600 null] >> endobj\n\
            7 0 obj << /Type /Annot /Subtype /Link /Rect [50 400 550 750] /Dest [4 0 R /XYZ 100 600 null] >> endobj\n";
        let doc = Document::from_bytes(pdf.to_vec()).unwrap();
        let mut app = App::new(Arc::new(|_| {}));
        app.resize(1200, 800, 1.0);
        app.show(PathBuf::from("links.pdf"), doc);
        assert!(app.book.as_ref().unwrap().split_view.is_none());

        // 1) Ctrl+Click link on Page 0 in primary pane -> opens Split View and jumps ONLY secondary pane to Page 2!
        app.set_modifiers(true, false, false);
        app.point(Some((600.0, 220.0)));
        app.press(true, false);
        app.press(false, false);
        assert!(app.book.as_ref().unwrap().split_view.is_some(), "Ctrl+Click must open Split View");
        assert_eq!(app.book.as_ref().unwrap().view.current(), 0, "primary pane must stay on Page 0");
        assert_eq!(
            app.book.as_ref().unwrap().split_view.as_ref().unwrap().current(),
            2,
            "secondary pane must jump to Page 2"
        );

        // 2) Ctrl+Click link on Page 2 in secondary (right) pane -> jumps ONLY primary (left) pane to Page 1!
        app.point(Some((900.0, 220.0)));
        app.press(true, false);
        app.press(false, false);
        assert_eq!(app.book.as_ref().unwrap().view.current(), 1, "primary pane must jump to Page 1");
        assert_eq!(
            app.book.as_ref().unwrap().split_view.as_ref().unwrap().current(),
            2,
            "secondary pane must stay on Page 2"
        );
    }

    #[test]
    fn studio_redact_and_diff_workflows() {
        let pdf_a = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n\
            4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
            5 0 obj << /Length 44 >> stream\nBT /F1 18 Tf 72 700 Td (Secret Token 123) Tj ET\nendstream endobj\n";
        let pdf_b = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n\
            4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
            5 0 obj << /Length 44 >> stream\nBT /F1 18 Tf 72 700 Td (Public Token 999) Tj ET\nendstream endobj\n";
        let doc_a = Document::from_bytes(pdf_a.to_vec()).unwrap();
        let doc_b = Document::from_bytes(pdf_b.to_vec()).unwrap();

        let mut app = App::new(Arc::new(|_| {}));
        app.resize(1200, 800, 1.0);
        app.show(PathBuf::from("a.pdf"), doc_a.clone());

        // 1) Open Document Studio via Ctrl+Shift+T, switch tabs, and close with Esc
        app.set_modifiers(true, false, true);
        app.key(&Key::Character("t".into()), None);
        app.set_modifiers(false, false, false);
        assert!(app.studio.open);
        app.open_tools_tab("stamp");
        assert_eq!(app.studio.tab, StudioTab::Stamp);
        app.key(&Key::Named(NamedKey::Escape), None);
        assert!(!app.studio.open);

        // 2) Enter Redact Mode, drag a redaction box, delete it with Delete, then re-stage and exit
        app.enter_redact_mode();
        assert!(app.redact.active);
        app.point(Some((450.0, 220.0)));
        app.press(true, false);
        app.point(Some((680.0, 290.0)));
        app.press(false, false);
        assert_eq!(app.redact.total_count(), 1);
        app.key(&Key::Named(NamedKey::Delete), None);
        assert_eq!(app.redact.total_count(), 0);
        app.key(&Key::Named(NamedKey::Escape), None);
        assert!(!app.redact.active);

        // 3) Launch Diff View, switch Overlay -> SideBySide -> TextDiff, and draw without panic
        let summary = diff_documents_text(&doc_a, &doc_b, &Cancel::default());
        assert_eq!(summary.changed_pages, vec![0]);
        app.event(Event::DiffReady { path: PathBuf::from("b.pdf"), result: Ok((doc_b, summary)) });
        assert!(app.diff.is_some());
        let mut px = vec![0u32; 1200 * 800];
        app.draw(&mut px);
        app.set_diff_mode("side");
        app.draw(&mut px);
        app.set_diff_mode("text");
        app.draw(&mut px);
        app.key(&Key::Named(NamedKey::Escape), None);
        assert!(app.diff.is_none());
    }

    fn djvu_app(path: &Path) -> App {
        let mut app = App::new(Arc::new(|_| {}));
        app.resize(1200, 800, 1.0);
        let d = DjvuDoc::open(path).expect("opened");
        let outline = d.outline();
        app.show_djvu(path.to_path_buf(), d, outline);
        app
    }

    #[test]
    fn djvu_is_redacted_and_saved_in_place() {
        let dir = std::env::temp_dir().join(format!("corpeti-redact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let sample = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/data/sample.djvu")).expect("the sample");
        let path = dir.join("a.djvu");
        std::fs::write(&path, &sample).expect("written");

        // What was under a box is nowhere, and marks beside it still show.
        for end in ["djvu", "pdf"] {
            let mut app = djvu_app(&path);
            let k = 72.0 / 200.0;
            let hide = [[90.0, 430.0, 910.0, 620.0], [90.0, 960.0, 360.0, 1050.0]];
            let boxes = hide.map(|r| RedactionRect { rect: corpeti_core::geom::Rect::new(r[0] * k, r[1] * k, r[2] * k, r[3] * k), color: [0.0; 3], label: None });
            app.redact.boxes.insert(1, boxes.to_vec());
            app.apply_redactions_in_memory();
            assert!(app.book.as_ref().is_some_and(|b| b.pending.redacted), "{end}");
            let to = dir.join(format!("out.{end}"));
            app.write_book_to(to.clone());
            assert!(matches!(app.mode, Mode::Read));
            let of = |app: &App, x: f64, y: f64| {
                let e = &app.book.as_ref().expect("a book").pages[1];
                // Where that is from the top, at one pixel for each of the original.
                let (w, h) = e.size_pt();
                let at = [(x * w) as i32, (y * h) as i32, 1, 1];
                match &e.source {
                    PageSource::Djvu(d) => d.render_page(e.page, 1.0, at, 0).expect("drawn").0[0],
                    PageSource::Pdf(d) => {
                        let page = d.pages.page(d, e.page).expect("a page");
                        let img = corpeti_core::render::Renderer::new(d.clone()).render(&page, w as u32, h as u32, &Cancel::default()).expect("drawn");
                        let p = img.pixmap.data().as_chunks::<4>().0[at[1] as usize * w as usize + at[0] as usize];
                        u32::from_be_bytes([0, p[0], p[1], p[2]])
                    }
                }
            };
            let (w, h) = app.book.as_ref().expect("a book").pages[1].size_pt();
            let see = |x: f64, y: f64| of(&app, x * k / w, 1.0 - y * k / h);
            assert_eq!([see(500.0, 560.0), see(200.0, 1000.0)], [0, 0], "{end}");
            let yellow = see(894.0, 890.0);
            assert!(yellow >> 16 > 200 && yellow & 255 < 160, "{end} {yellow:06x}");
            if end == "djvu" {
                let d = corpeti_core::djvu::Document::open(&to).expect("opened");
                let (text, notes) = (d.text(1).map(|t| t.0).unwrap_or_default(), d.notes(1));
                let said: String = notes.areas.iter().map(|a| a.text()).collect();
                assert!(!said.contains("pin was") && !said.contains("I am") && !said.contains("wikipedia") && !text.contains("pin"), "{said} {text}");
            } else {
                let d = Document::open(&to).expect("opened");
                let page = d.pages.page(&d, 1).expect("a page");
                assert!(nav::links(&d, &page).is_empty() && corpeti_core::annot::existing_notes(&d, &page).is_empty());
                assert_eq!(corpeti_core::render::Renderer::new(d.clone()).text(&page, &Cancel::default()).map_or(0, |t| t.chars.len()), 0);
            }
        }

        // Ctrl+S writes into the file itself, and the mark is there afterwards.
        let mut app = djvu_app(&path);
        let mark = Annotation::Arrow { from: (10.0, 10.0), to: (60.0, 40.0), color: [0.0, 0.0, 1.0], width: 2.0 };
        let b = app.book.as_mut().expect("a book");
        b.annot.per_page.insert(0, vec![mark]);
        b.dirty = true;
        app.set_modifiers(true, false, false);
        app.key(&Key::Character("s".into()), None);
        assert!(app.book.as_ref().is_some_and(|b| !b.dirty && b.path == path));
        let d = DjvuDoc::open(&path).expect("opened");
        assert!(d.notes(0).areas.iter().any(|a| a.arrow && a.line == [0, 0, 255]) && d.page_count() == 5 && d.outline().len() == 8);

        // A file that was cut off long ago: nothing will come, but what there
        // is can be saved, with every page in its place.
        let path = dir.join("cut.djvu"); // the other one is still open
        std::fs::write(&path, &sample[..sample.len() / 2]).expect("written");
        assert!(DjvuDoc::open(&path).expect("opened").is_arriving());
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(86400);
        std::fs::File::options().write(true).open(&path).and_then(|f| f.set_modified(long_ago)).expect("set");
        let mut app = djvu_app(&path);
        let d = app.book.as_ref().and_then(|b| b.djvu.clone()).expect("a document");
        assert!(d.is_coming(4) && !d.is_arriving());
        let to = dir.join("rest.pdf");
        app.write_book_to(to.clone());
        assert_eq!(Document::open(&to).expect("opened").pages.count(), 5);
        let _ = std::fs::remove_dir_all(&dir); // Windows keeps what is open
    }

    #[test]
    fn save_submenu_and_in_memory_studio_edits() {
        let pdf = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n\
            4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
            5 0 obj << /Length 44 >> stream\nBT /F1 18 Tf 72 700 Td (Secret Token 123) Tj ET\nendstream endobj\n";
        let doc = Document::from_bytes(pdf.to_vec()).unwrap();
        let mut app = App::new(Arc::new(|_| {}));
        app.resize(1200, 800, 1.0);
        app.show(PathBuf::from("work.pdf"), doc);

        // Save button is always visible in PDF mode and opens the Save / Save As submenu
        assert!(app.save_button_area().is_some());
        assert_eq!(app.save_disabled_reason(), None);
        app.click(Button::Save);
        assert!(app.save_menu);
        app.key(&Key::Named(NamedKey::Escape), None);
        assert!(!app.save_menu);

        // 1) Watermark stamp applies in-memory and is treated as irreversible -> Save disabled until undone!
        app.studio.wm_text = "DRAFT".into();
        app.apply_stamp_in_memory();
        assert!(app.book.as_ref().unwrap().dirty);
        assert!(app.save_disabled_reason().unwrap().contains("Watermarks"));
        app.org_undo();
        assert!(!app.book.as_ref().unwrap().dirty);
        assert_eq!(app.save_disabled_reason(), None);

        // 2) Lossless optimization keeps Save enabled; lossy downsample disables Save with reason
        app.studio.apply_preset(tools_ui::OptPreset::Lossless);
        app.apply_optimize_in_memory();
        assert!(app.book.as_ref().unwrap().dirty);
        assert_eq!(app.save_disabled_reason(), None);

        app.studio.apply_preset(tools_ui::OptPreset::Compact);
        app.apply_optimize_in_memory();
        assert!(app.save_disabled_reason().unwrap().contains("irreversible"));

        // 3) Metadata scrub & AES-256 encryption apply in-memory without saving, and disable Save
        app.book.as_mut().unwrap().pending = PendingStudio::default();
        app.toggle_scrub_metadata_in_memory();
        assert!(app.save_disabled_reason().unwrap().contains("metadata"));
        app.toggle_scrub_metadata_in_memory();
        assert_eq!(app.save_disabled_reason(), None);

        app.studio.user_pw = "pass123".into();
        app.apply_encrypt_in_memory();
        assert!(app.save_disabled_reason().unwrap().contains("Encrypting"));
        assert!(app.studio.user_pw.is_empty());

        // 4) Permanent redaction applies in-memory without saving, wipes page text, and disables Save!
        app.enter_redact_mode();
        app.point(Some((380.0, 130.0)));
        app.press(true, false);
        app.point(Some((760.0, 220.0)));
        app.press(false, false);
        assert_eq!(app.redact.total_count(), 1);
        app.apply_redactions_in_memory();
        assert!(!app.redact.active);
        assert_eq!(app.redact.total_count(), 0);
        assert!(app.book.as_ref().unwrap().dirty);
        assert!(app.save_disabled_reason().unwrap().contains("redactions"));
    }

    #[test]
    fn save_after_watermark_keeps_watermark_rendered_in_pool() {
        let pdf = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n\
            4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
            5 0 obj << /Length 40 >> stream\nBT /F1 18 Tf 72 700 Td (Base Page) Tj ET\nendstream endobj\n";
        let tmp = std::env::temp_dir().join("corpeti_wm_save_test.pdf");
        std::fs::write(&tmp, pdf).unwrap();
        let doc = Document::open(&tmp).unwrap();

        let mut app = App::new(Arc::new(|_| {}));
        app.resize(1200, 800, 1.0);
        app.show(tmp.clone(), doc);

        // Apply watermark in memory, then save to destination via write_pdf_to (Save As…)
        app.studio.wm_text = "CONFIDENTIAL".into();
        app.apply_stamp_in_memory();
        assert!(app.save_disabled_reason().is_some());
        app.write_pdf_to(tmp.clone());

        // Pool must now render/extract text from the newly saved watermarked document (NOT stale doc_id 0!)
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut extracted = String::new();
        while Instant::now() < deadline {
            if let Some(t) = app.book.as_ref().unwrap().pool.text(0) {
                extracted = t.text.clone();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = std::fs::remove_file(&tmp);
        assert!(
            extracted.contains("CONFIDENTIAL"),
            "pool must render newly saved watermarked PDF after Ctrl+S, got: {extracted:?}"
        );
    }
}
