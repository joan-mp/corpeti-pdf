//! Parts of a page drawn by others than who goes through it, see `plan`.
//!
//! Each begins with the state there is at its place, and only notes what is
//! to be drawn. They are put together in the order of the page, so when and
//! where they are made makes no difference.
//!
//! They run as tasks, and those must not wait for each other: the one waited
//! for may be further down on the same stack. A part that would have to is
//! given up, and done by who waits for it.
//!
//! Groups may need to know what is under them, which a part does not. Those
//! parts are drawn when it is their turn, on the page itself.

use super::interp::Start;
use super::later::{Due, Soon};
use super::surface::{Drawing, Record, Surface};
use parking_lot::Mutex;
use std::cell::Cell;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;

pub struct Fork {
    /// Gone while it is being made, and after that. Never locked for longer
    /// than it takes to put it in or out: who draws may wait for tasks, and
    /// one of those may be this part's own.
    start: Mutex<Option<Box<Start>>>,
    begun: AtomicBool,
    /// None if it was given up.
    made: Soon<Mutex<Option<Record>>>,
}

thread_local! {
    /// How many parts are being made on this thread, one within the other.
    static WITHIN: Cell<u32> = const { Cell::new(0) };
    /// How deep the stream is that the innermost one is of.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// There are few stacks as small as those of tasks.
const NESTED: u32 = 3;
const DEEPER: u32 = 10;

struct Stuck;

/// This part can't be made here.
pub fn give_up() -> ! {
    resume_unwind(Box::new(Stuck))
}

/// Called where something has to be waited for.
pub fn must_wait() {
    if WITHIN.get() > 0 {
        give_up();
    }
}

/// Whether a part is being made.
pub fn within() -> bool {
    WITHIN.get() > 0
}

/// Streams within streams take stack, of which tasks have little.
pub fn at_depth(depth: u32) {
    if within() && depth > DEPTH.get() + DEEPER {
        must_wait();
    }
}

impl Fork {
    pub fn begin(start: Start) -> Arc<Fork> {
        let f = Arc::new(Fork { start: Mutex::new(Some(Box::new(start))), begun: AtomicBool::new(false), made: Soon::default() });
        let it = f.clone();
        rayon::spawn(move || it.run());
        f
    }

    fn run(&self) {
        // Somebody was faster.
        if WITHIN.get() >= NESTED || self.begun.swap(true, Relaxed) {
            return;
        }
        let start = self.start.lock().take().unwrap();
        // Nobody needs it.
        if start.cancelled() {
            *self.start.lock() = Some(start);
            self.made.set(Mutex::new(None));
            return;
        }
        let before = (WITHIN.get(), DEPTH.replace(start.depth));
        WITHIN.set(before.0 + 1);
        let r = catch_unwind(AssertUnwindSafe(|| start.draw(None).into_record()));
        WITHIN.set(before.0);
        DEPTH.set(before.1);
        // Freed here, where it is nobody's time, if it is not needed again.
        match &r {
            Ok(_) => drop(start),
            Err(_) => *self.start.lock() = Some(start),
        }
        self.made.set(Mutex::new(r.ok()));
    }
}

impl Drawing for Fork {
    fn there(&self) -> bool {
        self.made.there()
    }

    fn take(&self) -> Option<Record> {
        if self.begun.swap(true, Relaxed) {
            self.made.wait();
            if let Some(r) = self.made.get().and_then(|m| m.lock().take()) {
                return Some(r);
            }
        }
        let start = self.start.lock().take().unwrap();
        match catch_unwind(AssertUnwindSafe(|| start.draw(None).into_record())) {
            Ok(r) => Some(r),
            Err(e) if e.is::<Stuck>() => {
                *self.start.lock() = Some(start);
                None
            }
            Err(e) => resume_unwind(e),
        }
    }

    fn draw_on(&self, s: Surface) -> Surface {
        let start = self.start.lock().take().unwrap();
        start.draw(Some(s))
    }
}
