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

impl Item {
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
