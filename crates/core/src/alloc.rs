//! The system's allocator, but large blocks are asked for in pages of 2 MB.
//! Each page is handed out on first touch, and all threads of a program
//! queue for that: with twenty of them, a page of 4 KB takes longer to get
//! than to fill.

use std::alloc::{GlobalAlloc, Layout, System};

/// `#[global_allocator] static ALLOC: Large = Large;`
pub struct Large;

/// Blocks from here on.
const FROM: usize = 1 << 20;

#[cfg(target_os = "linux")]
fn advise(p: *mut u8, len: usize) {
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
fn advise(_: *mut u8, _: usize) {}

// SAFETY: all blocks are the system's.
unsafe impl GlobalAlloc for Large {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        advise(p, l.size());
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(l);
        advise(p, l.size());
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let p = System.realloc(p, l, n);
        advise(p, n);
        p
    }
}
