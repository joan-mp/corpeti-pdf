//! Small blocks of memory. Pages are read on one core and drawn on another,
//! so most blocks are freed by a thread that did not ask for them, and the
//! system's allocator has both queue for a lock each time.
//!
//! Here a thread keeps what it frees, and gives away or takes whole batches
//! only. New blocks are cut one after another out of a run of memory that the
//! thread has for itself, whatever their sizes. Who frees a block says how
//! large it is, so none needs a header. Memory is used again; only [`trim`]
//! gives any back to the system.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::UnsafeCell;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

/// The largest block, and what sizes are rounded up to.
pub const MOST: usize = 1024;
const STEP: usize = 16;
const KINDS: usize = MOST / STEP;
/// Memory a thread gets at once to cut blocks from.
const RUN: usize = 64 << 10;
/// What is asked of the system at once: little at first, then twice as much
/// each time, up to a large page.
const FIRST: usize = 256 << 10;
const REGION: usize = 2 << 20;

/// What is written into a free block.
struct Free {
    next: *mut Free,
    /// In the first of a batch: the next batch.
    batch: *mut Free,
}

/// Blocks in a batch.
const fn batch(kind: usize) -> u32 {
    let n = 8192 / ((kind + 1) * STEP);
    if n > 64 { 64 } else { n as u32 }
}

/// Held for a few instructions at a time.
struct Lock(AtomicBool);

impl Lock {
    const fn new() -> Lock {
        Lock(AtomicBool::new(false))
    }
    #[inline]
    fn with<R>(&self, f: impl FnOnce() -> R) -> R {
        let mut turns = 0;
        while self.0.swap(true, Ordering::Acquire) {
            while self.0.load(Ordering::Relaxed) {
                turns += 1;
                if turns % 64 == 0 { std::thread::yield_now() } else { std::hint::spin_loop() }
            }
        }
        let r = f();
        self.0.store(false, Ordering::Release);
        r
    }
}

/// Batches that nobody has, one kind of blocks each.
#[repr(align(64))]
struct Pool {
    lock: Lock,
    first: UnsafeCell<*mut Free>,
    /// Leftover partial list from exited threads, accumulated until full.
    partial: UnsafeCell<(*mut Free, u32)>,
}

// SAFETY: `first` and `partial` are only touched with the lock held.
unsafe impl Sync for Pool {}

impl Pool {
    unsafe fn put(&self, b: *mut Free) {
        self.lock.with(|| {
            (*b).batch = *self.first.get();
            *self.first.get() = b;
        })
    }
    /// Merge a partial list of `count` blocks into `partial`, promoting a full
    /// `full`-block batch into `first` whenever enough blocks accumulate.
    unsafe fn put_partial(&self, mut head: *mut Free, mut count: u32, full: u32) {
        if head.is_null() || count == 0 {
            return;
        }
        self.lock.with(|| {
            let (phead, pcount) = &mut *self.partial.get();
            while !head.is_null() && count > 0 {
                let next = (*head).next;
                (*head).next = *phead;
                *phead = head;
                *pcount += 1;
                head = next;
                count -= 1;
                if *pcount >= full {
                    let batch = std::mem::replace(phead, null_mut());
                    *pcount = 0;
                    (*batch).batch = *self.first.get();
                    *self.first.get() = batch;
                }
            }
        })
    }
    unsafe fn take(&self) -> *mut Free {
        self.lock.with(|| {
            let b = *self.first.get();
            if !b.is_null() {
                *self.first.get() = (*b).batch;
            }
            b
        })
    }
}

static POOLS: [Pool; KINDS] = [const { Pool { lock: Lock::new(), first: UnsafeCell::new(null_mut()), partial: UnsafeCell::new((null_mut(), 0)) } }; KINDS];

/// Memory that nothing has been cut from yet.
struct Fresh {
    at: *mut u8,
    end: *mut u8,
    /// Runs that threads left over: each says where the next one is, and
    /// where it ends.
    left: *mut Free,
    /// How much to ask for next.
    size: usize,
}

struct Regions {
    lock: Lock,
    fresh: UnsafeCell<Fresh>,
}

// SAFETY: `fresh` is only touched with the lock held.
unsafe impl Sync for Regions {}

static REGIONS: Regions =
    Regions { lock: Lock::new(), fresh: UnsafeCell::new(Fresh { at: null_mut(), end: null_mut(), left: null_mut(), size: FIRST }) };

/// A run of at least `MOST` bytes, or nothing.
unsafe fn run() -> (*mut u8, *mut u8) {
    REGIONS.lock.with(|| {
        let f = &mut *REGIONS.fresh.get();
        if !f.left.is_null() {
            let r = f.left;
            f.left = (*r).next;
            return (r.cast(), (*r).batch.cast());
        }
        if f.at == f.end {
            let size = f.size;
            f.size = (size * 2).min(REGION);
            let p = System.alloc(Layout::from_size_align_unchecked(size, size));
            if p.is_null() {
                return (p, p);
            }
            if size == REGION {
                crate::alloc::advise(p, size);
            }
            (f.at, f.end) = (p, p.add(size));
        }
        let at = f.at;
        f.at = at.add(RUN);
        (at, f.at)
    })
}

/// What a thread has.
struct Own {
    /// Free blocks of each kind, and how many.
    now: [(*mut Free, u32); KINDS],
    /// Another batch: so that one block more or less does not mean to trade.
    spare: [*mut Free; KINDS],
    at: *mut u8,
    end: *mut u8,
}

impl Own {
    const fn new() -> Own {
        Own { now: [(null_mut(), 0); KINDS], spare: [null_mut(); KINDS], at: null_mut(), end: null_mut() }
    }

    #[inline(always)]
    unsafe fn get(&mut self, kind: usize) -> *mut u8 {
        let (first, n) = &mut self.now[kind];
        let b = *first;
        if b.is_null() {
            return self.more(kind);
        }
        *first = (*b).next;
        *n = n.saturating_sub(1);
        b.cast()
    }

    #[cold]
    #[inline(never)]
    unsafe fn more(&mut self, kind: usize) -> *mut u8 {
        let mut b = std::mem::replace(&mut self.spare[kind], null_mut());
        if b.is_null() {
            b = POOLS[kind].take();
        }
        if !b.is_null() {
            self.now[kind] = ((*b).next, batch(kind) - 1);
            return b.cast();
        }
        let size = (kind + 1) * STEP;
        if (self.end as usize) - (self.at as usize) < size {
            self.leave_run();
            (self.at, self.end) = run();
            if self.at.is_null() {
                return null_mut();
            }
        }
        let p = self.at;
        self.at = p.add(size);
        p
    }

    #[inline(always)]
    unsafe fn put(&mut self, p: *mut u8, kind: usize) {
        let b: *mut Free = p.cast();
        let (first, n) = &mut self.now[kind];
        (*b).next = *first;
        *first = b;
        *n += 1;
        if *n >= batch(kind) {
            *first = null_mut();
            *n = 0;
            self.give(b, kind);
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn give(&mut self, b: *mut Free, kind: usize) {
        let old = std::mem::replace(&mut self.spare[kind], b);
        if !old.is_null() {
            POOLS[kind].put(old);
        }
    }

    /// Everything is for the others.
    unsafe fn hand_in(&mut self) {
        self.leave_run();
        for kind in 0..KINDS {
            let (head, n) = self.now[kind];
            if !head.is_null() {
                let full = batch(kind);
                if n >= full {
                    POOLS[kind].put(head);
                } else {
                    POOLS[kind].put_partial(head, n, full);
                }
            }
            if !self.spare[kind].is_null() {
                POOLS[kind].put(self.spare[kind]);
            }
        }
        *self = Own::new();
    }

    /// What is left of the run is for somebody else.
    unsafe fn leave_run(&mut self) {
        let size = self.end as usize - self.at as usize;
        if size >= MOST {
            leave(self.at, self.end);
        } else if size >= STEP {
            self.put(self.at, size / STEP - 1);
        }
        (self.at, self.end) = (null_mut(), null_mut());
    }
}

struct Mine(UnsafeCell<Own>);

impl Drop for Mine {
    fn drop(&mut self) {
        // SAFETY: nobody uses it any more; what is freed on this thread from
        // now on goes to the pools.
        unsafe { (*self.0.get()).hand_in() }
    }
}

thread_local! {
    static MINE: Mine = const { Mine(UnsafeCell::new(Own::new())) };
}

#[inline(always)]
pub fn fits(l: &Layout) -> bool {
    l.size() <= MOST && l.align() <= STEP && l.size() > 0
}

#[inline(always)]
fn kind(size: usize) -> usize {
    (size - 1) / STEP
}

/// Whether blocks of these sizes are the same.
#[inline(always)]
pub fn same(a: usize, b: usize) -> bool {
    kind(a) == kind(b)
}

/// Have this thread keep nothing for itself.
pub fn hand_in() {
    // SAFETY: nothing else uses it meanwhile.
    _ = MINE.try_with(|m| unsafe { (*m.0.get()).hand_in() });
}

/// Give back runs of which all blocks are free, but for the page that says
/// so. Those that other threads keep for themselves are in use.
pub fn trim() {
    const RUNS: usize = !(RUN - 1);
    hand_in();
    // SAFETY: the batches taken from the pools are nobody else's, and what is
    // in a run is free if its blocks add up to all of it: each byte of it was
    // cut into blocks, or else it is in use or left over.
    unsafe {
        let mut blocks: Vec<Vec<usize>> = Vec::with_capacity(KINDS);
        let mut free: crate::hash::HashMap<usize, usize> = Default::default();
        for (kind, pool) in POOLS.iter().enumerate() {
            let mut all = Vec::new();
            let (mut b, mut partial) = pool.lock.with(|| (
                std::mem::replace(&mut *pool.first.get(), null_mut()),
                std::mem::replace(&mut *pool.partial.get(), (null_mut(), 0)).0,
            ));
            while !b.is_null() {
                let next = (*b).batch;
                while !b.is_null() {
                    all.push(b as usize);
                    *free.entry(b as usize & RUNS).or_insert(0) += (kind + 1) * STEP;
                    b = (*b).next;
                }
                b = next;
            }
            while !partial.is_null() {
                all.push(partial as usize);
                *free.entry(partial as usize & RUNS).or_insert(0) += (kind + 1) * STEP;
                partial = (*partial).next;
            }
            blocks.push(all);
        }
        for (kind, mut all) in blocks.into_iter().enumerate() {
            all.retain(|b| free[&(b & RUNS)] < RUN);
            all.sort_unstable();
            let full = batch(kind);
            for part in all.chunks(full as usize) {
                for (i, &b) in part.iter().enumerate() {
                    (*(b as *mut Free)).next = part.get(i + 1).map_or(null_mut(), |&n| n as *mut Free);
                }
                if part.len() == full as usize {
                    POOLS[kind].put(part[0] as *mut Free);
                } else {
                    POOLS[kind].put_partial(part[0] as *mut Free, part.len() as u32, full);
                }
            }
        }
        for run in free.into_iter().filter(|r| r.1 == RUN).map(|r| r.0) {
            #[cfg(target_os = "linux")]
            libc::madvise((run + 4096) as *mut libc::c_void, RUN - 4096, libc::MADV_DONTNEED);
            leave(run as *mut u8, (run + RUN) as *mut u8);
        }
    }
}

/// A run that somebody else may go on with.
unsafe fn leave(at: *mut u8, end: *mut u8) {
    let r: *mut Free = at.cast();
    (*r).batch = end.cast();
    REGIONS.lock.with(|| {
        let f = &mut *REGIONS.fresh.get();
        (*r).next = f.left;
        f.left = r;
    });
}

/// SAFETY: as of `GlobalAlloc::alloc`, for what `fits`.
#[inline(always)]
pub unsafe fn alloc(size: usize) -> *mut u8 {
    let k = kind(size);
    MINE.try_with(|m| (*m.0.get()).get(k)).unwrap_or_else(|_| late(k))
}

/// SAFETY: as of `GlobalAlloc::dealloc`, for what `alloc` gave.
#[inline(always)]
pub unsafe fn dealloc(p: *mut u8, size: usize) {
    let k = kind(size);
    if MINE.try_with(|m| (*m.0.get()).put(p, k)).is_err() {
        let b: *mut Free = p.cast();
        (*b).next = null_mut();
        POOLS[k].put_partial(b, 1, batch(k));
    }
}

/// For a thread that is ending, and has nothing of its own any more.
#[cold]
unsafe fn late(kind: usize) -> *mut u8 {
    let mut own = Own::new();
    let p = own.more(kind);
    drop(Mine(UnsafeCell::new(own)));
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Threads that make blocks, pass them on and end: no block is ever used
    /// twice at once, and memory is used again.
    #[test]
    fn blocks_are_apart_and_come_back() {
        let cut = || REGIONS.lock.with(|| unsafe { (*REGIONS.fresh.get()).at as usize });
        let left = || REGIONS.lock.with(|| unsafe {
            let (mut n, mut r) = (0, (*REGIONS.fresh.get()).left);
            while !r.is_null() {
                (n, r) = (n + 1, (*r).next);
            }
            n
        });
        let mut after = Vec::new();
        for round in 0..60usize {
            let (tx, rx) = std::sync::mpsc::channel::<(usize, usize, u8)>();
            let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
            std::thread::scope(|s| {
                for t in 0..8usize {
                    let (tx, rx) = (tx.clone(), rx.clone());
                    s.spawn(move || {
                        if t == 0 && round < 30 {
                            (0..20).for_each(|_| trim());
                        }
                        let mut v = (round * 8 + t) as u32 + 1;
                        let check = |(p, n, c): (usize, usize, u8)| unsafe {
                            assert!(std::slice::from_raw_parts(p as *const u8, n).iter().all(|&b| b == c));
                            dealloc(p as *mut u8, n);
                        };
                        let mut own = Vec::new();
                        for i in 0..20_000usize {
                            v = v.wrapping_mul(1664525).wrapping_add(1013904223);
                            let (n, c) = (1 + (v >> 8) as usize % if i % 3 == 0 { MOST } else { 64 }, (v >> 24) as u8);
                            let p = unsafe { alloc(n) };
                            assert!(p as usize % STEP == 0);
                            unsafe { p.write_bytes(c, n) };
                            if v >> 31 == 0 { own.push((p as usize, n, c)) } else { tx.send((p as usize, n, c)).unwrap() }
                            if own.len() > 500 {
                                check(own.swap_remove(v as usize % 500));
                            }
                            if i % 2 == 0 {
                                if let Ok(b) = rx.lock().unwrap().try_recv() {
                                    check(b);
                                }
                            }
                        }
                        own.into_iter().for_each(check);
                    });
                }
            });
            drop(tx);
            rx.lock().unwrap().iter().for_each(|(p, n, _)| unsafe { dealloc(p as *mut u8, n) });
            after.push(cut());
        }
        // The last rounds need no memory that those before did not.
        let new = after.windows(2).skip(39).filter(|w| w[0] != w[1]).count();
        assert!(new <= 4, "{new} of 20 rounds took more");
        // What is free in one place can be had for anything again.
        let all: Vec<usize> = (0..100_000).map(|_| unsafe { alloc(48) } as usize).collect();
        std::thread::spawn(move || all.into_iter().for_each(|p| unsafe { dealloc(p as *mut u8, 48) })).join().unwrap();
        let before = left();
        trim();
        assert!(left() > before + 40, "{before} runs left over, then {}", left());
    }
}
