//! Large blocks of memory: layers, images, unpacked streams. Each is the
//! system's own, and goes back to it when freed. The usual allocator keeps
//! them in pieces instead, hundreds of megabytes after some scrolling, to save
//! the time that new pages take. In large pages they take next to none; for
//! that a block has to begin where a large page does. To keep some of the
//! freed ones besides (8 to 64 MB) made nothing faster.

use std::ptr::null_mut;

/// Blocks from here on.
pub const FROM: usize = 2 << 20;
/// Large pages of the system.
const PAGE: usize = 2 << 20;

/// In whole pages, also where those have 64 KB. The end gets a large page if
/// it takes most of one: in small ones it would be hundreds of faults.
#[inline]
fn room(size: usize) -> usize {
    if size % PAGE > PAGE / 4 * 3 {
        return size.next_multiple_of(PAGE);
    }
    (size + 0xffff) & !0xffff
}

/// All zeros, and it begins where a large page does.
///
/// SAFETY: as of `GlobalAlloc::alloc`, for sizes from `FROM` on and
/// alignments up to it.
pub unsafe fn alloc(size: usize) -> *mut u8 {
    let len = room(size);
    let all = len + PAGE;
    let p = libc::mmap(null_mut(), all, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
    if p == libc::MAP_FAILED {
        return null_mut();
    }
    let p = p as usize;
    let at = (p + PAGE - 1) & !(PAGE - 1);
    if at > p {
        libc::munmap(p as *mut _, at - p);
    }
    if p + all > at + len {
        libc::munmap((at + len) as *mut _, p + all - at - len);
    }
    libc::madvise(at as *mut _, len, libc::MADV_HUGEPAGE);
    at as *mut u8
}

/// SAFETY: as of `GlobalAlloc::dealloc`, for what `alloc` gave.
pub unsafe fn dealloc(p: *mut u8, size: usize) {
    libc::munmap(p.cast(), room(size));
}

/// SAFETY: as of `GlobalAlloc::realloc`, both sizes from `FROM` on.
pub unsafe fn realloc(p: *mut u8, size: usize, new: usize) -> *mut u8 {
    let (a, b) = (room(size), room(new));
    if a == b {
        return p;
    }
    // Only the rest is moved or given back, if there is space behind it.
    let q = libc::mremap(p.cast(), a, b, 0);
    if q != libc::MAP_FAILED {
        return q.cast();
    }
    // Else it goes elsewhere, large pages and all, without a copy.
    let to = alloc(new);
    if to.is_null() {
        return to;
    }
    let q = libc::mremap(p.cast(), a, b, libc::MREMAP_MAYMOVE | libc::MREMAP_FIXED, to);
    if q != libc::MAP_FAILED {
        return q.cast();
    }
    std::ptr::copy_nonoverlapping(p, to, size.min(new));
    dealloc(p, size);
    to
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_blocks_are_apart() {
        std::thread::scope(|s| {
            for t in 0..6usize {
                s.spawn(move || unsafe {
                    let mut v = t as u32 + 1;
                    let mut own: Vec<(usize, usize, u8)> = Vec::new();
                    let ends = |p: usize, n: usize| [p as *mut u8, (p + n / 2) as *mut u8, (p + n - 1) as *mut u8];
                    for _ in 0..600 {
                        v = v.wrapping_mul(1664525).wrapping_add(1013904223);
                        let (n, c) = (FROM + (v >> 8) as usize % (6 << 20), (v >> 24) as u8 | 1);
                        if own.len() < 4 {
                            let p = alloc(n) as usize;
                            assert!(p != 0 && p % PAGE == 0);
                            assert!(ends(p, n).iter().all(|b| **b == 0));
                            ends(p, n).iter().for_each(|b| **b = c);
                            own.push((p, n, c));
                        } else {
                            let (p, m, c) = own.swap_remove(v as usize % 4);
                            assert!(ends(p, m).iter().all(|b| **b == c));
                            if v >> 30 == 0 {
                                let q = realloc(p as *mut u8, m, n) as usize;
                                assert!(*(q as *const u8) == c);
                                ends(q, n).iter().for_each(|b| **b = c);
                                own.push((q, n, c));
                            } else {
                                dealloc(p as *mut u8, m);
                            }
                        }
                    }
                    own.into_iter().for_each(|(p, n, _)| dealloc(p as *mut u8, n));
                });
            }
        });
    }
}
