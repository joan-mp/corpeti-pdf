//! A layer's pixels plus a queue of solid shapes and glyphs waiting to be
//! drawn on them. The queue is rasterized in horizontal bands, in parallel
//! when there is enough of it, always in paint order within a band. Anything
//! else that touches the pixels goes through [`Surface::px`], which drains
//! the queue first.

use super::canvas::IRect;
use super::fill::{Cov, Line, Scratch, Shape, SolidBlend};
use super::path::UPath;
use super::GlyphMask;
use crate::geom::Matrix;
use rayon::prelude::*;
use std::cell::RefCell;
use std::sync::Arc;
use tiny_skia::{Mask, Pixmap};

enum What {
    Shape(Shape),
    Glyph(Arc<GlyphMask>),
}

struct Item {
    what: What,
    /// Visible part, in layer pixels.
    r: IRect,
    /// Layer position of the shape's or glyph's own origin.
    origin: (i32, i32),
    blend: SolidBlend,
    /// Index into `masks`, or none.
    mask: u32,
}

const NONE: u32 = u32::MAX;
const BAND: usize = 32;
/// Lines queued before drawing: bounds the queue's memory.
const MAX_LINES: usize = 1 << 18;
const MAX_ITEMS: usize = 1 << 16;
/// Each mask covers the whole layer.
const MAX_MASKS: usize = 8;

pub struct Surface {
    pix: Pixmap,
    lines: Vec<Line>,
    items: Vec<Item>,
    masks: Vec<Arc<Mask>>,
    /// Rough drawing time of the queue in nanoseconds.
    cost: usize,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::default();
}

impl Surface {
    pub fn new(pix: Pixmap) -> Surface {
        Surface { pix, lines: Vec::new(), items: Vec::new(), masks: Vec::new(), cost: 0 }
    }

    pub fn width(&self) -> u32 {
        self.pix.width()
    }

    pub fn height(&self) -> u32 {
        self.pix.height()
    }

    /// The pixels, up to date.
    pub fn px(&mut self) -> &mut Pixmap {
        self.flush();
        &mut self.pix
    }

    pub fn into_pixmap(mut self) -> Pixmap {
        self.flush();
        self.pix
    }

    /// Queue a filled path. `m` maps to layer pixels; `r` is the part to draw.
    pub fn fill(&mut self, path: &UPath, m: &Matrix, r: IRect, even_odd: bool, blend: SolidBlend, mask: Option<Arc<Mask>>) {
        let Some(shape) = Shape::new(path, m, r, even_odd, &mut self.lines) else { return };
        let cost = 100 + shape.cost();
        self.push(Item { what: What::Shape(shape), r, origin: (r.x, r.y), blend, mask: NONE }, mask, cost);
    }

    /// Queue a glyph whose mask starts at `origin`; `r` is the part to draw.
    pub fn glyph(&mut self, g: Arc<GlyphMask>, origin: (i32, i32), r: IRect, blend: SolidBlend, mask: Option<Arc<Mask>>) {
        let cost = 50 + r.h as usize * 10;
        self.push(Item { what: What::Glyph(g), r, origin, blend, mask: NONE }, mask, cost);
    }

    fn push(&mut self, mut item: Item, mask: Option<Arc<Mask>>, cost: usize) {
        if let Some(m) = mask {
            let known = self.masks.iter().rposition(|k| Arc::ptr_eq(k, &m));
            item.mask = known.unwrap_or_else(|| {
                self.masks.push(m);
                self.masks.len() - 1
            }) as u32;
        }
        self.items.push(item);
        self.cost += cost;
        if self.lines.len() > MAX_LINES || self.items.len() >= MAX_ITEMS || self.masks.len() > MAX_MASKS {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.items.is_empty() {
            return;
        }
        let (w, h) = (self.pix.width() as usize, self.pix.height() as usize);
        let (items, lines, masks) = (&self.items, &self.lines, &self.masks);
        let px = self.pix.data_mut();
        if self.cost < 150_000 {
            SCRATCH.with_borrow_mut(|s| {
                for it in items {
                    it.draw(s, lines, masks, px, w, 0, h);
                }
            });
        } else {
            let mut bands: Vec<Vec<u32>> = vec![Vec::new(); h.div_ceil(BAND)];
            for (i, it) in items.iter().enumerate() {
                for b in &mut bands[it.r.y as usize / BAND..=(it.r.y + it.r.h - 1) as usize / BAND] {
                    b.push(i as u32);
                }
            }
            px.par_chunks_mut(w * 4 * BAND).zip(&bands).enumerate().with_max_len(1).for_each(|(b, (px, list))| {
                SCRATCH.with_borrow_mut(|s| {
                    let top = b * BAND;
                    let solid: usize = list.iter().map(|&i| &items[i as usize]).filter(|i| i.hides()).map(|i| i.r.w as usize * (i.r.h as usize).min(BAND)).sum();
                    if solid > px.len() / 4 * 3 {
                        return draw_visible(items, list, s, lines, masks, px, w, top);
                    }
                    for &i in list {
                        items[i as usize].draw(s, lines, masks, px, w, top, top + px.len() / (w * 4));
                    }
                });
            });
        }
        self.items.clear();
        self.lines.clear();
        self.masks.clear();
        self.cost = 0;
    }
}

/// Which pixels of a band are final, as what is on top of them is opaque.
struct Done {
    words: usize,
    bits: Vec<u64>,
    /// Pixels that are not.
    left: usize,
}

impl Done {
    /// The words that hold x0..x1 of a row, and which of their bits do.
    fn masks(&self, y: usize, x0: usize, x1: usize) -> impl Iterator<Item = (usize, u64)> + use<> {
        let (a, b, at) = (x0 / 64, (x1 - 1) / 64, y * self.words);
        (a..=b).map(move |i| {
            let lo = if i == a { !0 << (x0 % 64) } else { !0 };
            let hi = if i == b { !0 >> (63 - (x1 - 1) % 64) } else { !0 };
            (at + i, lo & hi)
        })
    }

    fn has(&self, y: usize, x0: usize, x1: usize) -> bool {
        self.masks(y, x0, x1).all(|(i, m)| self.bits[i] & m == m)
    }

    fn add(&mut self, y: usize, x0: usize, x1: usize) {
        for (i, m) in self.masks(y, x0, x1) {
            self.left -= (m & !self.bits[i]).count_ones() as usize;
            self.bits[i] |= m;
        }
    }
}

/// Draw a band in which shapes pile up: go through them from the top one
/// down, and leave out what is hidden. The pixels are the same.
#[allow(clippy::too_many_arguments)]
fn draw_visible(items: &[Item], list: &[u32], s: &mut Scratch, lines: &[Line], masks: &[Arc<Mask>], px: &mut [u8], w: usize, top: usize) {
    let rows = px.len() / (w * 4);
    let words = w.div_ceil(64);
    let mut done = Done { words, bits: vec![0; words * rows], left: w * rows };
    // Coverage of the solid shapes that show, in pieces: first pixel, length,
    // and either one value or where its values start in `cells`.
    let mut spans: Vec<(u32, u32, Result<u8, u32>)> = Vec::new();
    let mut cells: Vec<u8> = Vec::new();
    // What to draw, the top one first; solid shapes with their pieces.
    let mut show: Vec<(u32, std::ops::Range<usize>)> = Vec::new();
    for &i in list.iter().rev() {
        if done.left == 0 {
            break;
        }
        let it = &items[i as usize];
        let r = it.r;
        let (x0, x1) = (r.x as usize, (r.x + r.w) as usize);
        let (ya, yb) = ((r.y as usize).max(top), ((r.y + r.h) as usize).min(top + rows));
        if (ya..yb).all(|y| done.has(y - top, x0, x1)) {
            continue;
        }
        let from = spans.len();
        if let (true, What::Shape(shape)) = (it.hides(), &it.what) {
            shape.draw(s, lines, ya - r.y as usize..yb - r.y as usize, &mut |x, y, n, cov: Cov| {
                let (x, y) = (x0 + x, r.y as usize + y - top);
                if done.has(y, x, x + n) {
                    return;
                }
                let k = match cov {
                    Cov::Run(_, k) => {
                        if k == 255 {
                            done.add(y, x, x + n);
                        }
                        Ok(k)
                    }
                    Cov::Cells(c) => {
                        cells.extend_from_slice(c);
                        for (j, _) in c.as_chunks::<8>().0.iter().enumerate().filter(|(_, c)| **c == [255; 8]) {
                            done.add(y, x + j * 8, x + j * 8 + 8);
                        }
                        Err((cells.len() - n) as u32)
                    }
                };
                spans.push(((y * w + x) as u32, n as u32, k));
            });
            if spans.len() == from {
                continue;
            }
        }
        show.push((i, from..spans.len()));
    }
    for (i, r) in show.into_iter().rev() {
        let it = &items[i as usize];
        if !it.hides() {
            it.draw(s, lines, masks, px, w, top, top + rows);
            continue;
        }
        for &(o, n, k) in &spans[r] {
            let (o, n) = (o as usize, n as usize);
            let cov = match k {
                Ok(k) => Cov::Run(n, k),
                Err(at) => Cov::Cells(&cells[at as usize..at as usize + n]),
            };
            it.blend.blend(&mut px[o * 4..(o + n) * 4], cov, None);
        }
    }
}

impl Item {
    /// Whether nothing shows through where it covers a pixel in full.
    fn hides(&self) -> bool {
        self.mask == NONE && self.blend.opaque() && matches!(self.what, What::Shape(_))
    }

    /// Draw the rows top..bottom of the layer; `px` starts at `top`.
    fn draw(&self, s: &mut Scratch, lines: &[Line], masks: &[Arc<Mask>], px: &mut [u8], w: usize, top: usize, bottom: usize) {
        let mask = (self.mask != NONE).then(|| masks[self.mask as usize].data());
        let r = self.r;
        let (ya, yb) = ((r.y as usize).max(top), ((r.y + r.h) as usize).min(bottom));
        if ya >= yb {
            return;
        }
        match &self.what {
            What::Shape(shape) => {
                let ry = r.y as usize;
                shape.draw(s, lines, ya - ry..yb - ry, &mut |x, y, n, cov: Cov| {
                    let (x, y) = (r.x as usize + x, ry + y);
                    let o = (y - top) * w + x;
                    self.blend.blend(&mut px[o * 4..(o + n) * 4], cov, mask.map(|m| &m[y * w + x..y * w + x + n]));
                });
            }
            What::Glyph(g) => {
                let n = r.w as usize;
                for y in ya..yb {
                    let c = (y as i32 - self.origin.1) as usize * g.w as usize + (r.x - self.origin.0) as usize;
                    let x = r.x as usize;
                    let o = (y - top) * w + x;
                    self.blend.blend(&mut px[o * 4..(o + n) * 4], Cov::Cells(&g.cov[c..c + n]), mask.map(|m| &m[y * w + x..y * w + x + n]));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is hidden is left out, and nobody can tell.
    #[test]
    fn piles_look_the_same_as_drawn_one_by_one() {
        let mut seed = 5u64;
        let mut rnd = |a: f64, b: f64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            a + (b - a) * (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let (w, h) = (203, 150);
        let new = || Surface::new(Pixmap::new(w, h).unwrap());
        let (mut all, mut each) = (new(), new());
        for i in 0..3000 {
            let mut p = UPath::default();
            p.move_to(rnd(-50.0, 250.0), rnd(-50.0, 200.0));
            for _ in 0..2 + i % 3 {
                p.line_to(rnd(-50.0, 250.0), rnd(-50.0, 200.0));
            }
            p.close();
            let r = IRect { x: rnd(0.0, 100.0) as i32, y: rnd(0.0, 70.0) as i32, w: rnd(1.0, 103.0) as i32, h: rnd(1.0, 80.0) as i32 };
            let m = Matrix::translate(-r.x as f64 * 0.0, 0.0);
            let b = SolidBlend::new([rnd(0.0, 1.0) as f32, rnd(0.0, 1.0) as f32, 0.3], if i % 4 == 0 { 0.5 } else { 1.0 });
            all.fill(&p, &m, r, i % 5 == 0, b, None);
            each.fill(&p, &m, r, i % 5 == 0, b, None);
            each.flush();
        }
        assert!(all.cost > 150_000, "drawn in bands");
        assert!(all.px().data() == each.px().data());
    }
}
