//! The system's allocator, but small blocks are kept apart (see `small`), and
//! large ones come in pages of 2 MB (see `big`). Each page is handed out on
//! first touch, and all threads of a program queue for that: with twenty of
//! them, a page of 4 KB takes longer to get than to fill.

#[cfg(target_os = "linux")]
use crate::big;
use crate::small;
use std::alloc::{GlobalAlloc, Layout, System};

/// `#[global_allocator] static ALLOC: Large = Large;`
pub struct Large;

/// Blocks from here on.
#[cfg(target_os = "linux")]
const FROM: usize = 1 << 20;

#[cfg(target_os = "linux")]
pub(crate) fn advise(p: *mut u8, len: usize) {
    if len < FROM || p.is_null() {
        return;
    }
    // From the page it begins in: the system puts large blocks where a large
    // page begins, and the allocator a few bytes of its own in front.
    let a = p as usize & !4095;
    // SAFETY: these pages are there, and it changes no contents. If it is
    // not possible, all is as before.
    unsafe { libc::madvise(a as *mut libc::c_void, p as usize + len - a, libc::MADV_HUGEPAGE) };
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn advise(_: *mut u8, _: usize) {}

/// To be called before anything else. glibc learns from the large blocks it
/// sees freed which ones not to give back each time; it sees none here, and
/// would get new pages for the middle ones over and over.
pub fn start() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: it may be called at any time.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, big::FROM as i32);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 2 * big::FROM as i32);
    }
}

/// Give back what is free, where there is a lot of it in one place. Takes a
/// while after a lot was freed: for when there is nothing else to do.
pub fn trim() {
    rayon::broadcast(|_| small::hand_in());
    small::trim();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: it may be called at any time.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Whether `big` has it.
#[inline(always)]
fn large(l: &Layout) -> bool {
    #[cfg(target_os = "linux")]
    return l.size() >= big::FROM && l.align() <= 4096;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = l;
        false
    }
}

// SAFETY: blocks are the system's, of `small` or of `big`, and which they are
// can be told from their layout.
unsafe impl GlobalAlloc for Large {
    #[inline]
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if small::fits(&l) {
            return small::alloc(l.size());
        }
        #[cfg(target_os = "linux")]
        if large(&l) {
            return big::alloc(l.size());
        }
        let p = System.alloc(l);
        advise(p, l.size());
        p
    }
    #[inline]
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if small::fits(&l) {
            let p = small::alloc(l.size());
            if !p.is_null() {
                p.write_bytes(0, l.size());
            }
            return p;
        }
        #[cfg(target_os = "linux")]
        if large(&l) {
            return big::alloc(l.size());
        }
        let p = System.alloc_zeroed(l);
        advise(p, l.size());
        p
    }
    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if small::fits(&l) {
            return small::dealloc(p, l.size());
        }
        #[cfg(target_os = "linux")]
        if large(&l) {
            return big::dealloc(p, l.size());
        }
        System.dealloc(p, l)
    }
    #[inline]
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let new = Layout::from_size_align_unchecked(n, l.align());
        match (small::fits(&l), small::fits(&new)) {
            #[cfg(target_os = "linux")]
            (false, false) if large(&l) && large(&new) => big::realloc(p, l.size(), n),
            (false, false) if !large(&l) && !large(&new) => {
                let p = System.realloc(p, l, n);
                advise(p, n);
                p
            }
            (true, true) if small::same(l.size(), n) => p,
            _ => {
                let q = self.alloc(new);
                if !q.is_null() {
                    std::ptr::copy_nonoverlapping(p, q, l.size().min(n));
                    self.dealloc(p, l);
                }
                q
            }
        }
    }
}
