//! Clip paths. Each is a step from the clip before it; a band of rows works
//! out where it is by taking the steps that lead there, and each of them
//! costs its outline. Whole masks are only made for what can't do with that.
//!
//! Of every pixel on an edge there is its exact area, and which of 16 samples
//! are inside. Area alone can't tell edges that coincide from edges that
//! leave nothing between them; samples can.

use super::canvas::IRect;
use super::fill::{scale, Cov, Crossings, Ink, Line, Scratch, Shape, Wide, SX};
use super::path::UPath;
use crate::geom::Matrix;
use crate::simd::{bits16, mask16, F16, M16};
use rayon::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tiny_skia::{BlendMode, Mask};

pub struct Clip {
    /// Nothing is inside beyond this; in pixels of the layer.
    rect: IRect,
    size: (u32, u32),
    /// The clip it cuts further. Gone once this one is worked out.
    parent: Mutex<Option<Arc<Clip>>>,
    /// None: all of `rect`.
    path: Option<(UPath, Matrix, bool)>,
    /// Soft edges.
    soft: bool,
    shape: OnceLock<(Option<Shape>, Vec<Line>)>,
    /// Steps since something that is worked out.
    pub steps: u32,
    /// About how many lines its path has, and all of these steps.
    pub lines: usize,
    pub chain: usize,
    /// Something may go on from here again.
    fork: AtomicBool,
    /// It is going to be worked out for the whole layer.
    settled: AtomicBool,
    whole: OnceLock<Whole>,
}

/// A clip worked out for the whole layer.
struct Whole {
    mask: Arc<Mask>,
    samples: Vec<u16>,
    /// Where each row begins and ends, for bands that have that.
    ends: Vec<[Wide; 2]>,
    spans: Vec<bool>,
}

impl Drop for Clip {
    fn drop(&mut self) {
        // One after the other: chains can be longer than the stack is deep.
        let mut next = self.parent.get_mut().unwrap().take();
        while let Some(mut c) = next.and_then(|c| Arc::try_unwrap(c).ok()) {
            next = c.parent.get_mut().unwrap().take();
        }
    }
}

impl Clip {
    fn new(rect: IRect, size: (u32, u32)) -> Clip {
        Clip { rect, size, parent: Mutex::new(None), path: None, soft: true, shape: OnceLock::new(), steps: 0, lines: 0, chain: 0, fork: AtomicBool::new(false), settled: AtomicBool::new(false), whole: OnceLock::new() }
    }

    /// All of `rect`, in a layer of `size`.
    pub fn rect(rect: IRect, size: (u32, u32)) -> Arc<Clip> {
        Arc::new(Self::new(rect, size))
    }

    /// The part of `self` inside `path`, which lies within `rect`.
    pub fn cut(self: &Arc<Clip>, path: UPath, m: Matrix, even_odd: bool, soft: bool, rect: IRect) -> Arc<Clip> {
        let (steps, chain) = if self.settled.load(Ordering::Relaxed) { (1, 0) } else { (self.steps + 1, self.chain) };
        let lines = path.len() * 8;
        let mut c = Self::new(rect.intersect(&self.rect), self.size);
        c.parent = Mutex::new(Some(self.clone()));
        c.path = Some((path, m, even_odd));
        (c.soft, c.steps, c.lines, c.chain) = (soft, steps, lines, chain + lines);
        Arc::new(c)
    }

    /// Whether it was cut with that.
    pub fn cut_with(&self, path: &UPath, m: &Matrix, even_odd: bool, soft: bool) -> bool {
        self.soft == soft && self.path.as_ref().is_some_and(|(p, n, e)| *e == even_odd && n == m && p.same(path))
    }

    /// Something may draw with this clip again after others cut it.
    pub fn keep(&self) {
        self.fork.store(true, Ordering::Relaxed);
    }

    fn shape(&self) -> &(Option<Shape>, Vec<Line>) {
        self.shape.get_or_init(|| {
            let mut lines = Vec::new();
            let (p, m, eo) = self.path.as_ref().unwrap();
            (Shape::new(p.segments(), m, self.rect, *eo, &mut lines), lines)
        })
    }

    /// Make its lines now: bands that all come to it at the same time would
    /// wait for the one that does.
    pub fn prepare(&self) {
        if self.path.is_some() && !self.is_whole() {
            self.shape();
        }
    }

    /// It took much to get here.
    pub fn far(&self) -> bool {
        self.steps > MAX_STEPS || self.chain > MAX_CHAIN
    }

    /// Have it worked out for the whole layer if there is much before it, so
    /// that others can start from there: chains must not grow for ever.
    /// Only for what it takes to draw, if not for `steps` too.
    pub fn settle(&self, steps: bool) {
        if self.chain > MAX_CHAIN || steps && self.steps > MAX_STEPS {
            self.settled.store(true, Ordering::Relaxed);
        }
    }

    /// Whether that is to be done now.
    pub fn settles(&self) -> bool {
        self.settled.load(Ordering::Relaxed) && !self.is_whole()
    }

    /// Coverage of the whole layer.
    pub fn mask(self: &Arc<Clip>) -> Arc<Mask> {
        self.work_out().mask.clone()
    }

    fn work_out(self: &Arc<Clip>) -> &Whole {
        if let Some(w) = self.whole.get() {
            return w;
        }
        let mut out = Sheet::new(self.size);
        let steps = Steps::new(std::slice::from_ref(self));
        out.bands().for_each(|(b, part)| {
            WALK.with_borrow_mut(|w| {
                w.begin(b * BAND, self.size.0 as usize, part.ends.len());
                w.go(&steps, 0);
                w.write(part);
            })
        });
        self.finish(out);
        self.whole.get().unwrap()
    }

    /// Keep the whole, and let go of how it came to be.
    pub fn finish(&self, s: Sheet) {
        let _ = self.whole.set(Whole { mask: mask(s.cov, self.size), samples: s.samples, ends: s.ends, spans: s.spans });
        let before = self.parent.lock().unwrap().take();
        drop(before);
    }

    pub fn is_whole(&self) -> bool {
        self.whole.get().is_some()
    }
}

fn mask(cov: Vec<u8>, size: (u32, u32)) -> Arc<Mask> {
    Arc::new(Mask::from_vec(cov, tiny_skia::IntSize::from_wh(size.0, size.1).unwrap()).unwrap())
}

const BAND: usize = 32;

/// Clips to draw with, and all on the way there: worked out once, for bands
/// to go through at the same time without asking each other.
#[derive(Default)]
pub struct Steps {
    all: Vec<Step>,
    /// Which step each clip is.
    of: Vec<u32>,
}

struct Step {
    clip: Arc<Clip>,
    /// The one it cuts, if it isn't whole.
    from: u32,
    fork: bool,
    whole: bool,
}

const NONE: u32 = u32::MAX;

impl Steps {
    pub fn new(clips: &[Arc<Clip>]) -> Steps {
        let mut s = Steps { all: Vec::with_capacity(clips.len() + 1), of: Vec::with_capacity(clips.len()) };
        let mut known: HashMap<*const Clip, u32> = HashMap::new();
        let mut way: Vec<Arc<Clip>> = Vec::new();
        for c in clips {
            let mut c = c.clone();
            let mut from = loop {
                let p = Arc::as_ptr(&c);
                // Most often it goes on from the last one.
                if s.all.last().is_some_and(|l| Arc::as_ptr(&l.clip) == p) {
                    break s.all.len() as u32 - 1;
                }
                if let Some(&i) = known.get(&p) {
                    break i;
                }
                let before = if c.is_whole() { None } else { c.parent.lock().unwrap().clone() };
                // It may have become whole just now.
                let Some(before) = before else {
                    way.push(c);
                    break NONE;
                };
                way.push(std::mem::replace(&mut c, before));
            };
            for clip in way.drain(..).rev() {
                let (fork, whole) = (clip.fork.load(Ordering::Relaxed), clip.is_whole() && from == NONE);
                known.insert(Arc::as_ptr(&clip), s.all.len() as u32);
                s.all.push(Step { clip, from, fork, whole });
                from = s.all.len() as u32 - 1;
            }
            s.of.push(from);
        }
        s
    }
}
/// Steps, and lines of all of them, between clips that are kept whole.
const MAX_STEPS: u32 = 64;
pub const MAX_CHAIN: usize = 1 << 18;

/// Room for a whole layer.
pub struct Sheet {
    w: usize,
    cov: Vec<u8>,
    samples: Vec<u16>,
    ends: Vec<[Wide; 2]>,
    spans: Vec<bool>,
}

pub struct Part<'a> {
    cov: &'a mut [u8],
    samples: &'a mut [u16],
    ends: &'a mut [[Wide; 2]],
    spans: &'a mut bool,
}

impl Sheet {
    pub fn new(size: (u32, u32)) -> Sheet {
        let n = size.0 as usize * size.1 as usize;
        let h = size.1 as usize;
        Sheet { w: size.0 as usize, cov: vec![0; n], samples: vec![0; n], ends: vec![NOWHERE; h], spans: vec![false; h.div_ceil(BAND)] }
    }
    /// For each `BAND` of rows.
    pub fn bands(&mut self) -> impl IndexedParallelIterator<Item = (usize, Part<'_>)> {
        let n = self.w * BAND;
        let parts = self.cov.par_chunks_mut(n).zip(self.samples.par_chunks_mut(n)).zip(self.ends.par_chunks_mut(BAND)).zip(&mut self.spans);
        parts.map(|(((cov, samples), ends), spans)| Part { cov, samples, ends, spans }).enumerate()
    }
}

/// How much of the pixels of a band is inside.
#[derive(Default)]
struct State {
    cov: Vec<u8>,
    samples: Vec<u16>,
    /// Of each row, the pixels that may be inside: others were not written.
    reach: Vec<(u32, u32)>,
    /// And some that are, completely.
    core: Vec<(u32, u32)>,
    /// Most shapes are entered and left once along any line. As long as all
    /// are, this is where each of the 16 sample lines of a row begins and
    /// ends, and coverage is only made of it at the edges of rows that
    /// something is drawn in, once.
    spans: bool,
    ends: Vec<[Wide; 2]>,
    made: Vec<bool>,
}

/// The first pixel of each line whose sample is at or right of `x`. Where an
/// edge goes through a pixel there is a sample on either side of it: if it
/// has none, the nearest counts. Unless so little is there that it makes no
/// difference to [`area`].
#[inline(always)]
fn firsts(x: F16) -> F16 {
    let v = F16::splat;
    let at = (x - F16::load(&SX)).ceil();
    let (lo, hi) = (x.least(), x.most());
    let one = |m: M16, to: f32, at: F16| {
        let m = bits16(m);
        F16::pick(mask16(m & m.wrapping_neg()), v(to), at)
    };
    const LITTLE: f32 = 8.0 / 255.0;
    let (a, b) = (lo.floor(), hi.ceil());
    let at = if a < at.least() && (v(a + 1.0) - x).max(v(0.0)).sum() >= LITTLE { one(x.same(v(lo)), a, at) } else { at };
    if b > at.most() && (x - v(b - 1.0)).max(v(0.0)).sum() >= LITTLE { one(x.same(v(hi)), b, at) } else { at }
}

/// How much of pixel `x` lies between, of 255.
#[inline(always)]
fn area(x: u32, l: F16, r: F16) -> u8 {
    let v = F16::splat;
    let p = v(x as f32);
    let a = (r.min(p + v(1.0)) - l.max(p)).max(v(0.0)).sum();
    (a * (255.0 / 16.0) + 0.5) as u8
}

const NOWHERE: [Wide; 2] = [Wide([f32::INFINITY; 16]), Wide([f32::NEG_INFINITY; 16])];

impl State {
    /// Cut row `y` down to what lies between `a` and `b`.
    #[inline(always)]
    fn limit(&mut self, y: usize, a: F16, b: F16) {
        let v = F16::splat;
        let [l, r] = &mut self.ends[y];
        let (a, b) = (F16::load(&l.0).max(a), F16::load(&r.0).min(b));
        let some = a.lt(b);
        let (a, b) = (F16::pick(some, a, v(f32::INFINITY)), F16::pick(some, b, v(f32::NEG_INFINITY)));
        a.store(&mut l.0);
        b.store(&mut r.0);
        self.made[y] = false;
        let (from, to) = (a.least(), b.most());
        if from >= to {
            return self.nothing(y);
        }
        self.reach[y] = (from as u32, to.ceil() as u32);
        let (from, to) = (a.most(), b.least());
        self.core[y] = if from.ceil() < to.floor() { (from.ceil() as u32, to as u32) } else { (0, 0) };
    }

    fn nothing(&mut self, y: usize) {
        (self.reach[y], self.core[y]) = ((0, 0), (0, 0));
        if self.spans {
            (self.ends[y], self.made[y]) = (NOWHERE, true);
        }
    }

    /// Coverage and samples of the edges of row `y`.
    fn make(&mut self, y: usize, w: usize) {
        let v = F16::splat;
        self.made[y] = true;
        let (l, r) = (F16::load(&self.ends[y][0].0), F16::load(&self.ends[y][1].0));
        let ((a, b), (c, d)) = (self.reach[y], self.core[y]);
        let (c, d) = if c < d { (c, d) } else { (b, b) };
        let (from, to) = (firsts(l), firsts(r));
        for x in (a..c).chain(d..b) {
            let (i, at) = (y * w + x as usize, v(x as f32));
            self.cov[i] = area(x, l, r);
            self.samples[i] = bits16(from.le(at) & at.lt(to));
        }
    }

    /// Go on with coverage and samples of all pixels.
    fn give_up_spans(&mut self, w: usize) {
        self.fill(w);
        self.spans = false;
    }

    /// Coverage and samples of all pixels.
    fn fill(&mut self, w: usize) {
        if !self.spans {
            return;
        }
        for y in 0..self.reach.len() {
            if !self.made[y] {
                self.make(y, w);
            }
            let (a, b) = self.core[y];
            self.cov[y * w + a as usize..y * w + b as usize].fill(255);
            self.samples[y * w + a as usize..y * w + b as usize].fill(!0);
        }
    }
}

/// Goes from clip to clip within a band of rows.
#[derive(Default)]
pub struct Walk {
    top: usize,
    w: usize,
    rows: usize,
    /// Where it is, under it clips to come back to; as steps.
    stack: Vec<(u32, State)>,
    way: Vec<u32>,
    spare: Vec<State>,
    scratch: Scratch,
    new: Vec<u8>,
    new_samples: Vec<u16>,
    edges: Vec<(u32, u32, u32)>,
    crossings: Crossings,
    pub fine: Fine,
    pub seen: Vec<u8>,
}

thread_local! {
    pub static WALK: RefCell<Walk> = RefCell::default();
}

impl Walk {
    pub fn begin(&mut self, top: usize, w: usize, rows: usize) {
        (self.top, self.w, self.rows) = (top, w, rows);
        self.spare.extend(self.stack.drain(..).map(|s| s.1));
        let n = w * rows;
        self.fine.begin(w, rows);
        if self.new.len() < n {
            self.new.resize(n, 0);
            self.new_samples.resize(n, 0);
        }
    }

    fn state(&mut self) -> State {
        let n = self.w * self.rows;
        let mut s = self.spare.pop().unwrap_or_default();
        if s.cov.len() < n {
            s.cov.resize(n, 0);
            s.samples.resize(n, 0);
        }
        for v in [&mut s.reach, &mut s.core] {
            v.clear();
            v.resize(self.rows, (0, 0));
        }
        s.spans = false;
        s.ends.resize(self.rows, NOWHERE);
        s.made.resize(self.rows, false);
        s
    }

    /// Rows of the band within `r`.
    fn within(&self, r: &IRect) -> std::ops::Range<usize> {
        let (a, b) = ((r.y.max(0) as usize).max(self.top), ((r.y + r.h).max(0) as usize).min(self.top + self.rows));
        if r.w <= 0 || a >= b {
            return 0..0;
        }
        a - self.top..b - self.top
    }

    /// Get to clip `to` of those the steps were made for.
    pub fn go(&mut self, steps: &Steps, to: usize) {
        let to = steps.of[to];
        if self.stack.last().is_some_and(|x| x.0 == to) {
            return;
        }
        // Back to something known, then forward.
        let mut way = std::mem::take(&mut self.way);
        way.clear();
        let mut i = to;
        let known = loop {
            if let Some(k) = self.stack.iter().rposition(|x| x.0 == i) {
                break Some(k);
            }
            let from = steps.all[i as usize].from;
            if from == NONE {
                break None;
            }
            way.push(std::mem::replace(&mut i, from));
        };
        let first = &steps.all[i as usize];
        let c = &first.clip;
        match known {
            Some(i) => self.spare.extend(self.stack.drain(i + 1..).map(|s| s.1)),
            None => {
                self.spare.extend(self.stack.drain(..).map(|s| s.1));
                // Only as much of it as the next step leaves.
                let r = way.last().map_or(c.rect, |&n| steps.all[n as usize].clip.rect);
                let fork = way.is_empty();
                let mut s = self.state();
                let whole = c.whole.get().filter(|_| first.whole);
                // Bands are the same everywhere but in tests.
                let aligned = self.top % BAND == 0 && self.rows <= BAND;
                s.spans = whole.is_none_or(|w| aligned && w.spans[self.top / BAND]);
                if s.spans {
                    (0..self.rows).for_each(|y| s.nothing(y));
                }
                for y in self.within(&r) {
                    let (a, b) = (r.x.max(0) as usize, ((r.x + r.w) as usize).min(self.w));
                    if a >= b {
                        break;
                    }
                    let (i, at) = (y * self.w, (y + self.top) * self.w);
                    match whole {
                        Some(w) if s.spans => {
                            s.ends[y] = w.ends[self.top + y];
                            s.limit(y, F16::splat(a as f32), F16::splat(b as f32));
                            continue;
                        }
                        Some(w) => {
                            s.cov[i + a..i + b].copy_from_slice(&w.mask.data()[at + a..at + b]);
                            s.samples[i + a..i + b].copy_from_slice(&w.samples[at + a..at + b]);
                            let (f, t) = full_run(&s.cov[i + a..i + b]);
                            s.core[y] = ((a + f) as u32, (a + t) as u32);
                        }
                        None => {
                            s.ends[y] = [Wide([a as f32; 16]), Wide([b as f32; 16])];
                            s.core[y] = (a as u32, b as u32);
                        }
                    }
                    s.reach[y] = (a as u32, b as u32);
                }
                // Cut down, it is not `c` any more.
                self.stack.push((if fork { i } else { NONE }, s));
            }
        }
        for &i in way.iter().rev() {
            let step = &steps.all[i as usize];
            let c = &*step.clip;
            let from_kept = self.stack.last().unwrap().0 != NONE && steps.all[step.from as usize].fork;
            if from_kept {
                // Come back to that: go on with a copy.
                let mut s = self.state();
                let old = &self.stack.last().unwrap().1;
                s.spans = old.spans;
                if s.spans {
                    // All of it is cheap enough.
                    s.ends.copy_from_slice(&old.ends);
                    s.reach.copy_from_slice(&old.reach);
                    s.core.copy_from_slice(&old.core);
                    s.made.fill(false);
                }
                for y in self.within(&c.rect).filter(|_| !old.spans) {
                    let cut = |v: (u32, u32)| {
                        let (a, b) = (v.0.max(c.rect.x.max(0) as u32), v.1.min((c.rect.x + c.rect.w).max(0) as u32));
                        if a < b {
                            (a, b)
                        } else {
                            (0, 0)
                        }
                    };
                    (s.reach[y], s.core[y]) = (cut(old.reach[y]), cut(old.core[y]));
                    let (a, b) = (y * self.w + s.reach[y].0 as usize, y * self.w + s.reach[y].1 as usize);
                    s.cov[a..b].copy_from_slice(&old.cov[a..b]);
                    s.samples[a..b].copy_from_slice(&old.samples[a..b]);
                }
                self.stack.push((NONE, s));
            }
            self.cut(c);
            self.stack.last_mut().unwrap().0 = i;
        }
        self.way = way;
    }

    /// Take away what is outside of `c`.
    fn cut(&mut self, c: &Clip) {
        let (w, r) = (self.w, c.rect);
        let s = &mut self.stack.last_mut().unwrap().1;
        let (shape, lines) = c.shape();
        if s.spans && c.soft {
            let Some(shape) = shape else {
                return (0..self.rows).for_each(|y| s.nothing(y));
            };
            let rows = (r.y.max(0) as usize).max(self.top)..((r.y + r.h).max(0) as usize).min(self.top + self.rows);
            if rows.is_empty() {
                return (0..self.rows).for_each(|y| s.nothing(y));
            }
            if shape.cross(lines, rows.start - r.y as usize..rows.end - r.y as usize, &mut self.crossings) {
                let v = F16::splat;
                let (left, right) = (v(r.x as f32), v((r.x + r.w) as f32));
                for y in 0..self.rows {
                    if !rows.contains(&(y + self.top)) {
                        s.nothing(y);
                        continue;
                    }
                    if s.reach[y].0 >= s.reach[y].1 {
                        continue;
                    }
                    let k = y + self.top - rows.start;
                    let Crossings { x: [down, up], seen: [m, n] } = &self.crossings;
                    let (m, n) = (m[k], n[k]);
                    let (d, u) = (F16::load(&down[k].0), F16::load(&up[k].0));
                    // What lies to the right is not there: if there is only
                    // one, all is inside from there on.
                    let (a, b) = if m & n == 0xffff {
                        (d.min(u), d.max(u))
                    } else {
                        let has = |m: u16, x: F16, or: f32| F16::pick(mask16(m), x, v(or));
                        let a = has(m, d, f32::INFINITY).min(has(n, u, f32::INFINITY));
                        (a, has(m & n, d.max(u), f32::INFINITY))
                    };
                    s.limit(y, a + left, (b + left).min(right));
                }
                return;
            }
        }
        s.give_up_spans(w);
        let rows = {
            let (a, b) = ((r.y.max(0) as usize).max(self.top), ((r.y + r.h).max(0) as usize).min(self.top + self.rows));
            a.min(b)..b
        };
        let inside = s.reach.iter().enumerate().filter(|(_, r)| r.0 < r.1).map(|(y, _)| y);
        let (first, last) = (inside.clone().next(), inside.last());
        let (Some(shape), Some(first), Some(last)) = (shape, first, last) else {
            s.reach.fill((0, 0));
            s.core.fill((0, 0));
            return;
        };
        // Rows in which there is anything to cut.
        let rows = rows.start.max(self.top + first)..rows.end.min(self.top + last + 1);
        if rows.is_empty() {
            s.reach.fill((0, 0));
            s.core.fill((0, 0));
            return;
        }
        let local = rows.start - r.y as usize..rows.end - r.y as usize;
        let (x0, y0) = (r.x as usize, r.y as usize);
        self.edges.clear();
        let (new, edges, soft) = (&mut self.new, &mut self.edges, c.soft);
        // The row being cut: where it was looked at up to, and where it
        // begins and has its longest full run.
        let mut y = usize::MAX;
        let (mut at, mut lo, mut full) = (0usize, usize::MAX, (0usize, 0usize));
        let mut done = 0;
        let top = self.top;
        let end = |s: &mut State, y: usize, at: usize, lo: usize, full: (usize, usize)| {
            let (r, c) = (&mut s.reach[y], &mut s.core[y]);
            *r = if lo < at { (r.0.max(lo as u32), r.1.min(at as u32)) } else { (0, 0) };
            *c = (c.0.max(full.0 as u32), c.1.min(full.1 as u32));
            for v in [r, c] {
                if v.0 >= v.1 {
                    *v = (0, 0);
                }
            }
        };
        shape.draw(&mut self.scratch, lines, local.clone(), &mut |x, row, n, cov: Cov| {
            let (x, row) = (x0 + x, y0 + row - top);
            if row != y {
                if y != usize::MAX {
                    end(s, y, at, lo, full);
                    done = y + 1;
                }
                for k in done..row {
                    (s.reach[k], s.core[k]) = ((0, 0), (0, 0));
                }
                (y, at, lo, full) = (row, x, x, (0, 0));
                done = row;
            }
            if x > at {
                // A hole.
                let (a, b) = (at.max(s.reach[y].0 as usize), x.min(s.reach[y].1 as usize));
                if a < b {
                    s.cov[y * w + a..y * w + b].fill(0);
                    s.samples[y * w + a..y * w + b].fill(0);
                }
            }
            at = x + n;
            match cov {
                Cov::Run(_, 255) => {
                    if n > full.1 - full.0 {
                        full = (x, x + n);
                    }
                    return;
                }
                Cov::Run(_, k) => new[y * w + x..y * w + x + n].fill(k),
                Cov::Cells(c) => new[y * w + x..y * w + x + n].copy_from_slice(c),
            }
            let (a, b) = (x.max(s.reach[y].0 as usize), (x + n).min(s.reach[y].1 as usize));
            if a < b {
                edges.push((y as u32, a as u32, b as u32));
            }
        });
        if y != usize::MAX {
            end(s, y, at, lo, full);
            done = y + 1;
        }
        for k in done..self.rows {
            (s.reach[k], s.core[k]) = ((0, 0), (0, 0));
        }
        if edges.is_empty() {
            return;
        }
        if !soft {
            for &(y, a, b) in edges.iter() {
                for i in y as usize * w + a as usize..y as usize * w + b as usize {
                    if new[i] < 128 {
                        (s.cov[i], s.samples[i]) = (0, 0);
                    }
                }
            }
            return;
        }
        let ns = &mut self.new_samples;
        let (ya, yb) = (edges[0].0 as usize + top - y0, edges.last().unwrap().0 as usize + top - y0 + 1);
        for &(y, a, b) in edges.iter() {
            ns[y as usize * w + a as usize..y as usize * w + b as usize].fill(0);
        }
        shape.samples(&mut self.scratch, lines, ya..yb, &mut |x, row, m| {
            let i = (y0 + row - top) * w + x0 + x;
            match m {
                Ok(m) => ns[i..i + m.len()].copy_from_slice(m),
                Err((n, m)) => ns[i..i + n].fill(m),
            }
        });
        for &(y, a, b) in edges.iter() {
            let i = y as usize * w;
            let (a, b) = (i + a as usize, i + b as usize);
            meet(&mut s.cov[a..b], &mut s.samples[a..b], &new[a..b], &ns[a..b]);
        }
    }

    /// The part of x..x + n inside in row `y` of the layer, in up to three
    /// pieces: `f(from, to, coverage and samples)`, None if all is inside.
    #[inline]
    pub fn inside(&mut self, x: usize, y: usize, n: usize, mut f: impl FnMut(usize, usize, Option<(&[u8], &[u16])>)) {
        let s = &mut self.stack.last_mut().unwrap().1;
        let y = y - self.top;
        if s.spans && !s.made[y] {
            s.make(y, self.w);
        }
        let (a, b) = (x.max(s.reach[y].0 as usize), (x + n).min(s.reach[y].1 as usize));
        if a >= b {
            return;
        }
        let i = y * self.w;
        let part = |a: usize, b: usize| Some((&s.cov[i + a..i + b], &s.samples[i + a..i + b]));
        let (ca, cb) = (a.max(s.core[y].0 as usize), b.min(s.core[y].1 as usize));
        if ca >= cb {
            return f(a, b, part(a, b));
        }
        if a < ca {
            f(a, ca, part(a, ca));
        }
        f(ca, cb, None);
        if cb < b {
            f(cb, b, part(cb, b));
        }
    }

    /// Fill x0..x1 of row `y` with one opaque color, if there is a quick way.
    #[inline]
    pub fn flood(&mut self, color: u32, px: &mut [u8], x0: usize, x1: usize, y: usize) -> bool {
        let s = &self.stack.last().unwrap().1;
        let y = y - self.top;
        if !s.spans || s.core[y].0 >= s.core[y].1 || (s.reach[y].0 as usize) < x0 || s.reach[y].1 as usize > x1 {
            return false;
        }
        self.fine.flood(color, px, y, &s.ends[y]);
        true
    }

    /// What there is, for the whole width.
    pub fn write(&mut self, Part { cov, samples, ends, spans }: Part<'_>) {
        let s = &mut self.stack.last_mut().unwrap().1;
        s.fill(self.w);
        *spans = s.spans;
        if s.spans {
            ends.copy_from_slice(&s.ends);
        }
        for (y, r) in s.reach.iter().enumerate() {
            let (a, b) = (y * self.w + r.0 as usize, y * self.w + r.1 as usize);
            cov[a..b].copy_from_slice(&s.cov[a..b]);
            samples[a..b].copy_from_slice(&s.samples[a..b]);
        }
    }
}

/// The first sixteen, or all and nothing after them. In one piece if it can
/// be: what is written bit by bit takes long to be read as a whole.
#[inline(always)]
pub(super) fn sixteen<T: Copy + Default>(a: &[T]) -> [T; 16] {
    match a.first_chunk() {
        Some(a) => *a,
        None => {
            let mut v = [T::default(); 16];
            v[..a.len()].copy_from_slice(a);
            v
        }
    }
}

/// A long run of pixels that are all inside, if not the longest: in steps
/// of 16.
fn full_run(cov: &[u8]) -> (usize, usize) {
    let (mut best, mut from) = ((0, 0), None);
    let blocks = cov.as_chunks::<16>().0;
    for (i, c) in blocks.iter().map(|c| *c == [255; 16]).chain([false]).enumerate() {
        match (c, from) {
            (true, None) => from = Some(i),
            (false, Some(f)) => {
                if i - f > best.1 - best.0 {
                    best = (f, i);
                }
                from = None;
            }
            _ => {}
        }
    }
    (best.0 * 16, best.1 * 16)
}

/// Both at once. Samples in common tell how much of the smaller area is also
/// in the other.
fn meet(cov: &mut [u8], samples: &mut [u16], with: &[u8], with_samples: &[u16]) {
    for ((c, m), (&d, &n)) in cov.iter_mut().zip(samples).zip(with.iter().zip(with_samples)) {
        let both = *m & n;
        let (p, q, pq) = (m.count_ones(), n.count_ones(), both.count_ones());
        let least = (*c).min(d) as u32;
        let few = p.min(q);
        // Slivers between the samples: most often the same one again.
        let v = if few == 0 { least } else { (least * pq + few / 2) / few };
        (*c, *m) = (if *c == 255 { d } else if d == 255 { *c } else { v as u8 }, both);
    }
}

/// Pixels on the edge of a clip, in samples: what is painted there goes to
/// those inside. Painting a pixel over and over through half of it then
/// leaves the other half alone, and what meets at an edge leaves no seam.
///
/// Long opaque runs are not written at once: what comes next may cover them
/// again, as it does where things are piled up or nested.
#[derive(Default)]
pub struct Fine {
    w: usize,
    /// Of each row, a run that is not written yet, and its color.
    late: Vec<(u32, u32, u32)>,
    /// The edges around it, if they are to be painted with it.
    rims: Vec<Rim>,
    rimmed: Vec<bool>,
    /// Where the samples of each pixel of the band are, plus one.
    place: Vec<u32>,
    /// Pixels that are in samples now, a bit for each.
    live: Vec<u64>,
    any: bool,
    pixels: Vec<Pixel>,
    /// Places in `pixels` to use again.
    free: Vec<u32>,
}

#[repr(align(64))]
struct Pixel {
    c: [u32; 16],
    at: u32,
    /// Area and samples inside the clip last painted through.
    cov: u8,
    inside: u16,
}

/// Runs shorter than this are written at once.
const SHORT: usize = 32;

/// What a run is the core of: see [`State`].
#[derive(Clone, Copy)]
struct Rim {
    ends: [Wide; 2],
    /// First pixels inside and after that, of each line.
    at: [Wide; 2],
    reach: (u32, u32),
}

impl Fine {
    pub fn begin(&mut self, w: usize, rows: usize) {
        for p in self.pixels.drain(..) {
            self.place[p.at as usize] = 0;
        }
        self.free.clear();
        if self.any {
            self.live.fill(0);
            self.any = false;
        }
        self.w = w;
        self.late.clear();
        self.late.resize(rows, (0, 0, 0));
        self.rims.resize(rows, Rim { ends: NOWHERE, at: NOWHERE, reach: (0, 0) });
        self.rimmed.clear();
        self.rimmed.resize(rows, false);
    }

    /// Be ready for pixels in samples.
    #[inline(always)]
    fn ready(&mut self, n: usize) {
        if self.place.len() < n {
            self.place.resize(n, 0);
            self.live.resize(n.div_ceil(64), 0);
        }
        self.any = true;
    }

    /// The samples of pixel `at`.
    #[inline(always)]
    fn pixel(&mut self, px: &[[u8; 4]], at: usize) -> &mut Pixel {
        let place = self.place[at];
        if place != 0 {
            return &mut self.pixels[place as usize - 1];
        }
        let new = Pixel { c: [u32::from_le_bytes(px[at]); 16], at: at as u32, cov: 0, inside: 0 };
        let to = match self.free.pop() {
            Some(to) => {
                self.pixels[to as usize] = new;
                to
            }
            None => {
                self.pixels.push(new);
                self.pixels.len() as u32 - 1
            }
        };
        self.place[at] = to + 1;
        self.live[at / 64] |= 1 << (at % 64);
        &mut self.pixels[to as usize]
    }

    /// Paint pixels from..to of a rim.
    fn edge(&mut self, px: &mut [[u8; 4]], row: usize, from: u32, to: u32, color: u32) {
        let Rim { ends, at, .. } = self.rims[row];
        let load = |w: &Wide| F16::load(&w.0);
        let (l, r, first, end) = (load(&ends[0]), load(&ends[1]), load(&at[0]), load(&at[1]));
        for x in from..to {
            let i = row * self.w + x as usize;
            match area(x, l, r) {
                // Where there are samples, one was left to this: it must not
                // count.
                0 if self.place[i] == 0 => {}
                255 => {
                    let place = std::mem::take(&mut self.place[i]);
                    if place != 0 {
                        self.live[i / 64] &= !(1u64 << (i % 64));
                        self.free.push(place - 1);
                    }
                    px[i] = color.to_le_bytes();
                }
                cov => {
                    let v = F16::splat(x as f32);
                    let m = some(bits16(first.le(v) & v.lt(end)));
                    let p = self.pixel(px, i);
                    p.paint(color, 255, m);
                    (p.cov, p.inside) = (cov, m);
                }
            }
        }
    }

    /// Paint what is around the run that is late in a row, if anything in
    /// x..x + n is to change.
    #[inline]
    fn unrim(&mut self, px: &mut [u8], row: usize, x: usize, n: usize) {
        if self.rimmed[row] && x + n > self.rims[row].reach.0 as usize && x < self.rims[row].reach.1 as usize {
            self.unrim_now(px, row);
        }
    }

    fn unrim_now(&mut self, px: &mut [u8], row: usize) {
        let ((a, b), (c, d, color)) = (self.rims[row].reach, self.late[row]);
        self.rimmed[row] = false;
        let px = px.as_chunks_mut::<4>().0;
        self.edge(px, row, a, c, color);
        self.edge(px, row, d, b, color);
    }

    /// Another run is going to be the late one, x..x + n: write what there is
    /// outside of that.
    #[inline]
    fn give_way(&mut self, px: &mut [u8], row: usize, x: usize, n: usize) {
        if self.rimmed[row] {
            let (a, b) = self.rims[row].reach;
            if x <= a as usize && x + n >= b as usize {
                self.rimmed[row] = false;
                return;
            }
            self.unrim_now(px, row);
        }
        let (a, b, c) = self.late[row];
        self.write(px, row, a as usize, (b as usize).min(x), c);
        self.write(px, row, (a as usize).max(x + n), b as usize, c);
    }

    /// Fill a row within `ends`. If that lies within the last such fill, only
    /// what sticks out of that one is painted.
    fn flood(&mut self, color: u32, px: &mut [u8], row: usize, ends: &[Wide; 2]) {
        self.ready(px.len() / 4);
        let (l, r) = (F16::load(&ends[0].0), F16::load(&ends[1].0));
        let (first, end) = (firsts(l), firsts(r));
        let reach = (first.least() as u32, end.most() as u32);
        let core = (first.most() as u32, end.least() as u32);
        let old = self.rims[row];
        let (a, b, under) = self.late[row];
        let load = |w: &Wide| F16::load(&w.0);
        let nested = self.rimmed[row] && bits16(load(&old.ends[0]).le(l) & r.le(load(&old.ends[1]))) == 0xffff;
        let line = row * self.w;
        if nested {
            let px = px.as_chunks_mut::<4>().0;
            let (x0, x1) = reach;
            if old.reach.0 < x0 {
                self.edge(px, row, old.reach.0, x0.min(a), under);
                if a < x0 {
                    px[line + a as usize..line + x0 as usize].fill(under.to_le_bytes());
                }
            }
            if x1 < old.reach.1 {
                if x1 < b {
                    px[line + x1 as usize..line + b as usize].fill(under.to_le_bytes());
                }
                self.edge(px, row, x1.max(b), old.reach.1, under);
            }
            // In pixels of both, the samples that only the old one has.
            let mut only = |mut m: u16, from: &Wide, to: &Wide| {
                while m != 0 {
                    let k = m.trailing_zeros() as usize;
                    m &= m - 1;
                    for x in (from.0[k] as u32).max(x0)..(to.0[k] as u32).min(x1) {
                        self.pixel(px, line + x as usize).c[k] = under;
                    }
                }
            };
            let mut at = [Wide::default(); 2];
            first.store(&mut at[0].0);
            end.store(&mut at[1].0);
            only(bits16(load(&old.at[0]).lt(first)), &old.at[0], &at[0]);
            only(bits16(end.lt(load(&old.at[1]))), &at[1], &old.at[1]);
            self.rims[row] = Rim { ends: *ends, at, reach };
        } else {
            let (x, to) = (core.0 as usize, core.1 as usize);
            self.give_way(px, row, x, to - x);
            self.each(line + x, to - x, |_| {});
            let rim = &mut self.rims[row];
            (rim.ends, rim.reach) = (*ends, reach);
            first.store(&mut rim.at[0].0);
            end.store(&mut rim.at[1].0);
            self.rimmed[row] = true;
        }
        self.late[row] = (core.0, core.1, color);
    }

    fn each(&mut self, from: usize, n: usize, mut f: impl FnMut(&Pixel)) {
        let end = from + n;
        for w in from / 64..end.div_ceil(64) {
            let mut m = self.live[w];
            if m == 0 {
                continue;
            }
            if w == from / 64 {
                m &= !0 << (from % 64);
            }
            if w == end / 64 {
                m &= !(!0 << (end % 64));
            }
            self.live[w] &= !m;
            while m != 0 {
                let i = w * 64 + m.trailing_zeros() as usize;
                m &= m - 1;
                let at = std::mem::take(&mut self.place[i]) - 1;
                f(&self.pixels[at as usize]);
                self.free.push(at);
            }
        }
    }

    /// Put all pixels together.
    pub fn settle(&mut self, px: &mut [u8]) {
        for row in 0..self.late.len() {
            self.unrim(px, row, 0, self.w);
            let (a, b, c) = std::mem::take(&mut self.late[row]);
            self.write(px, row, a as usize, b as usize, c);
        }
        if self.any {
            let px = px.as_chunks_mut::<4>().0;
            self.each(0, px.len(), |p| px[p.at as usize] = p.resolve().to_le_bytes());
        }
    }

    #[inline]
    fn write(&self, px: &mut [u8], row: usize, a: usize, b: usize, color: u32) {
        if a < b {
            px.as_chunks_mut::<4>().0[row * self.w + a..row * self.w + b].fill(color.to_le_bytes());
        }
    }

    /// Something else is to happen to x..x + n: write what is late there.
    #[inline]
    fn make_way(&mut self, px: &mut [u8], row: usize, x: usize, n: usize) {
        self.unrim(px, row, x, n);
        let (a, b, c) = self.late[row];
        let (a, b, end) = (a as usize, b as usize, x + n);
        if end <= a || x >= b {
            return;
        }
        // The longer rest can wait.
        if b.saturating_sub(end) >= x.saturating_sub(a) {
            self.write(px, row, a, end.min(b), c);
            self.late[row] = (end.min(b) as u32, b as u32, c);
        } else {
            self.write(px, row, x, b, c);
            self.late[row] = (a as u32, x as u32, c);
        }
    }

    /// Paint `n` pixels of a row of the band from `x` on.
    #[inline]
    pub fn paint(&mut self, b: &impl Ink, px: &mut [u8], row: usize, x: usize, n: usize, cov: Cov) {
        let from = row * self.w + x;
        if b.opaque() && matches!(cov, Cov::Run(_, 255)) {
            if n >= SHORT {
                self.give_way(px, row, x, n);
            } else {
                self.make_way(px, row, x, n);
            }
            if self.any {
                self.each(from, n, |_| {});
            }
            if n >= SHORT {
                self.late[row] = (x as u32, (x + n) as u32, b.at(0));
                return;
            }
        } else {
            self.make_way(px, row, x, n);
            if self.any {
                let px = px.as_chunks_mut::<4>().0;
                self.each(from, n, |p| px[p.at as usize] = p.resolve().to_le_bytes());
            }
        }
        b.blend(&mut px[from * 4..(from + n) * 4], cov, None);
    }

    /// The same with another blend mode, through the edge of a clip if any.
    /// `under` is what is under the layer, if that counts: it is blended with
    /// as well, and then taken out again.
    #[allow(clippy::too_many_arguments)]
    pub fn mix(&mut self, mode: BlendMode, b: &impl Ink, px: &mut [u8], row: usize, x: usize, n: usize, cov: Cov, clip: Option<&[u8]>, under: Option<&[u8]>) {
        self.make_way(px, row, x, n);
        let from = row * self.w + x;
        let px = px.as_chunks_mut::<4>().0;
        if self.any {
            self.each(from, n, |p| px[p.at as usize] = p.resolve().to_le_bytes());
        }
        for (i, px) in px[from..from + n].chunks_mut(16).enumerate() {
            let at = i * 16;
            // Beyond the end it does not matter what they are.
            let mut k = match cov {
                Cov::Run(_, c) => [c; 16],
                Cov::Cells(c) => sixteen(&c[at..]),
            };
            if let Some(c) = clip {
                let c = sixteen(&c[at..]);
                k = std::array::from_fn(|i| super::fill::div255(k[i] as u16 * c[i] as u16) as u8);
            }
            if k == [0; 16] {
                continue;
            }
            let s = b.colors(at);
            // Nothing changes nothing, in any mode.
            if s == [0; 16] {
                continue;
            }
            let mut d = sixteen(px).map(u32::from_le_bytes);
            if let Some(u) = under {
                let own = d;
                let mut below = sixteen(&u.as_chunks::<4>().0[at..]).map(u32::from_le_bytes);
                super::blends::blend(BlendMode::SourceOver, &own, &mut below, &[255; 16]);
                d = below;
                super::blends::blend(mode, &s, &mut d, &k);
                for (i, p) in px.iter_mut().enumerate() {
                    let div = |v: u32| super::fill::div255(v as u16) as u32;
                    let rest = div((255 - (own[i] >> 24)) * (255 - div((s[i] >> 24) * k[i] as u32)));
                    let a = 255 - rest;
                    let t = d[i].to_le_bytes();
                    for c in 0..3 {
                        p[c] = (t[c] as i32 - div(u[(at + i) * 4 + c] as u32 * rest) as i32).clamp(0, a as i32) as u8;
                    }
                    p[3] = a as u8;
                }
                continue;
            }
            super::blends::blend(mode, &s, &mut d, &k);
            let d = d.map(u32::to_le_bytes);
            match <&mut [[u8; 4]; 16]>::try_from(&mut *px) {
                Ok(px) => *px = d,
                Err(_) => px.copy_from_slice(&d[..px.len()]),
            }
        }
    }

    /// The same through the edge of a clip.
    pub fn paint_edge(&mut self, b: &impl Ink, px: &mut [u8], row: usize, x: usize, n: usize, cov: Cov, (clip, inside): (&[u8], &[u16])) {
        self.make_way(px, row, x, n);
        let from = row * self.w + x;
        let px = px.as_chunks_mut::<4>().0;
        self.ready(px.len());
        for i in 0..n {
            let k = match cov {
                Cov::Run(_, k) => k,
                Cov::Cells(c) => c[i],
            };
            let (c, m, at) = (clip[i], inside[i], from + i);
            if c == 0 || k == 0 {
                continue;
            }
            let place = self.place[at];
            if c == 255 && k == 255 && b.opaque() {
                if place != 0 {
                    self.live[at / 64] &= !(1u64 << (at % 64));
                    self.place[at] = 0;
                    self.free.push(place - 1);
                }
                px[at] = b.at(i).to_le_bytes();
                continue;
            }
            let p = self.pixel(px, at);
            if c == 255 {
                p.paint(b.at(i), k, !0);
            } else {
                let m = some(m);
                p.paint(b.at(i), k, m);
                (p.cov, p.inside) = (c, m);
            }
        }
    }
}

/// An edge between the samples has one on its small side.
#[inline(always)]
fn some(m: u16) -> u16 {
    match m {
        0 => 1,
        0xffff => !1,
        m => m,
    }
}

impl Pixel {
    #[inline(always)]
    fn paint(&mut self, c: u32, k: u8, m: u16) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
        if k == 255 && c >> 24 == 255 {
            use std::arch::x86_64::*;
            // SAFETY: the feature is there at compile time, and the 16 values
            // are in place.
            return unsafe { _mm512_mask_storeu_epi32(self.c.as_mut_ptr().cast(), m, _mm512_set1_epi32(c as i32)) };
        }
        let s = scale(c, k as u32);
        let keep = 255 - (s >> 24);
        for i in 0..16 {
            let new = if keep == 0 { s } else { s + scale(self.c[i], keep) };
            self.c[i] = if m >> i & 1 != 0 { new } else { self.c[i] };
        }
    }

    /// Both sides of the last edge count by their area, not by how many
    /// samples they happen to have.
    fn resolve(&self) -> u32 {
        let (m, n) = (self.inside, self.inside.count_ones());
        let (a, b) = if n == 0 || n == 16 { (1.0 / 16.0, 1.0 / 16.0) } else { (self.cov as f32 / 255.0 / n as f32, (255 - self.cov) as f32 / 255.0 / (16 - n) as f32) };
        let mut sum = [0f32; 4];
        for (i, c) in self.c.iter().enumerate() {
            let w = if m >> i & 1 != 0 { a } else { b };
            for (s, c) in sum.iter_mut().zip(c.to_le_bytes()) {
                *s += c as f32 * w;
            }
        }
        u32::from_le_bytes(sum.map(|v| (v + 0.5) as u8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poly(p: &[(f64, f64)]) -> UPath {
        let mut u = UPath::default();
        u.move_to(p[0].0, p[0].1);
        p[1..].iter().for_each(|p| u.line_to(p.0, p.1));
        u.close();
        u
    }
    const ALL: IRect = IRect { x: 0, y: 0, w: 90, h: 70 };
    fn root() -> Arc<Clip> {
        Clip::rect(ALL, (90, 70))
    }
    fn cut(c: &Arc<Clip>, p: &UPath) -> Arc<Clip> {
        let r = IRect::from_rect(&p.device_bounds(&Matrix::IDENTITY)).intersect(&ALL);
        c.cut(p.clone(), Matrix::IDENTITY, false, true, r)
    }

    #[test]
    fn the_same_again_changes_nothing() {
        let p = poly(&[(10.3, 5.2), (80.7, 20.4), (40.1, 66.6)]);
        let one = cut(&root(), &p);
        let mut c = one.clone();
        for _ in 0..50 {
            c = cut(&c, &p);
        }
        assert!(one.mask().data() == c.mask().data());
        assert!(one.mask().data().iter().any(|&v| v > 0 && v < 255));
    }

    #[test]
    fn halves_leave_nothing_between_them() {
        let a = poly(&[(0.0, 0.0), (33.4, 0.0), (51.8, 70.0), (0.0, 70.0)]);
        let b = poly(&[(33.4, 0.0), (90.0, 0.0), (90.0, 70.0), (51.8, 70.0)]);
        let m = cut(&cut(&root(), &a), &b).mask();
        assert!(m.data().iter().all(|&v| v < 24), "{:?}", m.data().iter().max());
    }

    /// Going from clip to clip in any order is like working out each.
    #[test]
    fn any_order() {
        let mut seed = 9u64;
        let mut rnd = |a: f64, b: f64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            a + (b - a) * (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        for _ in 0..30 {
            let mut all = vec![root()];
            for _ in 0..25 {
                let from = all[rnd(0.0, all.len() as f64) as usize].clone();
                from.keep();
                let (x, y) = (rnd(20.0, 70.0), rnd(20.0, 50.0));
                let p: Vec<_> = (0..3 + rnd(0.0, 4.0) as usize).map(|_| (x + rnd(-60.0, 60.0), y + rnd(-60.0, 60.0))).collect();
                all.push(cut(&from, &poly(&p)));
            }
            let mut w = Walk::default();
            w.begin(BAND, 90, 32);
            let steps = Steps::new(&all);
            let mut got = Vec::new();
            for _ in 0..60 {
                let i = rnd(0.0, all.len() as f64) as usize;
                w.go(&steps, i);
                let (mut c, mut s) = (vec![0u8; 90 * 32], vec![0u16; 90 * 32]);
                w.write(Part { cov: &mut c, samples: &mut s, ends: &mut [NOWHERE; 32], spans: &mut false });
                // As seen by what is drawn.
                let mut seen = vec![0; 90 * 32];
                for y in 0..32 {
                    w.inside(3, BAND + y, 80, |a, b, m| match m {
                        Some((m, _)) => seen[y * 90 + a..y * 90 + b].copy_from_slice(m),
                        None => seen[y * 90 + a..y * 90 + b].fill(255),
                    });
                    assert!(seen[y * 90 + 3..y * 90 + 83] == c[y * 90 + 3..y * 90 + 83]);
                }
                got.push((i, c));
            }
            for (i, c) in got {
                assert!(all[i].mask().data()[BAND * 90..(BAND + 32) * 90] == c[..], "clip {i}");
            }
        }
    }

    /// Fills within fills, of which only what sticks out is painted, look like
    /// all of them one after the other.
    #[test]
    fn held_back_fills() {
        let mut seed = 5u64;
        let mut rnd = |a: f32, b: f32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            a + (b - a) * (seed >> 33) as f32 / (1u64 << 31) as f32
        };
        let (w, n) = (200, 400);
        for round in 0..40 {
            let step = [0.02, 0.3, 4.0][round % 3];
            let (mut a, mut b) = (Fine::default(), Fine::default());
            a.begin(w, 1);
            b.begin(w, 1);
            let (mut pa, mut pb) = (vec![255u8; w * 4], vec![255u8; w * 4]);
            let slope = rnd(-3.0, 3.0);
            let (mut l, mut r) = (rnd(5.0, 60.0), rnd(120.0, 150.0));
            for i in 0..n {
                // Further in, and now and then somewhere else.
                if i % 97 == 96 {
                    (l, r) = (rnd(5.0, 60.0), rnd(120.0, 150.0));
                }
                (l, r) = (l + rnd(0.0, step), r - rnd(0.0, step));
                if r - l < 60.0 {
                    (l, r) = (rnd(5.0, 60.0), rnd(130.0, 150.0));
                }
                let left: [f32; 16] = std::array::from_fn(|k| l + slope * k as f32 / 16.0);
                let right: [f32; 16] = std::array::from_fn(|k| r + slope * k as f32 / 16.0);
                let ends = [Wide(left), Wide(right)];
                let color = rnd(0.0, 1e7) as u32 | 0xff000000;
                a.flood(color, &mut pa, 0, &ends);
                b.flood(color, &mut pb, 0, &ends);
                b.unrim(&mut pb, 0, 0, w);
            }
            a.settle(&mut pa);
            b.settle(&mut pb);
            for (x, (a, b)) in pa.iter().zip(&pb).enumerate() {
                assert!(a.abs_diff(*b) <= 4, "round {round}, byte {x}: {a} {b}");
            }
        }
    }

    #[test]
    fn long_chains() {
        let p = poly(&[(10.3, 5.2), (80.7, 20.4), (40.1, 66.6)]);
        let mut c = root();
        for _ in 0..200_000 {
            c = cut(&c, &p);
        }
        drop(c);
    }

    /// Painting through an edge again and again is like painting once, and
    /// two clips that meet leave nothing of what was there.
    #[test]
    fn edges_do_not_wear_off() {
        use super::super::surface::{Surface, Through};
        let half = |b: bool| if b { poly(&[(0.0, 0.0), (33.4, 0.0), (51.8, 70.0), (0.0, 70.0)]) } else { poly(&[(33.4, 0.0), (90.0, 0.0), (90.0, 70.0), (51.8, 70.0)]) };
        let page = poly(&[(0.0, 0.0), (90.0, 0.0), (90.0, 70.0), (0.0, 70.0)]);
        let draw = |halves: &[bool]| {
            let mut s = Surface::new(tiny_skia::Pixmap::new(90, 70).unwrap());
            for &b in halves {
                let c = cut(&root(), &half(b));
                s.fill(&page, &Matrix::IDENTITY, ALL, false, super::super::surface::Paint::Solid(super::super::fill::SolidBlend::new([1.0, 0.0, 0.0], 1.0)), Through { clip: Some(c), ..Default::default() });
            }
            s.into_pixmap().data().to_vec()
        };
        let alpha = |d: &[u8]| d.iter().skip(3).step_by(4).copied().collect::<Vec<u8>>();
        let one = alpha(&draw(&[true]));
        assert!(one == alpha(&draw(&[true; 30])));
        assert!(one == *cut(&root(), &half(true)).mask().data());
        assert!(alpha(&draw(&[true, false])).iter().all(|&a| a == 255));
    }
}
