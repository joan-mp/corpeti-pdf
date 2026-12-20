//! Raster device: a stack of layers (transparency groups, soft-mask builds)
//! over tiny-skia, with clip masks and soft masks combined lazily.

use super::clip::Clip;
use super::fill::SolidBlend;
use super::later::{Due, Later, Soon};
use super::pool;
use super::path::UPath;
use super::pen::Pen;
use super::sample::{Coming, Image, Place, Texels};
use super::surface::{Drawing, Paint as Ink, Picture, Surface, Through, Veil};
use crate::geom::Matrix;
use crate::hash::HashMap;
use rayon::prelude::*;
use std::sync::Arc;
use tiny_skia::{BlendMode, FillRule, Mask, Pixmap, PixmapPaint, Transform};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl IRect {
    pub fn intersect(&self, o: &IRect) -> IRect {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = (self.x + self.w).min(o.x + o.w);
        let y1 = (self.y + self.h).min(o.y + o.h);
        IRect { x: x0, y: y0, w: (x1 - x0).max(0), h: (y1 - y0).max(0) }
    }
    /// What holds both.
    pub fn unite(&self, o: &IRect) -> IRect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        IRect { x, y, w: (self.x + self.w).max(o.x + o.w) - x, h: (self.y + self.h).max(o.y + o.h) - y }
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn from_rect(r: &crate::geom::Rect) -> IRect {
        let clampf = |v: f64| v.clamp(-1e8, 1e8);
        let x0 = clampf(r.x0).floor() as i32;
        let y0 = clampf(r.y0).floor() as i32;
        let x1 = clampf(r.x1).ceil() as i32;
        let y1 = clampf(r.y1).ceil() as i32;
        IRect { x: x0, y: y0, w: (x1 - x0).max(0), h: (y1 - y0).max(0) }
    }
}

/// A soft mask in device space: coverage values for `rect`, `outside` elsewhere.
pub struct SoftMask {
    pub rect: IRect,
    pub data: Arc<Soon<Vec<u8>>>,
    pub outside: u8,
    pub id: u64,
}

impl SoftMask {
    /// Once it is there.
    pub fn data(&self) -> &[u8] {
        self.data.get().unwrap()
    }
}

#[derive(Clone)]
struct ClipState {
    /// Device-space bounds of the clip.
    rect: IRect,
    /// Its shape within the owning layer (None = all of `rect`).
    path: Option<Arc<Clip>>,
    id: u64,
}

pub enum LayerKind {
    Page,
    Group { blend: BlendMode, alpha: f32, smask: Option<Arc<SoftMask>>, knockout: bool, isolated: bool },
    /// Rendering a soft mask's group.
    MaskBuild { luminosity: bool, backdrop: [f32; 3], transfer: Option<Vec<u8>> },
}

/// Clips there were. Maps cut each of their shapes with the same frame, and
/// draw several things in the same outline.
#[derive(Default)]
struct Known {
    by: HashMap<u64, Cutting>,
    /// Lines of all of them.
    lines: usize,
}

struct Cutting {
    /// What was cut.
    rect: IRect,
    from: Option<Arc<Clip>>,
    to: ClipState,
}

impl Known {
    const MOST: usize = 1024;
    const MOST_LINES: usize = 1 << 19;

    fn get(&self, key: u64, from: &ClipState, with: impl Fn(&Clip) -> bool) -> Option<ClipState> {
        let c = self.by.get(&key)?;
        let same = match (&c.from, &from.path) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        (same && c.rect == from.rect && c.to.path.as_ref().is_some_and(|p| with(p))).then(|| c.to.clone())
    }

    /// What is forgotten when must not depend on time, or pictures would.
    fn add(&mut self, key: u64, from: ClipState, to: ClipState) {
        let lines = to.path.as_ref().map_or(0, |p| p.lines);
        if self.by.len() >= Self::MOST || self.lines + lines > Self::MOST_LINES {
            self.by.clear();
            self.lines = 0;
        }
        self.lines += lines;
        self.by.insert(key, Cutting { rect: from.rect, from: from.path, to });
    }
}

struct Layer {
    known: Known,
    pix: Surface,
    rect: IRect,
    kind: LayerKind,
    clips: Vec<ClipState>,
    /// Clip-stack depth of the parent layer when this layer was pushed.
    parent_clip_depth: usize,
    /// Knockout group: each element composites with the group's initial
    /// backdrop instead of the elements before it.
    knockout: bool,
    /// What lies under a non-isolated group, for blending with. Made when
    /// first needed: it cannot change while the group is open.
    backdrop: Option<Arc<Soon<Pixmap>>>,
    /// How much of each pixel the elements cover, whatever their opacity.
    /// Kept for groups that are elements of a knockout group.
    shape: Option<Vec<u8>>,
}

impl Layer {
    /// Whether elements blend only with what is in the layer.
    fn isolated(&self) -> bool {
        !matches!(self.kind, LayerKind::Group { isolated: false, .. })
    }
}

pub struct Canvas {
    layers: Vec<Layer>,
    page: IRect,
    next_id: u64,
    /// Cached combined mask: (layer index, clip id, smask id) -> mask.
    combo: Option<((usize, u64, u64), Arc<Mask>)>,
    /// Keep clips as their bounding boxes: enough where nothing is drawn.
    pub(super) boxes: bool,
}

/// What a canvas for a part of the page begins with.
pub struct Seed {
    page: IRect,
    rect: IRect,
    size: (u32, u32),
    clip: ClipState,
    next_id: u64,
}

impl Seed {
    /// One that only keeps what is drawn, if not given a surface.
    pub fn canvas(&self, on: Option<Surface>) -> Canvas {
        if let Some(c) = &self.clip.path {
            c.keep();
        }
        Canvas {
            page: self.page,
            layers: vec![Layer { known: Known::default(), pix: on.unwrap_or_else(|| Surface::recording(self.size)), rect: self.rect, kind: LayerKind::Page, clips: vec![self.clip.clone()], parent_clip_depth: 0, knockout: false, backdrop: None, shape: None }],
            next_id: self.next_id,
            combo: None,
            boxes: false,
        }
    }
}

impl Canvas {
    pub fn new(w: u32, h: u32, background: Option<[u8; 4]>) -> Option<Canvas> {
        let mut pix = pool::take(w.max(1), h.max(1))?;
        if let Some(bg) = background {
            pix.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));
        }
        let rect = IRect { x: 0, y: 0, w: w as i32, h: h as i32 };
        Some(Canvas {
            page: rect,
            layers: vec![Layer { known: Known::default(), pix: Surface::new(pix), rect, kind: LayerKind::Page, clips: vec![ClipState { rect, path: None, id: 0 }], parent_clip_depth: 0, knockout: false, backdrop: None, shape: None }],
            next_id: 1,
            combo: None,
            boxes: false,
        })
    }

    pub fn into_pixmap(mut self) -> Pixmap {
        self.layers.swap_remove(0).pix.into_pixmap()
    }

    /// What is drawn, finished on other cores.
    pub(super) fn into_coming(mut self, cancel: &super::Cancel) -> Coming {
        coming(self.layers.swap_remove(0).pix, cancel)
    }

    pub fn page_rect(&self) -> IRect {
        self.page
    }

    /// Whether what comes next can be drawn apart from what there is: it
    /// must not depend on that.
    pub fn parts(&self) -> bool {
        !self.boxes && !self.special() && self.top().isolated()
    }

    /// Somewhere to draw what comes next. Not two of them at once have the
    /// same `number`.
    pub fn seed(&self, number: u64) -> Seed {
        let l = self.top();
        Seed { page: self.page, rect: l.rect, size: (l.pix.width(), l.pix.height()), clip: l.clips.last().unwrap().clone(), next_id: number << 32 }
    }

    pub fn add(&mut self, d: Arc<dyn Drawing>) {
        self.layers.last_mut().unwrap().pix.add(d);
    }

    pub fn into_surface(mut self) -> Surface {
        self.layers.swap_remove(0).pix
    }

    fn top(&self) -> &Layer {
        self.layers.last().unwrap()
    }

    /// Device-space bounds of the current clip.
    pub fn clip_rect(&self) -> IRect {
        self.top().clips.last().unwrap().rect
    }

    pub fn clip_is_empty(&self) -> bool {
        self.clip_rect().is_empty()
    }

    pub fn save(&mut self) {
        let l = self.layers.last_mut().unwrap();
        let c = l.clips.last().unwrap().clone();
        if let Some(p) = &c.path {
            p.keep();
        }
        l.clips.push(c);
    }

    pub fn clip_depth(&self) -> usize {
        self.top().clips.len()
    }

    /// Restore the clip stack to a given depth (for unbalanced q/Q).
    pub fn restore_to(&mut self, depth: usize) {
        let l = self.layers.last_mut().unwrap();
        while l.clips.len() > depth.max(1) {
            l.clips.pop();
        }
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Nothing is inside the clip any more.
    pub fn clip_all(&mut self) {
        let id = self.new_id();
        *self.layers.last_mut().unwrap().clips.last_mut().unwrap() = ClipState { rect: IRect { x: 0, y: 0, w: 0, h: 0 }, path: None, id };
    }

    /// Intersect the clip with a path that `m` takes to device space.
    pub fn clip_path(&mut self, path: &UPath, m: &Matrix, rule: FillRule) {
        self.clip_path_aa(path, m, rule, true)
    }

    /// Clip; `aa = false` gives a hard-edged clip (tiles that abut leave no seams).
    pub fn clip_path_aa(&mut self, path: &UPath, m: &Matrix, rule: FillRule, aa: bool) {
        let b = path.device_bounds(m);
        let l = self.layers.last_mut().unwrap();
        let cur = l.clips.last_mut().unwrap();
        let finite = b.x0.is_finite() && b.x1.is_finite() && b.y0.is_finite() && b.y1.is_finite();
        let rect = cur.rect.intersect(&IRect::from_rect(&b));
        if rect.is_empty() || !finite {
            return self.clip_all();
        }
        let upright = if self.boxes { None } else { path.as_rect(m) };
        let c = cur.rect;
        if upright.is_some_and(|r| r.x0 <= c.x as f64 && r.y0 <= c.y as f64 && r.x1 >= (c.x + c.w) as f64 && r.y1 >= (c.y + c.h) as f64)
            || (!self.boxes && upright.is_none() && path.covers_rect(m, &crate::geom::Rect::new(c.x as f64, c.y as f64, (c.x + c.w) as f64, (c.y + c.h) as f64)))
        {
            // All of it stays.
            return;
        }
        self.next_id += 1;
        let id = self.next_id;
        let sharp = |v: f64| (v - v.round()).abs() < 1e-3;
        if self.boxes {
            *cur = ClipState { rect, path: None, id };
            return;
        }
        // Rectangles of whole pixels need no path.
        if let Some(r) = upright.filter(|r| cur.path.is_none() && sharp(r.x0) && sharp(r.y0) && sharp(r.x1) && sharp(r.y1)) {
            let whole = crate::geom::Rect::new(r.x0.round(), r.y0.round(), r.x1.round(), r.y1.round());
            *cur = ClipState { rect: c.intersect(&IRect::from_rect(&whole)), path: None, id };
            return;
        }
        let local = |r: IRect| IRect { x: r.x - l.rect.x, y: r.y - l.rect.y, ..r };
        let to = m.then(&Matrix::translate(-l.rect.x as f64, -l.rect.y as f64));
        let even_odd = rule == FillRule::EvenOdd;
        let key = path.hash() ^ cur.path.as_ref().map_or(0, |p| Arc::as_ptr(p) as u64).rotate_left(17);
        if let Some(k) = l.known.get(key, cur, |p| p.cut_with(path, &to, even_odd, aa)) {
            // It may come after others that were cut from it.
            k.path.iter().for_each(|p| p.keep());
            *cur = k;
            return;
        }
        let from = cur.clone();
        let before = cur.path.take().unwrap_or_else(|| Clip::rect(local(c.intersect(&l.rect)), (l.pix.width(), l.pix.height())));
        let new = before.cut(path.clone(), to, even_odd, aa, local(rect));
        l.pix.clipped(&new);
        *cur = ClipState { rect, path: Some(new.clone()), id };
        // Others may be worked out for the whole layer, and are large then.
        if !new.far() {
            l.known.add(key, from, cur.clone());
        }
    }

    /// The mask to use for drawing into the top layer: clip ∩ soft mask.
    fn draw_mask(&mut self, smask: Option<&Arc<SoftMask>>) -> Option<Arc<Mask>> {
        let li = self.layers.len() - 1;
        let clip = self.layers[li].clips.last().unwrap().clone();
        let need_rect_mask = {
            let l = &self.layers[li];
            let full = clip.rect.intersect(&l.rect) == l.rect;
            !full && clip.path.is_none()
        };
        if smask.is_none() && !need_rect_mask {
            return clip.path.map(|p| p.mask());
        }
        let sid = smask.map(|s| s.id).unwrap_or(0);
        let key = (li, clip.id, sid);
        if let Some((k, m)) = &self.combo {
            if *k == key {
                return Some(m.clone());
            }
        }
        let l = &self.layers[li];
        let (lw, lh) = (l.pix.width() as i32, l.pix.height() as i32);
        let mut data: Vec<u8> = match &clip.path {
            Some(p) => p.mask().data().to_vec(),
            None => {
                let mut d = vec![0u8; (lw * lh) as usize];
                let r = clip.rect.intersect(&l.rect);
                for y in r.y..r.y + r.h {
                    let row = ((y - l.rect.y) * lw) as usize;
                    let a = row + (r.x - l.rect.x) as usize;
                    d[a..a + r.w as usize].fill(255);
                }
                d
            }
        };
        if let Some(sm) = smask {
            sm.data.wait();
            let sm_data = sm.data();
            let (lrx, lry) = (l.rect.x, l.rect.y);
            let (smx, smy, smw, smh, outside) = (sm.rect.x, sm.rect.y, sm.rect.w, sm.rect.h, sm.outside);
            let lw_u = lw as usize;
            let x_lo = (smx - lrx).clamp(0, lw) as usize;
            let x_hi = (smx + smw - lrx).clamp(0, lw) as usize;
            let row_op = |(y, row): (usize, &mut [u8])| {
                let dy = y as i32 + lry;
                if dy < smy || dy >= smy + smh || x_lo >= x_hi {
                    if outside == 0 {
                        row.fill(0);
                    } else if outside != 255 {
                        let o = outside as u32;
                        for d in row.iter_mut() {
                            *d = div255(*d as u32 * o) as u8;
                        }
                    }
                    return;
                }
                if x_lo > 0 {
                    if outside == 0 {
                        row[..x_lo].fill(0);
                    } else if outside != 255 {
                        let o = outside as u32;
                        for d in &mut row[..x_lo] {
                            *d = div255(*d as u32 * o) as u8;
                        }
                    }
                }
                let sm_off = ((dy - smy) * smw + (x_lo as i32 + lrx - smx)) as usize;
                let src = &sm_data[sm_off..sm_off + (x_hi - x_lo)];
                for (d, &v) in row[x_lo..x_hi].iter_mut().zip(src) {
                    *d = div255(*d as u32 * v as u32) as u8;
                }
                if x_hi < lw_u {
                    if outside == 0 {
                        row[x_hi..].fill(0);
                    } else if outside != 255 {
                        let o = outside as u32;
                        for d in &mut row[x_hi..] {
                            *d = div255(*d as u32 * o) as u8;
                        }
                    }
                }
            };
            if data.len() >= 16384 {
                data.par_chunks_mut(lw_u).enumerate().for_each(row_op);
            } else {
                data.chunks_mut(lw_u).enumerate().for_each(row_op);
            }
        }
        let m = Arc::new(Mask::from_vec(data, tiny_skia::IntSize::from_wh(lw as u32, lh as u32).unwrap()).unwrap());
        self.combo = Some((key, m.clone()));
        Some(m)
    }

    /// Draw one element, bounded by `region`, into the top layer. `draw`
    /// paints it on a surface given the device position of its corner, the
    /// blend mode and a mask of the surface's size. `opacity` is the part of
    /// its alpha that is not shape.
    fn element(
        &mut self,
        region: IRect,
        opacity: f32,
        blend: BlendMode,
        smask: Option<&Arc<SoftMask>>,
        shape: Option<&[u8]>,
        draw: &dyn Fn(&mut Surface, (i32, i32), BlendMode, Option<&Arc<Mask>>),
    ) {
        let r = region.intersect(&self.clip_rect()).intersect(&self.top().rect);
        if r.is_empty() {
            return;
        }
        let mask = self.draw_mask(smask);
        // The element by itself.
        let lr = self.top().rect;
        let crop = |m: Arc<Mask>| {
            let mut d = Vec::with_capacity((r.w * r.h) as usize);
            for y in r.y..r.y + r.h {
                let a = ((y - lr.y) * lr.w + r.x - lr.x) as usize;
                d.extend_from_slice(&m.data()[a..a + r.w as usize]);
            }
            Arc::new(Mask::from_vec(d, tiny_skia::IntSize::from_wh(r.w as u32, r.h as u32).unwrap()).unwrap())
        };
        let on_empty = |m: Option<Arc<Mask>>| {
            let mut s = Surface::new(Pixmap::new(r.w as u32, r.h as u32).unwrap());
            draw(&mut s, (r.x, r.y), BlendMode::SourceOver, m.map(crop).as_ref());
            s.into_pixmap()
        };
        let e = on_empty(mask);
        // Its shape: alpha with every opacity taken out.
        let shape: Vec<u8> = match shape {
            Some(s) => match self.draw_mask(None).map(crop) {
                Some(m) => s.iter().zip(m.data()).map(|(&s, &m)| div255(s as u32 * m as u32) as u8).collect(),
                None => s.to_vec(),
            },
            None if opacity <= 0.0 => vec![0; (r.w * r.h) as usize],
            None => {
                let full = smask.map(|_| {
                    let m = self.draw_mask(None);
                    on_empty(m)
                });
                let k = 255.0 / (255.0 * opacity.min(1.0));
                full.as_ref().unwrap_or(&e).data().as_chunks::<4>().0.iter().map(|p| (p[3] as f32 * k + 0.5).min(255.0) as u8).collect()
            }
        };
        let blends = blend != BlendMode::SourceOver && !self.top().isolated();
        let under = blends.then(|| self.make_backdrop(self.layers.len() - 1));
        under.iter().for_each(|u| u.wait());
        let under = under.as_ref().map(|u| u.get().unwrap().data());
        let l = self.layers.last_mut().unwrap();
        let (w, lw) = (r.w as usize, lr.w as usize);
        let (x, top) = ((r.x - lr.x) as usize, (r.y - lr.y) as usize);
        let knockout = l.knockout;
        let rows = l.pix.px().data_mut().par_chunks_exact_mut(lw * 4).enumerate().skip(top).take(r.h as usize);
        rows.zip(shape.par_chunks_exact(w)).with_min_len((16384 / w).max(1)).for_each(|((y, px), shape)| {
            let px = &mut px.as_chunks_mut::<4>().0[x..x + w];
            let e = &e.data().as_chunks::<4>().0[(y - top) * w..][..w];
            let under = under.map(|u| &u.as_chunks::<4>().0[y * lw + x..][..w]);
            composite(px, e, under, knockout.then_some(shape), blend);
        });
        if let Some(total) = &mut l.shape {
            for (total, f) in total.chunks_exact_mut(lw).skip(top).zip(shape.chunks_exact(w)) {
                for (t, &f) in total[x..x + w].iter_mut().zip(f) {
                    *t = (255 - div255((255 - *t as u32) * (255 - f as u32))) as u8;
                }
            }
        }
    }

    /// Composite everything below layer `i`, as far as its groups let it see.
    fn make_backdrop(&mut self, i: usize) -> Arc<Soon<Pixmap>> {
        if let Some(b) = &self.layers[i].backdrop {
            return b.clone();
        }
        let r = self.layers[i].rect;
        let b = match i.checked_sub(1) {
            None => Arc::new(Soon::ready(pool::take(r.w as u32, r.h as u32).unwrap())),
            Some(j) => {
                let under = (!self.layers[j].isolated()).then(|| self.make_backdrop(j));
                let p = &mut self.layers[j];
                // Elements of a knockout group do not see each other.
                p.pix.copy(IRect { x: r.x - p.rect.x, y: r.y - p.rect.y, ..r }, under, p.knockout)
            }
        };
        self.layers[i].backdrop = Some(b.clone());
        b
    }

    /// Whether elements need more than drawing in place.
    pub fn special(&self) -> bool {
        let l = self.top();
        l.knockout || l.shape.is_some()
    }

    /// Whether an element has to be drawn by itself first. Those that hide
    /// what is under them in full (`solid`) replace it anyway, as they have to
    /// in a knockout group.
    fn alone(&self, solid: bool) -> bool {
        let l = self.top();
        l.shape.is_some() || l.knockout && !solid
    }

    /// Fill a path with a solid color, normal blending.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_solid(&mut self, path: &UPath, m: &Matrix, bounds: IRect, even_odd: bool, rgb: [f32; 3], alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        self.fill_with(path, m, bounds, even_odd, opacity(alpha) == 255, alpha, blend, smask, &|_| Ink::Solid(SolidBlend::new(rgb, alpha)));
    }

    /// Fill a path with premultiplied pixels that cover `area`, normal blending.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_pixels(&mut self, path: &UPath, m: &Matrix, area: IRect, even_odd: bool, px: Arc<dyn Texels>, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        self.fill_with(path, m, area, even_odd, false, alpha, blend, smask, &|(ox, oy)| Ink::Pixels(Picture { px: px.clone(), rect: IRect { x: area.x - ox, y: area.y - oy, ..area }, alpha: opacity(alpha) }));
    }

    /// Fill a path with a repeated pattern tile, sampled on demand per band.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_tile(&mut self, path: &UPath, m: &Matrix, area: IRect, even_odd: bool, tile: Arc<Pixmap>, size: (u32, u32), inv: &Matrix, k: u8, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        self.fill_with(path, m, area, even_odd, false, alpha, blend, smask, &|(ox, oy)| {
            Ink::Tile(super::tile::TilePaint {
                tile: tile.clone(),
                size,
                to_cell: Matrix::translate(ox as f64, oy as f64).then(inv),
                k,
                alpha: opacity(alpha),
            })
        });
    }

    /// Fill a path with an image, normal blending. `to_device` is where its
    /// pixels go.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_image(&mut self, path: &UPath, m: &Matrix, px: Arc<dyn Texels>, size: (u32, u32), to_device: &Matrix, smooth: bool, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        let Some(inv) = to_device.invert() else { return };
        let bounds = IRect::from_rect(&path.device_bounds(m));
        self.fill_with(path, m, bounds, false, false, alpha, blend, smask, &|(ox, oy)| Ink::Image(Image { px: px.clone(), size, to_image: Matrix::translate(ox as f64, oy as f64).then(&inv), smooth, alpha: opacity(alpha), tint: None }));
    }

    /// The same for one that may not be decoded yet, on the unit square of
    /// `unit`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_later(&mut self, path: &UPath, m: &Matrix, img: &Arc<Later>, unit: &Matrix, tint: Option<[u8; 3]>, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        let Some(inv) = unit.invert() else { return };
        let bounds = IRect::from_rect(&path.device_bounds(m));
        let sides = (unit.a.hypot(unit.b), unit.c.hypot(unit.d));
        self.fill_with(path, m, bounds, false, false, alpha, blend, smask, &|(ox, oy)| Ink::Later(img.clone(), Place { to_unit: Matrix::translate(ox as f64, oy as f64).then(&inv), sides, tint, alpha: opacity(alpha) }));
    }

    /// `ink` is what to paint with, given the place of the surface; `solid` if
    /// nothing shows through it.
    #[allow(clippy::too_many_arguments)]
    fn fill_with(&mut self, path: &UPath, m: &Matrix, bounds: IRect, even_odd: bool, solid: bool, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>, ink: &dyn Fn((i32, i32)) -> Ink) {
        let Some((r, through, alone)) = self.solid_target(bounds, solid, blend, smask) else { return };
        let fill = |s: &mut Surface, (ox, oy): (i32, i32), through| {
            let m = m.then(&Matrix::translate(-ox as f64, -oy as f64));
            s.fill(path, &m, IRect { x: r.x - ox, y: r.y - oy, ..r }, even_odd, ink((ox, oy)), through);
        };
        if alone {
            return self.element(r, alpha, blend, smask, None, &|s, o, blend, mask| fill(s, o, Through { clip: None, mask: mask.cloned().map(Veil::Whole), blend }));
        }
        let l = self.layers.last_mut().unwrap();
        fill(&mut l.pix, (l.rect.x, l.rect.y), through);
    }

    /// Stroke a path with a solid color. It stays within `bounds`. `solid` if
    /// it has no opacity: `alpha` also stands for the width of thin lines.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stroke(&mut self, path: &UPath, pen: Pen, bounds: IRect, rgb: [f32; 3], solid: bool, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        let Some((r, through, alone)) = self.solid_target(bounds, solid, blend, smask) else { return };
        let pen = Arc::new(pen);
        let stroke = |s: &mut Surface, (ox, oy): (i32, i32), through| {
            let m = pen.on.then(&Matrix::translate(-ox as f64, -oy as f64));
            s.stroke(path, pen.clone(), &m, IRect { x: r.x - ox, y: r.y - oy, ..r }, Ink::Solid(SolidBlend::new(rgb, alpha)), through);
        };
        if alone {
            return self.element(r, alpha, blend, smask, None, &|s, o, blend, mask| stroke(s, o, Through { clip: None, mask: mask.cloned().map(Veil::Whole), blend }));
        }
        let l = self.layers.last_mut().unwrap();
        stroke(&mut l.pix, (l.rect.x, l.rect.y), through);
    }

    /// Draw a coverage mask at `rect` in a solid color.
    pub(super) fn draw_glyph(&mut self, g: Arc<super::GlyphMask>, rect: IRect, rgb: [f32; 3], alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        let Some((r, mask, alone)) = self.solid_target(rect, opacity(alpha) == 255, blend, smask) else { return };
        let glyph = |s: &mut Surface, (ox, oy): (i32, i32), through| {
            s.glyph(g.clone(), (rect.x - ox, rect.y - oy), IRect { x: r.x - ox, y: r.y - oy, ..r }, Ink::Solid(SolidBlend::new(rgb, alpha)), through);
        };
        if alone {
            return self.element(r, alpha, blend, smask, None, &|s, o, blend, mask| glyph(s, o, Through { clip: None, mask: mask.cloned().map(Veil::Whole), blend }));
        }
        let l = self.layers.last_mut().unwrap();
        glyph(&mut l.pix, (l.rect.x, l.rect.y), mask);
    }

    /// The visible part of `bounds` and what to draw it through. A
    /// rectangular clip needs nothing.
    /// The last one tells if the element has to be drawn by itself.
    fn solid_target(&mut self, bounds: IRect, solid: bool, blend: BlendMode, smask: Option<&Arc<SoftMask>>) -> Option<(IRect, Through, bool)> {
        let r = bounds.intersect(&self.clip_rect()).intersect(&self.top().rect);
        if r.is_empty() {
            return None;
        }
        if self.alone(solid && blend == BlendMode::SourceOver && smask.is_none()) {
            return Some((r, Through::default(), true));
        }
        let l = self.top();
        if blend != BlendMode::SourceOver && !l.isolated() && l.pix.under.is_none() {
            let under = self.make_backdrop(self.layers.len() - 1);
            self.layers.last_mut().unwrap().pix.under = Some(under);
        }
        let l = self.top();
        let through = Through { clip: l.clips.last().unwrap().path.clone(), mask: smask.map(|m| Veil::Soft(m.clone(), (l.rect.x, l.rect.y))), blend };
        Some((r, through, false))
    }

    /// Composite a premultiplied RGBA buffer covering device rect `r`.
    pub fn draw_buffer(&mut self, r: IRect, data: Vec<u8>, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        if r.is_empty() || self.clip_is_empty() {
            return;
        }
        let Some(size) = tiny_skia::IntSize::from_wh(r.w as u32, r.h as u32) else { return };
        if data.len() != r.w as usize * r.h as usize * 4 {
            return;
        }
        if !self.special() {
            return self.draw_pixels(r, r, Arc::new(data), alpha, blend, smask);
        }
        let Some(pm) = Pixmap::from_vec(data, size) else { return };
        self.draw_pixmap(r, &pm, alpha, blend, smask, None);
    }

    /// Composite an asynchronous premultiplied RGBA buffer if the layer does
    /// not need special (knockout / non-isolated) handling.
    pub(super) fn draw_pixels_async(&mut self, r: IRect, px: Arc<dyn Texels>, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) -> bool {
        if self.special() {
            return false;
        }
        self.draw_pixels(r, r, px, alpha, blend, smask);
        true
    }

    pub(super) fn is_special(&self) -> bool {
        self.special()
    }

    /// The same, whenever it is needed. Only `part` of
    /// it is not empty.
    fn draw_pixels(&mut self, r: IRect, part: IRect, px: Arc<dyn Texels>, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        let Some((part, through, _)) = self.solid_target(part, false, blend, smask) else { return };
        let l = self.layers.last_mut().unwrap();
        let to = |r: IRect| IRect { x: r.x - l.rect.x, y: r.y - l.rect.y, ..r };
        l.pix.picture(Picture { px, rect: to(r), alpha: opacity(alpha) }, to(part), through);
    }

    fn draw_pixmap(&mut self, r: IRect, pm: &Pixmap, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>, shape: Option<&[u8]>) {
        self.element(r, alpha, blend, smask, shape, &|s, (ox, oy), blend, mask| {
            let paint = PixmapPaint { opacity: alpha, blend_mode: blend, quality: tiny_skia::FilterQuality::Nearest };
            s.px().draw_pixmap(r.x - ox, r.y - oy, pm.as_ref(), &paint, Transform::identity(), mask.map(|m| &**m));
        });
    }

    /// Begin a transparency group (or a soft-mask build) covering `bounds`.
    pub fn push_layer(&mut self, bounds: IRect, kind: LayerKind) {
        let clip = self.clip_rect();
        let rect = bounds.intersect(&clip).intersect(&self.page);
        let rect = if rect.is_empty() { IRect { x: 0, y: 0, w: 1, h: 1 } } else { rect };
        let mut pix = pool::take(rect.w as u32, rect.h as u32).unwrap();
        if let LayerKind::MaskBuild { luminosity: true, backdrop, .. } = &kind {
            pix.fill(tiny_skia::Color::from_rgba(backdrop[0], backdrop[1], backdrop[2], 1.0).unwrap_or(tiny_skia::Color::BLACK));
        }
        // What is in it is cut when it is done, not before.
        let parent = self.layers.last().unwrap();
        let pc = parent.clips.last().unwrap().clone();
        let depth = parent.clips.len();
        let id = self.new_id();
        let knockout = matches!(kind, LayerKind::Group { knockout: true, .. });
        let shape = (matches!(kind, LayerKind::Group { .. }) && self.special()).then(|| vec![0; (rect.w * rect.h) as usize]);
        self.layers.push(Layer { known: Known::default(), pix: Surface::new(pix), rect, kind, clips: vec![ClipState { rect: pc.rect.intersect(&rect), path: None, id }], parent_clip_depth: depth, knockout, backdrop: None, shape });
    }

    /// End a group: composite it onto the layer below.
    pub fn pop_group(&mut self) {
        if self.layers.len() < 2 {
            return;
        }
        let l = self.layers.pop().unwrap();
        let LayerKind::Group { blend, alpha, smask, .. } = l.kind else { return };
        let below = self.layers.last_mut().unwrap();
        below.clips.truncate(l.parent_clip_depth.max(1));
        let (r, shape) = (l.rect, l.shape);
        let Some(shape) = shape else {
            if !self.special() {
                let d = coming(l.pix, &Default::default());
                let part = IRect { x: d.part.x + r.x, y: d.part.y + r.y, ..d.part };
                return self.draw_pixels(r, part, Arc::new(d), alpha, blend, smask.as_ref());
            }
            return self.draw_buffer(r, l.pix.into_pixmap().take(), alpha, blend, smask.as_ref());
        };
        // Shape covers the layer; elements are cut to what is visible.
        let v = r.intersect(&self.clip_rect()).intersect(&self.top().rect);
        let shape: Vec<u8> = (v.y..v.y + v.h).flat_map(|y| {
            let a = ((y - r.y) * r.w + v.x - r.x) as usize;
            shape[a..a + v.w as usize].iter().copied()
        }).collect();
        self.draw_pixmap(r, &l.pix.into_pixmap(), alpha, blend, smask.as_ref(), Some(&shape));
    }

    /// End a soft-mask build and return the mask.
    pub fn pop_mask(&mut self) -> Option<SoftMask> {
        if self.layers.len() < 2 {
            return None;
        }
        let l = self.layers.pop().unwrap();
        let LayerKind::MaskBuild { luminosity, backdrop, transfer } = l.kind else { return None };
        let below = self.layers.last_mut().unwrap();
        below.clips.truncate(l.parent_clip_depth.max(1));
        let mut outside = if luminosity {
            ((0.3 * backdrop[0] + 0.59 * backdrop[1] + 0.11 * backdrop[2]) * 255.0 + 0.5) as u8
        } else {
            0
        };
        if let Some(tr) = &transfer {
            outside = tr[outside as usize];
        }
        let (_, data) = l.pix.later(move |d| {
            let px = d.pix.data().as_chunks::<4>().0;
            let mut data = vec![0u8; px.len()];
            const K0: u32 = (0.3f32 * 65536.0) as u32;
            const K1: u32 = (0.59f32 * 65536.0) as u32;
            const K2: u32 = (0.11f32 * 65536.0) as u32;
            let tr = transfer.as_deref();
            let fill_chunk = |(dst, src): (&mut [u8], &[[u8; 4]])| {
                match (luminosity, tr) {
                    (true, Some(t)) => {
                        for (o, p) in dst.iter_mut().zip(src) {
                            let l = ((p[0] as u32 * K0 + p[1] as u32 * K1 + p[2] as u32 * K2 + 32768 + 255) >> 16) as usize;
                            *o = t[l];
                        }
                    }
                    (true, None) => {
                        for (o, p) in dst.iter_mut().zip(src) {
                            *o = ((p[0] as u32 * K0 + p[1] as u32 * K1 + p[2] as u32 * K2 + 32768 + 255) >> 16) as u8;
                        }
                    }
                    (false, Some(t)) => {
                        for (o, p) in dst.iter_mut().zip(src) {
                            *o = t[p[3] as usize];
                        }
                    }
                    (false, None) => {
                        for (o, p) in dst.iter_mut().zip(src) {
                            *o = p[3];
                        }
                    }
                }
            };
            if px.len() >= 16384 {
                data.par_chunks_mut(16384).zip(px.par_chunks(16384)).for_each(fill_chunk);
            } else {
                fill_chunk((&mut data, px));
            }
            data
        });
        self.next_id += 1;
        Some(SoftMask { rect: l.rect, data, outside, id: self.next_id })
    }

    /// Make the current layer a knockout group (for a group rendered on a
    /// canvas of its own).
    pub fn set_knockout(&mut self, on: bool) {
        self.layers.last_mut().unwrap().knockout = on;
    }
}

/// A row of an element `e` onto its group `px`. `under` is what is below the
/// group, if it has to blend with that. In a knockout group it replaces what
/// was there as far as its shape goes.
fn composite(px: &mut [[u8; 4]], e: &[[u8; 4]], under: Option<&[[u8; 4]]>, shape: Option<&[u8]>, mode: BlendMode) {
    const N: usize = 16;
    let load = |from: &[[u8; 4]]| super::clip::sixteen(from).map(u32::from_le_bytes);
    for (k, px) in px.chunks_mut(N).enumerate() {
        let at = k * N;
        let e = load(&e[at..]);
        let shape = shape.map(|f| &f[at..at + px.len()]);
        if e == [0; N] && shape.is_none_or(|f| f.iter().all(|&f| f == 0)) {
            continue;
        }
        // What it is drawn on: the group so far, or nothing in a knockout.
        let own = if shape.is_some() { [0; N] } else { load(px) };
        let mut new = own;
        match under {
            None => super::blends::blend(mode, &e, &mut new, &[255; N]),
            Some(u) => {
                let u = load(&u[at..]);
                new = u;
                super::blends::blend(BlendMode::SourceOver, &own, &mut new, &[255; N]);
                super::blends::blend(mode, &e, &mut new, &[255; N]);
                // Take the backdrop out again.
                for i in 0..N {
                    let rest = div255((255 - (own[i] >> 24)) * (255 - (e[i] >> 24)));
                    let a = 255 - rest;
                    let part = |c: u32| ((new[i] >> c & 255) as i32 - div255((u[i] >> c & 255) * rest) as i32).clamp(0, a as i32) as u32;
                    new[i] = part(0) | part(8) << 8 | part(16) << 16 | a << 24;
                }
            }
        }
        if let Some(f) = shape {
            for ((d, n), &f) in px.iter_mut().zip(&new).zip(f) {
                let n = n.to_le_bytes();
                for c in 0..4 {
                    d[c] = (div255(d[c] as u32 * (255 - f as u32)) + n[c] as u32).min(255) as u8;
                }
            }
        } else {
            px.iter_mut().zip(new).for_each(|(d, n)| *d = n.to_le_bytes());
        }
    }
}

fn coming(s: Surface, cancel: &super::Cancel) -> Coming {
    let (size, stop) = ((s.width(), s.height()), cancel.clone());
    let (part, soon) = s.later(move |d| (d, !stop.is_set()));
    Coming { soon, part, size, cancel: cancel.clone() }
}

#[inline(always)]
fn div255(v: u32) -> u32 {
    (v + 128 + (v + 128 >> 8)) >> 8
}

fn opacity(a: f32) -> u8 {
    (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Premultiplied `s` over `d`.
pub(super) fn over(d: &mut [u8], s: &[u8]) {
    for (d, s) in d.as_chunks_mut::<4>().0.iter_mut().zip(s.as_chunks::<4>().0) {
        let a = 255 - s[3] as u32;
        for c in 0..4 {
            d[c] = (s[c] as u32 + div255(d[c] as u32 * a)).min(255) as u8;
        }
    }
}


