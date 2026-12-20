//! A layer's pixels plus a queue of solid shapes and glyphs waiting to be
//! drawn on them. The queue is rasterized in horizontal bands, in parallel
//! when there is enough of it, always in paint order within a band. Anything
//! else that touches the pixels goes through [`Surface::px`], which drains
//! the queue first.

use super::canvas::{over, IRect, SoftMask};
use super::clip::{Clip, Sheet, Steps, Walk, MAX_CHAIN, WALK};
use super::fill::{div255, Colors, Ink, Cov, Line, Outline, Scratch, Shape, SolidBlend};
use super::later::{after, Due, Later, Soon};
use super::sample::{Drawn, Image, Place, Samples, Texels};
use super::tile::{TilePaint, Tiled};
use super::path::{Piece, UPath};
use super::pen::Pen;
use super::GlyphMask;
use crate::geom::Matrix;
use rayon::prelude::*;
use std::cell::RefCell;
use std::collections::hash_map::Entry;
use crate::hash::HashMap;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tiny_skia::{BlendMode, Mask, Pixmap};

enum What {
    /// A path as it came: lines are only made from it when it is drawn,
    /// on whatever core is free.
    Path(Piece, Matrix, bool),
    /// The same for a stroke. The matrix is for its outline.
    Stroke(Piece, Arc<Pen>, Matrix),
    /// With the group of lines it is in.
    Shape(Shape, u32),
    Nothing,
    Glyph(Arc<GlyphMask>),
    /// All of the rectangle.
    Rect,
}

struct Item {
    what: What,
    /// Visible part, in layer pixels.
    r: IRect,
    /// Layer position of the shape's or glyph's own origin.
    origin: (i32, i32),
    ink: Paint,
    through: Within,
}

/// What to paint with.
#[derive(Clone)]
pub enum Paint {
    Solid(SolidBlend),
    Pixels(Picture),
    Image(Image),
    Later(Arc<Later>, Place),
    Tile(TilePaint),
}

/// Premultiplied pixels for a rectangle of the layer.
#[derive(Clone)]
pub struct Picture {
    pub px: Arc<dyn Texels>,
    pub rect: IRect,
    pub alpha: u8,
}

/// What an item is seen through: indexes into `masks` and `clips`, or none.
#[derive(Clone, Copy, PartialEq)]
struct Within {
    clip: u32,
    mask: u32,
    blend: BlendMode,
    /// Blend with what is under the layer too.
    under: bool,
}

const NONE: u32 = u32::MAX;

impl Within {
    const ALL: Within = Within { clip: NONE, mask: NONE, blend: BlendMode::SourceOver, under: false };
}

/// What something is drawn through.
#[derive(Clone, Default)]
pub struct Through {
    pub clip: Option<Arc<Clip>>,
    pub mask: Option<Veil>,
    pub blend: BlendMode,
}

#[derive(Clone)]
pub enum Veil {
    /// As large as the layer.
    Whole(Arc<Mask>),
    /// With the place of the layer.
    Soft(Arc<SoftMask>, (i32, i32)),
}

impl Veil {
    fn bytes(&self) -> usize {
        match self {
            Veil::Whole(m) => m.data().len(),
            Veil::Soft(m, _) => m.rect.w as usize * m.rect.h as usize,
        }
    }

    fn same(&self, o: &Veil) -> bool {
        match (self, o) {
            (Veil::Whole(a), Veil::Whole(b)) => Arc::ptr_eq(a, b),
            (Veil::Soft(a, p), Veil::Soft(b, q)) => Arc::ptr_eq(a, b) && p == q,
            _ => false,
        }
    }

    /// Direct slice of mask bytes if `[x..x+n]` lies wholly inside the mask.
    fn slice(&self, x: usize, y: usize, n: usize) -> Option<&[u8]> {
        match self {
            Veil::Whole(m) => {
                let off = y * m.width() as usize + x;
                m.data().get(off..off + n)
            }
            Veil::Soft(m, at) => {
                let r = m.rect;
                let (mx, my) = (x as i32 + at.0 - r.x, y as i32 + at.1 - r.y);
                if my >= 0 && my < r.h && mx >= 0 && mx + n as i32 <= r.w {
                    let off = (my * r.w + mx) as usize;
                    m.data().get(off..off + n)
                } else {
                    None
                }
            }
        }
    }

    /// Take from `cov`, the coverage of pixels from x, y on.
    fn cut(&self, x: usize, y: usize, cov: &mut [u8]) {
        let by = |cov: &mut [u8], m: &[u8]| cov.iter_mut().zip(m).for_each(|(c, &m)| *c = div255(*c as u16 * m as u16) as u8);
        match self {
            Veil::Whole(m) => by(cov, &m.data()[y * m.width() as usize + x..]),
            Veil::Soft(m, at) => {
                let r = m.rect;
                let (x, y) = (x as i32 + at.0 - r.x, y as i32 + at.1 - r.y);
                let n = cov.len() as i32;
                let (a, b) = if y >= 0 && y < r.h { ((-x).clamp(0, n), (r.w - x).clamp(0, n)) } else { (0, 0) };
                let out = |cov: &mut [u8]| {
                    if m.outside != 255 {
                        cov.iter_mut().for_each(|c| *c = div255(*c as u16 * m.outside as u16) as u8);
                    }
                };
                let b = b.max(a);
                out(&mut cov[..a as usize]);
                out(&mut cov[b as usize..]);
                if a < b {
                    by(&mut cov[a as usize..b as usize], &m.data()[(y * r.w + x + a) as usize..]);
                }
            }
        }
    }
}


const BAND: usize = 32;
/// Bands that so many items begin in are cut into some of so many rows.
const MANY: usize = 1024;
const THIN: usize = 4;
/// Lines queued before drawing: bounds the queue's memory.
const MAX_LINES: usize = 1 << 18;
const MAX_ITEMS: usize = 1 << 16;
/// Items whose lines are made together: at most so many, and no more once
/// they take this many nanoseconds.
const SHARE: usize = 512;
const SHARE_COST: usize = 100_000;
const MAX_MASKS: usize = 64;
/// Bytes of pictures and masks.
const MAX_PIXELS: usize = 64 << 20;
/// Batches that wait to be drawn while the next one is filled.
const AHEAD: usize = 3;

pub struct Surface {
    size: (u32, u32),
    /// Where something may have been drawn.
    part: IRect,
    /// None while they are being drawn on.
    pix: Option<Pixmap>,
    waiting: Waiting,
    /// What is drawn at the moment, one after the other, meanwhile more is
    /// queued. With the bytes each holds on to.
    busy: VecDeque<(Busy, usize)>,
    spare: Waiting,
    /// What is under a layer that does not hide it, of the same size. For
    /// other blend modes than the normal one.
    pub under: Option<Arc<Soon<Pixmap>>>,
    /// What comes after `waiting`, when some of it is made elsewhere.
    parts: VecDeque<Part>,
    /// There were any. From then on nothing must depend on when they come.
    parted: bool,
    /// Nothing is drawn, only kept: for somebody else to go on with.
    record: Option<Vec<Waiting>>,
}

enum Part {
    Elsewhere(Arc<dyn Drawing>),
    /// Batches, which must end where they do but for the last one.
    Here(Vec<Waiting>),
}

/// A part of what is drawn on a surface, made on another core.
pub trait Drawing: Send + Sync {
    fn there(&self) -> bool;
    /// Waits for it, or makes it. None if it needs what is under it.
    fn take(&self) -> Option<Record>;
    /// Draw it on what is under it.
    fn draw_on(&self, s: Surface) -> Surface;
}

/// What was drawn on a surface that only keeps that.
#[derive(Default)]
pub struct Record {
    batches: Vec<Waiting>,
    part: IRect,
}

/// Parts to wait for at once.
const PARTS: usize = 64;

/// For addresses, which are different enough.
#[derive(Default, Clone, Copy)]
struct ByAddress(u64);

impl std::hash::Hasher for ByAddress {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!()
    }
    fn write_usize(&mut self, v: usize) {
        self.0 = (v as u64 >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// Bytes, and lines.
type Held = HashMap<usize, (usize, usize), std::hash::BuildHasherDefault<ByAddress>>;

/// The next one takes the picture, and whoever queues what else is left.
#[derive(Default)]
struct Left {
    pix: Option<Pixmap>,
    spare: Waiting,
}

type Busy = Arc<Soon<Mutex<Left>>>;

/// A part of the picture to keep as it is after a batch.
struct Copy {
    r: IRect,
    /// What is under the layer, if that is seen too.
    under: Option<Arc<Soon<Pixmap>>>,
    /// Without what is in the layer itself.
    bare: bool,
    to: Arc<Soon<Pixmap>>,
}

#[derive(Default)]
struct Waiting {
    paths: UPath,
    items: Vec<Item>,
    masks: Vec<Veil>,
    clips: Vec<Arc<Clip>>,
    /// Lines of clips nothing was drawn with yet.
    pending: usize,
    /// Pictures and clips there are, by address, and bytes of these and masks.
    held: Held,
    pixels: usize,
    /// What has to be there first.
    due: Vec<Arc<dyn Due>>,
    /// Rough drawing time in nanoseconds.
    cost: usize,
    under: Option<Arc<Soon<Pixmap>>>,
    copies: Vec<Copy>,
    /// What comes after `items`, not put behind them yet. That is for who
    /// draws it: whoever queues has enough to do.
    tails: Vec<Tail>,
    /// How many items and path segments are in those.
    more: (usize, usize),
}

struct Tail {
    paths: UPath,
    items: Vec<Item>,
    /// How many clips there are before its own.
    clips: u32,
    /// Which its masks are.
    masks: Vec<u32>,
}

thread_local! {
    static TOOLS: RefCell<Scratch> = RefCell::default();
}

impl Surface {
    pub fn new(pix: Pixmap) -> Surface {
        Surface { size: (pix.width(), pix.height()), part: IRect { x: 0, y: 0, w: 0, h: 0 }, pix: Some(pix), waiting: Waiting::default(), busy: VecDeque::new(), spare: Waiting::default(), under: None, parts: VecDeque::new(), parted: false, record: None }
    }

    /// One that keeps what is drawn, of the size of another one.
    pub fn recording(size: (u32, u32)) -> Surface {
        Surface { size, part: IRect { x: 0, y: 0, w: 0, h: 0 }, pix: None, waiting: Waiting::default(), busy: VecDeque::new(), spare: Waiting::default(), under: None, parts: VecDeque::new(), parted: false, record: Some(Vec::new()) }
    }

    pub fn into_record(mut self) -> Record {
        self.gather(true);
        let mut batches = self.record.take().unwrap();
        batches.push(self.waiting);
        batches.iter_mut().for_each(|b| b.gather());
        Record { batches, part: self.part }
    }

    /// Go on after something drawn elsewhere.
    pub fn add(&mut self, d: Arc<dyn Drawing>) {
        self.parted = true;
        self.parts.push_back(Part::Elsewhere(d));
        self.gather(false);
    }

    /// Where to put what is drawn now. If there were parts, always apart from
    /// them: batches must not depend on how many of these are there by now.
    fn now<'a>(parts: &'a mut VecDeque<Part>, waiting: &'a mut Waiting, apart: bool) -> &'a mut Waiting {
        if !apart {
            return waiting;
        }
        if !matches!(parts.back(), Some(Part::Here(_))) {
            parts.push_back(Part::Here(vec![Waiting::default()]));
        }
        match parts.back_mut() {
            Some(Part::Here(v)) => v.last_mut().unwrap(),
            _ => unreachable!(),
        }
    }

    /// Queue the parts that are there, up to the first one that is not; or
    /// all of them. When that is makes no difference for the picture.
    fn gather(&mut self, all: bool) {
        while let Some(p) = self.parts.front() {
            let ready = match p {
                Part::Elsewhere(d) => d.there(),
                // The last one goes on.
                Part::Here(_) => self.parts.len() > 1,
            };
            if !all && !ready && self.parts.len() <= PARTS {
                return;
            }
            let batches = match self.parts.pop_front().unwrap() {
                Part::Here(v) => v,
                Part::Elsewhere(d) => {
                    let Some(r) = d.take() else {
                        let rest = std::mem::take(&mut self.parts);
                        let it = std::mem::replace(self, Surface::recording(self.size));
                        *self = d.draw_on(it);
                        self.parts.extend(rest);
                        continue;
                    };
                    self.part = self.part.unite(&r.part);
                    r.batches
                }
            };
            let n = batches.len();
            for (i, b) in batches.into_iter().enumerate() {
                self.waiting.join(b);
                if i + 1 < n {
                    self.end_batch();
                } else if self.record.is_none() && self.waiting.full() {
                    self.send();
                }
            }
        }
    }

    fn end_batch(&mut self) {
        match &mut self.record {
            Some(r) => r.push(std::mem::take(&mut self.waiting)),
            None => self.send(),
        }
    }

    /// What is drawn from now on is another batch.
    fn split(&mut self) {
        if let Some(c) = Self::now(&mut self.parts, &mut self.waiting, self.parted).clips.last() {
            c.settle(!self.parted && self.record.is_none());
        }
        match self.parts.back_mut() {
            Some(Part::Here(v)) => v.push(Waiting::default()),
            _ => self.end_batch(),
        }
    }

    pub fn width(&self) -> u32 {
        self.size.0
    }

    pub fn height(&self) -> u32 {
        self.size.1
    }

    /// The pixels, up to date, to change any of them.
    pub fn px(&mut self) -> &mut Pixmap {
        self.part = IRect { x: 0, y: 0, w: self.size.0 as i32, h: self.size.1 as i32 };
        self.done()
    }

    fn done(&mut self) -> &mut Pixmap {
        self.gather(true);
        self.wait();
        for i in self.waiting.due.drain(..) {
            i.wait();
        }
        let pix = self.pix.as_mut().unwrap();
        self.waiting.draw(pix);
        pix
    }

    pub fn into_pixmap(mut self) -> Pixmap {
        self.done();
        self.pix.take().unwrap()
    }

    /// Finish it on other cores, and make something of it. Also gives the
    /// part that was drawn on.
    pub fn later<T: Send + Sync + 'static>(mut self, make: impl FnOnce(Drawn) -> T + Send + 'static) -> (IRect, Arc<Soon<T>>) {
        self.gather(true);
        let part = self.part;
        let mut w = std::mem::take(&mut self.waiting);
        let mut due = std::mem::take(&mut w.due);
        let (busy, pix) = (self.busy.pop_back().map(|b| b.0), self.pix.take());
        // Not worth to tell another one about.
        if busy.is_none() && w.cost < 20_000 && due.iter().all(|d| d.there()) {
            let mut pix = pix.unwrap();
            w.draw(&mut pix);
            return (part, Arc::new(Soon::ready(make(Drawn { pix, part }))));
        }
        due.extend(busy.clone().map(|b| b as Arc<dyn Due>));
        let soon = Arc::new(Soon::default());
        let to = soon.clone();
        after(&due, move || {
            let mut pix = pix.unwrap_or_else(|| busy.unwrap().get().unwrap().lock().unwrap().pix.take().unwrap());
            w.draw(&mut pix);
            to.set(make(Drawn { pix, part }));
        });
        (part, soon)
    }

    /// Until nothing is being drawn.
    fn wait(&mut self) {
        while self.busy.len() > 1 {
            self.first();
        }
        let Some((b, _)) = self.busy.pop_front() else { return };
        b.wait();
        let left = std::mem::take(&mut *b.get().unwrap().lock().unwrap());
        (self.pix, self.spare) = (left.pix, left.spare);
    }

    /// Until the first of those before the last one is drawn.
    fn first(&mut self) {
        let Some((b, _)) = self.busy.pop_front() else { return };
        b.wait();
        self.spare = std::mem::take(&mut b.get().unwrap().lock().unwrap().spare);
    }

    /// Draw what is queued, and go on meanwhile.
    fn send(&mut self) {
        while self.busy.len() >= AHEAD || self.busy.len() > 1 && self.busy.iter().map(|b| b.1).sum::<usize>() + self.waiting.pixels > 2 * MAX_PIXELS {
            self.first();
        }
        let mut w = std::mem::replace(&mut self.waiting, std::mem::take(&mut self.spare));
        // Clips that come from it know from now on.
        if let Some(c) = w.clips.last() {
            c.settle(!self.parted && self.record.is_none());
        }
        let before = self.busy.back().map(|b| b.0.clone());
        let pix = self.pix.take();
        let mut due = std::mem::take(&mut w.due);
        due.extend(before.clone().map(|b| b as Arc<dyn Due>));
        let busy = Busy::default();
        self.busy.push_back((busy.clone(), w.pixels));
        let draw = move |mut w: Waiting, lines: Vec<Vec<Line>>| {
            let mut pix = pix.unwrap_or_else(|| before.unwrap().get().unwrap().lock().unwrap().pix.take().unwrap());
            w.paint(&mut pix, lines);
            busy.set(Mutex::new(Left { pix: Some(pix), spare: w }));
        };
        if due.iter().all(|d| d.there()) {
            return after(&[], move || {
                let lines = w.lines();
                draw(w, lines);
            });
        }
        // The lines can be made before it is its turn.
        let ready: Arc<Soon<Mutex<Option<(Waiting, Vec<Vec<Line>>)>>>> = Default::default();
        due.push(ready.clone());
        let to = ready.clone();
        after(&due, move || {
            let (w, lines) = ready.get().unwrap().lock().unwrap().take().unwrap();
            draw(w, lines);
        });
        after(&[], move || {
            let lines = w.lines();
            to.set(Mutex::new(Some((w, lines))));
        });
    }

    /// The part `r` as it is now, on top of what is under the layer if that
    /// is given; only the latter if `bare`.
    pub fn copy(&mut self, r: IRect, under: Option<Arc<Soon<Pixmap>>>, bare: bool) -> Arc<Soon<Pixmap>> {
        if self.record.is_some() {
            super::fork::give_up();
        }
        let to = Arc::new(Soon::default());
        let w = Self::now(&mut self.parts, &mut self.waiting, self.parted);
        w.due.extend(under.clone().map(|u| u as Arc<dyn Due>));
        w.copies.push(Copy { r, under, bare, to: to.clone() });
        self.split();
        // Somebody may wait for it before anything else is drawn here.
        if self.parted {
            self.gather(true);
        }
        to
    }

    /// Queue a filled path. `m` maps to layer pixels; `r` is the part to draw.
    pub fn fill(&mut self, path: &UPath, m: &Matrix, r: IRect, even_odd: bool, ink: Paint, through: Through) {
        let paths = &mut Self::now(&mut self.parts, &mut self.waiting, self.parted).paths;
        let from = paths.begin();
        paths.append_all(path);
        let piece = paths.piece(from);
        let pixels = match &ink {
            Paint::Solid(_) => 32,
            Paint::Pixels(_) => 4,
            Paint::Image(_) | Paint::Later(..) | Paint::Tile(_) => 2,
        };
        let cost = 100 + path.len() * 20 + r.h as usize * (20 + r.w as usize / pixels);
        self.push(Item { what: What::Path(piece, *m, even_odd), r, origin: (r.x, r.y), ink, through: Within::ALL }, through, cost);
    }

    /// Queue a stroke; `m` takes its outline to layer pixels.
    pub fn stroke(&mut self, path: &UPath, pen: Arc<Pen>, m: &Matrix, r: IRect, ink: Paint, through: Through) {
        let paths = &mut Self::now(&mut self.parts, &mut self.waiting, self.parted).paths;
        let from = paths.begin();
        paths.append_all(path);
        let piece = paths.piece(from);
        let cost = 500 + path.len() * if pen.dash.is_some() { 1000 } else { 250 } + r.h as usize * (20 + r.w as usize / 32);
        self.push(Item { what: What::Stroke(piece, pen, *m), r, origin: (r.x, r.y), ink, through: Within::ALL }, through, cost);
    }

    /// Queue a glyph whose mask starts at `origin`; `r` is the part to draw.
    pub fn glyph(&mut self, g: Arc<GlyphMask>, origin: (i32, i32), r: IRect, ink: Paint, through: Through) {
        let cost = 50 + r.h as usize * (10 + r.w as usize / 16);
        self.push(Item { what: What::Glyph(g), r, origin, ink, through: Within::ALL }, through, cost);
    }

    /// Queue a picture; `r` is the part to draw.
    pub fn picture(&mut self, p: Picture, r: IRect, through: Through) {
        let cost = 100 + r.h as usize * (20 + r.w as usize / 4);
        self.push(Item { what: What::Rect, r, origin: (r.x, r.y), ink: Paint::Pixels(p), through: Within::ALL }, through, cost);
    }

    fn push(&mut self, mut item: Item, through: Through, mut cost: usize) {
        if through.blend != BlendMode::SourceOver {
            cost += item.r.w as usize * item.r.h as usize;
        }
        self.part = self.part.unite(&item.r);
        item.through.blend = through.blend;
        let w = Self::now(&mut self.parts, &mut self.waiting, self.parted);
        if let (true, Some(u)) = (through.blend != BlendMode::SourceOver, &self.under) {
            item.through.under = true;
            if w.under.is_none() {
                w.under = Some(u.clone());
                w.due.push(u.clone());
            }
        }
        if let Some(m) = through.mask {
            let known = w.masks.iter().rposition(|k| k.same(&m));
            item.through.mask = known.unwrap_or_else(|| {
                w.pixels += m.bytes();
                if let Veil::Soft(m, _) = &m {
                    w.due.push(m.data.clone());
                }
                w.masks.push(m);
                w.masks.len() - 1
            }) as u32;
        }
        if let Some(c) = through.clip {
            if !w.clips.last().is_some_and(|l| Arc::ptr_eq(l, &c)) {
                w.cost += 2000;
                // Its lines are made once, however often it comes back.
                if w.hold(Arc::as_ptr(&c) as usize, 0, c.lines) {
                    w.cost += c.lines * 20;
                }
                w.clips.push(c);
            }
            item.through.clip = w.clips.len() as u32 - 1;
        }
        if let What::Glyph(g) = &item.what {
            // Not those that are kept for text anyway.
            if g.cov.len() > 1 << 16 {
                w.hold(Arc::as_ptr(g) as usize, g.cov.len(), 0);
            }
        }
        let px = match &item.ink {
            Paint::Solid(_) | Paint::Later(..) | Paint::Tile(_) => None,
            Paint::Pixels(p) => Some(&p.px),
            Paint::Image(i) => Some(&i.px),
        };
        if let Paint::Later(i, _) = &item.ink {
            if w.hold(Arc::as_ptr(i) as usize, i.bytes, 0) {
                w.due.push(i.clone());
            }
        }
        // The same image may be drawn many times.
        if let Some(px) = px.filter(|px| w.hold(Arc::as_ptr(px).cast::<()>() as usize, px.bytes(), 0)) {
            w.due.extend(px.due());
        }
        w.items.push(item);
        w.cost += cost;
        if self.record.is_some() || !w.full() {
            return;
        }
        if self.parted {
            self.parts.push_back(Part::Here(vec![Waiting::default()]));
            self.gather(false);
        } else {
            self.send();
        }
    }

    /// There is a new clip.
    pub fn clipped(&mut self, c: &Arc<Clip>) {
        // Even if nothing is drawn.
        if c.chain > MAX_CHAIN {
            Self::now(&mut self.parts, &mut self.waiting, self.parted).clips.push(c.clone());
            self.split();
        }
    }
}

/// A stroke that is worth several cores.
fn long_stroke(paths: &UPath, p: &Piece, pen: &Pen, m: &Matrix, r: IRect, lines: &mut Vec<Line>) -> Option<Shape> {
    let Some(parts) = pen.parts_piece(paths, p) else {
        return pen.outline_piece(paths, p).and_then(|u| Shape::new(u.segments(), m, r, false, lines));
    };
    let outline = |p: &super::pen::Part| pen.outline_part(p).map(|u| (p.line, Outline::new(u.segments(), m, r)));
    Shape::of_parts(parts.par_iter().with_max_len(4).filter_map(outline).collect(), r, lines)
}

impl Waiting {
    fn full(&self) -> bool {
        self.paths.len() + self.more.1 + self.pending > MAX_LINES || self.items.len() + self.more.0 >= MAX_ITEMS || self.masks.len() > MAX_MASKS || self.pixels > MAX_PIXELS
    }

    /// Whether it did not have that yet.
    fn hold(&mut self, what: usize, bytes: usize, lines: usize) -> bool {
        let Entry::Vacant(e) = self.held.entry(what) else { return false };
        e.insert((bytes, lines));
        self.pixels += bytes;
        self.pending += lines;
        true
    }

    /// Put what waits in another one behind.
    fn join(&mut self, mut o: Waiting) {
        let clips = self.clips.len() as u32;
        let masks: Vec<u32> = o.masks.drain(..).map(|m| {
            let known = self.masks.iter().rposition(|k| k.same(&m));
            known.unwrap_or_else(|| {
                self.pixels += m.bytes();
                self.masks.push(m);
                self.masks.len() - 1
            }) as u32
        }).collect();
        self.more.0 += o.items.len();
        self.more.1 += o.paths.len();
        self.tails.push(Tail { paths: o.paths, items: o.items, clips, masks });
        self.clips.append(&mut o.clips);
        for (k, (bytes, lines)) in o.held.drain() {
            self.hold(k, bytes, lines);
        }
        self.due.append(&mut o.due);
        self.copies.append(&mut o.copies);
        self.under = self.under.take().or(o.under.take());
        self.cost += o.cost;
    }

    /// Put everything in one place.
    fn gather(&mut self) {
        self.items.reserve(self.more.0);
        self.more = (0, 0);
        for mut t in self.tails.drain(..) {
            if self.items.is_empty() && t.clips == 0 && t.masks.iter().zip(0..).all(|(a, b)| *a == b) {
                // As it is. What was there may have room for more.
                if self.items.capacity() <= t.items.capacity() && self.paths.is_empty() {
                    (self.items, self.paths) = (t.items, t.paths);
                    continue;
                }
            }
            let shift = self.paths.join(&t.paths);
            for mut it in t.items.drain(..) {
                if let What::Path(p, ..) | What::Stroke(p, ..) = &mut it.what {
                    shift(p);
                }
                if it.through.clip != NONE {
                    it.through.clip += t.clips;
                }
                if it.through.mask != NONE {
                    it.through.mask = t.masks[it.through.mask as usize];
                }
                self.items.push(it);
            }
        }
    }

    fn draw(&mut self, pix: &mut Pixmap) {
        let lines = self.lines();
        self.paint(pix, lines);
    }

    fn small(&self) -> bool {
        self.cost < 150_000
    }

    /// Make lines of all shapes.
    fn lines(&mut self) -> Vec<Vec<Line>> {
        self.gather();
        let small = self.small();
        let paths = &self.paths;
        let flatten = |(i, items): (usize, &mut [Item])| {
            let mut lines = Vec::new();
            for it in items {
                let shape = match &it.what {
                    What::Path(p, m, even_odd) => Shape::new(paths.part(p), m, it.r, *even_odd, &mut lines),
                    What::Stroke(p, pen, m) if p.len() >= super::pen::LONG => long_stroke(paths, p, pen, m, it.r, &mut lines),
                    What::Stroke(p, pen, m) => pen.outline_piece(paths, p).and_then(|u| Shape::new(u.segments(), m, it.r, false, &mut lines)),
                    _ => continue,
                };
                it.what = shape.map_or(What::Nothing, |s| What::Shape(s, i as u32));
            }
            lines
        };
        if small {
            self.items.chunks_mut(SHARE).enumerate().map(flatten).collect()
        } else {
            self.clips.par_iter().with_min_len(16).for_each(|c| c.prepare());
            let mut shares = Vec::new();
            let mut left = &mut self.items[..];
            while !left.is_empty() {
                let (mut n, mut cost) = (0, 0);
                while n < left.len().min(SHARE) && cost < SHARE_COST {
                    cost += match &left[n].what {
                        What::Path(p, ..) => 100 + p.len() * 20,
                        What::Stroke(p, ..) => 500 + p.len() * 250,
                        _ => 10,
                    };
                    n += 1;
                }
                let (share, rest) = left.split_at_mut(n);
                shares.push(share);
                left = rest;
            }
            shares.into_par_iter().with_max_len(1).enumerate().map(flatten).collect()
        }
    }

    /// Draw it, given its lines.
    fn paint(&mut self, pix: &mut Pixmap, lines: Vec<Vec<Line>>) {
        if !self.items.is_empty() || !self.clips.is_empty() {
            self.paint_items(pix, lines);
        }
        for c in self.copies.drain(..) {
            let mut b = super::pool::take(c.r.w as u32, c.r.h as u32).unwrap();
            let all = IRect { x: 0, y: 0, w: pix.width() as i32, h: pix.height() as i32 };
            let v = c.r.intersect(&all);
            let (bw, pw) = (c.r.w as usize * 4, all.w as usize * 4);
            if !v.is_empty() {
                let under = c.under.as_ref().map(|u| u.get().unwrap().data());
                let (from, n) = (v.x as usize * 4, v.w as usize * 4);
                let rows = b.data_mut().par_chunks_exact_mut(bw).skip((v.y - c.r.y) as usize).take(v.h as usize);
                rows.enumerate().with_min_len(64).for_each(|(y, d)| {
                    let d = &mut d[(v.x - c.r.x) as usize * 4..][..n];
                    let at = (v.y as usize + y) * pw + from;
                    match under {
                        Some(u) => {
                            d.copy_from_slice(&u[at..at + n]);
                            if !c.bare {
                                over(d, &pix.data()[at..at + n]);
                            }
                        }
                        None if c.bare => {}
                        None => d.copy_from_slice(&pix.data()[at..at + n]),
                    }
                });
            }
            c.to.set(b);
        }
    }

    fn paint_items(&mut self, pix: &mut Pixmap, lines: Vec<Vec<Line>>) {
        let small = self.small();
        let (w, h) = (pix.width() as usize, pix.height() as usize);
        let (items, masks, clips) = (&self.items, &self.masks, &self.clips);
        let under = self.under.as_ref().map(|u| u.get().unwrap().data());
        let steps = &Steps::new(clips);
        let all = Queue { items, lines: &lines, masks, steps, w, under };
        let last = clips.last().filter(|c| c.settles());
        let mut sheet = last.map(|_| Sheet::new((w as u32, h as u32)));
        let px = pix.data_mut();
        if small && last.is_none() {
            TOOLS.with_borrow_mut(|s| WALK.with_borrow_mut(|k| {
                // Only the rows that something is drawn in.
                let top = items.iter().map(|i| i.r.y as usize).min().unwrap_or(0);
                let end = items.iter().map(|i| (i.r.y + i.r.h) as usize).max().unwrap_or(0).min(h).max(top);
                let px = &mut px[top * w * 4..end * w * 4];
                k.begin(top, w, end - top);
                for it in items {
                    it.draw(s, k, &all, px, top, end);
                }
                k.fine.settle(px);
            }));
        } else {
            // What comes one after the other is often side by side, so that
            // most of it is in one band: those are cut into thinner ones.
            let mut many = vec![0; h.div_ceil(BAND)];
            if last.is_none() {
                items.iter().for_each(|it| many[it.r.y as usize / BAND] += 1);
            }
            let (mut tops, mut of) = (Vec::new(), vec![0; h]);
            for (b, n) in many.into_iter().enumerate() {
                let end = h.min((b + 1) * BAND);
                for top in (b * BAND..end).step_by(if n >= MANY { THIN } else { BAND }) {
                    of[top..end].fill(tops.len());
                    tops.push(top);
                }
            }
            let mut bands: Vec<Vec<u32>> = vec![Vec::new(); tops.len()];
            for (i, it) in items.iter().enumerate() {
                for b in &mut bands[of[it.r.y as usize]..=of[(it.r.y + it.r.h - 1) as usize]] {
                    b.push(i as u32);
                }
            }
            let draw = |top: usize, px: &mut [u8], list: &[u32], k: &mut Walk| {
                if list.is_empty() && last.is_none() {
                    return;
                }
                TOOLS.with_borrow_mut(|s| {
                    let rows = px.len() / (w * 4);
                    k.begin(top, w, rows);
                    let solid: usize = list.iter().map(|&i| &items[i as usize]).filter(|i| i.hides()).map(|i| i.r.w as usize * (i.r.h as usize).min(rows)).sum();
                    if solid > px.len() / 4 * 3 {
                        draw_visible(&all, list, s, k, px, top);
                    } else {
                        for &i in list {
                            items[i as usize].draw(s, k, &all, px, top, top + rows);
                        }
                    }
                    k.fine.settle(px);
                });
            };
            match (&mut sheet, last) {
                (Some(sheet), Some(last)) => px.par_chunks_mut(w * 4 * BAND).zip(&bands).zip(sheet.bands()).with_max_len(1).for_each(|((px, list), (b, part))| {
                    WALK.with_borrow_mut(|k| {
                        draw(b * BAND, px, list, k);
                        k.go(steps, clips.len() - 1);
                        k.write(part);
                    })
                }),
                _ => {
                    let (mut rest, mut parts) = (px, Vec::with_capacity(tops.len()));
                    for (b, &top) in tops.iter().enumerate() {
                        let end = tops.get(b + 1).map_or(h, |&t| t);
                        let (part, more) = rest.split_at_mut((end - top) * w * 4);
                        rest = more;
                        if !bands[b].is_empty() {
                            parts.push((top, part, &bands[b]));
                        }
                    }
                    parts.into_par_iter().with_max_len(1).for_each(|(top, px, list)| WALK.with_borrow_mut(|k| draw(top, px, list, k)))
                }
            }
        }
        if let (Some(s), Some(c)) = (sheet, last) {
            c.finish(s);
        }
        self.items.clear();
        self.paths.clear();
        self.masks.clear();
        self.clips.clear();
        self.pending = 0;
        self.held.clear();
        self.pixels = 0;
        self.cost = 0;
        self.under = None;
    }
}

/// What is waiting, and the width of the layer.
struct Queue<'a> {
    items: &'a [Item],
    lines: &'a [Vec<Line>],
    masks: &'a [Veil],
    steps: &'a Steps,
    w: usize,
    under: Option<&'a [u8]>,
}

/// Which pixels of a band are final, as what is on top of them is opaque.
struct Done {
    words: usize,
    bits: Vec<u64>,
    /// Pixels that are not.
    left: usize,
}

impl Done {
    /// The words that hold x0..x1 of a row, and which of their bits do.
    fn masks(&self, y: usize, x0: usize, x1: usize) -> impl Iterator<Item = (usize, u64)> + use<> {
        let (a, b, at) = (x0 / 64, (x1 - 1) / 64, y * self.words);
        (a..=b).map(move |i| {
            let lo = if i == a { !0 << (x0 % 64) } else { !0 };
            let hi = if i == b { !0 >> (63 - (x1 - 1) % 64) } else { !0 };
            (at + i, lo & hi)
        })
    }

    fn has(&self, y: usize, x0: usize, x1: usize) -> bool {
        self.masks(y, x0, x1).all(|(i, m)| self.bits[i] & m == m)
    }

    fn add(&mut self, y: usize, x0: usize, x1: usize) {
        for (i, m) in self.masks(y, x0, x1) {
            self.left -= (m & !self.bits[i]).count_ones() as usize;
            self.bits[i] |= m;
        }
    }
}

/// Draw a band in which shapes pile up: go through them from the top one
/// down, and leave out what is hidden. The pixels are the same.
fn draw_visible(q: &Queue, list: &[u32], s: &mut Scratch, k: &mut Walk, px: &mut [u8], top: usize) {
    let (items, lines, w) = (q.items, q.lines, q.w);
    let rows = px.len() / (w * 4);
    let words = w.div_ceil(64);
    let mut done = Done { words, bits: vec![0; words * rows], left: w * rows };
    // Coverage of the solid shapes that show, in pieces: first pixel, length,
    // and either one value or where its values start in `cells`.
    let mut spans: Vec<(u32, u32, Result<u8, u32>)> = Vec::new();
    let mut cells: Vec<u8> = Vec::new();
    // What to draw, the top one first; solid shapes with their pieces.
    let mut show: Vec<(u32, std::ops::Range<usize>)> = Vec::new();
    for &i in list.iter().rev() {
        if done.left == 0 {
            break;
        }
        let it = &items[i as usize];
        let r = it.r;
        let (x0, x1) = (r.x as usize, (r.x + r.w) as usize);
        let (ya, yb) = ((r.y as usize).max(top), ((r.y + r.h) as usize).min(top + rows));
        if (ya..yb).all(|y| done.has(y - top, x0, x1)) {
            continue;
        }
        let from = spans.len();
        if let (true, What::Shape(shape, g)) = (it.hides(), &it.what) {
            shape.draw(s, &lines[*g as usize], ya - r.y as usize..yb - r.y as usize, &mut |x, y, n, cov: Cov| {
                let (x, y) = (x0 + x, r.y as usize + y - top);
                if done.has(y, x, x + n) {
                    return;
                }
                let k = match cov {
                    Cov::Run(_, k) => {
                        if k == 255 {
                            done.add(y, x, x + n);
                        }
                        Ok(k)
                    }
                    Cov::Cells(c) => {
                        cells.extend_from_slice(c);
                        for (j, _) in c.as_chunks::<8>().0.iter().enumerate().filter(|(_, c)| **c == [255; 8]) {
                            done.add(y, x + j * 8, x + j * 8 + 8);
                        }
                        Err((cells.len() - n) as u32)
                    }
                };
                spans.push(((y * w + x) as u32, n as u32, k));
            });
            if spans.len() == from {
                continue;
            }
        }
        show.push((i, from..spans.len()));
    }
    for (i, r) in show.into_iter().rev() {
        let it = &items[i as usize];
        if !it.hides() {
            it.draw(s, k, q, px, top, top + rows);
            continue;
        }
        for &(o, n, c) in &spans[r] {
            let (o, n) = (o as usize, n as usize);
            let cov = match c {
                Ok(k) => Cov::Run(n, k),
                Err(at) => Cov::Cells(&cells[at as usize..at as usize + n]),
            };
            k.fine.paint(it.solid().unwrap(), px, o / w, o % w, n, cov);
        }
    }
}

impl Item {
    fn solid(&self) -> Option<&SolidBlend> {
        match &self.ink {
            Paint::Solid(b) => Some(b),
            _ => None,
        }
    }

    /// Whether nothing shows through where it covers a pixel in full.
    fn hides(&self) -> bool {
        self.through == Within::ALL && matches!(self.what, What::Shape(..)) && self.solid().is_some_and(|b| b.opaque())
    }

    /// Draw the rows top..bottom of the layer; `px` starts at `top`, and `k`
    /// looks after clips in these rows.
    fn draw(&self, s: &mut Scratch, k: &mut Walk, q: &Queue, px: &mut [u8], top: usize, bottom: usize) {
        match &self.ink {
            Paint::Solid(b) => self.draw_in(|_, _, _| *b, s, k, q, px, top, bottom),
            Paint::Pixels(p) => {
                let (all, w) = (p.px.rgba().as_chunks::<4>().0, p.rect.w as usize);
                let ink = |x: usize, y: usize, n: usize| {
                    let o = (y - p.rect.y as usize) * w + x - p.rect.x as usize;
                    Colors { px: &all[o..o + n], alpha: p.alpha }
                };
                self.draw_in(ink, s, k, q, px, top, bottom)
            }
            Paint::Image(i) => self.draw_in(|x, y, _| Samples::new(i, x, y), s, k, q, px, top, bottom),
            Paint::Later(i, at) => {
                if let Some(i) = i.get().map(|i| at.image(i)) {
                    self.draw_in(|x, y, _| Samples::new(&i, x, y), s, k, q, px, top, bottom)
                }
            }
            Paint::Tile(tp) => self.draw_in(|x, y, _| Tiled::new(tp, x, y), s, k, q, px, top, bottom),
        }
    }

    /// `ink` is for `n` pixels from x, y on.
    #[allow(clippy::too_many_arguments)]
    fn draw_in<I: Ink>(&self, ink: impl Fn(usize, usize, usize) -> I, s: &mut Scratch, k: &mut Walk, q: &Queue, px: &mut [u8], top: usize, bottom: usize) {
        let r = self.r;
        let (ya, yb) = ((r.y as usize).max(top), ((r.y + r.h) as usize).min(bottom));
        if ya >= yb {
            return;
        }
        let (clip, blend) = (self.through.clip != NONE, self.through.blend);
        if clip {
            k.go(q.steps, self.through.clip as usize);
        }
        // All there is to see of it is the clip.
        let all = match &self.what {
            What::Rect => true,
            What::Shape(shape, _) => shape.full,
            _ => false,
        };
        let solid = self.solid().filter(|b| b.opaque() && all && clip && blend == BlendMode::SourceOver && self.through.mask == NONE);
        let mut ya = ya;
        if let Some(b) = solid {
            while ya < yb && k.flood(b.at(0), px, r.x as usize, (r.x + r.w) as usize, ya) {
                ya += 1;
            }
        }
        let mut fine = std::mem::take(&mut k.fine);
        let mut seen = std::mem::take(&mut k.seen);
        let mask = (self.through.mask != NONE).then(|| &q.masks[self.through.mask as usize]);
        let under = q.under.filter(|_| self.through.under);
        // Coverage of some pixels of a row, given their place in the layer.
        let mut put = |x: usize, y: usize, n: usize, cov: Cov| {
            let ink = ink(x, y, n);
            let cov = match mask {
                None => cov,
                Some(m) => match cov {
                    Cov::Run(_, 255) => match m.slice(x, y, n) {
                        Some(sl) => Cov::Cells(sl),
                        None => {
                            seen.clear();
                            seen.resize(n, 255);
                            m.cut(x, y, &mut seen);
                            Cov::Cells(&seen)
                        }
                    },
                    Cov::Run(_, k) => {
                        seen.clear();
                        seen.resize(n, k);
                        m.cut(x, y, &mut seen);
                        Cov::Cells(&seen)
                    }
                    Cov::Cells(c) => {
                        seen.clear();
                        seen.extend_from_slice(&c[..n]);
                        m.cut(x, y, &mut seen);
                        Cov::Cells(&seen)
                    }
                },
            };
            if blend != BlendMode::SourceOver {
                let under = |x: usize, n: usize| under.map(|u| &u[(y * q.w + x) * 4..][..n * 4]);
                if !clip {
                    return fine.mix(blend, &ink, px, y - top, x, n, cov, None, under(x, n));
                }
                return k.inside(x, y, n, |a, b, m| {
                    let cov = match cov {
                        Cov::Run(_, k) => Cov::Run(b - a, k),
                        Cov::Cells(c) => Cov::Cells(&c[a - x..b - x]),
                    };
                    fine.mix(blend, &ink.from(a - x), px, y - top, a, b - a, cov, m.map(|m| m.0), under(a, b - a))
                });
            }
            if !clip {
                return fine.paint(&ink, px, y - top, x, n, cov);
            }
            k.inside(x, y, n, |a, b, m| {
                let cov = match cov {
                    Cov::Run(_, k) => Cov::Run(b - a, k),
                    Cov::Cells(c) => Cov::Cells(&c[a - x..b - x]),
                };
                match m {
                    None => fine.paint(&ink.from(a - x), px, y - top, a, b - a, cov),
                    Some(m) => fine.paint_edge(&ink.from(a - x), px, y - top, a, b - a, cov, m),
                }
            });
        };
        let (x0, n) = (r.x as usize, r.w as usize);
        match &self.what {
            What::Path(..) | What::Stroke(..) | What::Nothing => {}
            What::Rect => (ya..yb).for_each(|y| put(x0, y, n, Cov::Run(n, 255))),
            What::Shape(shape, _) if shape.full => (ya..yb).for_each(|y| put(x0, y, n, Cov::Run(n, 255))),
            What::Shape(shape, g) => {
                let ry = r.y as usize;
                shape.draw(s, &q.lines[*g as usize], ya - ry..yb - ry, &mut |x, y, n, cov: Cov| put(x0 + x, ry + y, n, cov));
            }
            What::Glyph(g) => {
                for y in ya..yb {
                    let c = (y as i32 - self.origin.1) as usize * g.w as usize + (r.x - self.origin.0) as usize;
                    put(x0, y, n, Cov::Cells(&g.cov[c..c + n]));
                }
            }
        }
        k.fine = fine;
        k.seen = seen;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is hidden is left out, and nobody can tell.
    #[test]
    fn piles_look_the_same_as_drawn_one_by_one() {
        let mut seed = 5u64;
        let mut rnd = |a: f64, b: f64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            a + (b - a) * (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let (w, h) = (203, 150);
        let new = || Surface::new(Pixmap::new(w, h).unwrap());
        let (mut all, mut each) = (new(), new());
        for i in 0..3000 {
            let mut p = UPath::default();
            p.move_to(rnd(-50.0, 250.0), rnd(-50.0, 200.0));
            for _ in 0..2 + i % 3 {
                p.line_to(rnd(-50.0, 250.0), rnd(-50.0, 200.0));
            }
            p.close();
            let r = IRect { x: rnd(0.0, 100.0) as i32, y: rnd(0.0, 70.0) as i32, w: rnd(1.0, 103.0) as i32, h: rnd(1.0, 80.0) as i32 };
            let m = Matrix::translate(-r.x as f64 * 0.0, 0.0);
            let b = SolidBlend::new([rnd(0.0, 1.0) as f32, rnd(0.0, 1.0) as f32, 0.3], if i % 4 == 0 { 0.5 } else { 1.0 });
            all.fill(&p, &m, r, i % 5 == 0, Paint::Solid(b), Through::default());
            each.fill(&p, &m, r, i % 5 == 0, Paint::Solid(b), Through::default());
            each.px();
        }
        assert!(all.waiting.cost > 150_000, "drawn in bands");
        assert!(all.px().data() == each.px().data());
    }
}
