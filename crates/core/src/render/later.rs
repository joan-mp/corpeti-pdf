//! Images that are decoded on other cores while the page is read on.
//! Nothing waits for one in a task: a thread that waits may be given just the
//! work that it waits for. What needs several is begun by the last of them.

use super::{Cancel, ImageCache, ImageKey};
use crate::document::Document;
use crate::image::{decode_image_cancellable, DecodedImage, ImageSource};
use crate::object::{Dict, Stream};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};

/// What all images of a page are decoded with.
pub struct Decoder {
    pub doc: Arc<Document>,
    pub cancel: Cancel,
    pub images: Arc<Mutex<ImageCache>>,
    /// Those being decoded, or waiting to be drawn.
    now: Mutex<HashMap<ImageKey, Weak<Later>>>,
}

pub struct Later {
    made: OnceLock<Option<Arc<DecodedImage>>>,
    job: Mutex<Option<Job>>,
    then: Mutex<Vec<Arc<Countdown>>>,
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
}

impl Countdown {
    fn one(&self) {
        if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            let f = self.last.lock().take();
            rayon::spawn(f.unwrap());
        }
    }
}

/// Do `f` on another core once all of `images` are there.
pub fn after(images: &[Arc<Later>], f: impl FnOnce() + Send + 'static) {
    let c = Arc::new(Countdown { left: AtomicUsize::new(1), last: Mutex::new(Some(Box::new(f))) });
    for i in images {
        let mut then = i.then.lock();
        if i.made.get().is_none() {
            c.left.fetch_add(1, Ordering::Relaxed);
            then.push(c.clone());
        }
    }
    c.one();
}

impl Decoder {
    pub fn new(doc: Arc<Document>, images: Arc<Mutex<ImageCache>>, cancel: Cancel) -> Arc<Decoder> {
        Arc::new(Decoder { doc, cancel, images, now: Default::default() })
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
        let l = Arc::new(Later { made: OnceLock::new(), job: Mutex::new(Some(job)), then: Default::default(), bytes });
        if let Some(k) = key {
            now.insert(k, Arc::downgrade(&l));
        }
        drop(now);
        let it = l.clone();
        rayon::spawn(move || it.run());
        l
    }
}

impl Later {
    pub fn ready(i: Arc<DecodedImage>) -> Arc<Later> {
        let bytes = i.rgba.len();
        Arc::new(Later { made: OnceLock::from(Some(i)), job: Default::default(), then: Default::default(), bytes })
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
        let _ = self.made.set(i);
        let then = std::mem::take(&mut *self.then.lock());
        then.iter().for_each(|c| c.one());
    }

    /// The image, if it is decoded and could be.
    pub fn get(&self) -> Option<&Arc<DecodedImage>> {
        self.made.get()?.as_ref()
    }

    /// Wait for it, or do it. Not for tasks, see above.
    pub fn wait(&self) -> Option<&Arc<DecodedImage>> {
        self.run();
        while self.made.get().is_none() {
            if rayon::yield_now() != Some(rayon::Yield::Executed) {
                std::thread::yield_now();
            }
        }
        self.get()
    }
}
