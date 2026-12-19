//! Pages drawn in the background. The window says what it wants, most urgent
//! first; workers draw what is missing, and stop drawing what it no longer
//! wants.

use corpeti_core::render::{page_matrix, Cancel, Renderer};
use corpeti_core::{Document, Matrix};
use parking_lot::{Condvar, Mutex};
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
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    renderer: Renderer,
    wake: Box<dyn Fn() + Send + Sync>,
}

pub struct Pool(Arc<Shared>);

const WORKERS: usize = 2;
/// Pages kept after they go out of sight.
const SPARE: usize = 64 << 20;

impl Pool {
    pub fn new(doc: Arc<Document>, wake: Box<dyn Fn() + Send + Sync>) -> Pool {
        let s = Arc::new(Shared { state: Default::default(), work: Condvar::new(), renderer: Renderer::new(doc), wake });
        for _ in 0..WORKERS {
            let s = s.clone();
            // Deeply nested forms need the stack; it costs nothing unused.
            let _ = std::thread::Builder::new().name("page".into()).stack_size(64 << 20).spawn(move || s.work());
        }
        Pool(s)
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
