//! Forms that are about to be drawn, read on other cores. Whoever draws them
//! never waits for one that nobody has begun with: it does that itself.
//! The same goes for fonts.

use super::later::Decoder;
use crate::content::OpBatch;
use crate::document::Document;
use crate::font::Font;
use crate::object::{Dict, ObjRef};
use parking_lot::{Condvar, Mutex};
use crate::hash::HashMap;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

/// Fonts of a document. Loading one waits for nothing else, so others may wait
/// for that.
#[derive(Default)]
pub struct Fonts(Mutex<HashMap<ObjRef, Slot>>);

type Slot = Arc<OnceLock<Option<Arc<Font>>>>;

impl Fonts {
    pub fn get(&self, doc: &Document, r: ObjRef) -> Option<Arc<Font>> {
        let slot = self.0.lock().entry(r).or_default().clone();
        slot.get_or_init(|| doc.get(r).as_dict().and_then(|d| Font::load(doc, d)).map(Arc::new)).clone()
    }

    /// Have the fonts loaded that some operators use.
    pub fn start(with: &Arc<Decoder>, b: &OpBatch, find: impl Fn(&[u8]) -> Option<ObjRef>) {
        for r in b.fonts().filter_map(find) {
            {
                let mut all = with.fonts.0.lock();
                if all.contains_key(&r) {
                    continue;
                }
                all.insert(r, Slot::default());
            }
            let with = with.clone();
            rayon::spawn(move || {
                if !with.cancel.is_set() {
                    let _ = catch_unwind(AssertUnwindSafe(|| with.fonts.get(&with.doc, r)));
                }
            });
        }
    }
}

/// The font of that name in some resources.
fn font_in(doc: &Document, res: &Dict, name: &[u8]) -> Option<ObjRef> {
    doc.resolve(res.get("Font")?).as_dict()?.get(std::str::from_utf8(name).ok()?)?.as_ref()
}

/// Operators that may be read and not drawn yet, all together.
const MOST: usize = 2_000_000;
/// Forms from here on are read by several cores each, see `run_stream`.
const LARGE: usize = 256 << 10;

#[derive(Default)]
struct State {
    begun: bool,
    done: bool,
    /// It is not something to be read here.
    no: bool,
    batches: VecDeque<OpBatch>,
}

pub struct Ahead {
    id: ObjRef,
    state: Mutex<State>,
    more: Condvar,
    so_far: Arc<SoFar>,
}

/// How it goes on this page.
#[derive(Default)]
pub struct SoFar {
    /// Operators in all that are read and not drawn.
    waiting: AtomicUsize,
    /// XObjects looked at, and bytes of those that were forms to read.
    seen: AtomicUsize,
    bytes: AtomicUsize,
}

impl SoFar {
    /// How many of `n` to have read. Handing over tiny ones is more work than
    /// reading them, and images are none: after some of those, only a few are
    /// tried, as what comes may be different.
    pub fn worth(&self, n: usize) -> usize {
        let (seen, bytes) = (self.seen.load(Relaxed), self.bytes.load(Relaxed));
        if seen > 256 {
            self.seen.store(seen / 2, Relaxed);
            self.bytes.store(bytes / 2, Relaxed);
        }
        if seen < 16 || bytes / seen >= 1024 { n } else { n.min(4) }
    }
}

impl Ahead {
    /// Have these read, the first ones first.
    pub fn start(with: &Arc<Decoder>, ids: Vec<ObjRef>, so_far: &Arc<SoFar>) -> Vec<Arc<Ahead>> {
        let all: Vec<Arc<Ahead>> = ids
            .into_iter()
            .map(|id| Arc::new(Ahead { id, state: Default::default(), more: Condvar::new(), so_far: so_far.clone() }))
            .collect();
        let next = Arc::new((AtomicUsize::new(0), all.iter().map(Arc::downgrade).collect::<Vec<_>>()));
        for _ in 0..all.len().div_ceil(4).min(rayon::current_num_threads()) {
            let (next, with) = (next.clone(), with.clone());
            rayon::spawn(move || {
                while let Some(a) = next.1.get(next.0.fetch_add(1, Relaxed)) {
                    if with.cancel.is_set() {
                        return;
                    }
                    if let Some(a) = a.upgrade() {
                        a.read(&with);
                    }
                }
            });
        }
        all
    }

    fn read(&self, with: &Arc<Decoder>) {
        {
            let mut s = self.state.lock();
            if s.begun || self.so_far.waiting.load(Relaxed) > MOST {
                return;
            }
            s.begun = true;
        }
        let good = catch_unwind(AssertUnwindSafe(|| self.lex(with)));
        let mut s = self.state.lock();
        s.done = true;
        s.no = s.no || good.is_err() && s.batches.is_empty();
        self.more.notify_one();
    }

    fn lex(&self, with: &Arc<Decoder>) {
        let doc = &*with.doc;
        let o = doc.get(self.id);
        let form = o.as_stream().filter(|s| s.dict.name("Subtype") == Some(b"Form") && doc.stream_raw(s).len() < LARGE);
        self.so_far.seen.fetch_add(1, Relaxed);
        self.so_far.bytes.fetch_add(form.map_or(0, |s| doc.stream_raw(s).len()), Relaxed);
        let Some(s) = form else {
            self.state.lock().no = true;
            return;
        };
        let res = s.dict.get("Resources").map(|r| doc.resolve(r));
        let mut lex = doc.content(s);
        // Those nobody wants any more are only held here.
        while !with.cancel.is_set() {
            let mut b = OpBatch::default();
            let last = b.fill(&mut lex);
            if let Some(res) = res.as_ref().and_then(|r| r.as_dict()) {
                Fonts::start(with, &b, |n| font_in(doc, res, n));
            }
            self.so_far.waiting.fetch_add(b.len(), Relaxed);
            let mut s = self.state.lock();
            s.batches.push_back(b);
            self.more.notify_one();
            if last {
                return;
            }
        }
    }

    /// Whether it is being read; nobody begins with it after this.
    pub fn take(&self) -> bool {
        let mut s = self.state.lock();
        let begun = std::mem::replace(&mut s.begun, true);
        while begun && s.batches.is_empty() && !s.done && !s.no {
            self.more.wait(&mut s);
        }
        begun && !s.no
    }

    /// The operators that come next.
    pub fn next(&self) -> Option<OpBatch> {
        let mut s = self.state.lock();
        loop {
            if let Some(b) = s.batches.pop_front() {
                self.so_far.waiting.fetch_sub(b.len(), Relaxed);
                return Some(b);
            }
            if s.done {
                return None;
            }
            self.more.wait(&mut s);
        }
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        let left: usize = self.state.get_mut().batches.iter().map(|b| b.len()).sum();
        self.so_far.waiting.fetch_sub(left, Relaxed);
    }
}
