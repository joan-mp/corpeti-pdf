//! Content stream interpreter: graphics state machine driving the canvas.

use super::ahead::Ahead;
use super::fork;
use super::canvas::{Canvas, IRect, LayerKind, SoftMask};
use super::pen::Pen;
use super::path::{Seg, UPath};
use super::sample::Texels;
use super::ResourceCache;
use crate::color::ColorSpace;
use crate::content::{Ask, ContentLexer, OpStream, MANY};
use crate::document::Document;
use crate::font::{Font, Kind as FontKind};
use crate::function::Function;
use crate::geom::{Matrix, Rect};
use super::later::{Due, Later};
use crate::image::{decode_image, DecodedImage, ImageSource};
use crate::object::{Dict, ObjRef, Object, Stream};
use crate::pages::Page;
use crate::shading::{self, Shading};
use parking_lot::{Mutex, RwLock};
use crate::hash::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use tiny_skia::{BlendMode, FillRule, Paint, PathBuilder, Pixmap, Transform};

/// The streams of a page, one after another. Large ones are opened when it is
/// their turn, as each has several cores to itself. Of the others some are
/// unpacked in advance: a page is often cut into eight.
struct PageContents<'a> {
    doc: &'a Document,
    streams: &'a [Arc<Stream>],
    /// The one that is next.
    next: usize,
    current: Option<Box<dyn std::io::Read + Send + 'a>>,
    /// What is read is used faster than one core can decode it.
    fast: bool,
    /// To unpack with elsewhere, if that is worth it.
    with: Option<Arc<super::later::Decoder>>,
    /// Those that follow, as far as somebody is at it.
    ahead: std::collections::VecDeque<Option<Unpacked>>,
}

impl std::io::Read for PageContents<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if let Some(reader) = &mut self.current {
            let n = reader.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            self.current = None;
        }
        let Some(stream) = self.streams.get(self.next) else { return Ok(0) };
        self.next += 1;
        self.current = Some(match self.ahead.pop_front().flatten() {
            Some(u) => Box::new(u),
            None if self.fast => self.doc.stream_reader_eager(stream),
            None => self.doc.stream_reader(stream).0,
        });
        if let Some(with) = &self.with {
            while self.ahead.len() < AHEAD {
                let Some(s) = self.streams.get(self.next + self.ahead.len()) else { break };
                let fits = UNPACKED.contains(&self.doc.stream_raw(s).len());
                self.ahead.push_back(fits.then(|| Unpacked::start(with.clone(), s.clone())));
            }
        }
        buf[0] = b'\n'; // separate tokens across streams
        Ok(1)
    }
}

/// Streams of a page unpacked in advance, and how large they can be: larger
/// ones are unpacked by several cores each.
const AHEAD: usize = 7;
const UNPACKED: std::ops::Range<usize> = 16 << 10..1 << 20;
/// Bytes in a block, and blocks that may lie waiting, of each stream.
const BLOCK: usize = 256 << 10;
const BLOCKS: usize = 16;

/// A stream that is unpacked on a thread of its own. Not as a task: it waits
/// for whoever reads if that takes too long, and tasks must not.
struct Unpacked {
    blocks: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    block: std::io::Cursor<Vec<u8>>,
}

impl Unpacked {
    fn start(with: Arc<super::later::Decoder>, s: Arc<Stream>) -> Unpacked {
        use std::io::Read;
        let (tx, blocks) = std::sync::mpsc::sync_channel(BLOCKS);
        std::thread::spawn(move || {
            let mut src = with.doc.stream_reader(&s).0;
            while !with.cancel.is_set() {
                let mut b = Vec::with_capacity(BLOCK);
                let r = (&mut src).take(BLOCK as u64).read_to_end(&mut b);
                let last = r.is_err() || b.len() < BLOCK;
                // What came before an error counts. Nobody may be there any more.
                if !b.is_empty() && tx.send(Ok(b)).is_err() || r.is_err_and(|e| tx.send(Err(e)).is_err()) || last {
                    return;
                }
            }
        });
        Unpacked { blocks, block: Default::default() }
    }
}

impl std::io::Read for Unpacked {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let n = self.block.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            let Ok(next) = self.blocks.recv() else { return Ok(0) };
            self.block = std::io::Cursor::new(next?);
        }
    }
}

const MAX_DEPTH: u32 = 64;
const GLYPHS: usize = 256;
/// Encoded bytes of content from which on others read it.
const LARGE: usize = 256 << 10;
/// Encoded bytes of forms too large for a part of a page.
const HEAVY: usize = 16 << 10;

/// Something shared by parts that are drawn at once. Each counts its own
/// references: cores that count the same ones wait for each other, and the
/// state is copied and dropped with every `q` and `Q`.
struct Near<T>(Arc<Arc<T>>);

impl<T> Near<T> {
    fn new(v: Arc<T>) -> Self {
        Near(Arc::new(v))
    }
    /// The same for somebody else.
    fn apart(&self) -> Self {
        Self::new(Arc::clone(&self.0))
    }
}

impl<T> Clone for Near<T> {
    fn clone(&self) -> Self {
        Near(self.0.clone())
    }
}

impl<T> std::ops::Deref for Near<T> {
    type Target = Arc<T>;
    fn deref(&self) -> &Arc<T> {
        &self.0
    }
}

#[derive(Clone)]
struct ColorState {
    cs: Near<ColorSpace>,
    rgb: [f32; 3],
    pattern: Option<Object>,
}

impl ColorState {
    fn new(cs: ColorSpace) -> Self {
        let rgb = to_rgb32(&cs, &cs.initial_color());
        ColorState { cs: Near::new(Arc::new(cs)), rgb, pattern: None }
    }

    fn apart(&self) -> Self {
        ColorState { cs: self.cs.apart(), rgb: self.rgb, pattern: self.pattern.clone() }
    }
}

/// The numbers among some operands, as many as a colour can have.
struct Numbers([f64; 32], usize);

impl Numbers {
    fn of(args: &[Object]) -> Numbers {
        let mut v = Numbers([0.0; 32], 0);
        for x in args.iter().filter_map(|o| o.as_f64()).take(32) {
            v.0[v.1] = x;
            v.1 += 1;
        }
        v
    }
}

impl std::ops::Deref for Numbers {
    type Target = [f64];
    fn deref(&self) -> &[f64] {
        &self.0[..self.1]
    }
}

fn to_rgb32(cs: &ColorSpace, c: &[f64]) -> [f32; 3] {
    let v = cs.to_rgb(c);
    [v[0] as f32, v[1] as f32, v[2] as f32]
}

#[derive(Clone)]
struct GState {
    ctm: Matrix,
    fill: ColorState,
    stroke: ColorState,
    line_width: f64,
    cap: tiny_skia::LineCap,
    join: tiny_skia::LineJoin,
    miter: f64,
    dash: Near<Vec<f64>>,
    dash_phase: f64,
    fill_alpha: f32,
    stroke_alpha: f32,
    blend: BlendMode,
    smask: Option<Arc<SoftMask>>,
    /// Transfer functions for red, green and blue.
    transfer: Option<Arc<[[u8; 256]; 3]>>,
    font: Option<Near<Font>>,
    font_size: f64,
    char_space: f64,
    word_space: f64,
    hscale: f64,
    leading: f64,
    render_mode: u8,
    rise: f64,
}

impl GState {
    /// The same for another part.
    fn apart(&self) -> Self {
        GState { fill: self.fill.apart(), stroke: self.stroke.apart(), dash: self.dash.apart(), font: self.font.as_ref().map(|f| f.apart()), ..self.clone() }
    }

    fn new(ctm: Matrix) -> Self {
        GState {
            ctm,
            fill: ColorState::new(ColorSpace::Gray),
            stroke: ColorState::new(ColorSpace::Gray),
            line_width: 1.0,
            cap: tiny_skia::LineCap::Butt,
            join: tiny_skia::LineJoin::Miter,
            miter: 10.0,
            dash: Near::new(Arc::new(Vec::new())),
            dash_phase: 0.0,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            blend: BlendMode::SourceOver,
            smask: None,
            transfer: None,
            font: None,
            font_size: 0.0,
            char_space: 0.0,
            word_space: 0.0,
            hscale: 1.0,
            leading: 0.0,
            render_mode: 0,
            rise: 0.0,
        }
    }
}

/// What names in the resources of the current stream stand for.
#[derive(Default)]
struct Names {
    fonts: HashMap<Vec<u8>, Option<Near<Font>>>,
    colors: HashMap<Vec<u8>, ColorState>,
}

#[derive(Default)]
struct Named {
    own: Names,
    /// What others found out who draw parts of the same stream.
    shared: Arc<Mutex<Names>>,
    /// 1-entry fast caches for consecutive repeated `Tf` / `cs` names.
    last_font: Option<(Vec<u8>, Option<Near<Font>>)>,
    last_color: Option<(Vec<u8>, ColorState)>,
    xobjects: HashMap<Vec<u8>, Option<ObjRef>>,
    /// Whether a `gs` takes no time.
    light: HashMap<Vec<u8>, bool>,
    /// Whether an XObject is a form to be divided itself.
    heavy: HashMap<Vec<u8>, bool>,
}

impl Named {
    fn font(&mut self, n: &[u8]) -> Option<Option<Near<Font>>> {
        if let Some(f) = self.own.fonts.get(n) {
            return Some(f.clone());
        }
        let f = self.shared.lock().fonts.get(n)?.as_ref().map(|f| f.apart());
        self.own.fonts.insert(n.to_vec(), f.clone());
        Some(f)
    }

    fn color(&mut self, n: &[u8]) -> Option<ColorState> {
        if let Some(c) = self.own.colors.get(n) {
            return Some(c.clone());
        }
        let c = self.shared.lock().colors.get(n)?.apart();
        self.own.colors.insert(n.to_vec(), c.clone());
        Some(c)
    }
}

pub struct Interp<'a> {
    pub(super) doc: &'a Document,
    cache: &'a ResourceCache,
    canvas: &'a mut Canvas,
    cancel: &'a (dyn Fn() -> bool + Sync),
    gs: GState,
    stack: Vec<(GState, usize)>,
    res: Vec<Arc<Dict>>,
    named: Named,
    path: UPath,
    pending_clip: Option<FillRule>,
    tm: Matrix,
    tlm: Matrix,
    text_clip: Option<PathBuilder>,
    depth: u32,
    forms: Vec<ObjRef>,
    /// Pattern space of the current content stream.
    base_ctm: Matrix,
    /// Inside a d1 Type 3 glyph or an uncolored pattern: ignore color operators.
    no_color: bool,
    ops: u64,
    cancelled: bool,
    /// Drawing a tile at several times the resolution it is seen at.
    fine: bool,
    /// Saved states that belong to the streams around this one.
    floor: usize,
    /// Open marked-content sections: whether each one hides its content.
    marked: Vec<bool>,
    /// How many of them do.
    hidden: u32,
    device_rect: Rect,
    /// Collecting the text instead of drawing.
    pub(super) text: Option<crate::text::Collector>,
    /// How often patterns were painted.
    used: HashMap<ObjRef, u32>,
    /// Groups that were drawn.
    drawn: Drawn,
    /// Decodes images; None where none are drawn.
    pub(super) images: Option<Arc<super::later::Decoder>>,
    /// Forms being read for when they are drawn, and how much that is.
    ahead: HashMap<ObjRef, Arc<Ahead>>,
    so_far: Arc<super::ahead::SoFar>,
    /// Glyphs drawn lately: those of all are behind a lock.
    glyphs: Vec<Option<(super::GlyphKey, Arc<super::GlyphMask>)>>,
    /// The number of the part that comes next; parts within a part have the
    /// same.
    part: u64,
    /// This draws a part of something, or what is in one. How such a part is
    /// divided must not depend on who draws it: only forms that are `heavy`
    /// are, which tasks leave to others.
    apart: bool,
    heavy: u32,
    /// Different ones for whoever needs one.
    numbers: Arc<AtomicU64>,
}

/// Groups that were drawn before, in the order of the page.
#[derive(Default, Clone)]
struct Drawn {
    /// The part in which each was drawn first.
    first: Arc<RwLock<HashMap<ObjRef, u64>>>,
    /// Those drawn here, by a part.
    own: crate::hash::HashSet<ObjRef>,
}

impl Drawn {
    /// Whether it is drawn for the first time. This must not depend on which
    /// parts are done by now.
    fn insert(&mut self, id: ObjRef, part: u64, first: bool) -> bool {
        let before = self.first.read().get(&id).is_some_and(|&p| p < part);
        if first && !before {
            self.first.write().entry(id).or_insert(part);
        }
        self.own.insert(id) && !before
    }
}

/// What a part of a page begins with.
pub struct Start {
    with: Arc<super::later::Decoder>,
    what: crate::content::Segment,
    canvas: super::canvas::Seed,
    gs: GState,
    res: Vec<Arc<Dict>>,
    shared: Arc<Mutex<Names>>,
    tm: (Matrix, Matrix),
    pub depth: u32,
    forms: Vec<ObjRef>,
    base_ctm: Matrix,
    no_color: bool,
    fine: bool,
    marked: Vec<bool>,
    device_rect: Rect,
    used: HashMap<ObjRef, u32>,
    drawn: Drawn,
    part: u64,
    numbers: Arc<AtomicU64>,
}

impl Start {
    pub fn cancelled(&self) -> bool {
        self.with.cancel.is_set()
    }

    /// Draw it on a surface, or on one that only keeps that.
    pub fn draw(&self, on: Option<super::surface::Surface>) -> super::surface::Surface {
        let mut canvas = self.canvas.canvas(on);
        let check = || self.with.cancel.is_set();
        let mut it = Interp::new(&self.with.doc, &self.with.cache, &mut canvas, self.base_ctm, &check);
        it.gs = self.gs.clone();
        it.res = self.res.clone();
        it.named.shared = self.shared.clone();
        (it.tm, it.tlm) = self.tm;
        it.depth = self.depth;
        it.forms = self.forms.clone();
        (it.no_color, it.fine) = (self.no_color, self.fine);
        it.marked = self.marked.clone();
        it.device_rect = self.device_rect;
        it.used = self.used.clone();
        it.drawn = self.drawn.clone();
        it.images = Some(self.with.clone());
        (it.part, it.apart, it.numbers) = (self.part, true, self.numbers.clone());
        it.run(&mut crate::content::PipedOps::part(&self.what));
        canvas.into_surface()
    }
}


fn blend_mode(o: &Object) -> BlendMode {
    let pick = |n: &[u8]| -> Option<BlendMode> {
        Some(match n {
            b"Normal" | b"Compatible" => BlendMode::SourceOver,
            b"Multiply" => BlendMode::Multiply,
            b"Screen" => BlendMode::Screen,
            b"Overlay" => BlendMode::Overlay,
            b"Darken" => BlendMode::Darken,
            b"Lighten" => BlendMode::Lighten,
            b"ColorDodge" => BlendMode::ColorDodge,
            b"ColorBurn" => BlendMode::ColorBurn,
            b"HardLight" => BlendMode::HardLight,
            b"SoftLight" => BlendMode::SoftLight,
            b"Difference" => BlendMode::Difference,
            b"Exclusion" => BlendMode::Exclusion,
            b"Hue" => BlendMode::Hue,
            b"Saturation" => BlendMode::Saturation,
            b"Color" => BlendMode::Color,
            b"Luminosity" => BlendMode::Luminosity,
            _ => return None,
        })
    };
    match o {
        Object::Name(n) => pick(n.as_bytes()).unwrap_or(BlendMode::SourceOver),
        Object::Array(a) => a.iter().find_map(|x| x.as_name().and_then(pick)).unwrap_or(BlendMode::SourceOver),
        _ => BlendMode::SourceOver,
    }
}

fn ts_of(m: &Matrix) -> Transform {
    Transform::from_row(m.a as f32, m.b as f32, m.c as f32, m.d as f32, m.e as f32, m.f as f32)
}

fn num(args: &[Object], i: usize) -> f64 {
    args.get(i).and_then(|o| o.as_f64()).unwrap_or(0.0)
}

/// Pixels of an em below which text can't be seen.
const TOO_SMALL: f64 = 0.25;

impl<'a> Interp<'a> {
    pub fn new(doc: &'a Document, cache: &'a ResourceCache, canvas: &'a mut Canvas, ctm: Matrix, cancel: &'a (dyn Fn() -> bool + Sync)) -> Self {
        let pr = canvas.page_rect();
        Interp {
            doc,
            cache,
            canvas,
            cancel,
            gs: GState::new(ctm),
            stack: Vec::new(),
            res: Vec::new(),
            named: Named::default(),
            path: UPath::default(),
            pending_clip: None,
            tm: Matrix::IDENTITY,
            tlm: Matrix::IDENTITY,
            text_clip: None,
            depth: 0,
            forms: Vec::new(),
            base_ctm: ctm,
            no_color: false,
            ops: 0,
            cancelled: false,
            fine: false,
            floor: 0,
            marked: Vec::new(),
            hidden: 0,
            device_rect: Rect::new(pr.x as f64, pr.y as f64, (pr.x + pr.w) as f64, (pr.y + pr.h) as f64),
            text: None,
            used: Default::default(),
            drawn: Default::default(),
            images: None,
            ahead: Default::default(),
            so_far: Default::default(),
            glyphs: Vec::new(),
            part: 1,
            apart: false,
            heavy: 0,
            numbers: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn run_page(&mut self, page: &Page) {
        // Clips of the page itself end with it: annotations are not cut.
        self.canvas.save();
        let contents = match page.dict.get("Contents") {
            Some(c) => self.doc.resolve(c),
            None => return,
        };
        let streams: Vec<Arc<Stream>> = match &contents {
            Object::Stream(s) => vec![s.clone()],
            Object::Array(a) => a.iter().filter_map(|o| self.doc.resolve(o).as_stream().cloned()).collect(),
            _ => vec![],
        };
        if let Some(r) = &page.resources {
            self.enter(r);
        }
        // Page-level transparency group: treated as the page itself.
        let size = streams.iter().map(|s| self.encoded_len(s)).sum();
        let contents = PageContents {
            doc: self.doc,
            streams: &streams,
            next: 0,
            current: None,
            fast: self.text.is_none(),
            with: self.images.clone().filter(|_| size >= LARGE && self.text.is_none()),
            ahead: Default::default(),
        };
        self.run_stream(Box::new(contents), size);
    }

    fn encoded_len(&self, s: &Stream) -> usize {
        s.dict.get("Length").and_then(|o| self.doc.resolve(o).as_f64()).unwrap_or(0.0) as usize
    }

    /// Have the forms drawn by some operators read. Returns those this began
    /// with.
    fn read_ahead(&mut self, b: &crate::content::OpBatch) -> Vec<ObjRef> {
        let Some(with) = self.images.clone().filter(|_| self.hidden == 0 && self.depth < MAX_DEPTH) else { return Vec::new() };
        let apart = fork::within() || self.canvas.parts() && b.parts();
        super::ahead::Fonts::start(&with, b, |n| {
            if self.named.own.fonts.contains_key(n) { None } else { self.lookup("Font", n)?.as_ref() }
        });
        // Parts read their own, but for those that are divided themselves. Of
        // others, one alone is needed about now.
        let few = b.xobjects() <= MANY && !fork::within();
        let most = match apart {
            true => b.xobjects() * few as usize,
            false => self.so_far.worth(b.xobjects()),
        };
        let least = if apart { 1 } else { 2 };
        if most < least {
            return Vec::new();
        }
        let mut ids: Vec<ObjRef> = Vec::new();
        let mut seen: crate::hash::HashSet<ObjRef> = crate::hash::HashSet::default();
        // Sections that are open, and how many of them hide what is in them.
        let (mut open, mut hidden) = (Vec::new(), 0);
        for op in b.iter() {
            if ids.len() == most {
                break;
            }
            match op.op {
                b"Do" if hidden == 0 => {
                    let n = op.args.first().and_then(|o| o.as_name());
                    let x = n.filter(|n| !apart || self.is_heavy(n)).and_then(|n| self.lookup("XObject", n));
                    if let Some(r) = x.and_then(|x| x.as_ref()).filter(|r| !self.forms.contains(r) && !self.ahead.contains_key(r)) {
                        if seen.insert(r) {
                            ids.push(r);
                        }
                    }
                }
                b"BDC" | b"BMC" => {
                    let oc = match op.args {
                        [tag, Object::Name(n), ..] if tag.as_name() == Some(b"OC") => self.lookup("Properties", n.as_bytes()),
                        _ => None,
                    };
                    let hide = oc.is_some_and(|oc| !self.shows(&oc));
                    open.push(hide);
                    hidden += hide as u32;
                }
                b"EMC" if open.pop() == Some(true) => hidden -= 1,
                _ => {}
            }
        }
        if ids.len() < least {
            return Vec::new();
        }
        let all = Ahead::start(&with, ids.clone(), &self.so_far);
        self.ahead.extend(ids.iter().copied().zip(all));
        ids
    }

    /// Have what comes next drawn by somebody else, if it can be. If not,
    /// says from which operator on to try again.
    fn hand_out(&mut self, lex: &mut impl OpStream) -> Result<(), u32> {
        let ready = self.hidden == 0 && self.path.is_empty() && self.pending_clip.is_none() && self.text_clip.is_none() && self.gs.render_mode < 4 && self.canvas.parts();
        if !ready {
            return Err(0);
        }
        let Some(with) = self.images.clone() else { return Err(u32::MAX) };
        let what = lex.segment(&mut |a| match a {
            Ask::State(a) => self.is_light(a),
            Ask::XObject(n) => !self.is_heavy(n),
        })?;
        for n in what.xobjects() {
            if !self.named.xobjects.contains_key(n) {
                let r = self.lookup("XObject", n).and_then(|x| x.as_ref());
                self.named.xobjects.insert(n.to_vec(), r);
            }
            if let (Some(r), true) = (self.named.xobjects[n], !self.apart) {
                self.drawn.first.write().entry(r).or_insert(self.part);
            }
        }
        let number = self.numbers.fetch_add(1, Relaxed);
        let start = Start {
            with,
            what: what.clone(),
            canvas: self.canvas.seed(number),
            gs: self.gs.apart(),
            res: self.res.clone(),
            shared: self.named.shared.clone(),
            tm: (self.tm, self.tlm),
            depth: self.depth,
            forms: self.forms.clone(),
            base_ctm: self.base_ctm,
            no_color: self.no_color,
            fine: self.fine,
            marked: self.marked.clone(),
            device_rect: self.device_rect,
            used: self.used.clone(),
            drawn: self.drawn.clone(),
            part: self.part,
            numbers: self.numbers.clone(),
        };
        self.canvas.add(fork::Fork::begin(start));
        // How often a pattern is used counts.
        if what.has_patterns() {
            let mut pat_refs = Vec::new();
            for n in what.patterns() {
                if let Some(r) = self.lookup("Pattern", n).and_then(|p| p.as_ref()) {
                    pat_refs.push(r);
                }
            }
            for r in pat_refs {
                *self.used.entry(r).or_insert(0) += 1;
            }
        }
        if !self.apart {
            self.part += 1;
        }
        self.cancelled |= (self.cancel)();
        for op in what.states() {
            self.exec(op.op, op.args);
        }
        Ok(())
    }

    fn is_heavy(&mut self, n: &[u8]) -> bool {
        if let Some(&h) = self.named.heavy.get(n) {
            return h;
        }
        let x = self.lookup("XObject", n).map(|x| self.doc.resolve(&x));
        let heavy = x.as_ref().and_then(|x| x.as_stream()).is_some_and(|s| self.encoded_len(s) > HEAVY && s.dict.name("Subtype") == Some(b"Form"));
        self.named.heavy.insert(n.to_vec(), heavy);
        heavy
    }

    /// Whether a `gs` takes no time, so that it can be done twice.
    fn is_light(&mut self, a: &[Object]) -> bool {
        let Some(n) = a.first().and_then(|o| o.as_name()) else { return true };
        if let Some(&l) = self.named.light.get(n) {
            return l;
        }
        let g = self.lookup("ExtGState", n).map(|g| self.doc.resolve(&g));
        let light = g.as_ref().and_then(|g| g.as_dict()).is_none_or(|d| {
            let mask = d.get("SMask").map(|m| self.doc.resolve(m));
            mask.is_none_or(|m| m.as_name().is_some()) && d.get("TR").is_none() && d.get("TR2").is_none()
        });
        self.named.light.insert(n.to_vec(), light);
        light
    }

    fn run_form_stream(&mut self, s: &Stream, id: Option<ObjRef>) {
        fork::at_depth(self.depth);
        // Better divided into parts itself.
        let heavy = (self.encoded_len(s) > HEAVY) as u32;
        if heavy > 0 {
            fork::must_wait();
        }
        self.heavy += heavy;
        self.run_form_ops(s, id);
        self.heavy -= heavy;
    }

    fn run_form_ops(&mut self, s: &Stream, id: Option<ObjRef>) {
        if let Some(a) = id.and_then(|id| self.ahead.remove(&id)).filter(|a| a.take()) {
            return self.run(&mut crate::content::PipedOps::ahead(a));
        }
        let size = self.encoded_len(s);
        if size < 64 << 10 {
            return self.run(&mut crate::content::PipedOps::lexing(self.doc.content(s)));
        }
        let src = if self.text.is_none() { self.doc.stream_reader_eager(s) } else { self.doc.stream_reader(s).0 };
        self.run_stream(src, size);
    }

    /// Run content. Large ones are decoded and read on other cores meanwhile.
    fn run_stream(&mut self, src: Box<dyn std::io::Read + Send + '_>, size: usize) {
        if size < LARGE {
            return self.run(&mut crate::content::PipedOps::lexing(ContentLexer::new(src)));
        }
        // Dropping the pieces stops the readers early on cancel.
        let names = crate::content::Names { doc: self.doc, res: self.res.clone() };
        std::thread::scope(|sc| self.run(&mut crate::content::PipedOps::new(crate::content::read_ahead(sc, src, Some(&names)))));
    }

    /// Back to the initial state, for drawing on top of the page.
    pub(super) fn reset(&mut self) {
        self.stack.clear();
        self.canvas.restore_to(1);
        self.gs = GState::new(self.base_ctm);
        self.path.clear();
        self.pending_clip = None;
        self.text_clip = None;
        self.marked.clear();
        self.hidden = 0;
    }

    pub(super) fn concat(&mut self, m: &Matrix) {
        self.gs.ctm = m.then(&self.gs.ctm);
    }

    /// Whether content in an optional group is to be drawn.
    pub(super) fn shows(&self, oc: &Object) -> bool {
        self.cache.layers.get_or_init(|| super::layers::Layers::new(self.doc)).visible(self.doc, oc)
    }

    pub(super) fn font_in(&mut self, res: Option<&Arc<Dict>>, name: &[u8]) -> Option<Arc<Font>> {
        self.res.extend(res.cloned());
        let f = self.load_font(name);
        if res.is_some() {
            self.leave();
        }
        f.map(|f| Arc::clone(&f))
    }

    /// Run operators written by us, over the page as it is.
    pub(super) fn run_made_up(&mut self, ops: Vec<u8>, res: Option<Arc<Dict>>, alpha: f32, multiply: bool) {
        self.gs.fill_alpha = alpha.clamp(0.0, 1.0);
        self.gs.stroke_alpha = self.gs.fill_alpha;
        if multiply {
            self.gs.blend = BlendMode::Multiply;
        }
        let pushed = res.is_some();
        self.res.extend(res);
        self.run(&mut ContentLexer::from_bytes(ops));
        if pushed {
            self.leave();
        }
    }

    /// Names stand for what is in `r` first.
    fn enter(&mut self, r: &Arc<Dict>) {
        self.res.push(r.clone());
        self.named = Named::default();
    }

    fn leave(&mut self) {
        self.res.pop();
        self.named = Named::default();
    }

    fn lookup(&self, cat: &str, name: &[u8]) -> Option<Object> {
        let key = std::str::from_utf8(name).ok()?;
        for r in self.res.iter().rev() {
            if let Some(c) = r.get(cat) {
                let c = self.doc.resolve(c);
                if let Some(v) = c.as_dict().and_then(|d| d.get(key)) {
                    return Some(v.clone());
                }
            }
        }
        None
    }

    pub(super) fn check_cancel(&mut self) -> bool {
        if !self.cancelled && self.ops % 4096 == 0 && (self.cancel)() {
            self.cancelled = true;
        }
        self.cancelled
    }

    fn run<L: OpStream>(&mut self, lex: &mut L) {
        let mut args: Vec<Object> = Vec::with_capacity(16);
        let mut opb = [0u8; 16];
        let base_stack = self.stack.len();
        let outer = std::mem::replace(&mut self.floor, base_stack);
        let base_clip = self.canvas.clip_depth();
        // Nor does a path or clip begun in one stream go on in another.
        let begun = (std::mem::take(&mut self.path), self.pending_clip.take(), self.text_clip.take());
        let mut prof: Option<crate::hash::HashMap<Vec<u8>, (u64, f64)>> =
            if self.depth == 0 && std::env::var_os("CORPETI_OPPROF").is_some() { Some(Default::default()) } else { None };
        let mut begun_with = Vec::new();
        let may = self.text.is_none() && prof.is_none() && !fork::within() && (!self.apart || self.heavy > 0);
        // Operators before that can't be drawn by others.
        let mut next = 0;
        loop {
            if self.cancelled {
                break;
            }
            if let Some(b) = lex.coming() {
                // What was not drawn after all is not needed.
                begun_with.drain(..).for_each(|id| drop(self.ahead.remove(&id)));
                begun_with = self.read_ahead(b);
                next = 0;
            }
            if may && lex.at() >= next {
                match self.hand_out(lex) {
                    Ok(()) => continue,
                    Err(n) => next = n,
                }
            }
            let Some(view) = lex.next_view(&mut args, &mut opb) else { break };
            self.ops += 1;
            if self.check_cancel() {
                break;
            }
            if let Some((all, piece)) = view.path {
                self.path.append(all, piece);
                continue;
            }
            let op = view.op;
            if op == b"BI" {
                if let Some(ii) = lex.inline_image() {
                    self.draw_inline_image(&ii.dict, &ii.data);
                }
                continue;
            }
            if prof.is_some() {
                let t = std::time::Instant::now();
                self.exec(op, view.args);
                let e = prof.as_mut().unwrap().entry(op.to_vec()).or_insert((0u64, 0f64));
                e.0 += 1;
                e.1 += t.elapsed().as_secs_f64();
            } else {
                self.exec(op, view.args);
            }
        }
        if let Some(p) = prof {
            let mut v: Vec<_> = p.into_iter().collect();
            v.sort_by(|a, b| b.1 .1.partial_cmp(&a.1 .1).unwrap());
            for (k, (n, t)) in v.iter().take(15) {
                eprintln!("[op] {:>6} {:>10} {:>9.3} ms", String::from_utf8_lossy(k), n, t * 1e3);
            }
        }
        begun_with.iter().for_each(|id| drop(self.ahead.remove(id)));
        // Unbalanced q: restore.
        while self.stack.len() > base_stack {
            let (g, d) = self.stack.pop().unwrap();
            self.gs = g;
            self.canvas.restore_to(d);
        }
        self.canvas.restore_to(base_clip);
        self.floor = outer;
        (self.path, self.pending_clip, self.text_clip) = begun;
    }

    fn exec(&mut self, op: &[u8], a: &[Object]) {
        match op {
            // ---------------------------------------------------------- state
            b"q" => {
                if self.stack.len() < 4096 {
                    self.stack.push((self.gs.clone(), self.canvas.clip_depth()));
                    self.canvas.save();
                }
            }
            b"Q" => {
                // A stream cannot undo what was saved outside it.
                if self.stack.len() > self.floor {
                    let (g, d) = self.stack.pop().unwrap();
                    self.gs = g;
                    self.canvas.restore_to(d);
                }
            }
            b"cm" => {
                if a.len() >= 6 {
                    let m = Matrix::new(num(a, 0), num(a, 1), num(a, 2), num(a, 3), num(a, 4), num(a, 5));
                    if m.is_finite() {
                        self.gs.ctm = m.then(&self.gs.ctm);
                    }
                }
            }
            b"w" => self.gs.line_width = num(a, 0).abs(),
            b"J" => {
                self.gs.cap = match num(a, 0) as i32 {
                    1 => tiny_skia::LineCap::Round,
                    2 => tiny_skia::LineCap::Square,
                    _ => tiny_skia::LineCap::Butt,
                }
            }
            b"j" => {
                self.gs.join = match num(a, 0) as i32 {
                    1 => tiny_skia::LineJoin::Round,
                    2 => tiny_skia::LineJoin::Bevel,
                    _ => tiny_skia::LineJoin::Miter,
                }
            }
            b"M" => self.gs.miter = num(a, 0).max(1.0),
            b"d" => {
                if let Some(arr) = a.first().and_then(|o| o.as_array()) {
                    self.gs.dash = Near::new(Arc::new(arr.iter().filter_map(|o| o.as_f64()).map(|v| v.abs()).collect()));
                    self.gs.dash_phase = num(a, 1);
                }
            }
            b"ri" | b"i" => {}
            b"gs" => {
                if let Some(n) = a.first().and_then(|o| o.as_name()) {
                    if let Some(g) = self.lookup("ExtGState", n) {
                        let g = self.doc.resolve(&g);
                        if let Some(d) = g.as_dict() {
                            self.apply_extgstate(d);
                        }
                    }
                }
            }
            // ---------------------------------------------------------- path
            b"m" | b"l" | b"c" | b"v" | b"y" | b"h" | b"re" => {
                self.path.op(op, a);
            }
            // ---------------------------------------------------------- paint
            b"S" => self.paint(false, true, FillRule::Winding, false),
            b"s" => self.paint(false, true, FillRule::Winding, true),
            b"f" | b"F" => self.paint(true, false, FillRule::Winding, false),
            b"f*" => self.paint(true, false, FillRule::EvenOdd, false),
            b"B" => self.paint(true, true, FillRule::Winding, false),
            b"B*" => self.paint(true, true, FillRule::EvenOdd, false),
            b"b" => self.paint(true, true, FillRule::Winding, true),
            b"b*" => self.paint(true, true, FillRule::EvenOdd, true),
            b"n" => self.paint(false, false, FillRule::Winding, false),
            b"W" => self.pending_clip = Some(FillRule::Winding),
            b"W*" => self.pending_clip = Some(FillRule::EvenOdd),
            // ---------------------------------------------------------- color
            b"CS" | b"cs" => {
                if self.no_color {
                    return;
                }
                if let Some(o) = a.first() {
                    let st = if let Some(n) = o.as_name() {
                        if let Some((k, v)) = &self.named.last_color {
                            if k.as_slice() == n {
                                v.clone()
                            } else {
                                let v = self.named.color(n).unwrap_or_else(|| {
                                    let st = ColorState::new(ColorSpace::parse(self.doc, o, self.res.last().map(|r| &**r)).unwrap_or(ColorSpace::Gray));
                                    self.named.own.colors.insert(n.to_vec(), st.clone());
                                    self.named.shared.lock().colors.insert(n.to_vec(), st.clone());
                                    st
                                });
                                self.named.last_color = Some((n.to_vec(), v.clone()));
                                v
                            }
                        } else {
                            let v = self.named.color(n).unwrap_or_else(|| {
                                let st = ColorState::new(ColorSpace::parse(self.doc, o, self.res.last().map(|r| &**r)).unwrap_or(ColorSpace::Gray));
                                self.named.own.colors.insert(n.to_vec(), st.clone());
                                self.named.shared.lock().colors.insert(n.to_vec(), st.clone());
                                st
                            });
                            self.named.last_color = Some((n.to_vec(), v.clone()));
                            v
                        }
                    } else {
                        ColorState::new(ColorSpace::parse(self.doc, o, self.res.last().map(|r| &**r)).unwrap_or(ColorSpace::Gray))
                    };
                    if op == b"CS" {
                        self.gs.stroke = st;
                    } else {
                        self.gs.fill = st;
                    }
                }
            }
            b"SC" | b"SCN" | b"sc" | b"scn" => {
                if self.no_color {
                    return;
                }
                let stroke = op[0] == b'S';
                let target = if stroke { &mut self.gs.stroke } else { &mut self.gs.fill };
                let nums = Numbers::of(a);
                if let Some(name) = a.last().and_then(|o| o.as_name()) {
                    // Pattern.
                    let pat = self.lookup("Pattern", name);
                    let target = if stroke { &mut self.gs.stroke } else { &mut self.gs.fill };
                    target.pattern = pat;
                    if let ColorSpace::Pattern { under: Some(u) } = &**target.cs.clone() {
                        target.rgb = to_rgb32(u, &nums);
                    }
                } else {
                    target.rgb = to_rgb32(&target.cs, &nums);
                    target.pattern = None;
                }
            }
            b"G" | b"g" | b"RG" | b"rg" | b"K" | b"k" => {
                if self.no_color {
                    return;
                }
                thread_local! {
                    static DEVICE: [Near<ColorSpace>; 3] = [ColorSpace::Gray, ColorSpace::Rgb, ColorSpace::Cmyk].map(|c| Near::new(Arc::new(c)));
                }
                let target = if op[0].is_ascii_uppercase() { &mut self.gs.stroke } else { &mut self.gs.fill };
                target.pattern = None;
                match op {
                    b"RG" | b"rg" => {
                        target.rgb = [num(a, 0).clamp(0.0, 1.0) as f32, num(a, 1).clamp(0.0, 1.0) as f32, num(a, 2).clamp(0.0, 1.0) as f32];
                        if !matches!(&**target.cs, ColorSpace::Rgb) {
                            target.cs = DEVICE.with(|d| d[1].clone());
                        }
                    }
                    b"G" | b"g" => {
                        let g = num(a, 0).clamp(0.0, 1.0) as f32;
                        target.rgb = [g, g, g];
                        if !matches!(&**target.cs, ColorSpace::Gray) {
                            target.cs = DEVICE.with(|d| d[0].clone());
                        }
                    }
                    _ => {
                        if !matches!(&**target.cs, ColorSpace::Cmyk) {
                            target.cs = DEVICE.with(|d| d[2].clone());
                        }
                        target.rgb = to_rgb32(&target.cs, &Numbers::of(a));
                    }
                }
            }
            // ---------------------------------------------------------- text
            b"BT" => {
                self.tm = Matrix::IDENTITY;
                self.tlm = Matrix::IDENTITY;
            }
            b"ET" => {
                if let Some(pb) = self.text_clip.take() {
                    match pb.finish() {
                        Some(p) => {
                            self.canvas.clip_path(&UPath::from_skia(&p), &Matrix::IDENTITY, FillRule::Winding);
                        }
                        None => self.canvas.clip_all(),
                    }
                }
            }
            b"Tc" => self.gs.char_space = num(a, 0),
            b"Tw" => self.gs.word_space = num(a, 0),
            b"Tz" => self.gs.hscale = num(a, 0) / 100.0,
            b"TL" => self.gs.leading = num(a, 0),
            b"Ts" => self.gs.rise = num(a, 0),
            b"Tr" => self.gs.render_mode = num(a, 0) as u8,
            b"Tf" => {
                self.gs.font_size = num(a, 1);
                if let Some(n) = a.first().and_then(|o| o.as_name()) {
                    if let Some((k, v)) = &self.named.last_font {
                        if k.as_slice() == n {
                            let same = match (&self.gs.font, v) {
                                (Some(a), Some(b)) => Arc::ptr_eq(&a.0, &b.0),
                                (None, None) => true,
                                _ => false,
                            };
                            if !same {
                                self.gs.font = v.clone();
                            }
                            return;
                        }
                    }
                    let f = self.load_font(n);
                    self.named.last_font = Some((n.to_vec(), f.clone()));
                    self.gs.font = f;
                }
            }
            b"Td" => {
                self.tlm = Matrix::translate(num(a, 0), num(a, 1)).then(&self.tlm);
                self.tm = self.tlm;
            }
            b"TD" => {
                self.gs.leading = -num(a, 1);
                self.tlm = Matrix::translate(num(a, 0), num(a, 1)).then(&self.tlm);
                self.tm = self.tlm;
            }
            b"Tm" => {
                if a.len() >= 6 {
                    self.tlm = Matrix::new(num(a, 0), num(a, 1), num(a, 2), num(a, 3), num(a, 4), num(a, 5));
                    self.tm = self.tlm;
                }
            }
            b"T*" => {
                self.tlm = Matrix::translate(0.0, -self.gs.leading).then(&self.tlm);
                self.tm = self.tlm;
            }
            b"Tj" => {
                if let Some(s) = a.first().and_then(|o| o.as_str_bytes()) {
                    self.show_text(s);
                }
            }
            b"'" => {
                self.tlm = Matrix::translate(0.0, -self.gs.leading).then(&self.tlm);
                self.tm = self.tlm;
                if let Some(s) = a.first().and_then(|o| o.as_str_bytes()) {
                    self.show_text(s);
                }
            }
            b"\"" => {
                self.gs.word_space = num(a, 0);
                self.gs.char_space = num(a, 1);
                self.tlm = Matrix::translate(0.0, -self.gs.leading).then(&self.tlm);
                self.tm = self.tlm;
                if let Some(s) = a.get(2).and_then(|o| o.as_str_bytes()) {
                    self.show_text(s);
                }
            }
            b"TJ" => {
                if let Some(arr) = a.first().and_then(|o| o.as_array()) {
                    for item in arr.iter() {
                        match item {
                            Object::String(s) => self.show_text(s.as_bytes()),
                            o => {
                                if let Some(v) = o.as_f64() {
                                    let tx = -v / 1000.0 * self.gs.font_size * self.gs.hscale;
                                    let vertical = self.gs.font.as_ref().map(|f| f.vertical).unwrap_or(false);
                                    if vertical {
                                        self.tm = Matrix::translate(0.0, -v / 1000.0 * self.gs.font_size).then(&self.tm);
                                    } else {
                                        self.tm = Matrix::translate(tx, 0.0).then(&self.tm);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            b"d0" | b"d1" => {}
            // ---------------------------------------------------------- marked content
            b"BMC" => self.marked.push(false),
            b"BDC" => {
                let oc = match a {
                    [tag, Object::Name(n), ..] if tag.as_name() == Some(b"OC") => self.lookup("Properties", n.as_bytes()),
                    _ => None,
                };
                let hide = oc.is_some_and(|oc| !self.shows(&oc));
                self.marked.push(hide);
                self.hidden += hide as u32;
            }
            b"EMC" => {
                if self.marked.pop() == Some(true) {
                    self.hidden -= 1;
                }
            }
            // ---------------------------------------------------------- objects
            b"Do" => {
                if let Some(n) = a.first().and_then(|o| o.as_name()) {
                    if let Some(x) = self.lookup("XObject", n) {
                        self.do_xobject(&x);
                    }
                }
            }
            b"sh" => {
                if let Some(n) = a.first().and_then(|o| o.as_name()).filter(|_| self.hidden == 0) {
                    if let Some(s) = self.lookup("Shading", n) {
                        self.paint_shading_op(&s);
                    }
                }
            }
            _ => {}
        }
    }

    fn apply_extgstate(&mut self, d: &Dict) {
        let doc = self.doc;
        if let Some(tr) = d.get("TR2").or_else(|| d.get("TR")) {
            self.gs.transfer = self.transfer(&doc.resolve(tr)).map(Arc::new);
        }
        for (k, v) in d.iter() {
            let v = doc.resolve(v);
            match k.as_bytes() {
                b"LW" => self.gs.line_width = v.as_f64().unwrap_or(1.0).abs(),
                b"LC" => self.exec(b"J", &[v.clone()]),
                b"LJ" => self.exec(b"j", &[v.clone()]),
                b"ML" => self.gs.miter = v.as_f64().unwrap_or(10.0).max(1.0),
                b"D" => {
                    if let Some(arr) = v.as_array() {
                        if arr.len() >= 2 {
                            self.exec(b"d", &[doc.resolve(&arr[0]), doc.resolve(&arr[1])]);
                        }
                    }
                }
                b"CA" => self.gs.stroke_alpha = v.as_f64().unwrap_or(1.0).clamp(0.0, 1.0) as f32,
                b"ca" => self.gs.fill_alpha = v.as_f64().unwrap_or(1.0).clamp(0.0, 1.0) as f32,
                b"BM" => self.gs.blend = blend_mode(&v),
                b"Font" => {
                    if let Some(arr) = v.as_array() {
                        if let (Some(Object::Ref(r)), Some(sz)) = (arr.first(), arr.get(1).and_then(|o| o.as_f64())) {
                            self.gs.font = self.load_font_ref(*r).map(Near::new);
                            self.gs.font_size = sz;
                        }
                    }
                }
                b"SMask" => match &v {
                    Object::Dict(sm) => {
                        self.gs.smask = self.build_soft_mask(sm).map(Arc::new);
                    }
                    _ => self.gs.smask = None,
                },
                _ => {}
            }
        }
    }

    /// Tables for a transfer function or one per component. None: identity.
    fn transfer(&self, tr: &Object) -> Option<[[u8; 256]; 3]> {
        let table = |o: &Object| -> Option<[u8; 256]> {
            let f = Function::parse_arc(self.doc, o)?;
            (f.n_in() == 1).then(|| std::array::from_fn(|i| {
                let mut v = [0.0];
                f.eval(&[i as f64 / 255.0], &mut v);
                (v[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8
            }))
        };
        match tr {
            Object::Array(a) if a.len() >= 3 => {
                let t: [Option<[u8; 256]>; 3] = std::array::from_fn(|i| table(&a[i]));
                let same = std::array::from_fn(|i| i as u8);
                t.iter().any(|t| t.is_some()).then(|| t.map(|t| t.unwrap_or(same)))
            }
            _ => table(tr).map(|t| [t; 3]),
        }
    }

    /// A color as it goes to the page.
    fn out(&self, rgb: [f32; 3]) -> [f32; 3] {
        match &self.gs.transfer {
            Some(t) => std::array::from_fn(|i| t[i][(rgb[i].clamp(0.0, 1.0) * 255.0 + 0.5) as usize] as f32 / 255.0),
            None => rgb,
        }
    }

    /// The same for premultiplied pixels.
    fn out_pixels(&self, px: &mut [u8]) {
        let Some(t) = &self.gs.transfer else { return };
        for p in px.as_chunks_mut::<4>().0 {
            let a = p[3] as u32;
            if a != 0 {
                for i in 0..3 {
                    p[i] = (t[i][(p[i] as u32 * 255 / a).min(255) as usize] as u32 * a / 255) as u8;
                }
            }
        }
    }

    // ------------------------------------------------------------------ paths

    fn paint(&mut self, fill: bool, stroke: bool, rule: FillRule, close: bool) {
        if close {
            self.path.close();
        }
        let path = std::mem::take(&mut self.path);
        if !path.is_empty() && self.hidden == 0 && self.text.is_none() && !self.canvas.clip_is_empty() {
            if fill {
                self.fill_path(&path, rule);
            }
            if stroke {
                self.stroke_path(&path);
            }
        }
        if let Some(r) = self.pending_clip.take() {
            self.canvas.clip_path(&path, &self.gs.ctm, r);
        }
        self.path = path;
        self.path.clear();
    }

    fn fill_path(&mut self, path: &UPath, rule: FillRule) {
        let bounds = path.device_bounds(&self.gs.ctm);
        let clip = self.canvas.clip_rect();
        let cr = Rect::new(clip.x as f64, clip.y as f64, (clip.x + clip.w) as f64, (clip.y + clip.h) as f64);
        if !bounds.intersects(&cr) && !(bounds.width() == 0.0 || bounds.height() == 0.0) {
            return;
        }
        // Very large paths: area-accumulation rasterizer (parallel, no edge
        // sorting, density mode for sub-pixel overlapping geometry).
        if path.len() > 20_000 && self.gs.fill.pattern.is_none() {
            let area = IRect::from_rect(&bounds).intersect(&clip);
            if area.is_empty() {
                return;
            }
            let t0 = std::time::Instant::now();
            let (cov, mode) = super::raster::coverage(path, &self.gs.ctm, area, rule == FillRule::EvenOdd, None);
            crate::trace(if mode == super::raster::Mode::Density { "accumulation raster (density)" } else { "accumulation raster" }, t0);
            let sm = self.gs.smask.clone();
            let mask = super::GlyphMask { dx: 0, dy: 0, w: area.w, h: area.h, cov };
            self.canvas.draw_glyph(Arc::new(mask), area, self.out(self.gs.fill.rgb), self.gs.fill_alpha, self.gs.blend, sm.as_ref());
            return;
        }
        if self.gs.fill.pattern.is_none() {
            let sm = self.gs.smask.clone();
            self.canvas.fill_solid(path, &self.gs.ctm, IRect::from_rect(&bounds), rule == FillRule::EvenOdd, self.out(self.gs.fill.rgb), self.gs.fill_alpha, self.gs.blend, sm.as_ref());
            return;
        }
        let Some(dp) = path.to_device(&self.gs.ctm, &self.device_rect) else { return };
        self.fill_with_pattern(&dp, rule, false);
    }

    /// Lines are at least a pixel wide, as readers expect of tables and
    /// plans. Not inside pattern tiles or in huge drawings, where exact
    /// coverage keeps dense line work from turning into a blot.
    fn stroke_path(&mut self, path: &UPath) {
        let ctm = self.gs.ctm;
        if self.fine || path.len() > 20_000 || self.gs.line_width * ctm.max_scale() >= 1.0 {
            return self.stroke_exact(path);
        }
        // The same stroke in device space, where its width is even.
        let scale = ctm.expansion();
        let dash = Near::new(Arc::new(self.gs.dash.iter().map(|d| d * scale).collect()));
        let (width, dash, phase) = (self.gs.line_width, std::mem::replace(&mut self.gs.dash, dash), self.gs.dash_phase);
        self.gs.ctm = Matrix::IDENTITY;
        self.gs.line_width = 1.0;
        self.gs.dash_phase = phase * scale;
        // Thinner lines are lighter, but less so than their area says.
        let light = if width > 0.0 { (width * scale).min(1.0).sqrt() as f32 } else { 1.0 };
        self.stroke_with(path, Some(ctm), light);
        self.gs.ctm = ctm;
        self.gs.line_width = width;
        self.gs.dash = dash;
        self.gs.dash_phase = phase;
    }

    fn stroke_exact(&mut self, path: &UPath) {
        self.stroke_with(path, None, 1.0);
    }

    /// Stroke. If `snap` is given, it takes the path to where it is to be
    /// stroked, and upright lines there are put on pixels. `light` is how much
    /// of its color it has for being thin.
    fn stroke_with(&mut self, path: &UPath, snap: Option<Matrix>, light: f32) {
        let ctm = self.gs.ctm;
        let scale = ctm.expansion();
        let lw = self.gs.line_width;
        let mut alpha = self.gs.stroke_alpha * light;
        let mut dev_w = lw * scale;
        // Culling with stroke expansion.
        let mut b = path.device_bounds(&snap.unwrap_or(ctm));
        // Corners, the ends of square caps, and what pixels take.
        let pad = dev_w.max(1.0) * self.gs.miter.max(1.5) + snap.map_or(0.0, |_| 1.0);
        b = Rect::new(b.x0 - pad, b.y0 - pad, b.x1 + pad, b.y1 + pad);
        let clip = self.canvas.clip_rect();
        let cr = Rect::new(clip.x as f64, clip.y as f64, (clip.x + clip.w) as f64, (clip.y + clip.h) as f64);
        if !b.intersects(&cr) {
            return;
        }
        // Dashes: average sub-pixel dash patterns into a solid, lighter stroke.
        let mut dash: Option<tiny_skia::StrokeDash> = None;
        if !self.gs.dash.is_empty() {
            let d = &self.gs.dash;
            let mut pat: Vec<f64> = d.iter().copied().collect();
            if pat.len() % 2 == 1 {
                pat.extend_from_within(..);
            }
            let period: f64 = pat.iter().sum();
            let on: f64 = pat.iter().step_by(2).sum();
            if period <= 0.0 {
                // Degenerate dash array: solid.
            } else if period * scale < 2.0 || path_length(path) * snap.map_or(1.0, |m| m.expansion()) / period > 2.0e5 {
                alpha *= (on / period) as f32;
            } else {
                let dv: Vec<f32> = pat.iter().map(|&v| (v * scale) as f32).collect();
                dash = tiny_skia::StrokeDash::new(dv, (self.gs.dash_phase * scale) as f32);
            }
        }
        if alpha <= 0.0 {
            return;
        }
        let own = snap.filter(|_| self.gs.stroke.pattern.is_some()).and_then(|m| path.to_device(&m, &self.device_rect)).map(|p| {
            let mut u = UPath::from_skia(&p);
            u.snap_to_pixels();
            u
        });
        let path = own.as_ref().unwrap_or(path);
        if self.gs.stroke.pattern.is_some() {
            let Some(up) = path.to_device(&Matrix::IDENTITY, &Rect::INFINITE) else { return };
            let st = tiny_skia::Stroke {
                width: lw.max(1.0 / scale.max(1e-300)) as f32,
                miter_limit: self.gs.miter as f32,
                line_cap: self.gs.cap,
                line_join: self.gs.join,
                dash: None,
            };
            let res = (scale as f32).clamp(1e-3, 1e4);
            let dashed = dash.and_then(|_| {
                let mut pat: Vec<f32> = self.gs.dash.iter().map(|&v| v as f32).collect();
                if pat.len() % 2 == 1 {
                    pat.extend_from_within(..);
                }
                up.dash(&tiny_skia::StrokeDash::new(pat, self.gs.dash_phase as f32)?, res)
            });
            let Some(outline) = dashed.as_ref().unwrap_or(&up).stroke(&st, res) else { return };
            let Some(dp) = UPath::from_skia(&outline).to_device(&ctm, &self.device_rect) else { return };
            std::mem::swap(&mut self.gs.fill, &mut self.gs.stroke);
            let fill_alpha = std::mem::replace(&mut self.gs.fill_alpha, alpha);
            self.fill_with_pattern(&dp, FillRule::Winding, true);
            self.gs.fill_alpha = fill_alpha;
            std::mem::swap(&mut self.gs.fill, &mut self.gs.stroke);
            return;
        }
        // Single segments: the stroke is a parallelogram, exact at any width.
        if snap.is_none() && dash.is_none() && dev_w > 0.0 && self.gs.cap != tiny_skia::LineCap::Round {
            if let Some(quads) = path.segment_quad(lw, self.gs.cap == tiny_skia::LineCap::Square) {
                let sm = self.gs.smask.clone();
                let mut b = quads.device_bounds(&ctm);
                // Keep zero-height bounds alive.
                b.add_point(b.x0 + 1e-6, b.y0 + 1e-6);
                self.canvas.fill_solid(&quads, &ctm, IRect::from_rect(&b), false, self.out(self.gs.stroke.rgb), alpha, self.gs.blend, sm.as_ref());
                return;
            }
        }
        let (true_w, true_alpha) = (dev_w, alpha);
        // Thin strokes: draw at least ~1px but keep the ink (alpha) proportional.
        if dev_w < 1.0 {
            if dev_w > 0.0 {
                alpha *= dev_w as f32;
            }
            dev_w = 1.0;
        }
        if alpha <= 0.0 {
            return;
        }
        let conformal = (ctm.a - ctm.d).abs() <= 1e-6 * scale.max(1e-9) && (ctm.b + ctm.c).abs() <= 1e-6 * scale.max(1e-9)
            || (ctm.a + ctm.d).abs() <= 1e-6 * scale.max(1e-9) && (ctm.b - ctm.c).abs() <= 1e-6 * scale.max(1e-9);
        let sm = self.gs.smask.clone();
        const LIM: f64 = 3.0e4;
        let huge = b.x0 < -LIM || b.y0 < -LIM || b.x1 > LIM || b.y1 > LIM || dev_w > 1.0e4;
        // Huge thin paths: rasterize asynchronously into a premultiplied RGBA
        // buffer when the canvas does not need special group compositing, so
        // the main thread keeps dispatching subsequent segments immediately.
        if path.len() > 20_000 && lw * scale <= 2.0 && dash.is_none() {
            let area = IRect::from_rect(&b).intersect(&clip);
            if area.is_empty() {
                return;
            }
            let square = self.gs.cap != tiny_skia::LineCap::Butt || self.gs.join != tiny_skia::LineJoin::Bevel;
            let wpx = (lw * scale).max(0.0);
            let rgb = self.out(self.gs.stroke.rgb);
            let stroke_a = self.gs.stroke_alpha * light;
            if !self.canvas.is_special() {
                let color = super::fill::Ink::at(&super::fill::SolidBlend::new(rgb, stroke_a), 0);
                let path_owned = path.clone();
                let soon = Arc::new(super::later::Soon::<Vec<u8>>::default());
                let out_soon = soon.clone();
                rayon::spawn(move || {
                    let t0 = std::time::Instant::now();
                    let rgba = if wpx < 1.0 {
                        super::raster::thin_stroke_rgba(&path_owned, &ctm, area, wpx.max(1e-6), color)
                    } else {
                        super::raster::stroke_rgba(&path_owned, &ctm, area, wpx, square, color)
                    };
                    crate::trace("accumulation stroke", t0);
                    out_soon.set(rgba);
                });
                let px = Arc::new(super::sample::AsyncRgba { soon, bytes: area.w as usize * area.h as usize * 4 });
                self.canvas.draw_pixels_async(area, px, 1.0, self.gs.blend, sm.as_ref());
                return;
            }
            let t0 = std::time::Instant::now();
            let cov = if wpx < 1.0 {
                super::raster::thin_stroke_coverage(path, &ctm, area, wpx.max(1e-6))
            } else {
                super::raster::stroke_coverage(path, &ctm, area, wpx, square)
            };
            crate::trace("accumulation stroke", t0);
            let mask = super::GlyphMask { dx: 0, dy: 0, w: area.w, h: area.h, cov };
            self.canvas.draw_glyph(Arc::new(mask), area, rgb, stroke_a, self.gs.blend, sm.as_ref());
            return;
        }
        let (rgb, blend) = (self.out(self.gs.stroke.rgb), self.gs.blend);
        let pen = if (conformal || lw * scale < 1.0) && !huge {
            let (width, a) = if true_w > 0.0 { (true_w, true_alpha) } else { (dev_w, alpha) };
            alpha = a;
            Pen { to: snap.unwrap_or(ctm), on: Matrix::IDENTITY, snap: snap.is_some(), width: width as f32, miter: self.gs.miter as f32, cap: self.gs.cap, join: self.gs.join, dash, scale: 1.0, seen: self.device_rect }
        } else {
            // Stroke in user space (small numbers), then fill the outline
            // through the f64 transform and clipper.
            let uw = if lw * scale < 1.0 { dev_w / scale.max(1e-300) } else { lw };
            let dash = dash.and_then(|_| {
                let mut pat: Vec<f32> = self.gs.dash.iter().map(|&v| v as f32).collect();
                if pat.len() % 2 == 1 {
                    pat.extend_from_within(..);
                }
                tiny_skia::StrokeDash::new(pat, self.gs.dash_phase as f32)
            });
            Pen { to: Matrix::IDENTITY, on: ctm, snap: false, width: uw as f32, miter: self.gs.miter as f32, cap: self.gs.cap, join: self.gs.join, dash, scale: (scale as f32).clamp(1e-3, 1e4), seen: Rect::INFINITE }
        };
        self.canvas.stroke(path, pen, IRect::from_rect(&b), rgb, self.gs.stroke_alpha >= 1.0, alpha, blend, sm.as_ref());
    }

    // ------------------------------------------------------------------ text

    fn load_font_ref(&mut self, r: ObjRef) -> Option<Arc<Font>> {
        self.cache.fonts.get(self.doc, r)
    }

    fn load_font(&mut self, name: &[u8]) -> Option<Near<Font>> {
        if let Some(f) = self.named.font(name) {
            return f;
        }
        let f = match self.lookup("Font", name) {
            Some(Object::Ref(r)) => self.load_font_ref(r),
            Some(Object::Dict(d)) => Font::load(self.doc, &d).map(Arc::new),
            _ => None,
        }
        .map(Near::new);
        self.named.own.fonts.insert(name.to_vec(), f.clone());
        self.named.shared.lock().fonts.insert(name.to_vec(), f.clone());
        f
    }

    fn show_text(&mut self, s: &[u8]) {
        if let Some(t) = &mut self.text {
            t.words += 1;
            self.cancelled |= t.full();
        }
        let Some(font) = self.gs.font.clone() else { return };
        let fs = self.gs.font_size;
        let hs = self.gs.hscale;
        let mode = self.gs.render_mode;
        let mut pos = 0;
        static DBG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *DBG.get_or_init(|| std::env::var_os("CORPETI_DEBUG_TEXT").is_some()) {
            eprintln!("[text] {} size {} mode {} tm {:?} ctm {:?}: {:?}", font.name, fs, mode, self.tm, self.gs.ctm, String::from_utf8_lossy(s));
            let mut p = 0;
            while p < s.len() {
                let c = font.next_char(s, &mut p);
                let g = if font.uses_code_as_glyph() { c.code } else { c.glyph };
                eprint!(" {:x}>{}{}", c.code, g, if font.outline(g).is_some() { "" } else { "(blank)" });
            }
            eprintln!();
        }
        // Text space to pixels, at the start of the string: along it only the
        // origin moves.
        let whole = Matrix::new(fs * hs, 0.0, 0.0, fs, 0.0, self.gs.rise).then(&self.tm).then(&self.gs.ctm);
        let along = self.tm.then(&self.gs.ctm);
        let unseen = mode == 3 || self.hidden > 0 || font.kind != FontKind::Type3 && font.matrix.then(&whole).max_scale() * 1000.0 * font.widest() < TOO_SMALL;
        if unseen && self.text.is_none() && !font.vertical {
            let mut x = 0.0;
            while pos < s.len() {
                let ch = font.next_char(s, &mut pos);
                let ws = if ch.is_space { self.gs.word_space } else { 0.0 };
                x += (ch.width * fs + self.gs.char_space + ws) * hs;
            }
            self.tm = Matrix::translate(x, 0.0).then(&self.tm);
            return;
        }
        // How far along it is, in text space.
        let (mut tx, mut ty) = (0.0, 0.0);
        while pos < s.len() {
            let ch = font.next_char(s, &mut pos);
            let k = font.squeeze(ch.code);
            let (dx, dy) = along.apply_vec(tx, ty);
            let mut trm = Matrix { a: whole.a * k, b: whole.b * k, e: whole.e + dx, f: whole.f + dy, ..whole };
            let down = font.vertical.then(|| font.vertical_metrics(ch.cid, ch.width));
            if let Some((_, vx, vy)) = down {
                trm = Matrix::translate(-vx, -vy).then(&trm);
            }
            if let Some(t) = &mut self.text {
                // The box of the character, in ems.
                let cell = if down.is_some() { Rect::new(0.0, 0.0, 1.0, 1.0) } else { Rect::new(0.0, font.extent.0, ch.width / k.max(1e-6), font.extent.1) };
                let c = self.canvas.clip_rect();
                if self.hidden == 0 && !c.is_empty() {
                    let clip = Rect::new(c.x as f64, c.y as f64, (c.x + c.w) as f64, (c.y + c.h) as f64);
                    t.push(self.doc, &font, &ch, &trm, cell, down.is_some(), &clip);
                }
            } else if mode != 3 {
                self.draw_glyph(&font, ch.glyph, ch.code, &trm, mode);
            }
            let ws = if ch.is_space { self.gs.word_space } else { 0.0 };
            match down {
                Some((w, _, _)) => ty += w * fs - self.gs.char_space - ws,
                None => tx += (ch.width * fs + self.gs.char_space + ws) * hs,
            }
        }
        self.tm = Matrix::translate(tx, ty).then(&self.tm);
    }

    fn draw_cached_glyph(&mut self, font: &Arc<Font>, g: u32, gm: &Matrix) -> bool {
        // Quantize the linear part (1/256 relative to the em scale keeps the
        // error below a 1/4 px at 256 px em sizes).
        let q = |v: f64| (v * 65536.0).round();
        let qm = [q(gm.a), q(gm.b), q(gm.c), q(gm.d)];
        if qm.iter().any(|v| !v.is_finite() || v.abs() > 2.0e9) {
            return false;
        }
        let (ox, oy) = (gm.e, gm.f);
        let (fx, fy) = (ox.floor(), oy.floor());
        let phase = ((((ox - fx) * 4.0) as u8).min(3), (((oy - fy) * 4.0) as u8).min(3));
        let key = super::GlyphKey { font: font.uid, glyph: g, m: qm.map(|v| v as i32), phase };
        let slot = (g as usize).wrapping_mul(7) ^ (phase.0 as usize) << 5 ^ (phase.1 as usize) << 3 ^ qm[0] as i32 as usize ^ font.uid as usize * 31;
        if self.glyphs.is_empty() {
            self.glyphs.resize(GLYPHS, None);
        }
        let slot = slot % GLYPHS;
        let near = self.glyphs[slot].as_ref().filter(|s| s.0 == key).map(|s| s.1.clone());
        let hit = near.or_else(|| {
            let m = self.cache.glyphs.get(&key)?;
            self.glyphs[slot] = Some((key, m.clone()));
            Some(m)
        });
        let mask = match hit {
            Some(m) => m,
            None => {
                let Some(outline) = font.outline(g) else { return true };
                // As the key says, so that it is the same whoever comes first.
                let [a, b, c, d] = qm.map(|v| v / 65536.0);
                let lin = Matrix::new(a, b, c, d, (phase.0 as f64 + 0.5) / 4.0, (phase.1 as f64 + 0.5) / 4.0);
                let up = UPath::from_skia(&outline);
                let b = up.device_bounds(&lin);
                if !(b.x0.is_finite() && b.y0.is_finite() && b.x1.is_finite() && b.y1.is_finite()) {
                    return true;
                }
                let r = IRect::from_rect(&b);
                let m = if r.is_empty() {
                    super::GlyphMask { dx: 0, dy: 0, w: 0, h: 0, cov: Vec::new() }
                } else {
                    let (cov, _) = super::raster::coverage(&up, &lin, r, false, Some(super::raster::Mode::Area));
                    super::GlyphMask { dx: r.x, dy: r.y, w: r.w, h: r.h, cov }
                };
                let m = Arc::new(m);
                self.cache.glyphs.put(key, m.clone());
                self.glyphs[slot] = Some((key, m.clone()));
                m
            }
        };
        if mask.w > 0 {
            let r = IRect { x: fx as i32 + mask.dx, y: fy as i32 + mask.dy, w: mask.w, h: mask.h };
            let sm = self.gs.smask.clone();
            self.canvas.draw_glyph(mask, r, self.out(self.gs.fill.rgb), self.gs.fill_alpha, self.gs.blend, sm.as_ref());
        }
        true
    }

    fn draw_glyph(&mut self, font: &Arc<Font>, glyph: u32, code: u32, trm: &Matrix, mode: u8) {
        if self.hidden > 0 {
            return;
        }
        if font.kind == FontKind::Type3 {
            self.draw_type3_glyph(font, code, trm);
            return;
        }
        let gm = font.matrix.then(trm);
        // Cull glyphs outside the clip.
        let em = gm.max_scale() * 1000.0;
        let (ox, oy) = gm.apply(0.0, 0.0);
        let clip = self.canvas.clip_rect();
        let margin = em * 2.0 + 2.0;
        if ox + margin < clip.x as f64 || oy + margin < clip.y as f64 || ox - margin > (clip.x + clip.w) as f64 || oy - margin > (clip.y + clip.h) as f64 {
            return;
        }
        // Sub-pixel text: too small to see as shapes.
        if em < TOO_SMALL {
            return;
        }
        let g = if font.uses_code_as_glyph() { code } else { glyph };
        // Common case: plain filled text, solid color, normal blending, a
        // moderate size: cached coverage masks.
        static NO_GC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if mode == 0 && em < 256.0 && !*NO_GC.get_or_init(|| std::env::var_os("CORPETI_NO_GLYPHCACHE").is_some()) && self.gs.fill.pattern.is_none() {
            if self.draw_cached_glyph(font, g, &gm) {
                return;
            }
        }
        let Some(outline) = font.outline(g) else { return };
        let ts = ts_of(&gm);
        let fill = matches!(mode, 0 | 2 | 4 | 6);
        let stroke = matches!(mode, 1 | 2 | 5 | 6);
        if fill {
            if self.gs.fill.pattern.is_some() {
                if let Some(dp) = (*outline).clone().transform(ts) {
                    self.fill_with_pattern(&dp, FillRule::Winding, false);
                }
            } else {
                let sm = self.gs.smask.clone();
                let path = UPath::from_skia(&outline);
                self.canvas.fill_solid(&path, &gm, IRect::from_rect(&path.device_bounds(&gm)), false, self.out(self.gs.fill.rgb), self.gs.fill_alpha, self.gs.blend, sm.as_ref());
            }
        }
        if stroke {
            if let Some(dp) = (*outline).clone().transform(ts) {
                // In device space, with the width the page gives it.
                let ctm = std::mem::replace(&mut self.gs.ctm, Matrix::IDENTITY);
                let k = ctm.expansion();
                let dash = Near::new(Arc::new(self.gs.dash.iter().map(|d| d * k).collect()));
                let (width, dash, phase) = (self.gs.line_width, std::mem::replace(&mut self.gs.dash, dash), self.gs.dash_phase);
                self.gs.line_width = if width > 0.0 { width * k } else { 1.0 };
                self.gs.dash_phase = phase * k;
                self.stroke_exact(&UPath::from_skia(&dp));
                (self.gs.ctm, self.gs.line_width, self.gs.dash, self.gs.dash_phase) = (ctm, width, dash, phase);
            }
        }
        if mode >= 4 {
            if let Some(dp) = (*outline).clone().transform(ts) {
                let pb = self.text_clip.get_or_insert_with(PathBuilder::new);
                pb.push_path(&dp);
            }
        }
    }

    fn draw_type3_glyph(&mut self, font: &Arc<Font>, code: u32, trm: &Matrix) {
        let Some(t3) = &font.type3 else { return };
        if self.depth > MAX_DEPTH / 2 {
            return;
        }
        let Some(name) = t3.names.get(code as usize).and_then(|n| n.clone()) else { return };
        let Some(proc_) = t3.procs.get(&name).map(|o| self.doc.resolve(o)) else { return };
        let Some(s) = proc_.as_stream().cloned() else { return };
        let saved = (self.gs.clone(), self.tm, self.tlm, self.no_color, self.base_ctm);
        self.stack.push((self.gs.clone(), self.canvas.clip_depth()));
        self.canvas.save();
        self.gs.ctm = t3.matrix.then(trm);
        // d1 glyphs are uncolored; we don't know until we parse: peek.
        let data = self.doc.decode_stream(&s).unwrap_or_default();
        let head = &data[..data.len().min(256)];
        if crate::parse::find(head, b"d1", 0).is_some() {
            self.no_color = true;
            self.gs.stroke = self.gs.fill.clone();
            self.gs.stroke_alpha = self.gs.fill_alpha;
        }
        if let Some(r) = &t3.resources {
            self.enter(r);
        }
        self.depth += 1;
        let lex = ContentLexer::from_bytes(data);
        self.run(&mut crate::content::PipedOps::lexing(lex));
        self.depth -= 1;
        if t3.resources.is_some() {
            self.leave();
        }
        if let Some((g, d)) = self.stack.pop() {
            self.gs = g;
            self.canvas.restore_to(d);
        }
        self.gs = saved.0;
        self.tm = saved.1;
        self.tlm = saved.2;
        self.no_color = saved.3;
        self.base_ctm = saved.4;
    }

    // ------------------------------------------------------------------ xobjects

    fn do_xobject(&mut self, x: &Object) {
        if self.hidden > 0 {
            if let Some(t) = &mut self.text {
                t.words += 1;
            }
            return;
        }
        let xr = x.as_ref();
        let o = self.doc.resolve(x);
        let Some(s) = o.as_stream().cloned() else { return };
        if s.dict.get("OC").is_some_and(|oc| !self.shows(oc)) {
            return;
        }
        match s.dict.name("Subtype") {
            Some(b"Image") => self.draw_image_stream(&s, xr),
            Some(b"Form") => self.draw_form(&s, xr),
            _ => {}
        }
    }

    pub(super) fn draw_form(&mut self, s: &Arc<Stream>, id: Option<ObjRef>) {
        let Some(before) = self.text.as_ref().map(|t| t.words) else {
            self.run_form(s, id);
            return;
        };
        let depth = self.depth as u32;
        if id.is_some_and(|r| self.cache.wordless.lock().get(&r).is_some_and(|&d| depth >= d)) {
            return;
        }
        let cut = self.text.as_mut().is_some_and(|t| std::mem::take(&mut t.cut));
        let whole = self.run_form(s, id) && !self.check_cancel();
        let Some(t) = &mut self.text else { return };
        if !whole {
            t.words += 1; // it could have some
        } else if let (true, Some(r), Some(_)) = (t.words == before, id, s.dict.get("Resources")) {
            let from = if t.cut { depth } else { 0 };
            self.cache.wordless.lock().entry(r).and_modify(|d| *d = from.min(*d)).or_insert(from);
        }
        t.cut |= cut;
    }

    /// Draw a form; false if there was a reason not to go through it.
    fn run_form(&mut self, s: &Arc<Stream>, id: Option<ObjRef>) -> bool {
        if self.depth >= MAX_DEPTH {
            if let Some(t) = &mut self.text {
                t.cut = true;
            }
            return true; // there is never anything this deep
        }
        if let Some(r) = id {
            if self.forms.contains(&r) {
                return false; // recursion
            }
        }
        let d = &s.dict;
        let matrix = d.get("Matrix").and_then(|o| self.doc.resolve(o).f64_array()).and_then(|v| Matrix::from_slice(&v)).unwrap_or_default();
        let bbox = d.get("BBox").and_then(|o| self.doc.resolve(o).f64_array()).and_then(|v| Rect::from_slice(&v));
        let ctm = matrix.then(&self.gs.ctm);
        // Cull forms entirely outside the clip.
        if let Some(bb) = bbox {
            let db = ctm.transform_rect(&bb);
            let clip = self.canvas.clip_rect();
            let cr = Rect::new(clip.x as f64, clip.y as f64, (clip.x + clip.w) as f64, (clip.y + clip.h) as f64);
            if !db.intersects(&cr) || self.text.as_ref().is_some_and(|t| db.width().max(db.height()) < t.least) {
                return false;
            }
        }
        let group = d.get("Group").map(|g| self.doc.resolve(g));
        let is_group = group.as_ref().and_then(|g| g.as_dict()).map(|g| g.name("S") == Some(b"Transparency")).unwrap_or(false);
        let resources = d.get("Resources").map(|r| self.doc.resolve(r)).and_then(|r| match r {
            Object::Dict(d) => Some(d),
            _ => None,
        });

        // Isolated groups do not depend on their backdrop: render once per
        // resolution bucket and composite the cached image ("impostor").
        let isolated = is_group
            && group.as_ref().and_then(|g| g.as_dict()).and_then(|g| g.get("I")).and_then(|o| self.doc.resolve(o).as_bool()).unwrap_or(false);
        if let (true, Some(bb), Some(fid)) = (isolated && self.text.is_none() && !self.canvas.special() && self.gs.transfer.is_none(), bbox, id) {
            if self.gs.fill.pattern.is_none() && self.gs.stroke.pattern.is_none() && self.draw_impostor(s, fid, bb, &ctm, resources.clone()) {
                return true;
            }
        }

        self.stack.push((self.gs.clone(), self.canvas.clip_depth()));
        self.canvas.save();
        self.gs.ctm = ctm;
        if let Some(bb) = bbox {
            let mut p = UPath::default();
            p.rect(bb.x0, bb.y0, bb.width(), bb.height());
            self.canvas.clip_path(&p, &ctm, FillRule::Winding);
        }
        let saved_base = self.base_ctm;
        self.base_ctm = ctm;
        let mut pushed_group = false;
        let knockout = is_group && group_knockout(self.doc, group.as_ref());
        if is_group && self.text.is_none() && (knockout || self.canvas.special() || isolated && self.form_blends(id, resources.as_deref()) || self.gs.blend != BlendMode::SourceOver || self.gs.fill_alpha < 1.0 || self.gs.smask.is_some()) {
            let b = bbox.map(|bb| ctm.transform_rect(&bb)).unwrap_or(self.device_rect);
            self.canvas.push_layer(
                IRect::from_rect(&b),
                LayerKind::Group { blend: self.gs.blend, alpha: self.gs.fill_alpha, smask: self.gs.smask.clone(), knockout, isolated },
            );
            pushed_group = true;
            // Inside the group, the group's own alpha/blend/mask are already applied at composite time.
            self.gs.blend = BlendMode::SourceOver;
            self.gs.fill_alpha = 1.0;
            self.gs.stroke_alpha = 1.0;
            self.gs.smask = None;
        }
        if let Some(r) = &resources {
            self.enter(r);
        }
        if let Some(r) = id {
            self.forms.push(r);
        }
        self.depth += 1;
        let marked = std::mem::take(&mut self.marked);
        let hidden = std::mem::replace(&mut self.hidden, 0);
        self.run_form_stream(s, id);
        // Sections cannot outlive the form.
        self.marked = marked;
        self.hidden = hidden;
        self.depth -= 1;
        if id.is_some() {
            self.forms.pop();
        }
        if resources.is_some() {
            self.leave();
        }
        if pushed_group {
            self.canvas.pop_group();
        }
        self.base_ctm = saved_base;
        if let Some((g, d)) = self.stack.pop() {
            self.gs = g;
            self.canvas.restore_to(d);
        }
        true
    }

    fn has_forms(&self, res: Option<&Dict>) -> bool {
        let Some(x) = res.and_then(|r| r.get("XObject")).map(|x| self.doc.resolve(x)) else { return false };
        let is_form = |o: &Object| self.doc.resolve(o).as_stream().is_some_and(|s| s.dict.name("Subtype") == Some(b"Form"));
        x.as_dict().is_some_and(|d| d.iter().any(|(_, o)| is_form(o)))
    }

    /// Whether anything in the form may blend other than normally.
    fn form_blends(&self, id: Option<ObjRef>, res: Option<&Dict>) -> bool {
        let Some(res) = res else { return true };
        if let Some(b) = id.and_then(|id| self.cache.blends.lock().get(&id).copied()) {
            return b;
        }
        let b = blends(self.doc, res, &mut id.into_iter().collect(), 0);
        if let Some(id) = id {
            self.cache.blends.lock().insert(id, b);
        }
        b
    }

    /// Draw an isolated group form through the impostor cache. Returns false
    /// when the form is not suitable (too large on screen, degenerate).
    fn draw_impostor(&mut self, s: &Arc<Stream>, fid: ObjRef, bb: Rect, ctm: &Matrix, resources: Option<Arc<Dict>>) -> bool {
        let scale = ctm.max_scale();
        if !(scale.is_finite() && scale > 0.0) || bb.width() <= 0.0 || bb.height() <= 0.0 {
            return false;
        }
        // Only when the whole form is comparable to the page (zoomed-in forms
        // are cheaper to draw clipped).
        let dev = ctm.transform_rect(&bb);
        let pr = self.canvas.page_rect();
        if dev.width() * dev.height() > 4.0 * (pr.w as f64 * pr.h as f64).max(1.0) {
            return false;
        }
        // Once, it is better drawn where it goes: exactly as large as it is
        // seen, and only what is in sight. Unless there are forms within it:
        // drawing each of them twice would double the work at every level.
        let c = self.canvas.clip_rect();
        let seen = dev.intersect(&Rect::new(c.x as f64, c.y as f64, (c.x + c.w) as f64, (c.y + c.h) as f64));
        let large = seen.width() * seen.height() > 0.75 * pr.w as f64 * pr.h as f64;
        if self.drawn.insert(fid, self.part, !self.apart) && (large || !self.has_forms(resources.as_deref())) {
            return false;
        }
        let Some(images) = self.images.clone() else { return false };
        // Resolution bucket: powers of sqrt(2) at or above the device scale.
        let r = 2f64.powf(((scale.log2() * 2.0).ceil() / 2.0).max(-60.0));
        let iw = (bb.width() * r).ceil().max(1.0);
        let ih = (bb.height() * r).ceil().max(1.0);
        if iw * ih > (8192.0 * 8192.0) || iw > 16384.0 || ih > 16384.0 {
            return false;
        }
        let rgb_bits = |c: [f32; 3]| (c[0].to_bits() as u64) << 32 ^ (c[1].to_bits() as u64) << 16 ^ c[2].to_bits() as u64;
        let key = super::ImpostorKey {
            form: fid,
            res: r.to_bits(),
            fill: rgb_bits(self.gs.fill.rgb),
            stroke: rgb_bits(self.gs.stroke.rgb),
            lw: self.gs.line_width.to_bits(),
        };
        let cached = self.cache.impostors.lock().get(&key, &images.cancel);
        let img = match cached {
            Some(i) => i,
            None => {
                let Some(pm) = self.render_impostor(s, fid, bb, r, iw as u32, ih as u32, resources) else { return false };
                if self.cancelled || (self.cancel)() {
                    self.cancelled = true;
                    return true;
                }
                let pm = Arc::new(pm);
                self.cache.impostors.lock().put(key, pm.clone());
                pm
            }
        };
        if self.cancelled {
            return true;
        }
        // Image pixels -> form space -> device.
        let img_to_dev = Matrix::new(1.0 / r, 0.0, 0.0, -1.0 / r, bb.x0, bb.y1).then(ctm);
        // Between pixels it goes on a bit further.
        let all = IRect { x: 0, y: 0, w: img.size.0 as i32, h: img.size.1 as i32 };
        let q = IRect { x: img.part.x - 1, y: img.part.y - 1, w: img.part.w + 2, h: img.part.h + 2 }.intersect(&all);
        if img.part.is_empty() {
            return true;
        }
        let mut p = UPath::default();
        p.rect(q.x as f64, q.y as f64, q.w as f64, q.h as f64);
        let (sm, size) = (self.gs.smask.clone(), (all.w as u32, all.h as u32));
        self.canvas.fill_image(&p, &img_to_dev, img, size, &img_to_dev, true, self.gs.fill_alpha, self.gs.blend, sm.as_ref());
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn render_impostor(&mut self, s: &Arc<Stream>, fid: ObjRef, bb: Rect, r: f64, iw: u32, ih: u32, resources: Option<Arc<Dict>>) -> Option<super::sample::Coming> {
        let mut canvas = Canvas::new(iw, ih, None)?;
        let group = s.dict.get("Group").map(|g| self.doc.resolve(g));
        canvas.set_knockout(group_knockout(self.doc, group.as_ref()));
        // Form space -> image pixels (y down).
        let m = Matrix::new(r, 0.0, 0.0, -r, -bb.x0 * r, bb.y1 * r);
        {
            let cancel = self.cancel;
            let mut sub = Interp::new(self.doc, self.cache, &mut canvas, m, cancel);
            sub.images = self.images.clone();
            (sub.apart, sub.heavy) = (self.apart, self.heavy);
            sub.depth = self.depth + 1;
            sub.forms = self.forms.clone();
            sub.forms.push(fid);
            // Inherit the graphics state except what group compositing applies.
            let mut g = self.gs.clone();
            g.ctm = m;
            g.blend = BlendMode::SourceOver;
            g.fill_alpha = 1.0;
            g.stroke_alpha = 1.0;
            g.smask = None;
            sub.gs = g;
            match resources {
                Some(r) => sub.res.push(r),
                None => {
                    if let Some(r) = self.res.last() {
                        sub.res.push(r.clone());
                    }
                }
            }
            let mut lex = self.doc.content(s);
            sub.run(&mut lex);
            if sub.cancelled {
                self.cancelled = true;
            }
        }
        Some(canvas.into_coming(&self.images.as_ref()?.cancel))
    }

    fn image_target(&self, m: &Matrix) -> (u32, u32) {
        let w = (m.a * m.a + m.b * m.b).sqrt();
        let h = (m.c * m.c + m.d * m.d).sqrt();
        // Cap by the visible area so huge off-screen images don't decode at full size.
        let pr = self.canvas.page_rect();
        let cap = (pr.w.max(pr.h) as f64 * 2.0).max(64.0);
        ((w.min(cap).ceil() as u32).max(1), (h.min(cap).ceil() as u32).max(1))
    }

    /// Size to decode an image at, and the part of it to decode if it would
    /// take much memory and little of it is in sight.
    fn image_need(&self, m: &Matrix, dict: &Dict) -> ((u32, u32), Option<[f64; 4]>) {
        let (w, h) = (m.a.hypot(m.b), m.c.hypot(m.d));
        let size = |k| dict.get(k).map(|o| self.doc.resolve(o)).and_then(|o| o.as_f64()).unwrap_or(0.0);
        let area = w.min(size("Width")) * h.min(size("Height"));
        // Quantized so that zooming doesn't thrash the cache.
        let q = |v: u32| v.next_power_of_two().max(16);
        if area <= (16 << 20) as f64 {
            let whole = |v: f64| q(v.min(1e6).ceil() as u32);
            return ((whole(w), whole(h)), None);
        }
        let c = self.canvas.clip_rect();
        let seen = m.invert().map(|i| i.transform_rect(&Rect::new(c.x as f64, c.y as f64, (c.x + c.w) as f64, (c.y + c.h) as f64)).intersect(&Rect::new(0.0, 0.0, 1.0, 1.0)));
        if let Some(r) = seen.filter(|r| r.width() * r.height() < 0.5) {
            let whole = |v: f64| v.min(4e9).ceil() as u32;
            return ((whole(w), whole(h)), Some([r.x0, 1.0 - r.y1, r.x1, 1.0 - r.y0]));
        }
        let (tw, th) = self.image_target(m);
        ((q(tw), q(th)), None)
    }

    fn draw_image_stream(&mut self, s: &Arc<Stream>, id: Option<ObjRef>) {
        if self.text.is_some() {
            return;
        }
        let ctm = self.gs.ctm;
        let db = ctm.transform_rect(&Rect::new(0.0, 0.0, 1.0, 1.0));
        let clip = self.canvas.clip_rect();
        let cr = Rect::new(clip.x as f64, clip.y as f64, (clip.x + clip.w) as f64, (clip.y + clip.h) as f64);
        if !db.intersects(&cr) {
            return;
        }
        let ((tw, th), part) = self.image_need(&ctm, &s.dict);
        let Some(images) = self.images.clone() else { return };
        let key = id.map(|r| (r, tw, th, part.unwrap_or_default().map(|v| (v as f32).to_bits())));
        let img = images.begin(s, self.res.last().cloned(), (tw, th), part, key);
        let get = |k| s.dict.get(k).map(|o| self.doc.resolve(o));
        let (stencil, masked) = (get("ImageMask").and_then(|o| o.as_bool()).unwrap_or(false), get("SMask").is_some_and(|o| o.as_stream().is_some()));
        // Its own soft mask takes the place of the current one.
        let sm = if masked { self.gs.smask.take() } else { None };
        self.draw_image(&img, stencil);
        if sm.is_some() {
            self.gs.smask = sm;
        }
    }

    fn draw_inline_image(&mut self, d: &Dict, data: &[u8]) {
        if self.hidden > 0 || self.text.is_some() {
            return;
        }
        let (tw, th) = self.image_target(&self.gs.ctm);
        let res = self.res.last().cloned();
        if let Some(img) = decode_image(self.doc, ImageSource::Inline(d, data), res.as_deref(), Some((tw, th))) {
            let stencil = img.stencil;
            self.draw_image(&Later::ready(Arc::new(img)), stencil);
        }
    }

    fn draw_image(&mut self, img: &Arc<Later>, stencil: bool) {
        let colored = !stencil || self.gs.fill.pattern.is_none();
        if !colored || !stencil && self.gs.transfer.is_some() {
            // These need its pixels now.
            img.wait();
            if let Some(i) = img.get() {
                self.draw_decoded_image(i);
            }
            return;
        }
        let ctm = self.gs.ctm;
        let mut p = UPath::default();
        p.rect(0.0, 0.0, 1.0, 1.0);
        let mut to = ctm;
        // Upright images paint every pixel they touch. Where two of them
        // meet, what is behind would show through soft edges.
        let upright = ctm.b.abs() + ctm.c.abs() < 1e-6 || ctm.a.abs() + ctm.d.abs() < 1e-6;
        if upright && !stencil {
            let r = p.device_bounds(&ctm);
            let (x, y) = ((r.x0 + 0.02).floor(), (r.y0 + 0.02).floor());
            p = UPath::default();
            p.rect(x, y, ((r.x1 - 0.02).ceil() - x).max(1.0), ((r.y1 - 0.02).ceil() - y).max(1.0));
            to = Matrix::IDENTITY;
        }
        let tint = stencil.then(|| self.out(self.gs.fill.rgb).map(|v| (v * 255.0) as u8));
        let sm = self.gs.smask.clone();
        self.canvas.fill_later(&p, &to, img, &ctm, tint, self.gs.fill_alpha, self.gs.blend, sm.as_ref());
    }

    /// With a pattern through it, or a transfer function.
    fn draw_decoded_image(&mut self, img: &Arc<DecodedImage>) {
        if !img.stencil {
            let mut rgba = img.rgba.clone();
            self.out_pixels(&mut rgba);
            // Nothing is left but to draw it.
            let transfer = self.gs.transfer.take();
            self.draw_image(&Later::ready(Arc::new(DecodedImage { rgba, ..**img })), false);
            self.gs.transfer = transfer;
            return;
        }
        let (w, h) = (img.width, img.height);
        let ctm = self.gs.ctm;
        let mut p = UPath::default();
        p.rect(0.0, 0.0, 1.0, 1.0);
        let Some(dp) = p.to_device(&ctm, &self.device_rect) else { return };
        // Image space: unit square, first row at the top.
        let [u0, v0, u1, v1] = img.part;
        let (pw, ph) = ((u1 - u0) / w as f64, (v1 - v0) / h as f64);
        let im = Matrix::new(pw, 0.0, 0.0, -ph, u0, 1.0 - v0).then(&ctm);
        // Much enlarged samples show as the squares they are.
        let blocky = !img.interpolate && ctm.a.hypot(ctm.b) * pw >= 4.0 && ctm.c.hypot(ctm.d) * ph >= 4.0;
        let quality = if blocky { tiny_skia::FilterQuality::Nearest } else { tiny_skia::FilterQuality::Bilinear };
        let Some(pm) = tiny_skia::PixmapRef::from_bytes(&img.rgba, w, h) else { return };
        let mut paint = Paint::default();
        paint.anti_alias = true;
        let area = IRect::from_rect(&p.device_bounds(&ctm)).intersect(&self.canvas.clip_rect());
        let Some(px) = self.pattern_pixels(area) else { return };
        px.due().iter().for_each(|d| d.wait());
        let mut buf = px.rgba().to_vec();
        let Some(mut cut) = Pixmap::new(area.w as u32, area.h as u32) else { return };
        let off = Transform::from_translate(-area.x as f32, -area.y as f32);
        paint.shader = tiny_skia::Pattern::new(pm, tiny_skia::SpreadMode::Pad, quality, 1.0, ts_of(&im));
        cut.fill_path(&dp, &paint, FillRule::Winding, off, None);
        for (p, c) in buf.chunks_exact_mut(4).zip(cut.data().chunks_exact(4)) {
            for v in p {
                *v = (*v as u32 * c[3] as u32 / 255) as u8;
            }
        }
        let sm = self.gs.smask.clone();
        self.canvas.draw_buffer(area, buf, self.gs.fill_alpha, self.gs.blend, sm.as_ref());
    }

    // ------------------------------------------------------------------ shadings & patterns

    fn paint_shading_op(&mut self, s: &Object) {
        if self.text.is_some() {
            return;
        }
        let res = self.res.last().cloned();
        let Some(sh) = Shading::parse(self.doc, s, res.as_deref()) else { return };
        let clip = self.canvas.clip_rect();
        let mut area = clip;
        if let Some(bb) = sh.bbox {
            area = area.intersect(&IRect::from_rect(&self.gs.ctm.transform_rect(&bb)));
        }
        if area.is_empty() {
            return;
        }
        let ctm = self.gs.ctm;
        let mut buf = self.render_shading(&sh, s.as_ref(), &ctm, area, false);
        self.out_pixels(&mut buf);
        let sm = self.gs.smask.clone();
        self.canvas.draw_buffer(area, buf, self.gs.fill_alpha, self.gs.blend, sm.as_ref());
    }

    fn render_shading(&self, sh: &Shading, id: Option<ObjRef>, m: &Matrix, area: IRect, background: bool) -> Vec<u8> {
        let key = id.map(|shading| super::ShadingKey { shading, m: *m, area: [area.x, area.y, area.w, area.h], background });
        if let Some(hit) = key.and_then(|k| self.cache.shadings.lock().get(&k)) {
            return (*hit).clone();
        }
        let t0 = std::time::Instant::now();
        let mut buf = vec![0u8; (area.w as usize) * (area.h as usize) * 4];
        if background {
            if let Some(bg) = sh.background {
                let c = [(bg[0] * 255.0) as u8, (bg[1] * 255.0) as u8, (bg[2] * 255.0) as u8, 255];
                for px in buf.chunks_exact_mut(4) {
                    px.copy_from_slice(&c);
                }
            }
        }
        let cancel = self.cancel;
        sh.render(self.doc, m, shading::IRect { x: area.x, y: area.y, w: area.w, h: area.h }, &mut buf, &|| cancel());
        if let Some(k) = key {
            if t0.elapsed().as_millis() >= 5 && !cancel() {
                self.cache.shadings.lock().put(k, Arc::new(buf.clone()));
            }
        }
        buf
    }

    /// Fill a device-space path with the current fill pattern.
    fn fill_with_pattern(&mut self, dp: &tiny_skia::Path, rule: FillRule, _stroke: bool) {
        let b = dp.bounds();
        let area = IRect::from_rect(&Rect::new(b.left() as f64, b.top() as f64, b.right() as f64, b.bottom() as f64)).intersect(&self.canvas.clip_rect());
        if area.is_empty() || self.paint_cells(dp, rule, area) {
            return;
        }
        match self.pattern_paint(area) {
            Some(Ok(buf)) => {
                let sm = self.gs.smask.clone();
                self.canvas.fill_pixels(&UPath::from_skia(dp), &Matrix::IDENTITY, area, rule == FillRule::EvenOdd, buf, self.gs.fill_alpha, self.gs.blend, sm.as_ref());
            }
            Some(Err((tile, size, inv, k))) => {
                let sm = self.gs.smask.clone();
                self.canvas.fill_tile(&UPath::from_skia(dp), &Matrix::IDENTITY, area, rule == FillRule::EvenOdd, tile, size, &inv, k, self.gs.fill_alpha, self.gs.blend, sm.as_ref());
            }
            None => {}
        }
    }

    /// Paint a pattern of few cells right where they show, if that makes no
    /// difference to painting them on a layer first. Many programs write
    /// pictures as patterns with one cell.
    fn paint_cells(&mut self, dp: &tiny_skia::Path, rule: FillRule, area: IRect) -> bool {
        let gs = &self.gs;
        if gs.fill_alpha < 1.0 || gs.blend != BlendMode::SourceOver || gs.smask.is_some() || gs.transfer.is_some() || self.text.is_some() || self.canvas.special() || dp.len() > 64 {
            return false;
        }
        let Some(pat) = gs.fill.pattern.clone() else { return false };
        let pid = pat.as_ref();
        let po = self.doc.resolve(&pat);
        if pid.is_some_and(|id| self.forms.contains(&id)) || po.as_stream().is_none() {
            return false;
        }
        let Some(t) = self.tiling(&po) else { return false };
        let m = t.matrix.then(&self.base_ctm);
        let Some(copies) = self.few_cells(&t, pid, &m, area) else { return false };
        let res = t.s.dict.get("Resources").map(|r| self.doc.resolve(r));
        if self.form_blends(pid, res.as_ref().and_then(|r| r.as_dict())) {
            return false;
        }
        self.count_use(pid);
        // The canvas is ours, but lent to whoever draws the cells.
        let mut canvas = std::mem::replace(self.canvas, Canvas::new(1, 1, None).unwrap());
        let depth = canvas.clip_depth();
        canvas.save();
        canvas.clip_path_aa(&UPath::from_skia(dp), &Matrix::IDENTITY, rule, true);
        let open = self.forms.len();
        self.forms.extend(pid);
        self.paint_pattern_copies(&t, &mut canvas, &m, &copies);
        self.forms.truncate(open);
        canvas.restore_to(depth);
        *self.canvas = canvas;
        true
    }

    fn tiling(&self, po: &Object) -> Option<Tiling> {
        let s = po.as_stream()?.clone();
        let d = &s.dict;
        let numbers = |k: &str| d.get(k).and_then(|o| self.doc.resolve(o).f64_array());
        let bbox = numbers("BBox").and_then(|v| Rect::from_slice(&v))?;
        let step = |k: &str, or: f64| d.get(k).and_then(|o| self.doc.resolve(o).as_f64()).unwrap_or(or);
        let (xstep, ystep) = (step("XStep", bbox.width()), step("YStep", bbox.height()));
        if xstep == 0.0 || ystep == 0.0 || self.depth >= MAX_DEPTH {
            return None;
        }
        let matrix = numbers("Matrix").and_then(|v| Matrix::from_slice(&v)).unwrap_or_default();
        let paint_type = d.get("PaintType").and_then(|o| o.as_i64()).unwrap_or(1);
        Some(Tiling { bbox, xstep, ystep, paint_type, matrix, s })
    }

    fn count_use(&mut self, pid: Option<ObjRef>) {
        *self.used.entry(pid.unwrap_or(ObjRef::new(0, 0))).or_insert(0) += 1;
    }

    /// The cells of a pattern over `area`, if they are few and large: those
    /// are painted at their true transform, which keeps nested patterns exact
    /// at any zoom. `m` takes pattern space to what `area` is in.
    fn few_cells(&self, t: &Tiling, pid: Option<ObjRef>, m: &Matrix, area: IRect) -> Option<Vec<(i64, i64)>> {
        let (cw, ch) = t.size(m);
        if cw < 1.5 || ch < 1.5 {
            return None;
        }
        let local = m.then(&Matrix::translate(-area.x as f64, -area.y as f64));
        let copies = pattern_copies(&local, t.bbox, t.xstep, t.ystep, &Rect::new(0.0, 0.0, area.w as f64, area.h as f64))?;
        // Used again and again, a tile that is kept is worth it.
        let uses = self.used.get(&pid.unwrap_or(ObjRef::new(0, 0))).map_or(0, |u| *u);
        let keep = uses >= 4 && pid.is_some() && t.paint_type == 1 && cw * ch < 250_000.0;
        (!keep && (copies.len() <= 16 || cw * ch >= (area.w as f64 * area.h as f64) / 4.0)).then_some(copies)
    }

    /// The current fill pattern over a part of the page.
    fn pattern_pixels(&mut self, area: IRect) -> Option<Arc<dyn Texels>> {
        match self.pattern_paint(area)? {
            Ok(px) => Some(px),
            Err((tile, (tw, th), inv, k)) => {
                let to_cell = Matrix::translate(area.x as f64, area.y as f64).then(&inv);
                let mut out = vec![0u8; area.w as usize * area.h as usize * 4];
                super::tile::repeat(tile.data().as_chunks().0, (tw, th), &to_cell, k as usize, area.w as usize, &mut out);
                self.out_pixels(&mut out);
                Some(Arc::new(out))
            }
        }
    }

    /// Either rendered pixels (`Ok`), or a repeated tile to sample on demand (`Err`).
    fn pattern_paint(&mut self, area: IRect) -> Option<Result<Arc<dyn Texels>, (Arc<Pixmap>, (u32, u32), Matrix, u8)>> {
        if area.is_empty() {
            return None;
        }
        let pat = self.gs.fill.pattern.clone()?;
        let pid = pat.as_ref();
        let po = self.doc.resolve(&pat);
        let pd = po.as_dict()?;
        let pm = pd.get("Matrix").and_then(|o| self.doc.resolve(o).f64_array()).and_then(|v| Matrix::from_slice(&v)).unwrap_or_default();
        let m = pm.then(&self.base_ctm);
        if pid.is_some_and(|id| self.forms.contains(&id)) {
            return None; // recursion
        }
        let mut buf = if pd.get("PatternType").and_then(|o| self.doc.resolve(o).as_i64()) == Some(2) {
            let sho = pd.get("Shading")?;
            let res = self.res.last().cloned();
            let sh = Shading::parse(self.doc, sho, res.as_deref())?;
            self.render_shading(&sh, sho.as_ref(), &m, area, true)
        } else {
            let open = self.forms.len();
            self.forms.extend(pid);
            let b = self.render_tiling(&po, pid, &m, area);
            self.forms.truncate(open);
            match b? {
                Ok(Ok(px)) => px,
                Ok(Err((tile, size, inv, k))) => {
                    if self.gs.transfer.is_none() {
                        return Some(Err((tile, size, inv, k)));
                    }
                    let to_cell = Matrix::translate(area.x as f64, area.y as f64).then(&inv);
                    let mut out = vec![0u8; area.w as usize * area.h as usize * 4];
                    super::tile::repeat(tile.data().as_chunks().0, size, &to_cell, k as usize, area.w as usize, &mut out);
                    out
                }
                Err(canvas) => match &self.images {
                    // Nobody has to wait for it.
                    Some(i) if self.gs.transfer.is_none() => return Some(Ok(Arc::new(canvas.into_coming(&i.cancel)))),
                    _ => canvas.into_pixmap().take(),
                },
            }
        };
        self.out_pixels(&mut buf);
        Some(Ok(Arc::new(buf)))
    }

    /// The pixels, a tile to repeat on demand, or what they still are to be drawn on.
    fn render_tiling(&mut self, po: &Object, pid: Option<ObjRef>, m: &Matrix, area: IRect) -> Option<Result<Result<Vec<u8>, (Arc<Pixmap>, (u32, u32), Matrix, u8)>, Canvas>> {
        let t = self.tiling(po)?;
        let (cw, ch) = t.size(m);
        if cw < 1.5 || ch < 1.5 {
            // Sub-pixel cells: the pattern is seen as its average color.
            let avg = self.pattern_average(&t, pid)?;
            return Some(Ok(Ok(avg.repeat(area.w as usize * area.h as usize))));
        }
        let few = self.few_cells(&t, pid, m, area);
        self.count_use(pid);
        if let Some(c) = few {
            let mut canvas = Canvas::new(area.w as u32, area.h as u32, None)?;
            let local = m.then(&Matrix::translate(-area.x as f64, -area.y as f64));
            self.paint_pattern_copies(&t, &mut canvas, &local, &c);
            return Some(Err(canvas));
        }
        // Many cells: render one into a tile and repeat it. Unless the tile
        // falls exactly on the pixel grid it is drawn finer than needed and
        // each pixel averages 4x4 samples of it. Inside such a tile, single
        // samples do: the outer average smooths them.
        let near = |v: f64| (v - v.round()).abs() < 1e-3;
        let ((vx, vy), (ux, uy)) = (m.apply_vec(t.xstep, 0.0), m.apply_vec(0.0, t.ystep));
        let on_grid = vy.abs() < 1e-6 && ux.abs() < 1e-6 && near(cw) && near(ch) || vx.abs() < 1e-6 && uy.abs() < 1e-6 && near(cw) && near(ch);
        let k = if on_grid || self.fine { 1 } else if cw * ch < 250_000.0 { 4 } else { 2 };
        let size = |v: f64| ((v * k as f64 - 1e-3).ceil().max(1.0) as u32).min(4096);
        let (tw, th) = (size(cw), size(ch));
        let key = pid.filter(|_| t.paint_type == 1).map(|id| super::TileKey { id, tw, th, fine: k > 1 || self.fine });
        let hit = key.and_then(|k| self.cache.tiles.lock().get(&k));
        let tile = match hit {
            Some(tile) => tile,
            None => {
                let fine = self.fine;
                self.fine = fine || k > 1;
                let tile = self.render_cell(&t, tw, th);
                self.fine = fine;
                let tile = Arc::new(tile?);
                if self.cancelled || (self.cancel)() {
                    self.cancelled = true;
                    return None;
                }
                if let Some(k) = key {
                    self.cache.tiles.lock().put(k, tile.clone());
                }
                tile
            }
        };
        // Device -> cells.
        let Some(inv) = Matrix::new(t.xstep, 0.0, 0.0, t.ystep, t.bbox.x0, t.bbox.y0).then(m).invert() else { return None };
        Some(Ok(Err((tile, (tw, th), inv, k as u8))))
    }

    /// Rasterize one pattern cell into a `tw` x `th` pixmap (y up in pattern space).
    fn render_cell(&mut self, t: &Tiling, tw: u32, th: u32) -> Option<Pixmap> {
        let (bbox, xstep, ystep) = (t.bbox, t.xstep, t.ystep);
        let mut canvas = Canvas::new(tw, th, None)?;
        // Pattern space -> tile pixels (no flip: the tile is sampled in pattern orientation).
        let m = Matrix::new(tw as f64 / xstep, 0.0, 0.0, th as f64 / ystep, -bbox.x0 * tw as f64 / xstep, -bbox.y0 * th as f64 / ystep);
        let window = Rect::new(0.0, 0.0, tw as f64, th as f64);
        let copies = pattern_copies(&m, bbox, xstep, ystep, &window).unwrap_or_else(|| vec![(0, 0)]);
        self.paint_pattern_copies(t, &mut canvas, &m, &copies);
        Some(canvas.into_pixmap())
    }

    /// Paint the given copies of a pattern cell, each clipped to the pattern BBox.
    fn paint_pattern_copies(&mut self, t: &Tiling, canvas: &mut Canvas, m: &Matrix, copies: &[(i64, i64)]) {
        let (s, bbox) = (&t.s, t.bbox);
        let res = s.dict.get("Resources").map(|r| self.doc.resolve(r)).and_then(|r| match r {
            Object::Dict(d) => Some(d),
            _ => None,
        });
        for &(i, j) in copies {
            let ctm = Matrix::translate(i as f64 * t.xstep, j as f64 * t.ystep).then(m);
            let cancel = self.cancel;
            let mut sub = Interp::new(self.doc, self.cache, canvas, ctm, cancel);
            sub.images = self.images.clone();
            (sub.apart, sub.heavy) = (self.apart, self.heavy);
            // It may be our canvas.
            sub.numbers = self.numbers.clone();
            sub.depth = self.depth + 1;
            sub.fine = self.fine;
            sub.forms = self.forms.clone();
            if t.paint_type == 2 {
                sub.gs.fill = self.gs.fill.clone();
                sub.gs.fill.pattern = None;
                sub.gs.fill.cs = Near::new(Arc::new(ColorSpace::Rgb));
                sub.gs.stroke = sub.gs.fill.clone();
                sub.no_color = true;
            }
            if let Some(r) = &res {
                sub.res.push(r.clone());
            } else if let Some(r) = self.res.last() {
                sub.res.push(r.clone());
            }
            // Clip to the cell's BBox (for this copy only).
            let base_depth = sub.canvas.clip_depth();
            sub.canvas.save();
            let mut p = UPath::default();
            p.rect(bbox.x0, bbox.y0, bbox.width(), bbox.height());
            sub.canvas.clip_path_aa(&p, &ctm, FillRule::Winding, copies.len() == 1);
            if !sub.canvas.clip_is_empty() {
                let mut lex = self.doc.content(s);
                sub.run(&mut lex);
            }
            sub.canvas.restore_to(base_depth);
            if sub.cancelled {
                self.cancelled = true;
                return;
            }
        }
    }

    /// Average premultiplied color of one pattern cell.
    fn pattern_average(&mut self, t: &Tiling, pid: Option<ObjRef>) -> Option<[u8; 4]> {
        let key = pid.filter(|_| t.paint_type == 1);
        if let Some(v) = key.and_then(|k| self.cache.averages.lock().get(&k).copied()) {
            return Some(v);
        }
        let n = 16u32;
        let fine = self.fine;
        self.fine = true;
        let tile = self.render_cell(t, n, n);
        self.fine = fine;
        let tile = tile?;
        if self.cancelled || (self.cancel)() {
            self.cancelled = true;
            return None;
        }
        let mut acc = [0u64; 4];
        for p in tile.data().chunks_exact(4) {
            for k in 0..4 {
                acc[k] += p[k] as u64;
            }
        }
        let cnt = (n * n) as u64;
        let v = acc.map(|a| ((a + cnt / 2) / cnt) as u8);
        if let Some(k) = key {
            self.cache.averages.lock().insert(k, v);
        }
        Some(v)
    }

    // ------------------------------------------------------------------ soft masks

    fn build_soft_mask(&mut self, sm: &Dict) -> Option<SoftMask> {
        if self.text.is_some() {
            return None;
        }
        let g = self.doc.resolve(sm.get("G")?);
        let gs = g.as_stream()?.clone();
        let luminosity = sm.name("S") != Some(b"Alpha");
        let group_cs = gs.dict.get("Group").map(|o| self.doc.resolve(o)).and_then(|o| o.as_dict().and_then(|d| d.get("CS").cloned()));
        let backdrop = match sm.get("BC").and_then(|o| self.doc.resolve(o).f64_array()) {
            Some(bc) => {
                let cs = group_cs.as_ref().and_then(|c| ColorSpace::parse(self.doc, c, None)).unwrap_or(match bc.len() {
                    1 => ColorSpace::Gray,
                    4 => ColorSpace::Cmyk,
                    _ => ColorSpace::Rgb,
                });
                let v = cs.to_rgb(&bc);
                [v[0] as f32, v[1] as f32, v[2] as f32]
            }
            None => [0.0, 0.0, 0.0],
        };
        let transfer = sm.get("TR").and_then(|raw| {
            let t = self.doc.resolve(raw);
            if t.as_name() == Some(b"Identity") {
                return None;
            }
            let f = Function::parse_arc(self.doc, raw)?;
            Some((0..256).map(|i| {
                let mut o = [0.0];
                f.eval(&[i as f64 / 255.0], &mut o);
                (o[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8
            }).collect::<Vec<u8>>())
        });
        let bbox = gs.dict.get("BBox").and_then(|o| self.doc.resolve(o).f64_array()).and_then(|v| Rect::from_slice(&v));
        let matrix = gs.dict.get("Matrix").and_then(|o| self.doc.resolve(o).f64_array()).and_then(|v| Matrix::from_slice(&v)).unwrap_or_default();
        let ctm = matrix.then(&self.gs.ctm);
        let bounds = bbox.map(|b| ctm.transform_rect(&b)).unwrap_or(self.device_rect);
        let ir = IRect::from_rect(&bounds);
        self.canvas.push_layer(ir, LayerKind::MaskBuild { luminosity, backdrop, transfer });
        // Render the group's content with a clean state (no smask, normal blend).
        let saved = self.gs.clone();
        self.gs.smask = None;
        self.gs.blend = BlendMode::SourceOver;
        self.gs.fill_alpha = 1.0;
        self.gs.stroke_alpha = 1.0;
        let saved_ctm = self.gs.ctm;
        // draw_form applies the form's Matrix itself.
        let id = sm.get("G").and_then(|o| o.as_ref());
        self.draw_form_plain(&gs, id);
        self.gs = saved;
        self.gs.ctm = saved_ctm;
        self.canvas.pop_mask()
    }

    /// Draw a form's content without treating it as a transparency group.
    fn draw_form_plain(&mut self, s: &Arc<Stream>, id: Option<ObjRef>) {
        if self.depth >= MAX_DEPTH {
            return;
        }
        let d = &s.dict;
        let matrix = d.get("Matrix").and_then(|o| self.doc.resolve(o).f64_array()).and_then(|v| Matrix::from_slice(&v)).unwrap_or_default();
        let ctm = matrix.then(&self.gs.ctm);
        let resources = d.get("Resources").map(|r| self.doc.resolve(r)).and_then(|r| match r {
            Object::Dict(d) => Some(d),
            _ => None,
        });
        self.stack.push((self.gs.clone(), self.canvas.clip_depth()));
        self.canvas.save();
        self.gs.ctm = ctm;
        let saved_base = self.base_ctm;
        self.base_ctm = ctm;
        if let Some(r) = &resources {
            self.enter(r);
        }
        if let Some(r) = id {
            self.forms.push(r);
        }
        self.depth += 1;
        self.run_form_stream(s, id);
        self.depth -= 1;
        if id.is_some() {
            self.forms.pop();
        }
        if resources.is_some() {
            self.leave();
        }
        self.base_ctm = saved_base;
        if let Some((g, d)) = self.stack.pop() {
            self.gs = g;
            self.canvas.restore_to(d);
        }
    }
}

/// A tiling pattern.
struct Tiling {
    s: Arc<Stream>,
    bbox: Rect,
    xstep: f64,
    ystep: f64,
    paint_type: i64,
    matrix: Matrix,
}

impl Tiling {
    /// Size of a cell in what `m` leads to.
    fn size(&self, m: &Matrix) -> (f64, f64) {
        let len = |(x, y): (f64, f64)| (x * x + y * y).sqrt();
        (len(m.apply_vec(self.xstep, 0.0)), len(m.apply_vec(0.0, self.ystep)))
    }
}

/// Cell copies (i, j) whose BBox, placed at (i*xstep, j*ystep) and mapped by
/// `m`, intersects `window`. None if there are too many to enumerate.
fn pattern_copies(m: &Matrix, bbox: Rect, xstep: f64, ystep: f64, window: &Rect) -> Option<Vec<(i64, i64)>> {
    let inv = m.invert()?;
    let w = inv.transform_rect(window);
    let (xs, ys) = (xstep.abs(), ystep.abs());
    if !(xs > 0.0 && ys > 0.0) {
        return None;
    }
    // Copy i covers [bbox.x0 + i*xs, bbox.x1 + i*xs].
    let i0 = ((w.x0 - bbox.x1) / xs).floor();
    let i1 = ((w.x1 - bbox.x0) / xs).ceil();
    let j0 = ((w.y0 - bbox.y1) / ys).floor();
    let j1 = ((w.y1 - bbox.y0) / ys).ceil();
    if !(i0.is_finite() && i1.is_finite() && j0.is_finite() && j1.is_finite()) || (i1 - i0 + 1.0) * (j1 - j0 + 1.0) > 4096.0 {
        return None;
    }
    let mut out = Vec::new();
    for j in j0 as i64..=j1 as i64 {
        for i in i0 as i64..=i1 as i64 {
            let cell = Rect::new(bbox.x0 + i as f64 * xs, bbox.y0 + j as f64 * ys, bbox.x1 + i as f64 * xs, bbox.y1 + j as f64 * ys);
            if m.transform_rect(&cell).intersects(window) {
                out.push((if xstep < 0.0 { -i } else { i }, if ystep < 0.0 { -j } else { j }));
            }
        }
    }
    Some(out)
}

fn path_length(p: &UPath) -> f64 {
    let mut len = 0.0;
    let mut cur = (0.0, 0.0);
    let mut start = (0.0, 0.0);
    for s in p.segments() {
        match s {
            Seg::M(x, y) => {
                cur = (x, y);
                start = cur;
            }
            Seg::L(x, y) => {
                len += ((x - cur.0).powi(2) + (y - cur.1).powi(2)).sqrt();
                cur = (x, y);
            }
            Seg::C(_, _, _, _, x, y) => {
                len += ((x - cur.0).powi(2) + (y - cur.1).powi(2)).sqrt();
                cur = (x, y);
            }
            Seg::Z => {
                len += ((start.0 - cur.0).powi(2) + (start.1 - cur.1).powi(2)).sqrt();
                cur = start;
            }
        }
    }
    len
}

/// Whether a transparency group dictionary asks for knockout (/K true).
/// Whether content with these resources may blend other than normally.
/// Resources too many to look at count as a yes.
pub(super) fn blends(doc: &Document, res: &Dict, seen: &mut crate::hash::HashSet<ObjRef>, depth: u32) -> bool {
    let dict = |k: &str| res.get(k).map(|o| doc.resolve(o)).and_then(|o| match o {
        Object::Dict(d) => Some(d),
        _ => None,
    });
    if let Some(gs) = dict("ExtGState") {
        for (_, v) in gs.iter().take(1000) {
            let v = doc.resolve(v);
            if v.as_dict().and_then(|d| d.get("BM")).is_some_and(|b| blend_mode(&doc.resolve(b)) != BlendMode::SourceOver) {
                return true;
            }
        }
    }
    if let Some(x) = dict("XObject") {
        for (_, v) in x.iter() {
            if v.as_ref().is_some_and(|r| !seen.insert(r)) {
                continue;
            }
            if seen.len() > 1000 || depth > 16 {
                return true;
            }
            let v = doc.resolve(v);
            let Some(d) = v.as_stream().map(|s| &s.dict).filter(|d| d.name("Subtype") == Some(b"Form")) else { continue };
            let inner = d.get("Resources").map(|o| doc.resolve(o));
            if inner.as_ref().and_then(|o| o.as_dict()).is_some_and(|r| blends(doc, r, seen, depth + 1)) {
                return true;
            }
        }
    }
    false
}

fn group_knockout(doc: &Document, group: Option<&Object>) -> bool {
    group.and_then(|g| g.as_dict()).and_then(|g| g.get("K")).map(|o| doc.resolve(o).as_bool().unwrap_or(false)).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// Streams unpacked in advance are read as if each had waited its turn.
    #[test]
    fn unpacked_in_advance_is_the_same() {
        let mut pdf = b"%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count 0 /Kids [] >> endobj\n".to_vec();
        let mut v = 5u32;
        for i in 0..24usize {
            // Some small, some large, one longer than may lie waiting.
            let n = [300, 60_000, 700_000, 90_000, 6_000_000, 40_000][i % 6];
            let text: Vec<u8> = (0..n).map(|_| { v = v.wrapping_mul(1664525).wrapping_add(1013904223); b"0123456789 .lm\n"[(v >> 24) as usize % if n > 1_000_000 { 2 } else { 15 }] }).collect();
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(&text).unwrap();
            let mut z = z.finish().unwrap();
            if i == 9 {
                z.truncate(z.len() / 2);
            } else if i == 13 {
                let at = z.len() / 3;
                z[at..at + 40].fill(0xff);
            }
            pdf.extend(format!("{} 0 obj << /Filter /FlateDecode /Length {} >> stream\n", i + 3, z.len()).bytes());
            pdf.extend(z);
            pdf.extend(b"\nendstream endobj\n");
        }
        let doc = Document::from_bytes(pdf).unwrap();
        let streams: Vec<_> = (3..27).map(|n| doc.get(ObjRef::new(n, 0)).as_stream().unwrap().clone()).collect();
        let with = super::super::later::Decoder::new(doc.clone(), Default::default(), Default::default());
        let open = |with| PageContents { doc: &doc, streams: &streams, next: 0, current: None, fast: true, with, ahead: Default::default() };
        let read = |with| {
            let mut all = Vec::new();
            let good = open(with).read_to_end(&mut all).is_ok();
            (good, all)
        };
        let (one, many) = (read(None), read(Some(with.clone())));
        assert!(one.1.len() > 20_000_000 && one.0 == many.0 && one.1 == many.1, "{} {} bytes, {} {}", one.0, one.1.len(), many.0, many.1.len());
        // Nobody reads on: those that unpack must not wait for ever.
        let mut some = open(Some(with.clone()));
        some.read_exact(&mut [0; 1000]).unwrap();
        drop(some);
        while Arc::strong_count(&with) > 1 {
            std::thread::yield_now();
        }
    }
}
