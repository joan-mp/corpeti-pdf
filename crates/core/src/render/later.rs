//! What other cores work out while the page is read on: images, and the
//! pixels of groups and masks. Nothing waits for one in a task: a thread that waits may be given just the
//! work that it waits for. What needs several is begun by the last of them.

use super::{Cancel, ImageCache, ImageKey};
use crate::document::Document;
use crate::image::{decode_image_cancellable, DecodedImage, ImageSource};
use crate::object::{Dict, Stream};
use parking_lot::Mutex;
use crate::hash::HashMap;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};

/// What all images of a page are decoded with.
pub struct Decoder {
    pub doc: Arc<Document>,
    pub cancel: Cancel,
    pub images: Arc<Mutex<ImageCache>>,
    pub fonts: Arc<super::ahead::Fonts>,
    pub cache: Arc<super::ResourceCache>,
    /// Those being decoded, or waiting to be drawn.
    now: Mutex<HashMap<ImageKey, Weak<Later>>>,
    todo: Mutex<Todo>,
}

/// Images nobody has begun with, and how many tasks go through them. One task
/// for each would wake a core every time, for work that is often done sooner
/// than that.
#[derive(Default)]
struct Todo {
    list: VecDeque<(Weak<Later>, usize)>,
    /// About how large those are together.
    bytes: usize,
    tasks: usize,
}

/// Something that will be there.
pub struct Soon<T> {
    made: OnceLock<T>,
    then: Mutex<Vec<Arc<Countdown>>>,
}

impl<T> Default for Soon<T> {
    fn default() -> Self {
        Soon { made: OnceLock::new(), then: Default::default() }
    }
}

impl<T> Soon<T> {
    pub fn ready(v: T) -> Self {
        Soon { made: OnceLock::from(v), then: Default::default() }
    }
    pub fn get(&self) -> Option<&T> {
        self.made.get()
    }
    pub fn set(&self, v: T) {
        let _ = self.made.set(v);
        let then = std::mem::take(&mut *self.then.lock());
        then.iter().for_each(|c| c.one());
    }
}

/// What something else may have to come after.
pub trait Due: Send + Sync {
    fn there(&self) -> bool;
    /// Count it, unless it is there.
    fn join(&self, c: &Arc<Countdown>);
    /// Do it, if nobody does.
    fn help(&self) {}
    /// Until it is there. Not for tasks, see above.
    fn wait(&self) {
        self.help();
        if self.there() {
            return;
        }
        super::fork::must_wait();
        if rayon::current_thread_index().is_none() {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let c = Countdown::new(true, move || { let _ = tx.send(()); });
            self.join(&c);
            c.one();
            let _ = rx.recv();
            return;
        }
        // On a thread that may have to do it itself, do.
        while !self.there() {
            if rayon::yield_now() != Some(rayon::Yield::Executed) {
                std::thread::yield_now();
            }
        }
    }
}

impl<T: Send + Sync> Due for Soon<T> {
    fn there(&self) -> bool {
        self.made.get().is_some()
    }
    fn join(&self, c: &Arc<Countdown>) {
        let mut then = self.then.lock();
        if self.made.get().is_none() {
            c.left.fetch_add(1, Ordering::Relaxed);
            then.push(c.clone());
        }
    }
}

impl Due for Later {
    fn there(&self) -> bool {
        self.made.there()
    }
    fn join(&self, c: &Arc<Countdown>) {
        self.made.join(c)
    }
    fn help(&self) {
        self.run()
    }
}

/// An image that is decoded at some point.
pub struct Later {
    made: Soon<Option<Arc<DecodedImage>>>,
    job: Mutex<Option<Job>>,
    /// About how much memory it takes.
    pub bytes: usize,
}

struct Job {
    with: Arc<Decoder>,
    stream: Arc<Stream>,
    res: Option<Arc<Dict>>,
    max: (u32, u32),
    part: Option<[f64; 4]>,
    key: Option<ImageKey>,
}

/// Something to do after a number of others.
pub struct Countdown {
    left: AtomicUsize,
    last: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Done at once by who comes last, not as a task.
    here: bool,
}

impl Countdown {
    fn new(here: bool, f: impl FnOnce() + Send + 'static) -> Arc<Countdown> {
        Arc::new(Countdown { left: AtomicUsize::new(1), last: Mutex::new(Some(Box::new(f))), here })
    }
    fn one(&self) {
        if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            let f = self.last.lock().take().unwrap();
            if self.here {
                f()
            } else {
                rayon::spawn(f)
            }
        }
    }
}

/// Do `f` on another core once all of these are there.
pub fn after(these: &[Arc<dyn Due>], f: impl FnOnce() + Send + 'static) {
    let c = Countdown::new(false, f);
    these.iter().for_each(|d| d.join(&c));
    c.one();
}

impl Decoder {
    pub fn new(doc: Arc<Document>, cache: Arc<super::ResourceCache>, cancel: Cancel) -> Arc<Decoder> {
        Arc::new(Decoder { doc, cancel, images: cache.images.clone(), fonts: cache.fonts.clone(), cache, now: Default::default(), todo: Default::default() })
    }

    /// The image of a stream, for at most `max` pixels.
    pub fn begin(self: &Arc<Self>, stream: &Arc<Stream>, res: Option<Arc<Dict>>, max: (u32, u32), part: Option<[f64; 4]>, key: Option<ImageKey>) -> Arc<Later> {
        let mut now = self.now.lock();
        if let Some(k) = &key {
            if let Some(i) = self.images.lock().get(k) {
                return Later::ready(i);
            }
            if let Some(l) = now.get(k).and_then(|l| l.upgrade()) {
                return l;
            }
        }
        let size = |k, most: u32| {
            let n = stream.dict.get(k).map(|o| self.doc.resolve(o)).and_then(|o| o.as_f64()).unwrap_or(0.0);
            n.clamp(0.0, most as f64 * 1.5)
        };
        let seen = part.map_or(1.0, |p| (p[2] - p[0]) * (p[3] - p[1]));
        let bytes = (size("Width", max.0) * size("Height", max.1) * seen * 4.0) as usize;
        let job = Job { with: self.clone(), stream: stream.clone(), res, max, part, key };
        let l = Arc::new(Later { made: Soon::default(), job: Mutex::new(Some(job)), bytes });
        if let Some(k) = key {
            now.insert(k, Arc::downgrade(&l));
        }
        drop(now);
        let mut todo = self.todo.lock();
        let size = bytes.max(1 << 12);
        todo.list.push_back((Arc::downgrade(&l), size));
        todo.bytes += size;
        if todo.tasks == 0 || todo.bytes >= 1 << 14 && todo.tasks < rayon::current_num_threads() {
            todo.tasks += 1;
            let all = self.clone();
            rayon::spawn(move || all.work());
        }
        drop(todo);
        l
    }

    fn work(&self) {
        loop {
            let next = {
                let mut todo = self.todo.lock();
                let next = todo.list.pop_front();
                todo.bytes -= next.as_ref().map_or(0, |n| n.1);
                todo.tasks -= next.is_none() as usize;
                next
            };
            // It may have been done, or not be needed any more.
            match next {
                Some((l, _)) => l.upgrade().iter().for_each(|l| l.run()),
                None => return,
            }
        }
    }
}

impl Later {
    pub fn ready(i: Arc<DecodedImage>) -> Arc<Later> {
        let bytes = i.rgba.len();
        Arc::new(Later { made: Soon::ready(Some(i)), job: Default::default(), bytes })
    }

    /// Decode it, unless that is done or under way.
    fn run(&self) {
        let Some(j) = self.job.lock().take() else { return };
        let stop = || j.with.cancel.is_set();
        let decode = || decode_image_cancellable(&j.with.doc, ImageSource::Stream(&j.stream), j.res.as_deref(), Some(j.max), j.part, &stop);
        let i = if stop() { None } else { catch_unwind(AssertUnwindSafe(decode)).unwrap_or(None).map(Arc::new) };
        if let (Some(k), Some(i), false) = (j.key, &i, stop()) {
            j.with.images.lock().put(k, i.clone());
        }
        self.made.set(i);
    }

    /// The image, if it is decoded and could be.
    pub fn get(&self) -> Option<&Arc<DecodedImage>> {
        self.made.get()?.as_ref()
    }
}
