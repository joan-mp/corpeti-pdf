//! Pages drawn in the background. The window says what it wants, most urgent
//! first; workers draw what is missing, and stop drawing what it no longer
//! wants.

use corpeti_core::render::{page_matrix, Cancel, Renderer};
use corpeti_core::text::PageText;
use corpeti_core::{Document, Matrix};
use parking_lot::{Condvar, Mutex};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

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

#[derive(Default)]
struct State {
    wants: Vec<(Key, (i32, i32))>,
    running: Vec<(Key, Cancel)>,
    /// Most recently used last.
    shots: Vec<Arc<Shot>>,
    texts: HashMap<usize, Arc<PageText>>,
    text_wants: Vec<usize>,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    renderer: Renderer,
    wake: Box<dyn Fn() + Send + Sync>,
    /// Copies begun: to the clipboard and to the middle button.
    copies: [AtomicUsize; 2],
}

/// Boxes around something found, in points from the top left of its page.
pub type Boxes = Vec<[f32; 4]>;

pub struct Pool(Arc<Shared>);

const WORKERS: usize = 2;
const SEARCHERS: usize = 4;
/// Pages whose text is kept.
const TEXTS: usize = 64;
/// Pages kept after they go out of sight.
const SPARE: usize = 64 << 20;

impl Pool {
    pub fn new(doc: Arc<Document>, wake: Box<dyn Fn() + Send + Sync>) -> Pool {
        let s = Arc::new(Shared { state: Default::default(), work: Condvar::new(), renderer: Renderer::new(doc), wake, copies: Default::default() });
        for _ in 0..WORKERS {
            let s = s.clone();
            // Deeply nested forms need the stack; it costs nothing unused.
            let _ = std::thread::Builder::new().name("page".into()).stack_size(64 << 20).spawn(move || s.work());
        }
        let t = s.clone();
        let _ = std::thread::Builder::new().name("text".into()).stack_size(64 << 20).spawn(move || t.read());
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
    pub fn want(&self, wants: Vec<(Key, (i32, i32))>) {
        let mut s = self.0.state.lock();
        if s.wants == wants {
            return;
        }
        for (k, c) in &s.running {
            if !wants.iter().any(|w| w.0 == *k) {
                c.set();
            }
        }
        s.wants = wants;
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

    /// Whether everything wanted is there.
    pub fn idle(&self) -> bool {
        let s = self.0.state.lock();
        s.wants.iter().all(|w| s.shots.iter().any(|t| t.key == w.0))
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let mut s = self.0.state.lock();
        s.closed = true;
        s.running.iter().for_each(|r| r.1.set());
        drop(s);
        self.0.work.notify_all();
    }
}

impl State {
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
            let (key, full, cancel) = loop {
                if s.closed {
                    return;
                }
                let next = s.wants.iter().find(|w| !s.shots.iter().any(|t| t.key == w.0) && !s.running.iter().any(|r| r.0 == w.0 && !r.1.is_set()));
                if let Some(&(key, full)) = next {
                    let cancel = Cancel::default();
                    s.running.push((key, cancel.clone()));
                    break (key, full, cancel);
                }
                self.work.wait(&mut s);
            };
            drop(s);
            let px = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.draw(&key, &cancel))).ok().flatten();
            let mut s = self.state.lock();
            s.running.retain(|r| !Arc::ptr_eq(&r.1 .0, &cancel.0));
            if !cancel.is_set() {
                s.shots.push(Arc::new(Shot { key, full, px: px.unwrap_or_default() }));
                s.trim();
                drop(s);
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
}
