//! Pictures to draw on, used again and again. New memory costs more than
//! most drawing: the system clears it and hands it out page by page. Those
//! in here are empty, and to get them so, only what was drawn on is cleared.

use super::canvas::IRect;
use std::sync::Mutex;
use tiny_skia::{IntSize, Pixmap};

/// Bytes to keep at most.
const KEEP: usize = 64 << 20;
/// Below this, the allocator does as well.
const SMALL: usize = 64 << 10;

/// The oldest first.
static FREE: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// An empty picture.
pub fn take(w: u32, h: u32) -> Option<Pixmap> {
    let size = IntSize::from_wh(w, h)?;
    let len = w as usize * h as usize * 4;
    if len >= SMALL {
        let mut free = FREE.lock().unwrap();
        if let Some(i) = free.iter().rposition(|v| v.len() == len) {
            let v = free.remove(i);
            drop(free);
            debug_assert!(v.iter().all(|&b| b == 0));
            return Pixmap::from_vec(v, size);
        }
    }
    Pixmap::new(w, h)
}

/// Back for others; only `part` of it may be other than empty.
pub fn give(p: Pixmap, part: IRect) {
    let (w, h) = (p.width() as i32, p.height() as i32);
    let mut v = p.take();
    if v.len() < SMALL || v.len() > KEEP {
        return;
    }
    let part = part.intersect(&IRect { x: 0, y: 0, w, h });
    if !part.is_empty() {
        let (a, n) = (part.x as usize * 4, part.w as usize * 4);
        for row in v.chunks_exact_mut(w as usize * 4).skip(part.y as usize).take(part.h as usize) {
            row[a..a + n].fill(0);
        }
    }
    let mut free = FREE.lock().unwrap();
    free.push(v);
    let mut sum: usize = free.iter().map(|v| v.len()).sum();
    while sum > KEEP {
        sum -= free.remove(0).len();
    }
}

/// Let go of all: nothing more to draw for now.
pub fn clear() {
    let all = std::mem::take(&mut *FREE.lock().unwrap());
    drop(all);
}
