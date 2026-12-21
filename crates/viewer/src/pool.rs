//! Pages drawn in the background. The window says what it wants, most urgent
//! first; workers draw what is missing, and stop drawing what it no longer
//! wants.

use corpeti_core::render::{page_matrix, Cancel, Renderer};
use corpeti_core::text::PageText;
use corpeti_core::{Document, Matrix};
use parking_lot::{Condvar, Mutex};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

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

/// Rendered low-res page thumbnail (`0x00RRGGBB`), cached in LRU order.
pub struct Thumb {
    pub page: usize,
    pub w: u32,
    pub h: u32,
    pub max_w: u32,
    pub max_h: u32,
    pub px: Vec<u32>,
}

#[derive(Default)]
struct State {
    wants: Vec<(Key, (i32, i32))>,
    /// How many of them are in sight; the others may be soon.
    seen: usize,
    running: Vec<Job>,
    /// Most recently used last.
    shots: Vec<Arc<Shot>>,
    costs: HashMap<usize, Cost>,
    texts: HashMap<usize, Arc<PageText>>,
    text_wants: Vec<usize>,
    /// Thumbnail requests: `(page, max_w, max_h)` in priority order.
    thumb_wants: Vec<(usize, u32, u32)>,
    thumb_running: Option<(usize, Cancel)>,
    thumbs: Vec<Arc<Thumb>>,
    closed: bool,
}

#[derive(Clone)]
struct Job {
    key: Key,
    full: (i32, i32),
    /// Only to have something to show until the real one is there.
    rough: bool,
    since: Instant,
    cancel: Cancel,
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    renderer: Renderer,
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
/// Pages kept after they go out of sight.
const SPARE: usize = 64 << 20;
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
        let s = Arc::new(Shared { state: Default::default(), work: Condvar::new(), renderer: Renderer::new(doc), wake, aside: OnceLock::new(), copies: Default::default(), drew: Default::default() });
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
        if s.wants == wants && s.seen == seen {
            return;
        }
        for r in &s.running {
            let still = if r.rough { wants[..seen].iter().any(|w| w.0.page == r.key.page) } else { wants.iter().any(|w| w.0 == r.key) };
            if !still {
                r.cancel.set();
            }
        }
        (s.wants, s.seen) = (wants, seen);
        s.trim();
        drop(s);
        self.0.work.notify_all();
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
        let (i, _) = s.shots.iter().enumerate().filter(|(_, t)| t.key.page == page).map(|(i, t)| (i, score(&t.key))).max_by(|a, b| a.1.total_cmp(&b.1))?;
        let shot = s.shots.remove(i);
        s.shots.push(shot.clone());
        Some(shot)
    }

    /// Whether a page is known to be slow to draw at this size.
    pub fn slow(&self, page: usize, pixels: i64) -> bool {
        self.0.state.lock().slow(page, pixels)
    }

    /// Whether to draw it in tiles: it is slow, and they take no longer all
    /// together. None if it is slow, but a small sample has to tell.
    pub fn tiled(&self, page: usize, pixels: i64, sample: i64) -> Option<bool> {
        self.0.state.lock().tiled(page, pixels, sample)
    }

    pub fn has(&self, key: &Key) -> bool {
        self.0.state.lock().has(key)
    }

    /// All there is of a page at this scale.
    pub fn exact(&self, page: usize, scale: f64) -> Vec<Arc<Shot>> {
        let s = self.0.state.lock();
        s.shots.iter().filter(|t| t.key.page == page && t.key.scale == scale && !t.px.is_empty()).cloned().collect()
    }

    /// Set which page thumbnails are visible in the sidebar (empty stops thumbnail work).
    pub fn want_thumbs(&self, pages: Vec<usize>, max_w: u32, max_h: u32) {
        let wants: Vec<(usize, u32, u32)> = pages.into_iter().map(|p| (p, max_w, max_h)).collect();
        let mut s = self.0.state.lock();
        if s.thumb_wants == wants {
            return;
        }
        if let Some((pg, cancel)) = &s.thumb_running {
            if !wants.iter().any(|w| w.0 == *pg) {
                cancel.set();
            }
        }
        s.thumb_wants = wants;
        drop(s);
        self.0.work.notify_all();
    }

    /// Fetch a rendered thumbnail for `page` if cached.
    pub fn thumb(&self, page: usize, max_w: u32, max_h: u32) -> Option<Arc<Thumb>> {
        let s = self.0.state.lock();
        s.thumbs
            .iter()
            .rev()
            .find(|t| t.page == page && t.max_w == max_w && t.max_h == max_h)
            .cloned()
    }

    /// Whether all requested thumbnails are finished.
    pub fn thumbs_idle(&self) -> bool {
        let s = self.0.state.lock();
        s.thumb_running.is_none()
            && s.thumb_wants
                .iter()
                .all(|&(p, mw, mh)| s.thumbs.iter().any(|t| t.page == p && t.max_w == mw && t.max_h == mh))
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
        s.shots.clear();
        s.thumbs.clear();
        s.texts.clear();
        self.0.renderer.set_layers(overrides);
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
        drop(s);
        self.0.work.notify_all();
    }
}

impl State {
    fn has(&self, key: &Key) -> bool {
        self.shots.iter().any(|t| t.key == *key)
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
            self.learn(&shot, took);
        }
        self.shots.push(Arc::new(shot));
        self.trim();
    }

    fn learn(&mut self, shot: &Shot, took: Duration) {
        let (pixels, secs) = ((shot.px.len() as f64).max(1.0), took.as_secs_f64());
        let c = self.costs.entry(shot.key.page).or_insert(Cost { pixels, secs, by_pixels: None });
        let (more, longer) = if pixels > c.pixels { (pixels / c.pixels, secs / c.secs) } else { (c.pixels / pixels, c.secs / secs) };
        if more >= LARGER && c.by_pixels.is_none() {
            // The first time there was more to load, so it is never exact.
            c.by_pixels = Some(longer > more.sqrt());
        }
        if pixels >= c.pixels {
            (c.pixels, c.secs) = (pixels, secs);
        }
    }

    /// What to draw next. If there is nothing yet, when to look again.
    fn next(&self, now: Instant) -> Result<Option<Job>, Instant> {
        let job = |key, full, rough| Ok(Some(Job { key, full, rough, since: now, cancel: Cancel::default() }));
        let running = |k: &Key| self.running.iter().find(|r| r.key == *k && !r.cancel.is_set());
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
            let shown = self.shots.iter().any(|t| t.key.page == key.page && t.key.part == [0, 0, t.full.0, t.full.1] && t.key.scale > rough.scale * 0.7);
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
                return job(*key, *full, false);
            }
        }
        let slow = || seen.iter().any(|w| self.slow(w.0.page, w.1 .0 as i64 * w.1 .1 as i64));
        if free && seen.iter().all(|w| self.has(&w.0)) && !slow() {
            if let Some((key, full)) = ahead.iter().find(|w| !self.has(&w.0) && running(&w.0).is_none()) {
                return job(*key, *full, false);
            }
        }
        later.map_or(Ok(None), Err)
    }

    fn trim(&mut self) {
        let mut spare = 0;
        for i in (0..self.shots.len()).rev() {
            if !self.wants.iter().any(|w| w.0 == self.shots[i].key) {
                spare += self.shots[i].px.len() * 4 + 64;
                if spare > SPARE {
                    self.shots.remove(i);
                }
            }
        }
    }
}

impl Shared {
    fn text_of(&self, page: usize, cancel: &Cancel) -> Option<Arc<PageText>> {
        if let Some(t) = self.state.lock().texts.get(&page) {
            return Some(t.clone());
        }
        let doc = &self.renderer.doc;
        let get = || self.renderer.text(&doc.pages.page(doc, page).ok()?, cancel);
        let t = std::panic::catch_unwind(std::panic::AssertUnwindSafe(get)).ok().flatten();
        (!cancel.is_set()).then(|| Arc::new(t.unwrap_or_default()))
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

    fn work(&self) {
        loop {
            let mut s = self.state.lock();
            let job = loop {
                if s.closed {
                    return;
                }
                match s.next(Instant::now()) {
                    Ok(Some(job)) => break job,
                    Ok(None) if self.drew.load(Ordering::Relaxed) => {
                        // Nothing to do for a while: give back memory.
                        if self.work.wait_for(&mut s, REST).timed_out() && s.running.is_empty() && self.drew.swap(false, Ordering::Relaxed) {
                            drop(s);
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
            let Job { key, full, rough, since, cancel } = job;
            let draw = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.draw(&key, &cancel))).ok().flatten();
            // Threads busy with the real one would only get to it afterwards.
            let px = match rough.then(|| self.aside.get_or_init(|| rayon::ThreadPoolBuilder::new().build().ok())) {
                Some(Some(p)) => p.install(draw),
                _ => draw(),
            };
            let mut s = self.state.lock();
            s.running.retain(|r| !Arc::ptr_eq(&r.cancel.0, &cancel.0));
            if !cancel.is_set() {
                // A rough one that fails says nothing about the real one.
                if px.is_some() || !rough {
                    s.add(Shot { key, full, px: px.unwrap_or_default() }, (!rough).then(|| since.elapsed()));
                }
                drop(s);
                self.work.notify_all();
                (self.wake)();
            }
        }
    }

    fn draw(&self, key: &Key, cancel: &Cancel) -> Option<Vec<u32>> {
        let doc = &self.renderer.doc;
        let page = doc.pages.page(doc, key.page).ok()?;
        let [x, y, w, h] = key.part;
        let m = page_matrix(&page, key.scale).0.then(&Matrix::translate(-x as f64, -y as f64));
        let img = self.renderer.render_with(&page, m, w as u32, h as u32, cancel)?;
        Some(img.pixmap.data().as_chunks::<4>().0.iter().map(|p| u32::from_be_bytes(*p) >> 8).collect())
    }

    /// Dedicated low-footprint worker that renders only visible sidebar thumbnails.
    fn render_thumbs(&self) {
        loop {
            let mut s = self.state.lock();
            let job = loop {
                if s.closed {
                    return;
                }
                let next = s.thumb_wants.iter().copied().find(|&(p, mw, mh)| {
                    !s.thumbs.iter().any(|t| t.page == p && t.max_w == mw && t.max_h == mh)
                });
                if let Some(req) = next {
                    let cancel = Cancel::default();
                    s.thumb_running = Some((req.0, cancel.clone()));
                    break (req, cancel);
                }
                self.work.wait(&mut s);
            };
            drop(s);
            let ((page_idx, max_w, max_h), cancel) = job;
            let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let doc = &self.renderer.doc;
                let page = doc.pages.page(doc, page_idx).ok()?;
                let (pw, ph) = page.size();
                if !pw.is_finite() || !ph.is_finite() || pw <= 0.0 || ph <= 0.0 {
                    return None;
                }
                let scale = (max_w as f64 / pw).min(max_h as f64 / ph).clamp(1e-4, 4.0);
                let (m, w, h) = page_matrix(&page, scale);
                let (w, h) = (w.clamp(1, max_w.max(1)), h.clamp(1, max_h.max(1)));
                let img = self.renderer.render_with(&page, m, w, h, &cancel)?;
                let px: Vec<u32> = img.pixmap.data().as_chunks::<4>().0.iter().map(|p| u32::from_be_bytes(*p) >> 8).collect();
                Some((w, h, px))
            }))
            .ok()
            .flatten();

            let mut s = self.state.lock();
            s.thumb_running = None;
            if !cancel.is_set() {
                let (w, h, px) = rendered.unwrap_or((1, 1, Vec::new()));
                s.thumbs.retain(|t| !(t.page == page_idx && t.max_w == max_w && t.max_h == max_h));
                s.thumbs.push(Arc::new(Thumb { page: page_idx, w, h, max_w, max_h, px }));
                if s.thumbs.len() > THUMBS {
                    s.thumbs.remove(0);
                }
                drop(s);
                (self.wake)();
            }
        }
    }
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
}
