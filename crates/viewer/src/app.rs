//! The reader: everything it shows and how it answers, without the window.

use crate::editor::{Editor, EditorFindHit};
use crate::fling::{reach, Fling};
use crate::markdown::{self, Block, FindHit, MdLayout};
use crate::paint::*;
use crate::pinch::Pinch;
use crate::pool::{Boxes, Key as Part, Pool, Shot, Thumb};
use crate::recent::{Recent, Seen};
use crate::view::{Fit, Placed, Spot, View};
use corpeti_core::nav::{self, Link, OutlineItem, Target};
use corpeti_core::render::{list_layers, page_matrix, Cancel, LayerItem};
use corpeti_core::object::ObjRef;
use corpeti_core::{Document, Error};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use winit::keyboard::{Key, NamedKey};
use winit::window::{CursorIcon, ResizeDirection};

pub enum Event {
    /// Something was drawn in the background.
    Wake,
    Opened { seq: u64, path: PathBuf, result: Opened },
    OpenedMd { seq: u64, path: PathBuf, result: Result<String, String> },
    Outline { seq: u64, items: Vec<OutlineItem> },
    /// What is below an entry of it.
    Below { seq: u64, id: ObjRef, items: Vec<OutlineItem> },
    /// A file picked in the dialog.
    Chosen(PathBuf),
    /// A save destination picked in the dialog.
    SaveChosen(PathBuf),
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
    Password { path: PathBuf, text: String, wrong: bool },
    Message { title: String, text: String },
}

#[derive(Clone, Copy, PartialEq, Debug)]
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
    doc: Arc<Document>,
    pool: Pool,
    view: View,
    outline: Vec<OutlineItem>,
    /// Outline entries whose children show.
    open: HashSet<usize>,
    /// Optional Content Groups (PDF layers) and their authored defaults.
    layers: Vec<LayerItem>,
    default_layers: Vec<bool>,
    links: HashMap<usize, Vec<Link>>,
    back: Vec<Spot>,
    ahead: Vec<Spot>,
    /// What was last asked for of each page in sight.
    parts: HashMap<usize, Part>,
    /// Where the selection began and where it goes to.
    select: Option<(Caret, Caret)>,
    find: Option<Find>,
}

struct MdDoc {
    path: Option<PathBuf>,
    editor: Editor,
    view: MdView,
    zoom: f32,
    read_scroll: f32,
    blocks_ver: u64,
    blocks: Vec<Block>,
    layout: Option<MdLayout>,
    read_select: Option<(usize, usize)>,
    find: Option<MdFind>,
}

struct MdFind {
    text: String,
    read_hits: Vec<FindHit>,
    edit_hits: Vec<EditorFindHit>,
    at: Option<usize>,
}

impl MdDoc {
    fn new(path: Option<PathBuf>, text: String, view: MdView) -> Self {
        let blocks = markdown::parse(&text);
        let editor = Editor::new(text);
        let blocks_ver = editor.version();
        MdDoc {
            path,
            editor,
            view,
            zoom: 1.0,
            read_scroll: 0.0,
            blocks_ver,
            blocks,
            layout: None,
            read_select: None,
            find: None,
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
        let need = self.layout.as_ref().is_none_or(|l| (l.width - pane_w).abs() > 0.5 || (l.zoom - self.zoom).abs() > 0.001);
        if need {
            let total_lines = self.editor.line_count();
            self.layout = Some(MdLayout::build(&self.blocks, fonts, pane_w, self.zoom, total_lines));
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
}

pub struct App {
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
            missing: None,
            last_tick: None,
            bar_cache: None,
            side_cache: None,
            asks: Vec::new(),
            dirty: true,
            wake_at: None,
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
        self.mode = Mode::Read;
        let view = if self.logical().0 >= 720.0 { MdView::Split } else { MdView::Edit };
        self.md = Some(MdDoc::new(None, String::new(), view));
        self.side_scroll = 0.0;
        self.side_tab = SideTab::Outline;
        self.dirty = true;
    }

    fn show_md(&mut self, path: PathBuf, text: String) {
        self.remember();
        self.halt();
        self.book = None;
        let mut doc = MdDoc::new(Some(path.clone()), text, MdView::Read);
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
            let mut c = std::process::Command::new("zenity");
            c.args([
                "--file-selection",
                "--save",
                "--confirm-overwrite",
                "--title=Save Markdown",
                "--file-filter=Markdown documents | *.md *.markdown *.mdown *.mkd",
                "--file-filter=All files | *",
            ]);
            if let Some(d) = dir {
                c.arg(format!("--filename={}/{suggested}", d.display()));
            } else {
                c.arg(format!("--filename={suggested}"));
            }
            let Ok(o) = c.stderr(std::process::Stdio::null()).output() else { return };
            let path = o.stdout.strip_suffix(b"\n").unwrap_or(&o.stdout);
            if o.status.success() && !path.is_empty() {
                tell(Event::SaveChosen(PathBuf::from(String::from_utf8_lossy(path).into_owned())));
            }
        });
    }

    fn write_markdown_to(&mut self, path: PathBuf) {
        let Some(md) = &mut self.md else { return };
        let tmp = path.with_extension("corpeti.tmp");
        let res = std::fs::write(&tmp, md.editor.text.as_bytes())
            .and_then(|_| std::fs::rename(&tmp, &path))
            .or_else(|_| {
                let _ = std::fs::remove_file(&tmp);
                std::fs::write(&path, md.editor.text.as_bytes())
            });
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
            Event::SaveChosen(p) => self.write_markdown_to(p),
            Event::Pasted(text) => {
                if self.mode == Mode::Find {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if self.book.is_some() {
                        let cur = self.book.as_ref().and_then(|b| b.find.as_ref()).map_or(String::new(), |f| f.text.clone());
                        self.look_for(cur + &clean);
                    } else if self.md.is_some() {
                        let cur = self.md.as_ref().and_then(|m| m.find.as_ref()).map_or(String::new(), |f| f.text.clone());
                        self.md_look_for(cur + &clean);
                    }
                } else if self.md_editor_active() {
                    if let Some(md) = &mut self.md {
                        md.editor.insert(&text);
                        self.md_after_edit();
                    }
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
                    let k = self.k as f64;
                    if let Some(b) = &mut self.book {
                        b.view.scroll(-dx * k, -dy * k);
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
        let (tell, d) = (self.tell.clone(), doc.clone());
        let sizer = Box::new(move |p| {
            let (w, h) = d.pages.page(&d, p).map_or((612.0, 792.0), |p| p.size());
            let ok = |v: f64| if v.is_finite() { v.clamp(1.0, 1e6) } else { 612.0 };
            (ok(w), ok(h))
        });
        let mut view = View::new(doc.pages.count(), sizer);
        let seen = self.recent.get(&path).cloned();
        if let Some(s) = &seen {
            view.fit = s.fit;
        }
        let layers = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| list_layers(&doc))).unwrap_or_default();
        let default_layers = layers.iter().map(|l| l.visible).collect();
        let has_layers = layers.iter().any(|l| l.id.is_some());
        let pool = Pool::new(doc.clone(), Box::new(move || tell(Event::Wake)));
        self.book = Some(Book {
            path,
            doc,
            pool,
            view,
            outline: Vec::new(),
            open: HashSet::new(),
            layers,
            default_layers,
            links: HashMap::new(),
            back: Vec::new(),
            ahead: Vec::new(),
            parts: HashMap::new(),
            select: None,
            find: None,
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
        self.remember();
    }

    /// Note where the reader is, for next time.
    pub fn remember(&mut self) {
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

    pub fn title(&self) -> String {
        if let Some(b) = &self.book {
            format!("{} — Corpeti PDF", name(&b.path))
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
            let mut c = std::process::Command::new("zenity");
            c.args([
                "--file-selection",
                "--title=Open Document",
                "--file-filter=PDF & Markdown | *.pdf *.PDF *.Pdf *.md *.MD *.markdown *.mdown *.mkd",
                "--file-filter=PDF documents | *.pdf *.PDF *.Pdf",
                "--file-filter=Markdown documents | *.md *.MD *.markdown *.mdown *.mkd",
                "--file-filter=All files | *",
            ]);
            if let Some(d) = dir {
                c.arg(format!("--filename={}/", d.display()));
            }
            let Ok(o) = c.stderr(std::process::Stdio::null()).output() else { return };
            let path = o.stdout.strip_suffix(b"\n").unwrap_or(&o.stdout);
            if o.status.success() && !path.is_empty() {
                tell(Event::Chosen(PathBuf::from(String::from_utf8_lossy(path).into_owned())));
            }
        });
    }

    // --------------------------------------------------------------- layout

    pub fn resize(&mut self, w: usize, h: usize, k: f64) {
        (self.w, self.h, self.k) = (w.max(1), h.max(1), k as f32);
        self.layout();
        self.dirty = true;
    }

    fn header(&self) -> f32 {
        if self.fullscreen { 0.0 } else { HEADER }
    }

    fn has_outline(&self) -> bool {
        self.book.as_ref().is_some_and(|b| !b.outline.is_empty())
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
        if self.active_side_tab() == SideTab::Layers {
            y += LAYER_HDR;
        }
        y + 6.0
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
        let most = (b.view.count as f32 * THUMB_ROW + 12.0 - view_h).max(0.0);
        let target = b.view.current() as f32 * THUMB_ROW - (view_h - THUMB_ROW) * 0.5;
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

    fn layout(&mut self) {
        let a = self.area();
        if let Some(b) = &mut self.book {
            b.view.resize(a[2] as f64, a[3] as f64, self.k as f64);
        }
    }

    fn logical(&self) -> (f32, f32) {
        (self.w as f32 / self.k, self.h as f32 / self.k)
    }

    fn page_text(&self) -> String {
        self.book.as_ref().map_or(String::new(), |b| format!("{} / {}", b.view.current() + 1, b.view.count))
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
            left(Button::PageField, (self.fonts.width(&format!("{0} / {0}", "0".repeat(n)), 13.0) + 24.0).max(72.0), 0.0);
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
        if self.book.is_some() && w > 470.0 {
            right(Button::ZoomIn, 32.0, 0.0);
            right(Button::Percent, 54.0, 0.0);
            right(Button::ZoomOut, 32.0, 6.0);
            right(Button::Fit, 36.0, 2.0);
            right(Button::Find, 36.0, 0.0);
        } else if self.md.is_some() && w > 520.0 {
            right(Button::ZoomIn, 32.0, 0.0);
            right(Button::Percent, 54.0, 0.0);
            right(Button::ZoomOut, 32.0, 6.0);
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
            SideTab::Outline => self.rows().len(),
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

    /// Scroll bar thumb.
    fn thumb(&self) -> Option<Area> {
        let b = self.book.as_ref()?;
        let at = b.view.progress()? as f32;
        let (w, h) = self.logical();
        let top = self.header() + 4.0;
        let room = h - top - 4.0;
        let one = b.view.page_size(b.view.current()).1 as f32 / self.k;
        let tall = (room * (h - top) / (one * b.view.count as f32)).clamp(36.0f32.min(room), room);
        Some(Area::new(w - 10.0, top + (room - tall) * at, 6.0, tall))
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
        if self.motion.target != ScrollTarget::Main {
            self.motion = Motion { target: ScrollTarget::Main, ..Default::default() };
        } else if touchpad {
            self.motion.fling.hold();
        } else {
            self.motion.fling = Fling::default();
        }
        if !touchpad {
            self.motion.glide -= py;
            if let Some(b) = &mut self.book {
                b.view.scroll(-px, 0.0);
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
            let (px, py) = (px * reach(b.view.w / k), py * reach(b.view.h / k));
            self.motion.fling.drag(now, [-px, -py]);
            b.view.scroll(-px, -py);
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
            reach(b.view.h / self.k as f64)
        } else if self.md.is_some() {
            reach(self.md_area().h as f64)
        } else {
            1.0
        }
    }

    fn glide(&mut self, dy: f64) {
        if self.motion.target != ScrollTarget::Main {
            self.motion = Motion { target: ScrollTarget::Main, ..Default::default() };
        }
        self.motion.glide += dy;
        self.show_bar();
    }

    fn zoom(&mut self, by: f64) {
        let a = self.area();
        let at = self.pointer.map(|(x, y)| ((x * self.k) as f64 - a[0] as f64, (y * self.k) as f64 - a[1] as f64));
        let at = at.filter(|p| p.0 >= 0.0 && p.1 >= 0.0).unwrap_or((a[2] as f64 / 2.0, a[3] as f64 / 2.0));
        self.zoom_at(by, at);
    }

    fn zoom_middle(&mut self, by: f64) {
        let a = self.area();
        self.zoom_at(by, (a[2] as f64 / 2.0, a[3] as f64 / 2.0));
    }

    fn zoom_at(&mut self, by: f64, at: (f64, f64)) {
        self.halt();
        if let Some(b) = &mut self.book {
            b.view.zoom(by, at.0, at.1);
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
            b.view.set_fit(f);
        }
    }

    // ------------------------------------------------------------ selection

    /// Place in the text nearest to a point, and its distance in points.
    fn caret(&self, x: f32, y: f32) -> Option<(Caret, usize, f32)> {
        let a = self.area();
        let b = self.book.as_ref()?;
        let (page, u, v) = b.view.nearest((x * self.k) as f64 - a[0] as f64, (y * self.k) as f64 - a[1] as f64)?;
        let t = b.pool.text(page)?;
        let (w, h) = b.view.page_size(page);
        let (px, py) = ((u * w as f64 / b.view.scale) as f32, (v * h as f64 / b.view.scale) as f32);
        let (i, far) = t.nearest(px, py)?;
        let after = t.past_middle(i, px, py);
        Some(((page, i + after as usize), i, far))
    }

    /// Whether the text of the page at a point has been read; asks for it if not.
    fn text_ready(&self, x: f32, y: f32) -> bool {
        let a = self.area();
        let Some(b) = &self.book else { return true };
        let at = b.view.nearest((x * self.k) as f64 - a[0] as f64, (y * self.k) as f64 - a[1] as f64);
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
        let from = b.find.as_ref().map_or(b.view.current(), |f| f.from);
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
                b.view.reveal(page, r);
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
            let from = b.view.spot();
            to(&mut b.view);
            if b.view.spot().page != from.page {
                b.back.push(from);
                b.ahead.clear();
            }
        }
    }

    fn travel(&mut self, back: bool) {
        self.halt();
        if let Some(b) = &mut self.book {
            let (from, to) = if back { (&mut b.back, &mut b.ahead) } else { (&mut b.ahead, &mut b.back) };
            if let Some(s) = from.pop() {
                to.push(b.view.spot());
                b.view.go(s);
            }
        }
    }

    fn follow(&mut self, t: Target) {
        match t {
            Target::Uri(u) => browse(&u),
            Target::Page { index, x, y } => {
                let Some(b) = &self.book else { return };
                let y = y.and_then(|y| {
                    let p = b.doc.pages.page(&b.doc, index).ok()?;
                    let at = page_matrix(&p, 1.0).0.apply(x.unwrap_or(p.crop_box.x0), y).1 / p.size().1;
                    (0.0..=1.0).contains(&at).then_some(at)
                });
                let above = 24.0 * self.k as f64;
                self.jump(|v| match y {
                    Some(y) => {
                        v.go(Spot { page: index, y });
                        v.scroll(0.0, -above);
                    }
                    None => v.go_page(index),
                });
            }
        }
    }

    fn link_at(&mut self, x: f32, y: f32) -> Option<Link> {
        let a = self.area();
        let (px, py) = ((x * self.k) as i32 - a[0], (y * self.k) as i32 - a[1]);
        let b = self.book.as_mut()?;
        if px < 0 || py < 0 {
            return None;
        }
        let at = b.view.visible().into_iter().find(|p| px >= p.x && py >= p.y && px < p.x + p.w && py < p.y + p.h)?;
        let page = b.doc.pages.page(&b.doc, at.page).ok()?;
        if b.links.len() > 64 {
            b.links.clear();
        }
        let links = b.links.entry(at.page).or_insert_with(|| nav::links(&b.doc, &page));
        let m = page_matrix(&page, b.view.scale).0;
        let (u, v) = ((px - at.x) as f64, (py - at.y) as f64);
        links.iter().rev().find(|l| {
            let r = m.transform_rect(&l.rect);
            u >= r.x0 && u <= r.x1 && v >= r.y0 && v <= r.y1
        }).cloned()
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
        let Some((x, y)) = self.pointer else { return CursorIcon::Default };
        match self.drag {
            Drag::Pan { moved: true, .. } => return CursorIcon::Grabbing,
            Drag::Bar(_) | Drag::MdBar(_, _) => return CursorIcon::Default,
            Drag::Select | Drag::MdSelect | Drag::MdEditSelect => return CursorIcon::Text,
            _ => {}
        }
        if let Some(d) = self.edge_at(x, y) {
            return d.into();
        }
        if self.button_at(x, y) == Some(Button::PageField) {
            return CursorIcon::Text;
        }
        if self.header_shown() && y < HEADER || x < self.side() || self.modal() {
            return CursorIcon::Default;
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
                    if lay.check_at(lx, doc_y).is_some() || lay.link_at(lx, doc_y).is_some() {
                        return CursorIcon::Pointer;
                    }
                }
                return CursorIcon::Text;
            }
            return CursorIcon::Default;
        }
        if x > self.logical().0 - BAR_GRAB && self.thumb().is_some() {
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
        matches!(self.mode, Mode::Password { .. } | Mode::Message { .. })
    }

    /// The pointer moved to a place in pixels, or left.
    pub fn point(&mut self, at: Option<(f64, f64)>) {
        self.pointer = at.map(|(x, y)| (x as f32 / self.k, y as f32 / self.k));
        self.dirty = true;
        let Some((x, y)) = self.pointer else {
            self.reveal = false;
            self.rest = None;
            return;
        };
        self.reveal = self.fullscreen && y < if self.reveal { HEADER + 12.0 } else { 3.0 };
        let b = self.button_at(x, y);
        if b != self.rest.map(|r| r.0) {
            self.rest = b.map(|b| (b, Instant::now()));
        }
        match &mut self.drag {
            Drag::None => {
                if x > self.logical().0 - BAR_GRAB {
                    self.show_bar();
                }
            }
            Drag::Pan { x: lx, y: ly, from, moved } => {
                if *moved || (x - from.0).hypot(y - from.1) > 4.0 {
                    let (dx, dy) = ((x - *lx) * self.k, (y - *ly) * self.k);
                    (*lx, *ly, *moved) = (x, y, true);
                    if let Some(b) = &mut self.book {
                        b.view.scroll(-dx as f64, -dy as f64);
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
                        b.view.go_progress(((y - grab - top) / room.max(1.0)) as f64);
                    }
                }
                self.show_bar();
            }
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
        let Some((x, y)) = self.pointer else { return };
        if !down {
            let drag = std::mem::replace(&mut self.drag, Drag::None);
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
                if let Some(t) = self.link_at(x, y).filter(|_| !middle).and_then(|l| l.target(&self.book.as_ref()?.doc)) {
                    self.follow(t);
                }
            }
            return;
        }
        self.halt();
        self.rest = None;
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
        if let Some([all, before, next, close]) = self.find_areas() {
            if close.has(x, y) {
                return self.close_find();
            } else if before.has(x, y) || next.has(x, y) {
                return self.step(next.has(x, y));
            } else if all.has(x, y) {
                return self.open_find();
            }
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
            // Page thumbnail click -> jump to page
            if self.active_side_tab() == SideTab::Pages {
                if let Some(page) = self.row_at(x, y) {
                    self.jump(|v| v.go_page(page));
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
            // PDF Outline click
            if let Some(i) = self.row_at(x, y).map(|r| self.rows()[r]) {
                let Some(b) = &mut self.book else { return };
                let item = &b.outline[i];
                let parent = item.parent;
                let target = item.target(&b.doc);
                let fold = 10.0 + indent(item.level) + 18.0;
                if parent && (x < fold || target.is_none()) {
                    if !b.open.remove(&i) {
                        b.open.insert(i);
                        // Read when it is opened for the first time.
                        if let (Some(id), false) = (item.id, b.outline.get(i + 1).is_some_and(|n| n.level > item.level)) {
                            let (seq, tell, doc, item) = (self.seq, self.tell.clone(), b.doc.clone(), item.clone());
                            let _ = std::thread::Builder::new().name("outline".into()).stack_size(64 << 20).spawn(move || {
                                let items = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nav::below(&doc, &item)));
                                tell(Event::Below { seq, id, items: items.unwrap_or_default() });
                            });
                        }
                    }
                } else if let Some(t) = target {
                    self.follow(t);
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
                    let mut jumped_slug = false;
                    let mut toggled = false;
                    if let Some(md) = &mut self.md {
                        let doc_y = (y - r.y) + md.read_scroll;
                        let lx = x - r.x;
                        let lay = md.ensure_layout(fonts, r.w);
                        if let Some(line_idx) = lay.check_at(lx, doc_y) {
                            let mut src = md.editor.text.clone();
                            if markdown::toggle_task_line(&mut src, line_idx) {
                                md.editor.replace_all(src);
                                md.sync_blocks();
                                md.layout = None;
                                toggled = true;
                            }
                        } else if let Some(target) = lay.link_at(lx, doc_y).map(str::to_string) {
                            if let Some(slug) = target.strip_prefix('#') {
                                if let Some(h) = lay.headings.iter().find(|h| h.slug.eq_ignore_ascii_case(slug)) {
                                    let total = lay.total_h;
                                    md.read_scroll = h.y.clamp(0.0, (total - r.h).max(0.0));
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
                    if let Some(u) = open_uri {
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
        if x > self.logical().0 - BAR_GRAB {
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
            Button::Save => self.save_markdown(false),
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
                let wide = self.book.as_ref().is_some_and(|b| b.view.fit == Fit::Width);
                self.fit(if wide { Fit::Page } else { Fit::Width });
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
            Mode::Read => {}
        }
        let ch = if let Key::Character(c) = key { c.to_lowercase() } else { String::new() };
        if self.ctrl {
            match ch.as_str() {
                "o" => return self.choose(),
                "n" => return self.new_markdown(),
                "q" | "w" => return self.asks.push(Ask::Quit),
                "f" => return self.open_find(),
                "s" if self.md.is_some() => return self.save_markdown(self.shift),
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
                "+" | "=" if self.md.is_some() => return self.zoom_middle(1.15),
                "-" | "_" if self.md.is_some() => return self.zoom_middle(1.0 / 1.15),
                "c" if self.book.is_some() => return self.copy(false),
                "a" if self.book.is_some() => {
                    let b = self.book.as_mut().unwrap();
                    b.select = Some(((0, 0), (b.view.count - 1, usize::MAX)));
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
                let v = &mut self.book.as_mut().unwrap().view;
                if v.visible().iter().any(|p| p.w as f64 > v.w) {
                    v.scroll(if on { line } else { -line }, 0.0);
                } else {
                    let p = v.current();
                    self.halt();
                    self.book.as_mut().unwrap().view.go_page(if on { p + 1 } else { p.saturating_sub(1) });
                    self.show_bar();
                }
            }
            Some(NamedKey::F9) => self.click(Button::Outline),
            _ => match ch.as_str() {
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
        if let Some(z) = self.zoomed.filter(|_| !self.eager) {
            let until = z + Duration::from_millis(70);
            if now < until {
                return self.wait(until); // stretch what there is meanwhile
            }
            self.zoomed = None;
        }
        let Some(b) = &mut self.book else { return };
        let v = &b.view;
        let seen = v.visible();
        let mut wants = Vec::new();
        let mut parts = HashMap::new();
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
            // What was asked for is kept as long as it will do; also check any cached crop covering `near`.
            let old = b
                .parts
                .get(&p.page)
                .filter(|o| o.scale == v.scale)
                .map(|o| o.part)
                .filter(|o| o[0] <= near[0] && o[1] <= near[1] && o[0] + o[2] >= near[0] + near[2] && o[1] + o[3] >= near[1] + near[3])
                .or_else(|| b.pool.covering(p.page, v.scale, near).map(|k| k.part));
            let [x, y, w, h] = grow(0, 0);
            let tile = |i: i32, j: i32, [tw, th]: [i32; 2]| [i * tw, j * th, tw.min(p.w - i * tw), th.min(p.h - j * th)];
            let key = |part| Part { page: p.page, scale: v.scale, part };
            match b.pool.tiled(p.page, all, SAMPLE[0] as i64 * SAMPLE[1] as i64) {
                _ if old.is_some_and(|o| b.pool.has(&key(o))) => {}
                Some(false) => {}
                Some(true) => {
                    // They stay as they are while the page moves.
                    let mut tiles = Vec::new();
                    for j in y / TILE[1]..=(y + h - 1) / TILE[1] {
                        for i in x / TILE[0]..=(x + w - 1) / TILE[0] {
                            let off = ((i * 2 + 1) * TILE[0] / 2 - x - w / 2, (j * 2 + 1) * TILE[1] / 2 - y - h / 2);
                            tiles.push((off.0.abs() + off.1.abs(), tile(i, j, TILE)));
                        }
                    }
                    tiles.sort_by_key(|t| t.0);
                    wants.extend(tiles.into_iter().map(|(_, part)| (key(part), (p.w, p.h))));
                    continue;
                }
                None => {
                    // By itself, or its time says nothing.
                    wants.push((key(tile((x + w / 2) / SAMPLE[0], (y + h / 2) / SAMPLE[1], SAMPLE)), (p.w, p.h)));
                    continue;
                }
            }
            let part = old.unwrap_or_else(|| match all <= WHOLE && !b.pool.slow(p.page, all) {
                true => [0, 0, p.w, p.h],
                false => grow(vw / 8, vh / 3),
            });
            let key = key(part);
            parts.insert(p.page, key);
            wants.push((key, (p.w, p.h)));
        }
        let in_sight = wants.len();
        if let (Some(first), Some(last)) = (seen.first(), seen.last()) {
            // The next one the way it moves, where it will stop, and the other.
            let left = self.motion.glide + self.motion.fling.left()[1];
            let (mut next, mut other) = (last.page + 1, first.page.wrapping_sub(1));
            if left < 0.0 {
                (next, other) = (other, next);
            }
            let stop = Some(v.page_after(left)).filter(|p| ![next, other].contains(p) && !(first.page..=last.page).contains(p));
            for page in [Some(next), stop, Some(other)].into_iter().flatten() {
                if page < v.count {
                    let (w, h) = v.page_size(page);
                    if w as i64 * h as i64 <= WHOLE {
                        wants.push((Part { page, scale: v.scale, part: [0, 0, w, h] }, (w, h)));
                    }
                }
            }
        }
        b.parts = parts;
        b.pool.want(wants, in_sight);

        // Request sidebar page thumbnails ONLY when the sidebar is open on the Pages tab.
        let want_pages = self.sidebar && self.active_side_tab() == SideTab::Pages;
        if want_pages {
            if let Some(cur) = self.book.as_ref().map(|b| b.view.current()) {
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
        self.opening.is_none() && self.motion.glide == 0.0 && self.book.as_ref().is_none_or(|b| b.pool.idle()) && thumbs_ok
    }

    /// Draw the window. Returns whether to go on right away.
    pub fn draw(&mut self, px: &mut [u32]) -> bool {
        let now = Instant::now();
        self.dirty = false;
        self.wake_at = None;
        let mut moving = self.tick(now);
        if let (Drag::Select, Some((_, y))) = (self.drag, self.pointer) {
            // Past the edges, the page goes along.
            let (top, bottom) = (self.header() + 12.0, self.logical().1 - 12.0);
            let past = (y - bottom).max(0.0) + (y - top).min(0.0);
            if past != 0.0 {
                if let Some(b) = &mut self.book {
                    b.view.scroll(0.0, (past.clamp(-80.0, 80.0) * 0.25 * self.k) as f64);
                }
                self.extend();
                moving = true;
            }
        }
        self.want(now);
        let mut f = Frame { px, w: self.w, h: self.h };
        let a = self.area();
        f.fill([a[0], a[1], a[2], a[3]], pack(CANVAS));
        if self.md.is_some() {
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
        let a = self.area();
        let Some(b) = &self.book else { return };
        let mut missing = None;
        let mut broken = None;
        for p in b.view.visible() {
            let at = Placed { x: p.x + a[0], y: p.y + a[1], ..p };
            let (x0, y0) = (at.x.max(a[0]), at.y.max(a[1]));
            let (x1, y1) = ((at.x + at.w).min(a[0] + a[2]), (at.y + at.h).min(a[1] + a[3]));
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let on = [x0, y0, x1 - x0, y1 - y0];
            let shot = b.pool.best(p.page, b.view.scale, [x0 - at.x, y0 - at.y, on[2], on[3]]);
            match shot {
                Some(s) if s.px.is_empty() => {
                    f.fill(on, 0xffffff);
                    broken = Some(on);
                }
                Some(s) => {
                    picture(f, &s, &at, on, b.view.scale);
                    // Tiles that are there.
                    for t in b.pool.exact(p.page, b.view.scale) {
                        if !Arc::ptr_eq(&t, &s) {
                            copy(f, &t, &at, on);
                        }
                    }
                }
                None => {
                    f.fill(on, 0xffffff);
                    missing = missing.or(Some(on));
                }
            }
        }
        let k = self.k;
        let mut note = |text: &str, on: [i32; 4]| {
            let r = on.map(|v| v as f32 / k);
            let w = self.fonts.width(text, 14.0) + 32.0;
            let area = Area::new(r[0] + (r[2] - w) / 2.0, r[1] + r[3] / 2.0 - 18.0, w, 36.0);
            let mut p = Painter::new(area, k, self.fonts);
            p.label(text, area, 14.0, [0x77, 0x77, 0x7c]);
            f.over(&p.pix, (area.x * k) as i32, (area.y * k) as i32);
        };
        if let Some(on) = broken {
            note("This page can’t be drawn", on);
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
        let a = self.area();
        let Some(b) = &self.book else { return };
        let select = self.selected();
        for p in b.view.visible() {
            let k = b.view.scale as f32;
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
        let near = self.pointer.is_some_and(|(x, y)| x > self.logical().0 - BAR_GRAB && y > self.header());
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
        let md_dirty = self.md.as_ref().is_some_and(|m| m.editor.dirty);
        let title = if let Some(b) = &self.book {
            name(&b.path)
        } else if let Some(md) = &self.md {
            if md.editor.dirty { format!("{} •", md.name()) } else { md.name() }
        } else {
            "Corpeti PDF".into()
        };
        let percent = if let Some(b) = &self.book {
            format!("{:.0}%", b.view.percent())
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
                let on = b == Button::Outline && look.sidebar;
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
                    if look.md_dirty { ACCENT } else { DIM }
                } else if on {
                    ACCENT
                } else {
                    TEXT
                };
                let icon = match b {
                    Button::Outline => if look.layers_only { Icon::Layers } else { Icon::Outline },
                    Button::Open => Icon::Folder,
                    Button::Save => Icon::Save,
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
            Button::Find => "Find  Ctrl+F",
            Button::PageField => "Go to page  Ctrl+G",
            Button::Fit if self.book.as_ref().is_some_and(|b| b.view.fit == Fit::Width) => "Fit page  Ctrl+2",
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
                if tab == SideTab::Layers { b.layers.len() } else { b.outline.len() },
            )
        } else if let Some(md) = &self.md {
            (md.blocks_ver as usize, md.blocks.iter().filter(|b| matches!(b, Block::Heading { .. })).count())
        } else {
            return;
        };
        let look = SideLook {
            h,
            k: self.k,
            scroll: self.side_scroll,
            hover: self.pointer.and_then(|(x, y)| self.row_at(x, y)),
            open: open_hash,
            items: item_count,
            seq: self.seq ^ (w as u64) << 32,
            tab,
            tab_count: tabs.len(),
            layers_hash,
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
                    if look.hover == Some(r) {
                        p.rect(Area::new(6.0, y, w - 12.0, ROW), 6.0, RAISED, 1.0);
                    }
                    let x = 12.0 + indent(lvl.saturating_sub(1) as usize);
                    let t = self.fonts.elide(title, 13.0, (w - x - 18.0).max(20.0));
                    p.text(&t, x, y + ROW / 2.0 + 4.5, 13.0, if lvl <= 1 { TEXT } else { [0xc9, 0xc8, 0xc6] });
                }
            } else if let Some(b) = &self.book {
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
            p.rect(Area::new(w - 1.0, top, 1.0, h - top), 0.0, EDGE, 1.0);
            let pix = p.pix;
            self.side_cache = Some((look, pix));
        }
        f.over(&self.side_cache.as_ref().unwrap().1, 0, (top * self.k).round() as i32);
    }

    fn draw_side_pages(&mut self, f: &mut Frame, w: f32, top: f32, h: f32, tabs: &[(SideTab, &'static str)]) {
        let Some(b) = &self.book else { return };
        let k = self.k;
        let cur_page = b.view.current();
        let hover = self.pointer.and_then(|(x, y)| self.row_at(x, y));
        let (max_w, max_h, mw_px, mh_px) = thumb_box(w, k);

        let all = Area::new(0.0, top, w, h - top);
        let mut p = Painter::new(all, k, self.fonts);
        p.rect(all, 0.0, BAR, 1.0);

        let mut cur_y = top;
        if tabs.len() > 1 {
            draw_side_tab_strip(&mut p, w, cur_y, SideTab::Pages, tabs);
            cur_y += SIDE_TABS;
        }
        let list_top = cur_y + 6.0;
        let first = (self.side_scroll / THUMB_ROW).floor().max(0.0) as usize;
        let mut blits: Vec<(Arc<Thumb>, [i32; 4])> = Vec::new();

        for page in first..b.view.count {
            let slot_y = list_top + page as f32 * THUMB_ROW - self.side_scroll;
            if slot_y > h {
                break;
            }
            if slot_y + THUMB_ROW < cur_y {
                continue;
            }
            let active = page == cur_page;
            if hover == Some(page) {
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
            if active {
                p.rect(Area::new(card_x - 3.0, card_y - 3.0, pw + 6.0, ph + 6.0), 3.5, ACCENT, 1.0);
            } else {
                p.rect(Area::new(card_x - 1.0, card_y - 1.0, pw + 2.0, ph + 2.0), 1.5, EDGE, 0.9);
            }
            p.rect(Area::new(card_x, card_y, pw, ph), 0.0, [0xf8, 0xf8, 0xf6], 1.0);
            if let Some(t) = thumb.filter(|t| !t.px.is_empty()) {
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
            p.text(&lbl, (w - lw) * 0.5, slot_y + 10.0 + max_h + 19.0, 11.8, if active { ACCENT } else { DIM });
        }

        // Re-paint top tab strip over any scrolled card peeking up into it
        if tabs.len() > 1 {
            p.rect(Area::new(0.0, top, w, SIDE_TABS), 0.0, BAR, 1.0);
            draw_side_tab_strip(&mut p, w, top, SideTab::Pages, tabs);
        }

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

        // Blit rendered thumbnail bitmaps directly onto the framebuffer, clipped below tabs.
        let clip_top = (cur_y * k).round() as i32;
        let clip_w = ((w - 1.0) * k).round().max(0.0) as i32;
        let clip_h = ((h * k).round() as i32 - clip_top).max(0);
        let clip = [0, clip_top, clip_w, clip_h];
        for (thumb, dst) in blits {
            blit_thumb(f, &thumb, dst, clip);
        }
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
                let Some((x, y)) = self.pointer.filter(|_| self.drag == Drag::None) else { return };
                if x < self.side() || self.header_shown() && y < HEADER {
                    return;
                }
                let uri = if self.book.is_some() {
                    self.link_at(x, y).and_then(|l| match l.target(&self.book.as_ref()?.doc)? {
                        Target::Uri(u) => Some(u),
                        _ => None,
                    })
                } else if let Some(r) = self.md_panes().1.filter(|r| r.has(x, y)) {
                    let fonts = self.fonts;
                    self.md.as_mut().and_then(|md| {
                        let doc_y = (y - r.y) + md.read_scroll;
                        md.ensure_layout(fonts, r.w).link_at(x - r.x, doc_y).map(str::to_string)
                    })
                } else {
                    None
                };
                let Some(u) = uri else { return };
                let t = self.fonts.elide(&u, 12.5, (w - self.side()) * 0.7);
                let cw = self.fonts.width(&t, 12.5) + 20.0;
                let bot = if self.md.as_ref().is_some_and(|m| m.view != MdView::Read) { STATUS_BAR } else { 0.0 };
                let side = if y > h - 60.0 - bot && x < self.side() + cw + 20.0 { w - cw - 8.0 } else { self.side() + 8.0 };
                self.card(f, Area::new(side, h - 36.0 - bot, cw, 28.0), |p, a| p.label(&t, a, 12.5, TEXT));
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
            let badge_w = if is_markdown(&s.path) { 30.0 } else { 0.0 };
            let t = self.fonts.elide(&name(&s.path), 14.0, a.w - 24.0 - badge_w);
            p.text(&t, a.x + 12.0, a.y + 19.0, 14.0, TEXT);
            if is_markdown(&s.path) {
                let pill = Area::new(a.x + a.w - 38.0, a.y + 8.0, 26.0, 16.0);
                p.rect(pill, 4.0, RAISED, 1.0);
                p.label("MD", pill, 10.0, ACCENT);
            }
            let dir = s.path.parent().map_or(String::new(), |d| d.display().to_string());
            let dir = match std::env::var("HOME") {
                Ok(home) if dir.starts_with(&home) => format!("~{}", &dir[home.len()..]),
                _ => dir,
            };
            let t = self.fonts.elide(&dir, 12.0, a.w - 24.0);
            p.text(&t, a.x + 12.0, a.y + 35.5, 12.0, DIM);
        }
        f.over(&p.pix, 0, (HEADER * self.k).round() as i32);
    }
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
    if let Ok(mut c) = std::process::Command::new("xdg-open").arg(uri).spawn() {
        std::thread::spawn(move || c.wait());
    }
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
    let (w, rows) = (f.w, on[1] as usize..(on[1] + on[3]) as usize);
    let line = |(i, row): (usize, &mut [u32])| {
        let row = &mut row[on[0] as usize..(on[0] + on[2]) as usize];
        let Some((y, ty)) = place(((on[1] - at.y + i as i32) as f64 + 0.5) * ky - 0.5, py, ph) else { return row.fill(0xffffff) };
        let a = &s.px[y as usize * pw as usize..][..pw as usize];
        let b = &s.px[(y as i32 + 1).min(ph - 1) as usize * pw as usize..][..pw as usize];
        for (d, c) in row.iter_mut().zip(&cols) {
            *d = match *c {
                None => 0xffffff,
                Some((x, tx)) => {
                    let (x, n) = (x as usize, (x as usize + 1).min(pw as usize - 1));
                    mix(mix(a[x], a[n], tx), mix(b[x], b[n], tx), ty)
                }
            };
        }
    };
    let px = &mut f.px[rows.start * w..rows.end * w];
    // Never on the threads that draw pages: they may be busy for seconds, and
    // the window would stand still.
    static WINDOW: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    match WINDOW.get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(4).thread_name(|_| "window".into()).build().ok()) {
        Some(p) => p.install(|| px.par_chunks_exact_mut(w).enumerate().with_min_len(32).for_each(line)),
        None => px.chunks_exact_mut(w).enumerate().for_each(line),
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
}
