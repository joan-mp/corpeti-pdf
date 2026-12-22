//! Pages drawn in the background. The window says what it wants, most urgent
//! first; workers draw what is missing, and stop drawing what it no longer
//! wants.

use crate::djvu::DjvuDoc;
use corpeti_core::render::{page_matrix, Cancel, Renderer};
use corpeti_core::text::PageText;
use corpeti_core::{Document, Matrix, Page};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Backing document for one virtual page (PDF or DjVu).
#[derive(Clone)]
pub enum PageSource {
    Pdf(Arc<Document>),
    Djvu(Arc<DjvuDoc>),
}

/// One virtual page in an open/edited PDF or DjVu (supports reorder, duplicate,
/// delete, rotate, and inserting pages from other PDF documents with zero disk I/O).
#[derive(Clone)]
pub struct PageEntry {
    pub doc: Option<Arc<Document>>,
    pub source: PageSource,
    pub doc_id: usize,
    pub page: usize,
    pub rotate_delta: i32,
}

impl PageEntry {
    pub fn pdf(doc: Arc<Document>, doc_id: usize, page: usize, rotate_delta: i32) -> Self {
        PageEntry {
            doc: Some(doc.clone()),
            source: PageSource::Pdf(doc),
            doc_id,
            page,
            rotate_delta,
        }
    }

    pub fn djvu(djvu: Arc<DjvuDoc>, doc_id: usize, page: usize, rotate_delta: i32) -> Self {
        PageEntry {
            doc: None,
            source: PageSource::Djvu(djvu),
            doc_id,
            page,
            rotate_delta,
        }
    }

    pub fn size_pt(&self) -> (f64, f64) {
        match &self.source {
            PageSource::Pdf(doc) => {
                if let Ok(mut p) = doc.pages.page(doc, self.page) {
                    p.rotate = (p.rotate + self.rotate_delta).rem_euclid(360);
                    p.size()
                } else {
                    (612.0, 792.0)
                }
            }
            PageSource::Djvu(djvu) => {
                let (w, h) = djvu.page_size_pt(self.page);
                if self.rotate_delta.rem_euclid(180) == 90 { (h, w) } else { (w, h) }
            }
        }
    }

    /// Unrotated page user-space crop box and effective display rotation (works for both PDF and DjVu).
    pub fn page_box_and_rot(&self) -> Option<(corpeti_core::geom::Rect, i32)> {
        match &self.source {
            PageSource::Pdf(doc) => {
                let p = doc.pages.page(doc, self.page).ok()?;
                Some((p.crop_box, (p.rotate + self.rotate_delta).rem_euclid(360)))
            }
            PageSource::Djvu(djvu) => {
                let (w, h) = djvu.page_size_pt(self.page);
                Some((corpeti_core::geom::Rect::new(0.0, 0.0, w, h), self.rotate_delta.rem_euclid(360)))
            }
        }
    }
}

/// Semantic kind of an internal PDF cross-reference, used to frame hover previews intelligently.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RefKind {
    #[default]
    General,
    Figure,
    Table,
    Equation,
    Citation,
    Section,
    Definition,
    Theorem,
    Footnote,
}

impl RefKind {
    pub fn label(self) -> Option<&'static str> {
        match self {
            RefKind::General => None,
            RefKind::Figure => Some("Figure"),
            RefKind::Table => Some("Table"),
            RefKind::Equation => Some("Equation"),
            RefKind::Citation => Some("Reference"),
            RefKind::Section => Some("Section"),
            RefKind::Definition => Some("Definition"),
            RefKind::Theorem => Some("Theorem"),
            RefKind::Footnote => Some("Footnote"),
        }
    }
}

/// Pack a short reference number/token (e.g. `"1.2.3"` from `"thm.1.2.3"` or `"definition 1.2.3"`)
/// into a fixed `Copy` byte array for orphan-anchor healing across page breaks.
pub fn extract_ref_hint(dest_name: Option<&str>, link_text: &str) -> [u8; 12] {
    let mut out = [0u8; 12];
    let pick_num = |s: &str| -> Option<String> {
        // Find the last numeric dotted token like "1.2.3", "3.2", "12"
        let mut best: Option<&str> = None;
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit() {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                let tok = s[start..i].trim_end_matches('.');
                if !tok.is_empty() && tok.len() <= 12 {
                    best = Some(tok);
                }
            } else {
                i += 1;
            }
        }
        best.map(str::to_string)
    };
    let chosen = pick_num(link_text).or_else(|| dest_name.and_then(pick_num));
    if let Some(tok) = chosen {
        let b = tok.as_bytes();
        let n = b.len().min(out.len());
        out[..n].copy_from_slice(&b[..n]);
    }
    out
}

fn hint_str(hint: &[u8; 12]) -> &str {
    let len = hint.iter().position(|&b| b == 0).unwrap_or(hint.len());
    std::str::from_utf8(&hint[..len]).unwrap_or("")
}

fn contains_token(hay: &str, tok: &str) -> bool {
    if tok.is_empty() {
        return false;
    }
    hay.match_indices(tok).any(|(idx, _)| {
        let before_ok = idx == 0 || !hay.as_bytes()[idx - 1].is_ascii_alphanumeric();
        let after = idx + tok.len();
        let after_ok = after >= hay.len() || !hay.as_bytes()[after].is_ascii_alphanumeric();
        before_ok && after_ok
    })
}

/// Classify a PDF named destination string (e.g. LaTeX hyperref `"figure.1"`, `"cite.foo"`).
pub fn classify_dest_name(name: &str) -> RefKind {
    let s = name.trim().to_ascii_lowercase();
    if s.is_empty() {
        return RefKind::General;
    }
    let has_prefix = |ps: &[&str]| ps.iter().any(|p| s.starts_with(p));
    if has_prefix(&["figure.", "figure:", "figure_", "fig.", "fig:", "fig_", "subfigure.", "diagram.", "listing."])
        || s.contains(".figure.")
        || s.starts_with("figure") && s.as_bytes().get(6).is_some_and(|b| b.is_ascii_digit())
    {
        RefKind::Figure
    } else if has_prefix(&["table.", "table:", "table_", "tab.", "tab:", "tab_"])
        || s.contains(".table.")
        || s.starts_with("table") && s.as_bytes().get(5).is_some_and(|b| b.is_ascii_digit())
    {
        RefKind::Table
    } else if has_prefix(&["equation.", "equation:", "equation_", "eqn.", "eq.", "eq:", "eq_", "formula.", "ams."])
        || s.contains(".equation.")
    {
        RefKind::Equation
    } else if has_prefix(&["cite.", "cite:", "bib.", "bib:", "bibitem.", "ref."]) || s.contains("cite.") {
        RefKind::Citation
    } else if has_prefix(&["hfootnote.", "footnote.", "fn.", "foot."]) {
        RefKind::Footnote
    } else if has_prefix(&["definition.", "defn.", "def."]) {
        RefKind::Definition
    } else if has_prefix(&["theorem.", "thm.", "lemma.", "lem.", "proposition.", "prop.", "corollary.", "cor."]) {
        RefKind::Theorem
    } else if has_prefix(&["section.", "subsection.", "subsubsection.", "chapter.", "appendix.", "algorithm.", "part."]) {
        RefKind::Section
    } else {
        RefKind::General
    }
}

/// Classify a hovered link from the text inside the link rect and short prefix text immediately before it.
pub fn classify_link_text(link_text: &str, left_ctx: &str) -> RefKind {
    let lt = link_text.trim();
    let lc = left_ctx.trim_end();
    let lt_low = lt.to_ascii_lowercase();
    let ctx_low = format!("{} {}", lc.to_ascii_lowercase(), lt_low);

    let contains_word = |hay: &str, words: &[&str]| {
        words.iter().any(|w| {
            hay.match_indices(w).any(|(idx, _)| {
                let before_ok = idx == 0 || !hay.as_bytes()[idx - 1].is_ascii_alphabetic();
                let after = idx + w.len();
                let after_ok = after >= hay.len() || !hay.as_bytes()[after].is_ascii_alphabetic();
                before_ok && after_ok
            })
        })
    };

    if contains_word(&ctx_low, &["figure", "figures", "fig", "figs", "diagram", "plot", "chart", "scheme"]) {
        return RefKind::Figure;
    }
    if contains_word(&ctx_low, &["table", "tables", "tab", "tabs"]) {
        return RefKind::Table;
    }
    if contains_word(&ctx_low, &["equation", "equations", "eq", "eqs", "eqn", "eqns", "formula"]) {
        return RefKind::Equation;
    }
    if contains_word(&ctx_low, &["footnote", "footnotes"]) {
        return RefKind::Footnote;
    }
    if contains_word(&ctx_low, &["definition", "definitions", "def", "defn"]) {
        return RefKind::Definition;
    }
    if contains_word(&ctx_low, &["theorem", "theorems", "lemma", "lemmas", "proposition", "propositions", "corollary", "corollaries"]) {
        return RefKind::Theorem;
    }
    if contains_word(&ctx_low, &["section", "sections", "sec", "chapter", "appendix", "algorithm"]) {
        return RefKind::Section;
    }
    // Bracketed citations like "[12]", "[1, 2]", or bare number right after '[' / ',' inside brackets
    if (lt.starts_with('[') && lt.ends_with(']'))
        || lt_low.contains("et al")
        || (lt.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '-' || c == ' ')
            && !lt.is_empty()
            && lc.rfind('[').is_some_and(|b| lc.rfind(']').is_none_or(|e| b > e)))
    {
        return RefKind::Citation;
    }
    // Parenthesized equation numbers like "(1)" or "(3.2)" (excluding 4-digit years like "(2017)")
    if lt.starts_with('(') && lt.ends_with(')') && lt.len() >= 3 && lt.len() <= 7 {
        let inner = &lt[1..lt.len() - 1];
        if inner.chars().all(|c| c.is_ascii_digit() || c == '.') && !(inner.len() == 4 && inner.starts_with("19") || inner.starts_with("20")) {
            return RefKind::Equation;
        }
    }
    RefKind::General
}

/// High-DPI cropped preview rendered asynchronously for cross-reference hover popups.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PreviewReq {
    pub page: usize,
    /// Optional normalized horizontal target inside the page (`0..=1000`, `u16::MAX` = unspecified).
    pub focus_x_milli: u16,
    /// Normalized vertical target inside the page (0 = top, 1000 = bottom).
    pub focus_y_milli: u16,
    pub kind: RefKind,
    /// Optional short numeric label (e.g. `"1.2.3"`) used to heal LaTeX page-break orphan anchors.
    pub hint_num: [u8; 12],
    pub width: u32,
    pub height: u32,
}

pub struct PreviewShot {
    pub req: PreviewReq,
    /// Actual page rendered (may be `req.page + 1` when healing a LaTeX page-break orphan anchor).
    pub page: usize,
    /// Normalized target y on `self.page` (`0.0..=1.0`).
    pub resolved_y: f64,
    /// Refined semantic reference kind (after optional target-page text analysis).
    pub kind: RefKind,
    pub w: u32,
    pub h: u32,
    /// Normalized y inside the preview pixmap where the target anchor sits (`0.0..=1.0`).
    pub marker_y: f32,
    /// `0x00RRGGBB` pixel buffer.
    pub px: Vec<u32>,
}

/// A part of a page at a scale.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Key {
    pub page: usize,
    /// Pixels per point.
    pub scale: f64,
    /// x, y, width and height, in pixels of the page.
    pub part: [i32; 4],
}

pub struct Shot {
    pub key: Key,
    /// Size of the whole page at this scale.
    pub full: (i32, i32),
    /// 0x00RRGGBB; empty if the page could not be drawn.
    pub px: Vec<u32>,
}

/// What is known of the time a page takes, from the largest picture of it.
struct Cost {
    pixels: f64,
    secs: f64,
    /// Whether it grows with the pixels, as with a heavy shading, or is about
    /// the same for any size, as with many lines. None: not known yet.
    by_pixels: Option<bool>,
}

struct Cached {
    shot: Arc<Shot>,
    /// False once compression proved this tile is incompressible (e.g., noisy photo).
    packable: bool,
}

/// Losslessly compressed off-screen `Shot` kept inside the 64 MB `SPARE` budget.
struct PackedShot {
    key: Key,
    full: (i32, i32),
    len: usize,
    stride: usize,
    data: Vec<u8>,
}

/// Rendered low-res page thumbnail (`0x00RRGGBB`), cached in LRU order by
/// source identity `(doc_id, src_page, rotate_delta)` so reordering/duplicating
/// pages never re-renders thumbnails.
pub struct Thumb {
    pub doc_id: usize,
    pub src_page: usize,
    pub rotate_delta: i32,
    pub w: u32,
    pub h: u32,
    pub max_w: u32,
    pub max_h: u32,
    pub px: Vec<u32>,
}

type ThumbReq = (usize, usize, i32, u32, u32);

#[derive(Default)]
struct State {
    wants: Vec<(Key, (i32, i32))>,
    /// How many of them are in sight; the others may be soon.
    seen: usize,
    running: Vec<Job>,
    /// Uncompressed hot shots; most recently used last.
    shots: Vec<Cached>,
    /// Off-screen shots queued for background compression into `packed` (never stalls UI thread).
    pack_queue: Vec<Arc<Shot>>,
    /// Goes up when pictures are out of date: those being compressed at that
    /// moment must not come back.
    era: u64,
    /// Compressed off-screen shots; most recently used last.
    packed: Vec<PackedShot>,
    costs: HashMap<usize, Cost>,
    texts: HashMap<usize, Arc<PageText>>,
    text_wants: Vec<usize>,
    /// Thumbnail requests: `(doc_id, src_page, rotate_delta, max_w, max_h)` in priority order.
    thumb_wants: Vec<ThumbReq>,
    thumb_running: Option<(ThumbReq, Cancel)>,
    thumbs: Vec<Arc<Thumb>>,
    /// Floating cross-reference hover preview request & cached result.
    preview_want: Option<PreviewReq>,
    preview_running: Option<(PreviewReq, Cancel)>,
    preview: Option<Arc<PreviewShot>>,
    /// When something was last drawn, or done by who reads.
    stirred: Option<Instant>,
    closed: bool,
}

#[derive(Clone)]
struct Job {
    /// Area actually rendered by the worker (either a single tile/page, or the union box of `batch`).
    key: Key,
    /// Individual cache tiles sliced out of `key` when macro-batching vector-bound grid tiles.
    batch: Vec<Key>,
    full: (i32, i32),
    /// Only to have something to show until the real one is there.
    rough: bool,
    since: Instant,
    cancel: Cancel,
}

impl Job {
    fn covers_key(&self, k: &Key) -> bool {
        self.key == *k || self.batch.iter().any(|b| b == k)
    }
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    plan: RwLock<Vec<PageEntry>>,
    renderers: Mutex<HashMap<usize, Arc<Renderer>>>,
    djvus: Mutex<HashMap<usize, Arc<DjvuDoc>>>,
    wake: Box<dyn Fn() + Send + Sync>,
    /// Threads for rough pictures, if there ever is one.
    aside: OnceLock<Option<rayon::ThreadPool>>,
    /// Copies begun: to the clipboard and to the middle button.
    copies: [AtomicUsize; 2],
    /// Something was drawn since memory was last given back.
    drew: AtomicBool,
}

/// Boxes around something found, in points from the top left of its page.
pub type Boxes = Vec<[f32; 4]>;

pub struct Pool(Arc<Shared>);

/// One of them only for rough pictures.
const WORKERS: usize = 3;
const SEARCHERS: usize = 4;
/// Pages whose text is kept.
const TEXTS: usize = 64;
/// Maximum cached sidebar thumbnails (LRU).
const THUMBS: usize = 256;
/// Pages/tiles kept after they go out of sight (raw hot + compressed cold combined).
const SPARE: usize = 64 << 20;
/// Portion of `SPARE` kept uncompressed in RAM for instant micro-pans (~4 viewports).
const HOT_SPARE: usize = 32 << 20;
/// Maximum pixel area of one macro-batched union render for vector-bound grid tiles (~24 MB scratch).
const MACRO_MAX_PX: i64 = 6_000_000;
/// After that long with nothing to draw, memory is given back.
const REST: Duration = Duration::from_millis(1500);
/// What takes longer is slow: a rough picture comes first, only what is in
/// sight is drawn, and nothing ahead of time.
const SLOW: Duration = Duration::from_millis(1000);
/// Pixels of the real picture for one of the rough one.
const ROUGH: f64 = 16.0;
/// How much larger one picture must be than another to learn from their times.
const LARGER: f64 = 4.0;

impl Pool {
    pub fn new(doc: Arc<Document>, wake: Box<dyn Fn() + Send + Sync>) -> Pool {
        let initial_plan: Vec<PageEntry> = (0..doc.pages.count())
            .map(|page| PageEntry::pdf(doc.clone(), 0, page, 0))
            .collect();
        let mut renderers = HashMap::new();
        renderers.insert(0usize, Arc::new(Renderer::new(doc)));
        Self::spawn(initial_plan, renderers, HashMap::new(), wake)
    }

    pub fn new_djvu(djvu: Arc<DjvuDoc>, wake: Box<dyn Fn() + Send + Sync>) -> Pool {
        let initial_plan: Vec<PageEntry> = (0..djvu.page_count())
            .map(|page| PageEntry::djvu(djvu.clone(), 0, page, 0))
            .collect();
        let mut djvus = HashMap::new();
        djvus.insert(0usize, djvu);
        Self::spawn(initial_plan, HashMap::new(), djvus, wake)
    }

    fn spawn(
        initial_plan: Vec<PageEntry>,
        renderers: HashMap<usize, Arc<Renderer>>,
        djvus: HashMap<usize, Arc<DjvuDoc>>,
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Pool {
        let s = Arc::new(Shared {
            state: Default::default(),
            work: Condvar::new(),
            plan: RwLock::new(initial_plan),
            renderers: Mutex::new(renderers),
            djvus: Mutex::new(djvus),
            wake,
            aside: OnceLock::new(),
            copies: Default::default(),
            drew: Default::default(),
        });
        for _ in 0..WORKERS {
            let s = s.clone();
            // Deeply nested forms need the stack; it costs nothing unused.
            let _ = std::thread::Builder::new().name("page".into()).stack_size(64 << 20).spawn(move || s.work());
        }
        let t = s.clone();
        let _ = std::thread::Builder::new().name("text".into()).stack_size(64 << 20).spawn(move || t.read());
        let th = s.clone();
        let _ = std::thread::Builder::new().name("thumb".into()).stack_size(64 << 20).spawn(move || th.render_thumbs());
        Pool(s)
    }

    /// Replace the virtual page plan after reorder / rotate / duplicate / delete / merge / save.
    /// Keeps source-keyed thumbnails intact for unchanged `(doc_id, page)` entries.
    pub fn set_plan(&self, entries: Vec<PageEntry>) {
        {
            let mut rends = self.0.renderers.lock();
            let mut djvus = self.0.djvus.lock();
            for e in &entries {
                match &e.source {
                    PageSource::Pdf(doc) => {
                        rends.entry(e.doc_id).or_insert_with(|| Arc::new(Renderer::new(doc.clone())));
                    }
                    PageSource::Djvu(dj) => {
                        djvus.entry(e.doc_id).or_insert_with(|| dj.clone());
                    }
                }
            }
        }
        *self.0.plan.write() = entries;
        let mut s = self.0.state.lock();
        for r in &s.running {
            r.cancel.set();
        }
        s.shots.clear();
        s.pack_queue.clear();
        s.era += 1;
        s.packed.clear();
        s.texts.clear();
        s.costs.clear();
        s.preview = None;
        drop(s);
        self.0.work.notify_all();
    }

    /// Replace the entire document after saving, dropping old renderers and thumbnails so
    /// saved changes (watermarks, annotations, forms, redactions) render immediately.
    pub fn reset_after_save(&self, entries: Vec<PageEntry>) {
        {
            let mut rends = self.0.renderers.lock();
            let mut djvus = self.0.djvus.lock();
            rends.clear();
            djvus.clear();
            for e in &entries {
                match &e.source {
                    PageSource::Pdf(doc) => {
                        rends.entry(e.doc_id).or_insert_with(|| Arc::new(Renderer::new(doc.clone())));
                    }
                    PageSource::Djvu(dj) => {
                        djvus.entry(e.doc_id).or_insert_with(|| dj.clone());
                    }
                }
            }
        }
        *self.0.plan.write() = entries;
        let mut s = self.0.state.lock();
        for r in &s.running {
            r.cancel.set();
        }
        s.shots.clear();
        s.pack_queue.clear();
        s.era += 1;
        s.packed.clear();
        s.texts.clear();
        s.costs.clear();
        s.thumbs.clear();
        s.preview = None;
        drop(s);
        self.0.work.notify_all();
    }

    /// More has come of these pages of a DjVu document. What there was of them
    /// is shown until they are drawn again.
    pub fn grown(&self, doc_id: usize, pages: &[usize]) {
        let changed: Vec<usize> = {
            let plan = self.0.plan.read();
            (0..plan.len()).filter(|&i| plan[i].doc_id == doc_id && pages.contains(&plan[i].page)).collect()
        };
        let mut s = self.0.state.lock();
        for r in s.running.iter().filter(|r| changed.contains(&r.key.page)) {
            r.cancel.set();
        }
        let shots = std::mem::take(&mut s.shots);
        let mut kept = Vec::new();
        for mut c in shots.into_iter().rev() {
            if changed.contains(&c.shot.key.page) {
                if c.shot.px.is_empty() || kept.contains(&c.shot.key.page) {
                    continue;
                }
                kept.push(c.shot.key.page);
                // Not exactly the scale that is wanted: good enough until then.
                let mut key = c.shot.key;
                key.scale *= 1.0 - 1e-6;
                c.shot = Arc::new(Shot { key, full: c.shot.full, px: c.shot.px.clone() });
            }
            s.shots.push(c);
        }
        s.shots.reverse();
        s.pack_queue.retain(|q| !changed.contains(&q.key.page));
        s.era += 1;
        s.packed.retain(|p| !changed.contains(&p.key.page));
        s.texts.retain(|p, _| !changed.contains(p));
        s.costs.retain(|p, _| !changed.contains(p));
        s.thumbs.retain(|t| t.doc_id != doc_id || !pages.contains(&t.src_page));
        s.preview = None;
        drop(s);
        self.0.work.notify_all();
    }

    /// The text of a page, once it has been read.
    pub fn text(&self, page: usize) -> Option<Arc<PageText>> {
        let mut s = self.0.state.lock();
        if let Some(t) = s.texts.get(&page) {
            return Some(t.clone());
        }
        if !s.text_wants.contains(&page) {
            s.text_wants.push(page);
            if s.text_wants.len() > 8 {
                s.text_wants.remove(0);
            }
            self.0.work.notify_all();
        }
        None
    }

    /// Give the text between two places, each a page and a character of it.
    pub fn copy(&self, from: (usize, usize), to: (usize, usize), primary: bool, done: impl FnOnce(String) + Send + 'static) {
        let s = self.0.clone();
        let turn = s.copies[primary as usize].fetch_add(1, Ordering::Relaxed) + 1;
        let _ = std::thread::Builder::new().name("copy".into()).stack_size(64 << 20).spawn(move || {
            let mut out = String::new();
            for page in from.0..=to.0 {
                if s.copies[primary as usize].load(Ordering::Relaxed) != turn {
                    return; // something else was copied since
                }
                let Some(t) = s.text_of(page, &Cancel::default()) else { continue };
                let a = if page == from.0 { from.1 } else { 0 };
                let b = if page == to.0 { to.1 } else { usize::MAX };
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out += t.slice(a..b.min(t.chars.len()));
                if out.len() > 256 << 20 {
                    break;
                }
            }
            done(out);
        });
    }

    /// Look for text in every page, starting at `from` and going round.
    /// `tell` gets what is found in that order, and how many pages are done.
    pub fn search(&self, what: String, from: usize, count: usize, tell: impl Fn(Vec<(usize, Vec<Boxes>)>, usize) + Send + 'static) -> Cancel {
        let cancel = Cancel::default();
        let (s, stop) = (self.0.clone(), cancel.clone());
        let _ = std::thread::Builder::new().name("search".into()).spawn(move || {
            let (tx, rx) = std::sync::mpsc::sync_channel(64);
            let next = AtomicUsize::new(0);
            std::thread::scope(|sc| {
                for _ in 0..SEARCHERS {
                    let (s, stop, next, what, tx) = (&s, &stop, &next, &what, tx.clone());
                    let _ = std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(sc, move || loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= count || stop.is_set() {
                            return;
                        }
                        let t = s.text_of((from + i) % count, stop).unwrap_or_default();
                        let hits: Vec<Boxes> = t.find(what).into_iter().map(|r| t.boxes(r)).collect();
                        if tx.send((i, hits)).is_err() {
                            return;
                        }
                    });
                }
                drop(tx);
                // Back in order, a batch at a time.
                let (mut early, mut done, mut batch, mut told) = (BTreeMap::new(), 0, Vec::new(), std::time::Instant::now());
                for (i, hits) in rx {
                    early.insert(i, hits);
                    while let Some(h) = early.remove(&done) {
                        if !h.is_empty() {
                            batch.push(((from + done) % count, h));
                        }
                        done += 1;
                    }
                    if stop.is_set() {
                        return;
                    }
                    if done == count || told.elapsed().as_millis() >= 30 {
                        tell(std::mem::take(&mut batch), done);
                        told = std::time::Instant::now();
                    }
                }
            });
        });
        cancel
    }

    /// Set what is wanted, with each page's size in pixels.
    pub fn want(&self, wants: Vec<(Key, (i32, i32))>, seen: usize) {
        let mut s = self.0.state.lock();
        let any_packed = wants
            .iter()
            .any(|w| s.packed.iter().any(|p| p.key == w.0) || s.pack_queue.iter().any(|q| q.key == w.0));
        if s.wants == wants && s.seen == seen && !any_packed {
            return;
        }
        // Rescue any wanted shots still sitting in `pack_queue` (instant pointer move, 0 ms!).
        let mut qi = 0;
        while qi < s.pack_queue.len() {
            if wants.iter().any(|w| w.0 == s.pack_queue[qi].key) {
                let shot = s.pack_queue.remove(qi);
                if !s.shots.iter().any(|t| t.shot.key == shot.key) {
                    s.shots.push(Cached { shot, packable: true });
                }
            } else {
                qi += 1;
            }
        }
        // Extract any wanted tiles (plus any missing whole-page fallback for a visible page)
        // currently sitting in the compressed cache so they draw on this exact frame.
        let mut to_unpack = Vec::new();
        let seen_slice = &wants[..seen.min(wants.len())];
        let mut i = 0;
        while i < s.packed.len() {
            let p = &s.packed[i];
            let wanted = wants.iter().any(|w| w.0 == p.key);
            let needed_fallback = !wanted
                && p.key.part == [0, 0, p.full.0, p.full.1]
                && seen_slice.iter().any(|w| w.0.page == p.key.page)
                && !s.shots.iter().any(|t| {
                    t.shot.key.page == p.key.page
                        && !t.shot.px.is_empty()
                        && t.shot.key.part == [0, 0, t.shot.full.0, t.shot.full.1]
                })
                && !to_unpack.iter().any(|u: &PackedShot| {
                    u.key.page == p.key.page && u.key.part == [0, 0, u.full.0, u.full.1]
                });
            if wanted || needed_fallback {
                to_unpack.push(s.packed.remove(i));
            } else {
                i += 1;
            }
        }
        // Promote wanted raw shots to the MRU end so active tiles stay hot.
        s.touch_keys(&wants);
        // Never cancel a running macro-batch as long as ANY tile in the batch is still wanted!
        for r in &s.running {
            let still = if r.rough {
                wants[..seen.min(wants.len())].iter().any(|w| w.0.page == r.key.page)
            } else if !r.batch.is_empty() {
                r.batch.iter().any(|bk| wants.iter().any(|w| w.0 == *bk))
            } else {
                wants.iter().any(|w| w.0 == r.key)
            };
            if !still {
                r.cancel.set();
            }
        }
        (s.wants, s.seen) = (wants, seen);
        // Queue demoted off-screen tiles for background worker compression (NEVER compress on UI thread!).
        let to_pack = s.take_demotable();
        for shot in to_pack {
            if !s.pack_queue.iter().any(|q| q.key == shot.key) {
                s.pack_queue.push(shot);
            }
        }
        s.trim_budget();
        drop(s);

        if !to_unpack.is_empty() {
            let unpacked: Vec<Arc<Shot>> = to_unpack
                .into_iter()
                .filter_map(|p| {
                    let px = decompress_px(&p.data, p.len, p.stride)?;
                    Some(Arc::new(Shot { key: p.key, full: p.full, px }))
                })
                .collect();
            let mut s = self.0.state.lock();
            for shot in unpacked {
                if !s.shots.iter().any(|t| t.shot.key == shot.key) {
                    s.shots.push(Cached { shot, packable: true });
                }
            }
            s.trim_budget();
            drop(s);
        }
        self.0.work.notify_all();
    }

    /// Find any cached shot (hot or compressed) at `(page, scale)` that fully covers `rect`.
    pub fn covering(&self, page: usize, scale: f64, rect: [i32; 4]) -> Option<Key> {
        let covers = |k: &Key| {
            k.page == page
                && k.scale == scale
                && k.part[0] <= rect[0]
                && k.part[1] <= rect[1]
                && k.part[0] + k.part[2] >= rect[0] + rect[2]
                && k.part[1] + k.part[3] >= rect[1] + rect[3]
        };
        let s = self.0.state.lock();
        if let Some(t) = s.shots.iter().rev().find(|t| !t.shot.px.is_empty() && covers(&t.shot.key)) {
            return Some(t.shot.key);
        }
        s.packed.iter().rev().find(|p| covers(&p.key)).map(|p| p.key)
    }

    /// The best picture there is of part of a page: one that covers it at the
    /// right scale, or else the one that shows the most of it.
    pub fn best(&self, page: usize, scale: f64, part: [i32; 4]) -> Option<Arc<Shot>> {
        let mut s = self.0.state.lock();
        let score = |k: &Key| {
            let z = scale / k.scale;
            let p = k.part.map(|v| v as f64 * z);
            let over = |a: usize| (p[a] + p[a + 2]).min((part[a] + part[a + 2]) as f64) - p[a].max(part[a] as f64);
            let covered = over(0).max(0.0) * over(1).max(0.0) / (part[2] as f64 * part[3] as f64).max(1.0);
            (covered * 100.0).round() - (z.log2().abs()).min(50.0) / 100.0
        };
        let (i, _) = s.shots.iter().enumerate().filter(|(_, t)| t.shot.key.page == page).map(|(i, t)| (i, score(&t.shot.key))).max_by(|a, b| a.1.total_cmp(&b.1))?;
        let entry = s.shots.remove(i);
        let shot = entry.shot.clone();
        s.shots.push(entry);
        Some(shot)
    }

    /// Whether to draw it in tiles: it is slow, and they take no longer all
    /// together. None if it is slow, but a small sample has to tell.
    pub fn tiled(&self, page: usize, pixels: i64, sample: i64) -> Option<bool> {
        self.0.state.lock().tiled(page, pixels, sample)
    }

    /// Somebody is reading: not the time to give back memory.
    pub fn stir(&self) {
        self.0.state.lock().stirred = Some(Instant::now());
    }

    /// Whether there is a picture of the whole page, other than this one, that
    /// is not much worse.
    pub fn stand_in(&self, key: &Key) -> bool {
        let s = self.0.state.lock();
        let good = |k: &Key, full: (i32, i32)| k.page == key.page && k != key && k.part == [0, 0, full.0, full.1] && k.scale > key.scale * 0.7;
        s.shots.iter().any(|t| !t.shot.px.is_empty() && good(&t.shot.key, t.shot.full)) || s.packed.iter().any(|p| good(&p.key, p.full))
    }

    pub fn has(&self, key: &Key) -> bool {
        self.0.state.lock().has(key)
    }

    /// All there is of a page at this scale, refreshing their LRU order.
    pub fn exact(&self, page: usize, scale: f64) -> Vec<Arc<Shot>> {
        let mut s = self.0.state.lock();
        let mut out = Vec::new();
        let mut matched = Vec::new();
        let mut keep = Vec::with_capacity(s.shots.len());
        for t in s.shots.drain(..) {
            if t.shot.key.page == page && t.shot.key.scale == scale && !t.shot.px.is_empty() {
                out.push(t.shot.clone());
                matched.push(t);
            } else {
                keep.push(t);
            }
        }
        keep.extend(matched);
        s.shots = keep;
        out
    }

    /// Set which page thumbnails are visible in the sidebar (empty stops thumbnail work).
    pub fn want_thumbs(&self, pages: Vec<usize>, max_w: u32, max_h: u32) {
        let wants: Vec<ThumbReq> = {
            let plan = self.0.plan.read();
            pages
                .into_iter()
                .filter_map(|p| plan.get(p).map(|e| (e.doc_id, e.page, e.rotate_delta, max_w, max_h)))
                .collect()
        };
        let mut s = self.0.state.lock();
        if s.thumb_wants == wants {
            return;
        }
        if let Some((req, cancel)) = &s.thumb_running {
            if !wants.contains(req) {
                cancel.set();
            }
        }
        s.thumb_wants = wants;
        drop(s);
        self.0.work.notify_all();
    }

    /// Fetch a rendered thumbnail for virtual `page` if cached.
    pub fn thumb(&self, page: usize, max_w: u32, max_h: u32) -> Option<Arc<Thumb>> {
        let (doc_id, src_page, rotate_delta) = {
            let plan = self.0.plan.read();
            let e = plan.get(page)?;
            (e.doc_id, e.page, e.rotate_delta)
        };
        let s = self.0.state.lock();
        s.thumbs
            .iter()
            .rev()
            .find(|t| t.doc_id == doc_id && t.src_page == src_page && t.rotate_delta == rotate_delta && t.max_w == max_w && t.max_h == max_h)
            .cloned()
    }

    /// Request an asynchronous cropped cross-reference preview for a target page region.
    pub fn want_preview(&self, req: Option<PreviewReq>) {
        let mut s = self.0.state.lock();
        if s.preview_want == req {
            return;
        }
        if let Some((cur, cancel)) = &s.preview_running {
            if Some(*cur) != req {
                cancel.set();
            }
        }
        s.preview_want = req;
        if req.is_none() {
            s.preview = None;
        }
        drop(s);
        self.0.work.notify_all();
    }

    /// Fetch the rendered cross-reference preview if it matches `req`.
    pub fn preview(&self, req: PreviewReq) -> Option<Arc<PreviewShot>> {
        let s = self.0.state.lock();
        s.preview.as_ref().filter(|p| p.req == req).cloned()
    }

    /// Whether the requested cross-reference preview (if any) has finished rendering.
    pub fn preview_idle(&self) -> bool {
        let s = self.0.state.lock();
        match s.preview_want {
            None => true,
            Some(req) => s.preview_running.is_none() && s.preview.as_ref().is_some_and(|p| p.req == req),
        }
    }

    /// Whether all requested thumbnails are finished.
    pub fn thumbs_idle(&self) -> bool {
        let s = self.0.state.lock();
        s.thumb_running.is_none()
            && s.thumb_wants.iter().all(|&(did, sp, rot, mw, mh)| {
                s.thumbs
                    .iter()
                    .any(|t| t.doc_id == did && t.src_page == sp && t.rotate_delta == rot && t.max_w == mw && t.max_h == mh)
            })
    }

    /// Whether everything wanted is there.
    pub fn idle(&self) -> bool {
        let s = self.0.state.lock();
        s.running.is_empty() && s.next(Instant::now()).is_ok_and(|j| j.is_none())
    }

    /// Apply new Optional Content Group (layer) visibility overrides and re-render.
    pub fn set_layers(&self, overrides: impl IntoIterator<Item = (corpeti_core::object::ObjRef, bool)>) {
        let mut s = self.0.state.lock();
        for r in &s.running {
            r.cancel.set();
        }
        if let Some((_, c)) = &s.thumb_running {
            c.set();
        }
        if let Some((_, c)) = &s.preview_running {
            c.set();
        }
        s.shots.clear();
        s.pack_queue.clear();
        s.era += 1;
        s.packed.clear();
        s.thumbs.clear();
        s.texts.clear();
        s.preview = None;
        if let Some(r0) = self.0.renderers.lock().get(&0).cloned() {
            r0.set_layers(overrides);
        }
        drop(s);
        self.0.work.notify_all();
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let mut s = self.0.state.lock();
        s.closed = true;
        s.running.iter().for_each(|r| r.cancel.set());
        if let Some((_, c)) = &s.thumb_running {
            c.set();
        }
        if let Some((_, c)) = &s.preview_running {
            c.set();
        }
        drop(s);
        self.0.work.notify_all();
    }
}

impl State {
    fn has(&self, key: &Key) -> bool {
        self.shots.iter().any(|t| t.shot.key == *key)
            || self.pack_queue.iter().any(|q| q.key == *key)
            || self.packed.iter().any(|p| p.key == *key)
    }

    fn touch_keys(&mut self, wants: &[(Key, (i32, i32))]) {
        let mut hit = Vec::new();
        let mut rest = Vec::with_capacity(self.shots.len());
        for t in self.shots.drain(..) {
            if wants.iter().any(|w| w.0 == t.shot.key) {
                hit.push(t);
            } else {
                rest.push(t);
            }
        }
        rest.extend(hit);
        self.shots = rest;
    }

    fn slow(&self, page: usize, pixels: i64) -> bool {
        self.costs.get(&page).is_some_and(|c| {
            let more = if c.by_pixels == Some(false) { 1.0 } else { (pixels as f64 / c.pixels).min(ROUGH) };
            c.secs * more > SLOW.as_secs_f64()
        })
    }

    fn tiled(&self, page: usize, pixels: i64, sample: i64) -> Option<bool> {
        let Some(c) = self.costs.get(&page).filter(|_| self.slow(page, pixels)) else { return Some(false) };
        c.by_pixels.or((c.pixels < sample as f64 * LARGER).then_some(false))
    }

    /// A picture of a page is done. Rough ones compete with the real one, so
    /// their time tells nothing.
    fn add(&mut self, shot: Shot, took: Option<Duration>) {
        if let Some(took) = took {
            self.learn_size(shot.key.page, shot.px.len(), took);
        }
        self.packed.retain(|p| p.key != shot.key);
        self.pack_queue.retain(|q| q.key != shot.key);
        self.shots.push(Cached { shot: Arc::new(shot), packable: true });
        self.trim_budget();
    }

    fn learn_size(&mut self, page: usize, px_len: usize, took: Duration) {
        let (pixels, secs) = ((px_len as f64).max(1.0), took.as_secs_f64());
        let c = self.costs.entry(page).or_insert(Cost { pixels, secs, by_pixels: None });
        let (more, longer) = if pixels > c.pixels { (pixels / c.pixels, secs / c.secs) } else { (c.pixels / pixels, c.secs / secs) };
        if more >= LARGER && c.by_pixels.is_none() {
            // The first time there was more to load, so it is never exact.
            c.by_pixels = Some(longer > more.sqrt());
        }
        if pixels >= c.pixels {
            (c.pixels, c.secs) = (pixels, secs);
        }
    }

    /// Build a single macro-tile batch job when a vector-bound page (`by_pixels != Some(true)`)
    /// has multiple missing grid tiles at the same `(page, scale)`, so one display-list walk
    /// populates all of them into the deterministic tile cache at once.
    fn make_batch_job(&self, first: Key, full: (i32, i32), now: Instant, include_ahead: bool) -> Job {
        let running = |k: &Key| self.running.iter().any(|r| !r.cancel.is_set() && r.covers_key(k));
        let is_whole = first.part == [0, 0, full.0, full.1];
        let pixel_bound = self.costs.get(&first.page).is_some_and(|c| c.by_pixels == Some(true));
        if is_whole || pixel_bound {
            return Job { key: first, batch: Vec::new(), full, rough: false, since: now, cancel: Cancel::default() };
        }
        let mut batch = vec![first];
        let mut x0 = first.part[0];
        let mut y0 = first.part[1];
        let mut x1 = x0 + first.part[2];
        let mut y1 = y0 + first.part[3];
        let limit = if include_ahead { self.wants.len() } else { self.seen.min(self.wants.len()) };
        for (wk, _) in &self.wants[..limit] {
            if *wk == first || wk.page != first.page || wk.scale != first.scale {
                continue;
            }
            if wk.part == [0, 0, full.0, full.1] || self.has(wk) || running(wk) {
                continue;
            }
            let nx0 = x0.min(wk.part[0]);
            let ny0 = y0.min(wk.part[1]);
            let nx1 = x1.max(wk.part[0] + wk.part[2]);
            let ny1 = y1.max(wk.part[1] + wk.part[3]);
            let area = (nx1 - nx0) as i64 * (ny1 - ny0) as i64;
            if area <= MACRO_MAX_PX {
                (x0, y0, x1, y1) = (nx0, ny0, nx1, ny1);
                batch.push(*wk);
            }
        }
        if batch.len() <= 1 {
            return Job { key: first, batch: Vec::new(), full, rough: false, since: now, cancel: Cancel::default() };
        }
        let union = Key { page: first.page, scale: first.scale, part: [x0, y0, x1 - x0, y1 - y0] };
        Job { key: union, batch, full, rough: false, since: now, cancel: Cancel::default() }
    }

    /// What to draw next. If there is nothing yet, when to look again.
    fn next(&self, now: Instant) -> Result<Option<Job>, Instant> {
        let job = |key, full, rough| Ok(Some(Job { key, batch: Vec::new(), full, rough, since: now, cancel: Cancel::default() }));
        let running = |k: &Key| self.running.iter().find(|r| !r.cancel.is_set() && r.covers_key(k));
        let mut later: Option<Instant> = None;
        let free = self.running.iter().filter(|r| !r.rough && !r.cancel.is_set()).count() < WORKERS - 1;
        let (seen, ahead) = self.wants.split_at(self.seen.min(self.wants.len()));
        for (key, full) in seen.iter().filter(|w| !self.has(&w.0)) {
            let [_, _, w, h] = key.part;
            let (w, h) = (w as f64 * h as f64, full.0 as f64 * full.1 as f64);
            let z = (w / h / ROUGH).sqrt();
            let size = (((full.0 as f64 * z) as i32).max(1), ((full.1 as f64 * z) as i32).max(1));
            let rough = Key { page: key.page, scale: key.scale * z, part: [0, 0, size.0, size.1] };
            // Any picture of the whole page that is not much worse will do.
            let shown = self.shots.iter().any(|t| t.shot.key.page == key.page && t.shot.key.part == [0, 0, t.shot.full.0, t.shot.full.1] && t.shot.key.scale > rough.scale * 0.7);
            let begun = self.running.iter().any(|r| r.rough && r.key.page == key.page && !r.cancel.is_set());
            if !shown && !begun {
                let known = self.slow(key.page, w as i64);
                match running(key) {
                    _ if known => return job(rough, size, true),
                    Some(r) if now >= r.since + SLOW => return job(rough, size, true),
                    Some(r) => later = Some(later.map_or(r.since + SLOW, |l| l.min(r.since + SLOW))),
                    None => {}
                }
            }
            if free && running(key).is_none() {
                // Include adjacent pan-border tiles on the same page in the same single render walk
                // when vector-bound, so panning into neighboring tiles is instant with zero reloads!
                return Ok(Some(self.make_batch_job(*key, *full, now, true)));
            }
        }
        let slow = || seen.iter().any(|w| self.slow(w.0.page, w.1 .0 as i64 * w.1 .1 as i64));
        if free && seen.iter().all(|w| self.has(&w.0)) && !slow() {
            if let Some((key, full)) = ahead.iter().find(|w| !self.has(&w.0) && running(&w.0).is_none()) {
                return Ok(Some(self.make_batch_job(*key, *full, now, true)));
            }
        }
        later.map_or(Ok(None), Err)
    }

    fn offscreen_raw_bytes(&self) -> usize {
        let shots_b: usize = self
            .shots
            .iter()
            .filter(|t| !self.wants.iter().any(|w| w.0 == t.shot.key))
            .map(|t| t.shot.px.len() * 4 + 64)
            .sum();
        let queue_b: usize = self.pack_queue.iter().map(|q| q.px.len() * 4 + 64).sum();
        shots_b + queue_b
    }

    fn packed_bytes(&self) -> usize {
        self.packed.iter().map(|p| p.data.len() + 64).sum()
    }

    /// Whether `shot` is pinned in `shots` right now: either directly wanted,
    /// overlapping the visible viewport at the active scale, or the protected
    /// whole-page fallback for a visible page.
    fn is_protected_fallback(&self, idx: usize) -> bool {
        let t = &self.shots[idx].shot;
        if t.px.is_empty() || t.key.part != [0, 0, t.full.0, t.full.1] {
            return false;
        }
        let seen = &self.wants[..self.seen.min(self.wants.len())];
        if !seen.iter().any(|w| w.0.page == t.key.page) {
            return false;
        }
        // Protect the highest-scale (or newest) whole-page shot for this visible page.
        self.shots
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.shot.key.page == t.key.page
                    && !c.shot.px.is_empty()
                    && c.shot.key.part == [0, 0, c.shot.full.0, c.shot.full.1]
            })
            .max_by(|(ia, a), (ib, b)| {
                a.shot
                    .key
                    .scale
                    .total_cmp(&b.shot.key.scale)
                    .then_with(|| ia.cmp(ib))
            })
            .is_some_and(|(best_i, _)| best_i == idx)
    }

    fn overlaps_seen(&self, k: &Key) -> bool {
        let seen = &self.wants[..self.seen.min(self.wants.len())];
        let [ax0, ay0, aw, ah] = k.part;
        let (ax1, ay1) = (ax0 + aw, ay0 + ah);
        seen.iter().any(|(wk, _)| {
            if wk.page != k.page || wk.scale != k.scale {
                return false;
            }
            let [bx0, by0, bw, bh] = wk.part;
            ax0 < bx0 + bw && ax1 > bx0 && ay0 < by0 + bh && ay1 > by0
        })
    }

    /// Move off-screen raw shots past `HOT_SPARE` (or from stale zoom levels) out of `shots`
    /// so they can be compressed into `packed` outside the lock.
    fn take_demotable(&mut self) -> Vec<Arc<Shot>> {
        self.take_demotable_to(HOT_SPARE)
    }

    fn take_demotable_to(&mut self, hot_limit: usize) -> Vec<Arc<Shot>> {
        let seen = &self.wants[..self.seen.min(self.wants.len())];
        let mut keep_mask = vec![true; self.shots.len()];
        let mut pinned = vec![false; self.shots.len()];
        let mut hot = 0usize;

        // Pass 1: unconditionally pin wanted shots, same-scale shots overlapping the
        // viewport (so panning never blurs/flashes while new crops render), and the
        // best whole-page fallback for every visible page (so missing tiles never flash white).
        for (i, entry) in self.shots.iter().enumerate() {
            let t = &entry.shot;
            if self.wants.iter().any(|w| w.0 == t.key) {
                pinned[i] = true;
            } else if self.is_protected_fallback(i) || self.overlaps_seen(&t.key) {
                pinned[i] = true;
                hot += t.px.len() * 4 + 64;
            }
        }

        // Pass 2: among remaining off-screen packable shots, keep the newest current-scale
        // ones hot up to `hot_limit` and demote older / stale-scale ones to `packed`.
        let mut demote = Vec::new();
        for i in (0..self.shots.len()).rev() {
            if pinned[i] {
                continue;
            }
            let entry = &self.shots[i];
            if !entry.packable {
                continue;
            }
            let t = &entry.shot;
            let bytes = t.px.len() * 4 + 64;
            let same_scale = seen.is_empty() || seen.iter().any(|w| w.0.scale == t.key.scale);
            if same_scale && hot + bytes <= hot_limit {
                hot += bytes;
            } else {
                keep_mask[i] = false;
            }
        }
        let mut kept = Vec::with_capacity(self.shots.len());
        for (i, entry) in self.shots.drain(..).enumerate() {
            if keep_mask[i] {
                kept.push(entry);
            } else if !entry.shot.px.is_empty() {
                demote.push(entry.shot);
            }
        }
        self.shots = kept;
        demote
    }

    /// Strictly enforce `offscreen_raw_bytes + packed_bytes <= SPARE`,
    /// evicting stale-scale entries before current-scale tiles and preserving
    /// visible-page fallbacks & overlapping viewport crops until last resort.
    fn trim_budget(&mut self) {
        self.trim_budget_to(SPARE);
    }

    fn trim_budget_to(&mut self, spare_limit: usize) {
        let seen = &self.wants[..self.seen.min(self.wants.len())];
        let is_active_scale = |scale: f64| seen.iter().any(|w| w.0.scale == scale);
        while self.offscreen_raw_bytes() + self.packed_bytes() > spare_limit {
            if let Some(i) = self.packed.iter().position(|p| !is_active_scale(p.key.scale)) {
                self.packed.remove(i);
            } else if let Some(i) = self.pack_queue.iter().position(|q| !is_active_scale(q.key.scale)) {
                self.pack_queue.remove(i);
            } else if let Some(i) = self.shots.iter().enumerate().find_map(|(i, t)| {
                (!self.wants.iter().any(|w| w.0 == t.shot.key)
                    && !is_active_scale(t.shot.key.scale)
                    && !self.is_protected_fallback(i))
                .then_some(i)
            }) {
                self.shots.remove(i);
            } else if !self.packed.is_empty() {
                self.packed.remove(0);
            } else if !self.pack_queue.is_empty() {
                self.pack_queue.remove(0);
            } else if let Some(i) = self.shots.iter().enumerate().find_map(|(i, t)| {
                (!self.wants.iter().any(|w| w.0 == t.shot.key)
                    && !self.is_protected_fallback(i)
                    && !self.overlaps_seen(&t.shot.key))
                .then_some(i)
            }) {
                self.shots.remove(i);
            } else if let Some(i) = self.shots.iter().position(|t| !self.wants.iter().any(|w| w.0 == t.shot.key)) {
                self.shots.remove(i);
            } else {
                break;
            }
        }
    }
}

impl Shared {
    fn resolve_page(&self, virtual_page: usize) -> Option<(Arc<Renderer>, Page)> {
        let entry = self.plan.read().get(virtual_page)?.clone();
        let renderer = self.renderers.lock().get(&entry.doc_id)?.clone();
        let mut page = renderer.doc.pages.page(&renderer.doc, entry.page).ok()?;
        page.rotate = (page.rotate + entry.rotate_delta).rem_euclid(360);
        Some((renderer, page))
    }

    fn text_of(&self, page: usize, cancel: &Cancel) -> Option<Arc<PageText>> {
        if let Some(t) = self.state.lock().texts.get(&page) {
            return Some(t.clone());
        }
        let entry = self.plan.read().get(page)?.clone();
        match &entry.source {
            PageSource::Pdf(_) => {
                let (renderer, p) = self.resolve_page(page)?;
                let get = || renderer.text(&p, cancel);
                let t = std::panic::catch_unwind(std::panic::AssertUnwindSafe(get)).ok().flatten();
                (!cancel.is_set()).then(|| Arc::new(t.unwrap_or_default()))
            }
            PageSource::Djvu(dj) => {
                if cancel.is_set() {
                    return None;
                }
                let pt = dj.page_text(entry.page);
                (!cancel.is_set()).then(|| Arc::new(pt))
            }
        }
    }

    /// Read the text of pages as it is wanted, the last one first.
    fn read(&self) {
        loop {
            let mut s = self.state.lock();
            let page = loop {
                if s.closed {
                    return;
                }
                match s.text_wants.pop() {
                    Some(p) if !s.texts.contains_key(&p) => break p,
                    Some(_) => {}
                    None => self.work.wait(&mut s),
                }
            };
            drop(s);
            let t = self.text_of(page, &Cancel::default()).unwrap_or_default();
            let mut s = self.state.lock();
            if s.texts.len() >= TEXTS {
                s.texts.clear();
            }
            s.texts.insert(page, t);
            drop(s);
            (self.wake)();
        }
    }

    fn drain_pack_queue(&self, to_pack: Vec<Arc<Shot>>, era: u64) {
        if to_pack.is_empty() {
            return;
        }
        let packed: Vec<(Option<PackedShot>, Arc<Shot>)> = to_pack
            .into_iter()
            .map(|shot| (pack_shot(&shot), shot))
            .collect();
        let mut s = self.state.lock();
        if s.era != era {
            return;
        }
        for (maybe_p, raw) in packed {
            if s.wants.iter().any(|w| w.0 == raw.key) {
                if !s.shots.iter().any(|t| t.shot.key == raw.key) {
                    s.shots.push(Cached { shot: raw, packable: maybe_p.is_some() });
                }
            } else if let Some(p) = maybe_p {
                s.packed.retain(|x| x.key != p.key);
                s.packed.push(p);
            } else if s.offscreen_raw_bytes() + s.packed_bytes() + raw.px.len() * 4 + 64 <= SPARE {
                if !s.shots.iter().any(|t| t.shot.key == raw.key) {
                    s.shots.insert(0, Cached { shot: raw, packable: false });
                }
            }
        }
        s.trim_budget();
    }

    fn work(&self) {
        loop {
            let mut s = self.state.lock();
            let job = loop {
                if s.closed {
                    return;
                }
                match s.next(Instant::now()) {
                    Ok(Some(job)) => break job,
                    Ok(None) if !s.pack_queue.is_empty() => {
                        let (to_pack, era) = (std::mem::take(&mut s.pack_queue), s.era);
                        drop(s);
                        self.drain_pack_queue(to_pack, era);
                        s = self.state.lock();
                    }
                    Ok(None) if self.drew.load(Ordering::Relaxed) => {
                        // Give back memory once nothing was drawn and nobody
                        // did anything for a while. While fingers zoom, no
                        // page is drawn, but all will be needed right after.
                        let calm = s.stirred.map(|t| t + REST);
                        if let Some(calm) = calm.filter(|&c| Instant::now() < c) {
                            self.work.wait_until(&mut s, calm);
                        } else if !s.running.is_empty() {
                            self.work.wait_for(&mut s, REST);
                        } else if self.drew.swap(false, Ordering::Relaxed) {
                            drop(s);
                            let all: Vec<_> = self.renderers.lock().values().cloned().collect();
                            for r in all {
                                r.cache.shrink();
                            }
                            corpeti_core::alloc::trim();
                            s = self.state.lock();
                        }
                    }
                    Ok(None) => self.work.wait(&mut s),
                    Err(then) => drop(self.work.wait_until(&mut s, then)),
                }
            };
            s.running.push(job.clone());
            drop(s);
            self.drew.store(true, Ordering::Relaxed);
            // Another one may have to look at how long this takes.
            self.work.notify_all();
            let Job { key, batch, full, rough, since, cancel } = job;
            let draw = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.draw(&key, &cancel))).ok().flatten();
            // Threads busy with the real one would only get to it afterwards.
            let px = match rough.then(|| self.aside.get_or_init(|| rayon::ThreadPoolBuilder::new().build().ok())) {
                Some(Some(p)) => p.install(draw),
                _ => draw(),
            };
            let mut s = self.state.lock();
            s.running.retain(|r| !Arc::ptr_eq(&r.cancel.0, &cancel.0));
            s.stirred = Some(Instant::now());
            if !cancel.is_set() {
                if !batch.is_empty() {
                    if let Some(union_px) = px {
                        let took = since.elapsed();
                        let [ux, uy, uw, uh] = key.part;
                        s.learn_size(key.page, union_px.len(), took);
                        if uw > 0 && uh > 0 && union_px.len() == (uw as usize) * (uh as usize) {
                            for tk in batch {
                                let [tx, ty, tw, th] = tk.part;
                                if tw <= 0 || th <= 0 || tx < ux || ty < uy || tx + tw > ux + uw || ty + th > uy + uh {
                                    continue;
                                }
                                let mut tile_px = Vec::with_capacity((tw as usize) * (th as usize));
                                let dx = (tx - ux) as usize;
                                let dy = (ty - uy) as usize;
                                for row in 0..th as usize {
                                    let start = (dy + row) * (uw as usize) + dx;
                                    tile_px.extend_from_slice(&union_px[start..start + tw as usize]);
                                }
                                s.add(Shot { key: tk, full, px: tile_px }, None);
                            }
                        }
                    } else {
                        for tk in batch {
                            s.add(Shot { key: tk, full, px: Vec::new() }, None);
                        }
                    }
                } else if px.is_some() || !rough {
                    // A rough one that fails says nothing about the real one.
                    s.add(Shot { key, full, px: px.unwrap_or_default() }, (!rough).then(|| since.elapsed()));
                }
                let mut to_pack = s.take_demotable();
                to_pack.extend(std::mem::take(&mut s.pack_queue));
                let era = s.era;
                drop(s);
                self.drain_pack_queue(to_pack, era);
                self.work.notify_all();
                (self.wake)();
            }
        }
    }

    fn draw(&self, key: &Key, cancel: &Cancel) -> Option<Vec<u32>> {
        let entry = self.plan.read().get(key.page)?.clone();
        match &entry.source {
            PageSource::Pdf(_) => {
                let (renderer, page) = self.resolve_page(key.page)?;
                let [x, y, w, h] = key.part;
                let m = page_matrix(&page, key.scale).0.then(&Matrix::translate(-x as f64, -y as f64));
                let img = renderer.render_with(&page, m, w as u32, h as u32, cancel)?;
                Some(img.pixmap.data().as_chunks::<4>().0.iter().map(|p| u32::from_be_bytes(*p) >> 8).collect())
            }
            PageSource::Djvu(dj) => {
                if cancel.is_set() {
                    return None;
                }
                let (px, _) = dj.render_page(entry.page, key.scale, key.part, entry.rotate_delta)?;
                (!cancel.is_set()).then_some(px)
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PreviewFrame {
    kind: RefKind,
    /// Normalized horizontal crop `[x0, x1]` (`0.0..=1.0`) to trim empty margins / zoom into column.
    span_x0: f64,
    span_x1: f64,
    /// Where `focus_y` should be placed inside the preview viewport (`0.0 = top`, `1.0 = bottom`).
    anchor_frac: f64,
}

/// Group `PageText` characters into simple normalized visual lines `(y_center, x0, x1, text)`.
fn extract_norm_lines(ptxt: &PageText, pw: f64, ph: f64) -> Vec<(f64, f64, f64, String)> {
    let mut lines: Vec<(f64, f64, f64, String)> = Vec::new();
    let inv_w = 1.0 / pw.max(1.0);
    let inv_h = 1.0 / ph.max(1.0);
    for ch in &ptxt.chars {
        let Some(c) = ptxt.text.get(ch.at as usize..).and_then(|s| s.chars().next()) else {
            continue;
        };
        let [l, t, r, b] = ch.rect;
        if !(l.is_finite() && t.is_finite() && r.is_finite() && b.is_finite()) {
            continue;
        }
        let yc = ((t + b) as f64 * 0.5 * inv_h).clamp(0.0, 1.0);
        let x0 = (l as f64 * inv_w).clamp(0.0, 1.0);
        let x1 = (r as f64 * inv_w).clamp(0.0, 1.0);
        let same_line = lines.last().is_some_and(|&(ly, _, lx1, _)| (ly - yc).abs() < 0.011 && x0 >= lx1 - 0.12);
        if same_line {
            let last = lines.last_mut().unwrap();
            if x0 > last.2 + 0.004 && !last.3.ends_with(' ') && c != ' ' {
                last.3.push(' ');
            }
            last.1 = last.1.min(x0);
            last.2 = last.2.max(x1);
            last.3.push(c);
        } else {
            lines.push((yc, x0, x1, c.to_string()));
        }
    }
    lines
}

fn starts_with_caption(text: &str, prefixes: &[&str]) -> bool {
    let low = text.trim_start().to_ascii_lowercase();
    prefixes.iter().any(|p| {
        low.starts_with(p)
            && low.as_bytes().get(p.len()).is_some_and(|b| b.is_ascii_whitespace() || *b == b'.' || b.is_ascii_digit())
    })
}

/// Compute smart reference type, horizontal margin/column crop, and vertical anchor placement
/// from target-page text layout so figures, tables, equations, citations, and sections frame
/// the actual important content cleanly at readable zoom.
fn analyze_preview_frame(
    ptxt: Option<&PageText>,
    pw: f64,
    ph: f64,
    focus_x: Option<f64>,
    focus_y: f64,
    initial_kind: RefKind,
) -> PreviewFrame {
    let lines = ptxt.map(|t| extract_norm_lines(t, pw, ph)).unwrap_or_default();

    // 1) Page content horizontal bounds (trim outer blank margins) & 2-column detection
    let mut c_x0 = 1.0f64;
    let mut c_x1 = 0.0f64;
    let mut left_col = 0usize;
    let mut right_col = 0usize;
    let mut spanning = 0usize;
    let mut l_x0 = 1.0f64;
    let mut l_x1 = 0.0f64;
    let mut r_x0 = 1.0f64;
    let mut r_x1 = 0.0f64;
    for &(_, x0, x1, ref s) in &lines {
        if s.trim().len() < 4 {
            continue;
        }
        c_x0 = c_x0.min(x0);
        c_x1 = c_x1.max(x1);
        if x1 <= 0.505 {
            left_col += 1;
            l_x0 = l_x0.min(x0);
            l_x1 = l_x1.max(x1);
        } else if x0 >= 0.495 {
            right_col += 1;
            r_x0 = r_x0.min(x0);
            r_x1 = r_x1.max(x1);
        } else if x1 - x0 > 0.30 {
            spanning += 1;
        }
    }
    let (content_x0, content_x1) = if c_x1 > c_x0 + 0.25 {
        (c_x0.clamp(0.02, 0.28), c_x1.clamp(0.72, 0.98))
    } else {
        (0.08, 0.92)
    };
    let is_two_col = left_col >= 8 && right_col >= 8 && (left_col + right_col) > spanning * 2;

    // 2) Refine General kind by inspecting lines right near `focus_y`
    let mut kind = initial_kind;
    if kind == RefKind::General {
        for &(ly, _, x1, ref s) in &lines {
            if (ly - focus_y).abs() <= 0.045 {
                let tr = s.trim();
                if starts_with_caption(tr, &["figure", "fig"]) {
                    kind = RefKind::Figure;
                    break;
                } else if starts_with_caption(tr, &["table", "tab"]) {
                    kind = RefKind::Table;
                    break;
                } else if tr.starts_with('[') && tr.chars().nth(1).is_some_and(|c| c.is_ascii_digit()) {
                    kind = RefKind::Citation;
                    break;
                } else if x1 > 0.72 && tr.ends_with(')') && tr.rfind('(').is_some_and(|i| {
                    let inner = &tr[i + 1..tr.len() - 1];
                    !inner.is_empty() && inner.len() <= 5 && inner.chars().all(|c| c.is_ascii_digit() || c == '.')
                }) {
                    kind = RefKind::Equation;
                    break;
                }
            }
        }
    }

    // 3) Smart vertical anchor (`anchor_frac` = where `focus_y` lands in preview, 0 = top, 1 = bottom)
    let anchor_frac = match kind {
        RefKind::Figure => {
            // Check if a Figure caption sits strictly BELOW `focus_y` (meaning `focus_y` is already at top of float, e.g. hypcap)
            let caption_below = lines.iter().any(|(ly, _, _, s)| {
                *ly > focus_y + 0.06 && *ly < focus_y + 0.45 && starts_with_caption(s, &["figure", "fig"])
            });
            if caption_below {
                0.08
            } else {
                // Compare long prose lines immediately above vs below `focus_y`.
                // In standard LaTeX/academic papers, the figure is ABOVE "Figure X: ..." and prose is below -> anchor near bottom (0.85).
                // Only when prose sits above and the graphic/diagram sits below -> anchor near top (0.14).
                let prose_above = lines
                    .iter()
                    .filter(|(ly, _, _, s)| {
                        *ly >= focus_y - 0.30
                            && *ly < focus_y - 0.025
                            && s.trim().len() >= 42
                            && !starts_with_caption(s, &["figure", "fig"])
                    })
                    .count();
                let prose_below = lines
                    .iter()
                    .filter(|(ly, _, _, s)| {
                        *ly > focus_y + 0.04
                            && *ly <= focus_y + 0.32
                            && s.trim().len() >= 42
                            && !starts_with_caption(s, &["figure", "fig"])
                    })
                    .count();
                if prose_above >= 2 && prose_above > prose_below + 1 {
                    0.14
                } else {
                    0.86
                }
            }
        }
        RefKind::Table => {
            // Tables normally have their caption at the top, rows below; flip only if caption is strictly above `focus_y`.
            let caption_above = lines.iter().any(|(ly, _, _, s)| {
                *ly >= focus_y - 0.35 && *ly < focus_y - 0.04 && starts_with_caption(s, &["table", "tab"])
            });
            if caption_above { 0.84 } else { 0.12 }
        }
        RefKind::Equation => 0.46,
        RefKind::Citation | RefKind::Footnote => 0.16,
        RefKind::Section | RefKind::Definition | RefKind::Theorem | RefKind::General => 0.14,
    };

    // 4) Smart horizontal framing (margin-trimmed & column-aware for high readability)
    let pad = 0.032;
    let (span_x0, span_x1) = if is_two_col
        && matches!(
            kind,
            RefKind::Citation | RefKind::Section | RefKind::Definition | RefKind::Theorem | RefKind::Footnote | RefKind::Equation | RefKind::General
        )
        && focus_x.is_some()
    {
        let fx = focus_x.unwrap();
        let (cx0, cx1) = if fx >= 0.48 { (r_x0, r_x1) } else { (l_x0, l_x1) };
        let x0 = (cx0 - pad).clamp(0.0, 0.52);
        let x1 = (cx1 + pad).clamp(x0 + 0.44, 1.0);
        (x0, x1)
    } else if matches!(kind, RefKind::Figure | RefKind::Table) {
        // Keep enough horizontal breathing room for full figures/tables while trimming empty page margins.
        let mut x0 = (content_x0 - 0.055).max(0.02);
        let mut x1 = (content_x1 + 0.055).min(0.98);
        if x1 - x0 < 0.78 {
            let mid = (x0 + x1) * 0.5;
            x0 = (mid - 0.39).max(0.02);
            x1 = (x0 + 0.78).min(0.98);
        }
        (x0, x1)
    } else {
        let mut x0 = (content_x0 - pad).max(0.02);
        let mut x1 = (content_x1 + pad).min(0.98);
        // Ensure tight, readable horizontal zoom on single-column pages without cutting text.
        if x1 - x0 > 0.86 {
            let mid = focus_x.map_or(0.5, |fx| fx.clamp(0.43, 0.57));
            x0 = (mid - 0.43).clamp(0.02, 0.12);
            x1 = (x0 + 0.86).min(0.98);
        }
        (x0, x1)
    };

    PreviewFrame { kind, span_x0, span_x1, anchor_frac }
}

/// Detect classic LaTeX `hyperref` + `amsthm` page-break orphan anchors:
/// `\refstepcounter` emits the PDF destination at the blank bottom margin of page `N`,
/// then TeX pushes the entire Definition/Theorem/Proposition onto the top of page `N + 1`.
/// Returns `Some(y_on_next_page)` when the target actually lives at the top of `next_ptxt`.
fn heal_orphan_pagebreak_anchor(
    cur_ptxt: Option<&PageText>,
    cur_pw: f64,
    cur_ph: f64,
    next_ptxt: Option<&PageText>,
    next_pw: f64,
    next_ph: f64,
    focus_y: f64,
    kind: RefKind,
    hint: &str,
) -> Option<f64> {
    if kind == RefKind::Figure || focus_y < 0.68 {
        return None;
    }
    let next_lines = extract_norm_lines(next_ptxt?, next_pw, next_ph);
    if next_lines.is_empty() {
        return None;
    }
    let cur_lines = cur_ptxt.map(|t| extract_norm_lines(t, cur_pw, cur_ph)).unwrap_or_default();

    // If the target label (e.g. "1.2.3") already appears near/below `focus_y` on the current page, keep it!
    if !hint.is_empty()
        && cur_lines
            .iter()
            .any(|(ly, _, _, s)| *ly >= focus_y - 0.05 && *ly <= focus_y + 0.25 && contains_token(s, hint))
    {
        return None;
    }

    // 1) Exact match: target number token appears near the top of the next page (skipping running header at y < 0.12
    //    unless it actually starts with a statement/section keyword).
    if !hint.is_empty() {
        if let Some((ly, _, _, _)) = next_lines.iter().find(|(ly, _, _, s)| {
            *ly >= 0.11
                && *ly <= 0.45
                && contains_token(s, hint)
                && (starts_with_caption(
                    s,
                    &["definition", "theorem", "proposition", "lemma", "corollary", "remark", "example", "table", "section"],
                ) || *ly >= 0.13)
        }) {
            return Some(*ly);
        }
    }

    // 2) Fallback for unlabeled links: anchor sits in blank bottom margin (`focus_y > 0.76`) with zero
    //    non-footer content lines below it on the current page -> jump to first body line on the next page.
    let has_content_below = cur_lines.iter().any(|(ly, _, _, s)| {
        let tr = s.trim();
        *ly > focus_y + 0.015 && !(*ly > 0.88 && tr.len() <= 6)
    });
    if focus_y > 0.76 && !has_content_below {
        if let Some((ly, _, _, _)) = next_lines.iter().find(|(ly, _, _, s)| *ly >= 0.12 && s.trim().len() >= 6) {
            return Some(*ly);
        }
    }
    None
}

impl Shared {
    fn render_preview_job(&self, req: PreviewReq, cancel: &Cancel) -> Option<PreviewShot> {
        let page_count = self.plan.read().len();
        let mut target_page = req.page;
        let mut entry = self.plan.read().get(target_page)?.clone();
        let (mut pw, mut ph) = entry.size_pt();
        if !pw.is_finite() || !ph.is_finite() || pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let out_w = req.width.max(32);
        let out_h = req.height.max(32);
        let focus_x = (req.focus_x_milli <= 1000).then(|| req.focus_x_milli as f64 / 1000.0);
        let mut focus_y = (req.focus_y_milli as f64 / 1000.0).clamp(0.0, 1.0);

        let mut ptxt = self.text_of(target_page, cancel);
        if let Some(t) = &ptxt {
            self.state.lock().texts.entry(target_page).or_insert_with(|| t.clone());
        }

        // Heal classic LaTeX page-break orphan anchors where the PDF destination stays at the blank
        // bottom of page N while the actual Definition/Theorem starts at the top of page N+1.
        let hint = hint_str(&req.hint_num);
        if focus_y >= 0.68 && req.kind != RefKind::Figure && target_page + 1 < page_count {
            if let Some(next_entry) = self.plan.read().get(target_page + 1).cloned() {
                let (npw, nph) = next_entry.size_pt();
                let next_ptxt = self.text_of(target_page + 1, cancel);
                if let Some(t) = &next_ptxt {
                    self.state.lock().texts.entry(target_page + 1).or_insert_with(|| t.clone());
                }
                if let Some(healed_y) = heal_orphan_pagebreak_anchor(
                    ptxt.as_deref(),
                    pw,
                    ph,
                    next_ptxt.as_deref(),
                    npw,
                    nph,
                    focus_y,
                    req.kind,
                    hint,
                ) {
                    target_page += 1;
                    entry = next_entry;
                    pw = npw;
                    ph = nph;
                    ptxt = next_ptxt;
                    focus_y = healed_y;
                }
            }
        }

        let frame = analyze_preview_frame(ptxt.as_deref(), pw, ph, focus_x, focus_y, req.kind);

        let span_w = (frame.span_x1 - frame.span_x0).clamp(0.42, 1.0);
        let scale = (out_w as f64 / (pw * span_w)).clamp(0.3, 4.5);
        let full_w = (pw * scale).round().max(1.0) as i32;
        let full_h = (ph * scale).round().max(1.0) as i32;
        let crop_w = (out_w as i32).min(full_w).max(1);
        let crop_h = (out_h as i32).min(full_h).max(1);
        let max_x = (full_w - crop_w).max(0);
        let crop_x = (frame.span_x0 * full_w as f64).round().clamp(0.0, max_x as f64) as i32;
        let focus_px = focus_y * full_h as f64;
        let max_y = (full_h - crop_h).max(0);
        let crop_y = (focus_px - crop_h as f64 * frame.anchor_frac).round().clamp(0.0, max_y as f64) as i32;
        let marker_y = ((focus_px - crop_y as f64) / crop_h.max(1) as f64).clamp(0.0, 1.0) as f32;

        let px = match &entry.source {
            PageSource::Pdf(_) => {
                let (renderer, page) = self.resolve_page(target_page)?;
                let m = page_matrix(&page, scale).0.then(&Matrix::translate(-crop_x as f64, -crop_y as f64));
                let img = renderer.render_with(&page, m, crop_w as u32, crop_h as u32, cancel)?;
                img.pixmap.data().as_chunks::<4>().0.iter().map(|p| u32::from_be_bytes(*p) >> 8).collect()
            }
            PageSource::Djvu(dj) => {
                let (px, _) = dj.render_page(entry.page, scale, [crop_x, crop_y, crop_w, crop_h], entry.rotate_delta)?;
                px
            }
        };
        Some(PreviewShot {
            req,
            page: target_page,
            resolved_y: focus_y,
            kind: frame.kind,
            w: crop_w as u32,
            h: crop_h as u32,
            marker_y,
            px,
        })
    }
}

impl Shared {

    /// Dedicated low-footprint worker that renders cross-reference previews (priority) and sidebar thumbnails.
    fn render_thumbs(&self) {
        enum JobKind {
            Preview(PreviewReq, Cancel),
            Thumb(ThumbReq, Cancel),
        }
        loop {
            let mut s = self.state.lock();
            let job = loop {
                if s.closed {
                    return;
                }
                if let Some(req) = s.preview_want {
                    if s.preview.as_ref().is_none_or(|p| p.req != req) {
                        let cancel = Cancel::default();
                        s.preview_running = Some((req, cancel.clone()));
                        break JobKind::Preview(req, cancel);
                    }
                }
                let next = s.thumb_wants.iter().copied().find(|&(did, sp, rot, mw, mh)| {
                    !s.thumbs.iter().any(|t| {
                        t.doc_id == did && t.src_page == sp && t.rotate_delta == rot && t.max_w == mw && t.max_h == mh
                    })
                });
                if let Some(req) = next {
                    let cancel = Cancel::default();
                    s.thumb_running = Some((req, cancel.clone()));
                    break JobKind::Thumb(req, cancel);
                }
                self.work.wait(&mut s);
            };
            drop(s);

            match job {
                JobKind::Preview(req, cancel) => {
                    let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.render_preview_job(req, &cancel)
                    }))
                    .ok()
                    .flatten();
                    let mut s = self.state.lock();
                    s.preview_running = None;
                    if !cancel.is_set() && s.preview_want == Some(req) {
                        if let Some(shot) = rendered {
                            s.preview = Some(Arc::new(shot));
                        }
                        drop(s);
                        (self.wake)();
                    }
                }
                JobKind::Thumb((doc_id, src_page, rotate_delta, max_w, max_h), cancel) => {
                    let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if let Some(renderer) = self.renderers.lock().get(&doc_id).cloned() {
                            let mut page = renderer.doc.pages.page(&renderer.doc, src_page).ok()?;
                            page.rotate = (page.rotate + rotate_delta).rem_euclid(360);
                            let (pw, ph) = page.size();
                            if !pw.is_finite() || !ph.is_finite() || pw <= 0.0 || ph <= 0.0 {
                                return None;
                            }
                            let scale = (max_w as f64 / pw).min(max_h as f64 / ph).clamp(1e-4, 4.0);
                            let (m, w, h) = page_matrix(&page, scale);
                            let (w, h) = (w.clamp(1, max_w.max(1)), h.clamp(1, max_h.max(1)));
                            let img = renderer.render_with(&page, m, w, h, &cancel)?;
                            let px: Vec<u32> = img.pixmap.data().as_chunks::<4>().0.iter().map(|p| u32::from_be_bytes(*p) >> 8).collect();
                            return Some((w, h, px));
                        }
                        if let Some(dj) = self.djvus.lock().get(&doc_id).cloned() {
                            if let Some(small) = dj.small_picture(src_page, (max_w, max_h), rotate_delta) {
                                return Some(small);
                            }
                            let (pw, ph) = dj.page_size_pt(src_page);
                            let (ew, eh) = if rotate_delta.rem_euclid(180) == 90 { (ph, pw) } else { (pw, ph) };
                            if ew <= 0.0 || eh <= 0.0 {
                                return None;
                            }
                            let scale = (max_w as f64 / ew).min(max_h as f64 / eh).clamp(1e-4, 4.0);
                            let (px, (fw, fh)) = dj.render_page(src_page, scale, [0, 0, 0, 0], rotate_delta)?;
                            return Some((fw as u32, fh as u32, px));
                        }
                        None
                    }))
                    .ok()
                    .flatten();

                    let mut s = self.state.lock();
                    s.thumb_running = None;
                    if !cancel.is_set() {
                        let (w, h, px) = rendered.unwrap_or((1, 1, Vec::new()));
                        s.thumbs.retain(|t| {
                            !(t.doc_id == doc_id && t.src_page == src_page && t.rotate_delta == rotate_delta && t.max_w == max_w && t.max_h == max_h)
                        });
                        s.thumbs.push(Arc::new(Thumb { doc_id, src_page, rotate_delta, w, h, max_w, max_h, px }));
                        if s.thumbs.len() > THUMBS {
                            s.thumbs.remove(0);
                        }
                        drop(s);
                        (self.wake)();
                    }
                }
            }
        }
    }
}

fn pack_shot(shot: &Shot) -> Option<PackedShot> {
    let stride = shot.key.part[2].max(1) as usize;
    let data = compress_px(&shot.px, stride)?;
    Some(PackedShot {
        key: shot.key,
        full: shot.full,
        len: shot.px.len(),
        stride,
        data,
    })
}

/// Fast, lossless, pure-Rust `u32` pixel codec tailored to PDF pages & vector maps:
/// - `0x00..=0x3F`: literal run of `(tag + 1)` pixels (`1..=64`)
/// - `0x40..=0x7E`: RLE repeat of `(tag - 0x40 + 2)` copies of next `u32`
/// - `0x7F`: long RLE repeat (`u16` len + `u32` pixel)
/// - `0x80..=0xBE`: previous-row (`-stride`) copy of `(tag - 0x80 + 2)` pixels
/// - `0xBF`: long previous-row (`-stride`) copy (`u16` len)
/// - `0xC0..=0xFF`: LZ match of `(tag - 0xC0 + 2)` pixels at `u16` pixel distance
///
/// Returns `None` if the tile is incompressible (>= 85% of raw size).
fn compress_px(px: &[u32], stride: usize) -> Option<Vec<u8>> {
    let len = px.len();
    if len < 64 {
        return None;
    }
    let raw_bytes = len * 4;
    let limit = raw_bytes * 85 / 100;
    let mut out = Vec::with_capacity((raw_bytes / 6).max(256));
    let mut ht = [u32::MAX; 1024];
    let hash2 = |a: u32, b: u32| -> usize {
        ((a.wrapping_mul(0x9E37_79B1) ^ b.wrapping_mul(0x85EB_CA77)) >> 22) as usize
    };
    let flush_lit = |out: &mut Vec<u8>, px: &[u32], start: usize, end: usize| {
        let mut p = start;
        while p < end {
            let chunk = (end - p).min(64);
            out.push((chunk - 1) as u8);
            for &v in &px[p..p + chunk] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            p += chunk;
        }
    };

    let mut i = 0usize;
    let mut lit_start = 0usize;
    while i < len {
        if out.len() >= limit {
            return None;
        }
        let v = px[i];
        // 1) Check horizontal RLE run
        let mut rle = 1usize;
        if i + 1 < len && px[i + 1] == v {
            rle = 2;
            let max_rle = (len - i).min(65535);
            while rle < max_rle && px[i + rle] == v {
                rle += 1;
            }
        }
        // 2) Check previous-row (-stride) run
        let mut prev = 0usize;
        if stride > 0 && i >= stride && i + 1 < len && px[i - stride] == v && px[i + 1 - stride] == px[i + 1] {
            prev = 2;
            let max_prev = (len - i).min(65535);
            while prev < max_prev && px[i + prev] == px[i + prev - stride] {
                prev += 1;
            }
        }
        if prev >= 2 && prev >= rle {
            if lit_start < i {
                flush_lit(&mut out, px, lit_start, i);
            }
            if prev <= 64 {
                out.push(0x80 + (prev - 2) as u8);
            } else {
                out.push(0xBF);
                out.extend_from_slice(&(prev as u16).to_le_bytes());
            }
            i += prev;
            lit_start = i;
            continue;
        }
        if rle >= 2 {
            if lit_start < i {
                flush_lit(&mut out, px, lit_start, i);
            }
            if rle <= 64 {
                out.push(0x40 + (rle - 2) as u8);
            } else {
                out.push(0x7F);
                out.extend_from_slice(&(rle as u16).to_le_bytes());
            }
            out.extend_from_slice(&v.to_le_bytes());
            i += rle;
            lit_start = i;
            continue;
        }
        // 3) Check 2+-pixel LZ match via 4 KB L1 hash table
        if i + 1 < len {
            let h = hash2(v, px[i + 1]);
            let cand = ht[h];
            ht[h] = i as u32;
            if cand != u32::MAX {
                let c = cand as usize;
                let dist = i - c;
                if (1..=65535).contains(&dist) && px[c] == v && px[c + 1] == px[i + 1] {
                    let mut mlen = 2usize;
                    let max_m = (len - i).min(65);
                    while mlen < max_m && px[c + mlen] == px[i + mlen] {
                        mlen += 1;
                    }
                    if lit_start < i {
                        flush_lit(&mut out, px, lit_start, i);
                    }
                    out.push(0xC0 + (mlen - 2) as u8);
                    out.extend_from_slice(&(dist as u16).to_le_bytes());
                    i += mlen;
                    lit_start = i;
                    continue;
                }
            }
        }
        i += 1;
        if i - lit_start == 64 {
            flush_lit(&mut out, px, lit_start, i);
            lit_start = i;
        }
    }
    if lit_start < len {
        flush_lit(&mut out, px, lit_start, len);
    }
    if out.len() >= limit {
        return None;
    }
    out.shrink_to_fit();
    Some(out)
}

fn decompress_px(data: &[u8], expected_len: usize, stride: usize) -> Option<Vec<u32>> {
    let mut out = Vec::with_capacity(expected_len);
    let mut pos = 0usize;
    let read_u16 = |pos: &mut usize| -> Option<usize> {
        let bytes: [u8; 2] = data.get(*pos..*pos + 2)?.try_into().ok()?;
        *pos += 2;
        Some(u16::from_le_bytes(bytes) as usize)
    };
    let read_u32 = |pos: &mut usize| -> Option<u32> {
        let bytes: [u8; 4] = data.get(*pos..*pos + 4)?.try_into().ok()?;
        *pos += 4;
        Some(u32::from_le_bytes(bytes))
    };
    while pos < data.len() {
        let tag = data[pos];
        pos += 1;
        match tag {
            0x00..=0x3F => {
                let n = tag as usize + 1;
                let bytes = n * 4;
                let slice = data.get(pos..pos + bytes)?;
                if out.len() + n > expected_len {
                    return None;
                }
                for c in slice.chunks_exact(4) {
                    out.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                }
                pos += bytes;
            }
            0x40..=0x7F => {
                let n = if tag == 0x7F { read_u16(&mut pos)? } else { (tag - 0x40) as usize + 2 };
                let val = read_u32(&mut pos)?;
                if out.len() + n > expected_len {
                    return None;
                }
                out.resize(out.len() + n, val);
            }
            0x80..=0xBF => {
                let n = if tag == 0xBF { read_u16(&mut pos)? } else { (tag - 0x80) as usize + 2 };
                if stride == 0 || out.len() < stride || out.len() + n > expected_len {
                    return None;
                }
                let mut left = n;
                while left > 0 {
                    let take = left.min(stride);
                    let start = out.len() - stride;
                    out.extend_from_within(start..start + take);
                    left -= take;
                }
            }
            0xC0..=0xFF => {
                let n = (tag - 0xC0) as usize + 2;
                let dist = read_u16(&mut pos)?;
                if dist == 0 || dist > out.len() || out.len() + n > expected_len {
                    return None;
                }
                if n <= dist {
                    let start = out.len() - dist;
                    out.extend_from_within(start..start + n);
                } else {
                    for _ in 0..n {
                        let v = out[out.len() - dist];
                        out.push(v);
                    }
                }
            }
        }
    }
    (out.len() == expected_len).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(page: usize, scale: f64) -> (Key, (i32, i32)) {
        let side = (1000.0 * scale) as i32;
        (Key { page, scale, part: [0, 0, side, side] }, (side, side))
    }

    fn add(s: &mut State, (key, full): (Key, (i32, i32)), took: u64) {
        s.add(Shot { key, full, px: vec![0; key.part[2] as usize * key.part[3] as usize] }, Some(Duration::from_millis(took)));
    }

    fn start(s: &mut State, now: Instant) -> Job {
        let j = s.next(now).unwrap().unwrap();
        s.running.push(j.clone());
        j
    }

    /// Nothing of a page that has changed comes back, wherever it was kept.
    #[test]
    fn old_pictures_stay_away() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/data/sample.djvu");
        let pool = Pool::new_djvu(DjvuDoc::open(&path).expect("opened"), Box::new(|| {}));
        let shot = |p: usize| Arc::new(Shot { key: page(p, 1.0).0, full: (9, 9), px: vec![7; { let k = page(p, 1.0).0.part; (k[2] * k[3]) as usize }] });
        let has = |p: usize| pool.0.state.lock().has(&page(p, 1.0).0);
        let era = pool.0.state.lock().era;
        pool.0.drain_pack_queue(vec![shot(3), shot(4)], era);
        assert!(has(3) && has(4));
        pool.grown(0, &[4]);
        assert!(has(3) && !has(4));
        // This one was being compressed all the while.
        pool.0.drain_pack_queue(vec![shot(4)], era);
        assert!(!has(4));
        let era = pool.0.state.lock().era;
        pool.set_layers([]);
        pool.0.drain_pack_queue(vec![shot(3)], era);
        assert!(!has(3));
    }

    #[test]
    fn pages_in_sight_come_before_the_next_ones() {
        let t = Instant::now();
        let mut s = State { wants: vec![page(3, 1.0), page(4, 1.0)], seen: 1, ..Default::default() };
        assert_eq!(start(&mut s, t).key.page, 3);
        assert_eq!(s.next(t).err(), Some(t + SLOW));
        s.running.clear();
        add(&mut s, page(3, 1.0), 20);
        assert_eq!(start(&mut s, t).key.page, 4);
        assert!(s.next(t).unwrap().is_none());
    }

    #[test]
    fn slow_pages_get_a_rough_picture_once() {
        let t = Instant::now();
        let mut s = State { wants: vec![page(0, 2.0), page(1, 2.0)], seen: 1, ..Default::default() };
        let real = start(&mut s, t);
        let rough = start(&mut s, t + SLOW);
        assert!(!real.rough && rough.rough);
        assert_eq!(rough.key.part, [0, 0, 500, 500]);
        assert!(s.next(t + SLOW * 2).unwrap().is_none());
        // There it is. The real one goes on, and nothing else begins.
        s.running.pop();
        add(&mut s, (rough.key, rough.full), 500);
        assert!(s.next(t + SLOW * 3).unwrap().is_none());
        // Not for the next page either once it is done, as that may be slow too.
        s.running.clear();
        add(&mut s, page(0, 2.0), 8000);
        assert!(s.next(t).unwrap().is_none());
        // Zooming in a little shows what there is, and far in asks again.
        s.wants = vec![page(0, 2.5)];
        assert!(!s.next(t).unwrap().unwrap().rough);
        s.wants = vec![page(0, 16.0)];
        assert!(s.next(t).unwrap().unwrap().rough);
    }

    #[test]
    fn a_thread_is_left_for_rough_ones() {
        let t = Instant::now();
        let mut s = State { wants: vec![page(0, 1.0), page(1, 1.0), page(2, 1.0)], seen: 3, ..Default::default() };
        start(&mut s, t);
        start(&mut s, t);
        assert_eq!(s.next(t).err(), Some(t + SLOW));
        assert!(start(&mut s, t + SLOW).rough);
    }

    #[test]
    fn memory_is_kept_while_somebody_reads() {
        let doc = Document::from_bytes(b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj 3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 9 9]>>endobj trailer<</Root 1 0 R>>".to_vec()).unwrap();
        let pool = Pool::new(doc, Box::new(|| {}));
        pool.0.drew.store(true, Ordering::Relaxed);
        // As with two fingers: nothing is drawn, for longer than a rest.
        let t = Instant::now();
        while t.elapsed() < REST + REST / 3 {
            pool.stir();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(pool.0.drew.load(Ordering::Relaxed));
        std::thread::sleep(REST + REST / 3);
        assert!(!pool.0.drew.load(Ordering::Relaxed));
    }

    #[test]
    fn tells_pages_slow_by_pixels_from_others() {
        let mut s = State { wants: vec![page(0, 1.0), page(1, 1.0)], seen: 2, ..Default::default() };
        add(&mut s, page(0, 1.0), 400);
        add(&mut s, page(1, 1.0), 400);
        assert!(!s.slow(0, 1_000_000) && s.slow(0, 4_000_000));
        assert_eq!((s.tiled(0, 1_000_000, 80_000), s.tiled(0, 4_000_000, 80_000), s.tiled(0, 4_000_000, 900_000)), (Some(false), None, Some(false)));
        add(&mut s, page(0, 2.0), 1600);
        add(&mut s, page(1, 2.0), 500);
        assert_eq!((s.costs[&0].by_pixels, s.costs[&1].by_pixels), (Some(true), Some(false)));
        assert!(s.slow(0, 4_000_000) && !s.slow(1, 16_000_000));
        assert_eq!((s.tiled(0, 4_000_000, 80_000), s.tiled(1, 4_000_000, 80_000)), (Some(true), Some(false)));
    }

    #[test]
    fn pixel_codec_roundtrips_and_skips_incompressible() {
        let (w, h) = (640usize, 512usize);
        // 1) Solid white tile -> extreme compression
        let white = vec![0x00ff_ffffu32; w * h];
        let enc = compress_px(&white, w).unwrap();
        assert!(enc.len() < 128, "solid tile should compress to <128B, got {}", enc.len());
        assert_eq!(decompress_px(&enc, white.len(), w).unwrap(), white);

        // 2) Map-like tile: background + diagonal roads + vertical/horizontal grid + text speckles
        let mut map = vec![0x00f7_f5eeu32; w * h];
        for y in 0..h {
            for x in 0..w {
                if x % 64 == 0 || y % 64 == 0 {
                    map[y * w + x] = 0x00c8_c4b8;
                }
                if (x as isize - y as isize).abs() <= 2 {
                    map[y * w + x] = 0x00d9_534f;
                }
                if (x + y * 2) % 97 == 0 && (x & 3) != 0 {
                    map[y * w + x] = 0x0022_2222;
                }
            }
        }
        let enc = compress_px(&map, w).unwrap();
        assert!(enc.len() * 10 < map.len() * 4, "map tile should compress >10x, got {} bytes", enc.len());
        assert_eq!(decompress_px(&enc, map.len(), w).unwrap(), map);

        // 3) Incompressible pseudo-random noise -> returns None (stored raw or skipped)
        let mut seed = 0x1234_5678u32;
        let noise: Vec<u32> = (0..w * h)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                seed & 0x00ff_ffff
            })
            .collect();
        assert!(compress_px(&noise, w).is_none());
    }

    #[test]
    fn two_tier_cache_stays_under_64mb_and_reuses_panned_tiles() {
        let mut s = State::default();
        let (tw, th) = (640i32, 512i32);
        let tile_key = |scale: f64, gx: i32, gy: i32| Key {
            page: 0,
            scale,
            part: [gx * tw, gy * th, tw, th],
        };
        let make_map_tile = |id: u32| -> Vec<u32> {
            let mut px = vec![0x00f8_f6f0u32; (tw * th) as usize];
            for y in 0..th as usize {
                px[y * tw as usize + ((y + id as usize * 7) % tw as usize)] = 0x0033_55aa ^ id;
                if y % 32 == 0 {
                    for x in 0..tw as usize {
                        px[y * tw as usize + x] = 0x00cc_ccbb;
                    }
                }
            }
            px
        };

        // Add 20 stale-scale tiles (scale 2.0) and 80 current-scale tiles (scale 4.0) = 131 MB raw!
        for i in 0..20 {
            let k = tile_key(2.0, i, 0);
            s.shots.push(Cached { shot: Arc::new(Shot { key: k, full: (12800, 10240), px: make_map_tile(i as u32) }), packable: true });
        }
        s.wants = vec![(tile_key(4.0, 79, 0), (25600, 20480))];
        s.seen = 1;
        let (test_hot, test_spare) = (16 << 20, 64 << 20);
        for i in 0..80 {
            let k = tile_key(4.0, i, 0);
            s.shots.push(Cached { shot: Arc::new(Shot { key: k, full: (25600, 20480), px: make_map_tile(100 + i as u32) }), packable: true });
            for demoted in s.take_demotable_to(test_hot) {
                if let Some(p) = pack_shot(&demoted) {
                    s.packed.push(p);
                }
            }
            s.trim_budget_to(test_spare);
            assert!(s.offscreen_raw_bytes() + s.packed_bytes() <= test_spare);
        }

        // All 80 current-scale tiles (>104 MB raw!) still fit in the 64 MB budget!
        for i in 0..80 {
            assert!(s.has(&tile_key(4.0, i, 0)), "tile {i} should still be cached");
        }
        assert!(s.offscreen_raw_bytes() <= test_hot);
        assert!(s.offscreen_raw_bytes() + s.packed_bytes() <= test_spare);

        // Stale scale entries are evicted before current-scale entries when pressure hits budget.
        s.packed.insert(
            0,
            PackedShot {
                key: tile_key(1.5, 0, 0),
                full: (9600, 7680),
                len: (tw * th) as usize,
                stride: tw as usize,
                data: vec![0u8; test_spare],
            },
        );
        s.trim_budget_to(test_spare);
        assert!(!s.has(&tile_key(1.5, 0, 0)), "stale scale entry must be evicted first");
        assert!(s.has(&tile_key(4.0, 0, 0)), "current-scale tile must survive stale eviction");
        assert!(s.offscreen_raw_bytes() + s.packed_bytes() <= test_spare);
    }

    #[test]
    fn panning_never_demotes_fallback_or_overlapping_crop() {
        let mut s = State::default();
        // Whole-page fallback sits at index 0 (oldest, just like after exact() promotes tiles).
        let fb_key = Key { page: 0, scale: 0.5, part: [0, 0, 1000, 1000] };
        s.shots.push(Cached {
            shot: Arc::new(Shot { key: fb_key, full: (1000, 1000), px: vec![0x00ee_eeee; 1_000_000] }),
            packable: true,
        });
        // Overlapping previous viewport crop at scale 4.0 that still covers 80% of the viewport.
        let crop_a = Key { page: 0, scale: 4.0, part: [0, 0, 1200, 1000] };
        s.shots.push(Cached {
            shot: Arc::new(Shot { key: crop_a, full: (8000, 8000), px: vec![0x00dd_dddd; 1_200_000] }),
            packable: true,
        });
        // 20 newer off-screen tiles (> 26 MB > HOT_SPARE) pushed after fallback & crop_a.
        for i in 0..20 {
            let k = Key { page: 0, scale: 4.0, part: [4000 + i * 640, 4000, 640, 512] };
            s.shots.push(Cached {
                shot: Arc::new(Shot { key: k, full: (8000, 8000), px: vec![0x00cc_cccc; 640 * 512] }),
                packable: true,
            });
        }
        // User panned right by 200px: wants Crop B (overlaps Crop A), not yet rendered.
        let crop_b = Key { page: 0, scale: 4.0, part: [200, 0, 1200, 1000] };
        s.wants = vec![(crop_b, (8000, 8000))];
        s.seen = 1;

        let demoted = s.take_demotable_to(16 << 20);
        assert!(!demoted.is_empty(), "non-overlapping tiles past HOT_SPARE should be demoted");
        assert!(
            s.shots.iter().any(|c| c.shot.key == fb_key),
            "whole-page fallback must stay in hot shots so missing tiles never flash white"
        );
        assert!(
            s.shots.iter().any(|c| c.shot.key == crop_a),
            "overlapping same-scale crop must stay in hot shots until replacement renders"
        );
    }

    #[test]
    fn classifies_reference_kinds_and_frames_figures_above_captions() {
        assert_eq!(classify_dest_name("figure.1"), RefKind::Figure);
        assert_eq!(classify_dest_name("table.2"), RefKind::Table);
        assert_eq!(classify_dest_name("equation.3.1"), RefKind::Equation);
        assert_eq!(classify_dest_name("cite.hochreiter1997"), RefKind::Citation);
        assert_eq!(classify_dest_name("Hfootnote.1"), RefKind::Footnote);
        assert_eq!(classify_dest_name("subsection.3.2"), RefKind::Section);

        assert_eq!(classify_link_text("1", "as shown in Figure "), RefKind::Figure);
        assert_eq!(classify_link_text("Table 3", "See "), RefKind::Table);
        assert_eq!(classify_link_text("(2)", "in Eq. "), RefKind::Equation);
        assert_eq!(classify_link_text("13", "by Hochreiter ["), RefKind::Citation);
        assert_eq!(classify_link_text("3.2", "discussed in Section "), RefKind::Section);

        // Simulate a LaTeX page: diagram above y=0.50, "Figure 1: ..." at y=0.51, dense prose below y=0.58..0.80
        let mut text = String::new();
        let mut chars = Vec::new();
        let mut add_line = |line_no: u32, y_pt: f32, s: &str| {
            for (i, c) in s.chars().enumerate() {
                let at = text.len() as u32;
                text.push(c);
                chars.push(corpeti_core::text::TextChar {
                    at,
                    line: line_no,
                    rect: [108.0 + i as f32 * 5.0, y_pt, 113.0 + i as f32 * 5.0, y_pt + 10.0],
                });
            }
            text.push('\n');
        };
        add_line(0, 180.0, "Multi-Head"); // short label inside diagram
        add_line(1, 400.0, "Figure 1: The Transformer - model architecture.");
        add_line(2, 460.0, "Most competitive neural sequence transduction models have an encoder-decoder structure.");
        add_line(3, 476.0, "Here, the encoder maps an input sequence of symbol representations to continuous vectors.");
        add_line(4, 492.0, "Given z, the decoder then generates an output sequence of symbols one element at a time.");
        let ptxt = PageText { text, chars };

        let fig_frame = analyze_preview_frame(Some(&ptxt), 612.0, 792.0, Some(0.40), 0.507, RefKind::Figure);
        assert!(fig_frame.anchor_frac > 0.75, "LaTeX figure with caption below should frame UPWARD: {fig_frame:?}");
        assert!(fig_frame.span_x1 - fig_frame.span_x0 < 0.90, "outer margins should be trimmed for higher zoom: {fig_frame:?}");

        let tab_frame = analyze_preview_frame(Some(&ptxt), 612.0, 792.0, Some(0.20), 0.10, RefKind::Table);
        assert!(tab_frame.anchor_frac < 0.20, "Table should frame downward from caption: {tab_frame:?}");

        let eq_frame = analyze_preview_frame(Some(&ptxt), 612.0, 792.0, None, 0.50, RefKind::Equation);
        assert!((eq_frame.anchor_frac - 0.46).abs() < 0.05, "Equation should be vertically centered: {eq_frame:?}");

        // Orphan LaTeX page-break anchor: PDF dest points to blank bottom of page N (y=0.825),
        // while "Definition 1.2.3." actually starts at the top of page N+1.
        let mut next_text = String::new();
        let mut next_chars = Vec::new();
        let mut add_next = |line_no: u32, y_pt: f32, s: &str| {
            for (i, c) in s.chars().enumerate() {
                let at = next_text.len() as u32;
                next_text.push(c);
                next_chars.push(corpeti_core::text::TextChar {
                    at,
                    line: line_no,
                    rect: [72.0 + i as f32 * 5.0, y_pt, 77.0 + i as f32 * 5.0, y_pt + 10.0],
                });
            }
            next_text.push('\n');
        };
        add_next(0, 70.0, "1.2 THE TANGENT SPACE");
        add_next(1, 130.0, "Definition 1.2.3. Consider a smooth manifold M and its tangent bundle TM.");
        let next_ptxt = PageText { text: next_text, chars: next_chars };
        let healed = heal_orphan_pagebreak_anchor(
            Some(&ptxt),
            595.0,
            842.0,
            Some(&next_ptxt),
            595.0,
            842.0,
            0.825,
            RefKind::Definition,
            "1.2.3",
        );
        assert!(healed.is_some_and(|y| y > 0.13 && y < 0.20), "expected healed y at Definition 1.2.3 on next page, got {healed:?}");
    }

    #[test]
    fn macro_batch_combines_vector_grid_tiles_and_never_stalls_ui_pack() {
        let mut s = State::default();
        // Vector-bound slow page: by_pixels = Some(false), already has fit-to-screen whole-page fallback
        s.costs.insert(0, Cost { pixels: 1_000_000.0, secs: 1.5, by_pixels: Some(false) });
        s.shots.push(Cached {
            shot: Arc::new(Shot {
                key: Key { page: 0, scale: 1.0, part: [0, 0, 800, 640] },
                full: (800, 640),
                px: vec![0x00ee_eeee; 800 * 640],
            }),
            packable: true,
        });
        let full = (6400, 5120);
        let mk = |gx: i32, gy: i32| Key { page: 0, scale: 8.0, part: [gx * 640, gy * 512, 640, 512] };
        // 2x2 visible tiles in seen + 2 adjacent border tiles in ahead
        s.wants = vec![
            (mk(1, 1), full),
            (mk(2, 1), full),
            (mk(1, 2), full),
            (mk(2, 2), full),
            (mk(3, 1), full),
            (mk(3, 2), full),
        ];
        s.seen = 4;

        let job = s.next(Instant::now()).unwrap().expect("should emit 1 macro-batch job");
        // All 6 tiles (3x2 = 1920x1024 = 1.97M px <= MACRO_MAX_PX) combine into ONE render pass!
        assert_eq!(job.batch.len(), 6);
        assert_eq!(job.key.part, [640, 512, 1920, 1024]);
        for &(k, _) in &s.wants {
            assert!(job.covers_key(&k));
        }

        // Once all seen tiles are cached on a slow page, ahead tiles do NOT trigger extra CPU walks.
        for &(k, _) in &s.wants[..4] {
            s.shots.push(Cached {
                shot: Arc::new(Shot { key: k, full, px: vec![0x00ff_ffff; 640 * 512] }),
                packable: true,
            });
        }
        assert!(
            s.next(Instant::now()).unwrap().is_none(),
            "slow page with all visible tiles cached must stay idle instead of burning CPU on off-screen prefetch"
        );
    }
}
