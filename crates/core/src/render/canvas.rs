//! Raster device: a stack of layers (transparency groups, soft-mask builds)
//! over tiny-skia, with clip masks and soft masks combined lazily.

use super::clip::Clip;
use super::fill::SolidBlend;
use super::later::Later;
use super::pool;
use super::path::UPath;
use super::sample::{Drawn, Image, Place, Texels};
use super::surface::{Paint as Ink, Picture, Surface, Through, Veil};
use crate::geom::Matrix;
use std::sync::Arc;
use tiny_skia::{BlendMode, FillRule, Mask, Paint, Path, Pixmap, PixmapPaint, Transform};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    pub data: Vec<u8>,
    pub outside: u8,
    pub id: u64,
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

struct Layer {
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
    backdrop: Option<Pixmap>,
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
    next_id: u64,
    /// Cached combined mask: (layer index, clip id, smask id) -> mask.
    combo: Option<((usize, u64, u64), Arc<Mask>)>,
    /// Keep clips as their bounding boxes: enough where nothing is drawn.
    pub(super) boxes: bool,
}

impl Canvas {
    pub fn new(w: u32, h: u32, background: Option<[u8; 4]>) -> Option<Canvas> {
        let mut pix = pool::take(w.max(1), h.max(1))?;
        if let Some(bg) = background {
            pix.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));
        }
        let rect = IRect { x: 0, y: 0, w: w as i32, h: h as i32 };
        Some(Canvas {
            layers: vec![Layer { pix: Surface::new(pix), rect, kind: LayerKind::Page, clips: vec![ClipState { rect, path: None, id: 0 }], parent_clip_depth: 0, knockout: false, backdrop: None, shape: None }],
            next_id: 1,
            combo: None,
            boxes: false,
        })
    }

    pub fn into_pixmap(mut self) -> Pixmap {
        self.layers.swap_remove(0).pix.into_pixmap()
    }

    pub(super) fn into_drawn(mut self) -> Drawn {
        self.layers.swap_remove(0).pix.into_drawn()
    }

    pub fn page_rect(&self) -> IRect {
        self.layers[0].rect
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

    pub fn restore(&mut self) {
        let l = self.layers.last_mut().unwrap();
        if l.clips.len() > 1 {
            l.clips.pop();
        }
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

    /// Intersect the clip with a device-space path.
    pub fn clip_path(&mut self, path: &Path, rule: FillRule, bounds: IRect) {
        self.clip_path_aa(path, rule, bounds, true)
    }

    /// Clip; `aa = false` gives a hard-edged clip (tiles that abut leave no seams).
    pub fn clip_path_aa(&mut self, path: &Path, rule: FillRule, bounds: IRect, aa: bool) {
        let id = self.new_id();
        let l = self.layers.last_mut().unwrap();
        let cur = l.clips.last().unwrap().clone();
        let rect = cur.rect.intersect(&bounds);
        if rect.is_empty() {
            *l.clips.last_mut().unwrap() = ClipState { rect, path: None, id };
            return;
        }
        if self.boxes {
            *l.clips.last_mut().unwrap() = ClipState { rect, path: None, id };
            return;
        }
        // Rectangular axis-aligned clips need no mask.
        if let Some(r) = path_as_rect(path) {
            let pr = IRect::from_rect(&r);
            let exact = (r.x0 - r.x0.round()).abs() < 1e-3
                && (r.y0 - r.y0.round()).abs() < 1e-3
                && (r.x1 - r.x1.round()).abs() < 1e-3
                && (r.y1 - r.y1.round()).abs() < 1e-3;
            if exact && cur.path.is_none() {
                let rect = cur.rect.intersect(&pr);
                *l.clips.last_mut().unwrap() = ClipState { rect, path: None, id };
                return;
            }
        }
        let local = |r: IRect| IRect { x: r.x - l.rect.x, y: r.y - l.rect.y, ..r };
        let before = cur.path.unwrap_or_else(|| Clip::rect(local(cur.rect.intersect(&l.rect)), (l.pix.width(), l.pix.height())));
        let path = UPath::from_skia(path);
        let lines = path.len() * 8;
        let to = Matrix::translate(-l.rect.x as f64, -l.rect.y as f64);
        let new = before.cut(path, to, rule == FillRule::EvenOdd, aa, local(rect));
        l.pix.clipped(&new, lines);
        *l.clips.last_mut().unwrap() = ClipState { rect, path: Some(new), id };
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
            for y in 0..lh {
                let dy = y + l.rect.y;
                for x in 0..lw {
                    let dx = x + l.rect.x;
                    let v = if dx >= sm.rect.x && dx < sm.rect.x + sm.rect.w && dy >= sm.rect.y && dy < sm.rect.y + sm.rect.h {
                        sm.data[((dy - sm.rect.y) * sm.rect.w + (dx - sm.rect.x)) as usize]
                    } else {
                        sm.outside
                    };
                    let o = (y * lw + x) as usize;
                    data[o] = ((data[o] as u32 * v as u32 + 127) / 255) as u8;
                }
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
        let l = self.top();
        let alone = l.knockout || l.shape.is_some() || blend != BlendMode::SourceOver && !l.isolated();
        let mask = self.draw_mask(smask);
        if !alone {
            let l = self.layers.last_mut().unwrap();
            return draw(&mut l.pix, (l.rect.x, l.rect.y), blend, mask.as_ref());
        }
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
        if blends {
            self.make_backdrop(self.layers.len() - 1);
        }
        let l = self.layers.last_mut().unwrap();
        let (n, lw) = (r.w as usize * 4, lr.w as usize * 4);
        let at = |y: usize| (r.y - lr.y) as usize * lw + y * lw + (r.x - lr.x) as usize * 4;
        let px = l.pix.px().data_mut();
        // What it is drawn on: the group so far, or nothing in a knockout.
        let mut own = Pixmap::new(r.w as u32, r.h as u32).unwrap();
        if !l.knockout {
            for (y, o) in own.data_mut().chunks_exact_mut(n).enumerate() {
                o.copy_from_slice(&px[at(y)..at(y) + n]);
            }
        }
        let paint = PixmapPaint { opacity: 1.0, blend_mode: blend, quality: tiny_skia::FilterQuality::Nearest };
        let new = if blends {
            let under = l.backdrop.as_ref().unwrap().data();
            let mut t = Pixmap::new(r.w as u32, r.h as u32).unwrap();
            for (y, (t, o)) in t.data_mut().chunks_exact_mut(n).zip(own.data().chunks_exact(n)).enumerate() {
                t.copy_from_slice(&under[at(y)..at(y) + n]);
                over(t, o);
            }
            t.draw_pixmap(0, 0, e.as_ref(), &paint, Transform::identity(), None);
            // Take the backdrop out again.
            for (y, row) in t.data_mut().chunks_exact_mut(n).enumerate() {
                let i = y * n;
                let rows = row.as_chunks_mut::<4>().0.iter_mut().zip(under[at(y)..at(y) + n].as_chunks::<4>().0);
                for ((t, b), (o, e)) in rows.zip(own.data()[i..i + n].as_chunks::<4>().0.iter().zip(e.data()[i..i + n].as_chunks::<4>().0)) {
                    let a = 255 - div255((255 - o[3] as u32) * (255 - e[3] as u32));
                    for c in 0..3 {
                        t[c] = (t[c] as i32 - div255(b[c] as u32 * (255 - a)) as i32).clamp(0, a as i32) as u8;
                    }
                    t[3] = a as u8;
                }
            }
            t
        } else {
            own.draw_pixmap(0, 0, e.as_ref(), &paint, Transform::identity(), None);
            own
        };
        for (y, row) in new.data().chunks_exact(n).enumerate() {
            let d = &mut px[at(y)..at(y) + n];
            if l.knockout {
                // It replaces what was there as far as its shape goes.
                let f = &shape[y * r.w as usize..];
                for ((d, s), &f) in d.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<4>().0).zip(f) {
                    for c in 0..4 {
                        d[c] = (div255(d[c] as u32 * (255 - f as u32)) + s[c] as u32).min(255) as u8;
                    }
                }
            } else {
                d.copy_from_slice(row);
            }
        }
        if let Some(total) = &mut l.shape {
            for (y, f) in shape.chunks_exact(r.w as usize).enumerate() {
                let a = ((r.y - lr.y) as usize + y) * lr.w as usize + (r.x - lr.x) as usize;
                for (t, &f) in total[a..].iter_mut().zip(f) {
                    *t = (255 - div255((255 - *t as u32) * (255 - f as u32))) as u8;
                }
            }
        }
    }

    /// Composite everything below layer `i`, as far as its groups let it see.
    fn make_backdrop(&mut self, i: usize) {
        if self.layers[i].backdrop.is_some() {
            return;
        }
        let sees = i > 0 && !self.layers[i - 1].isolated();
        if sees {
            self.make_backdrop(i - 1);
        }
        let r = self.layers[i].rect;
        let mut b = Pixmap::new(r.w as u32, r.h as u32).unwrap();
        if let Some(p) = i.checked_sub(1).map(|i| &mut self.layers[i]) {
            let pr = p.rect;
            let v = r.intersect(&pr);
            p.pix.px();
            let knockout = p.knockout;
            let under = p.backdrop.take();
            let (pw, w, n) = (pr.w as usize, r.w as usize, v.w as usize * 4);
            for y in v.y..v.y + v.h {
                let from = ((y - pr.y) as usize * pw + (v.x - pr.x) as usize) * 4;
                let to = ((y - r.y) as usize * w + (v.x - r.x) as usize) * 4;
                let d = &mut b.data_mut()[to..to + n];
                if let Some(u) = under.as_ref().filter(|_| sees) {
                    d.copy_from_slice(&u.data()[from..from + n]);
                }
                // Elements of a knockout group do not see each other.
                if !knockout {
                    over(d, &p.pix.px().data()[from..from + n]);
                }
            }
            p.backdrop = under;
        }
        self.layers[i].backdrop = Some(b);
    }

    /// Fill `rect` (device space) with `paint`, modulated by a coverage
    /// buffer of rect.w x rect.h (and the clip and soft mask).
    pub fn fill_coverage(&mut self, rect: IRect, cov: &[u8], paint: &Paint, smask: Option<&Arc<SoftMask>>) {
        let vis = rect.intersect(&self.clip_rect()).intersect(&self.top().rect);
        self.element(rect, paint_opacity(paint), paint.blend_mode, smask, None, &|s, (ox, oy), blend, mask| {
            let (lw, lh) = (s.width() as i32, s.height() as i32);
            let mut data = vec![0u8; (lw * lh) as usize];
            for y in vis.y..vis.y + vis.h {
                let src = ((y - rect.y) * rect.w + (vis.x - rect.x)) as usize;
                let dst = ((y - oy) * lw + (vis.x - ox)) as usize;
                let n = vis.w as usize;
                match mask {
                    Some(b) => {
                        for ((d, &c), &m) in data[dst..dst + n].iter_mut().zip(&cov[src..src + n]).zip(&b.data()[dst..dst + n]) {
                            *d = ((c as u32 * m as u32 + 127) / 255) as u8;
                        }
                    }
                    None => data[dst..dst + n].copy_from_slice(&cov[src..src + n]),
                }
            }
            let mask = Mask::from_vec(data, tiny_skia::IntSize::from_wh(lw as u32, lh as u32).unwrap()).unwrap();
            if let Some(rr) = tiny_skia::Rect::from_xywh((vis.x - ox) as f32, (vis.y - oy) as f32, vis.w as f32, vis.h as f32) {
                let paint = Paint { blend_mode: blend, ..paint.clone() };
                s.px().fill_rect(rr, &paint, Transform::identity(), Some(&mask));
            }
        });
    }

    /// Whether elements need more than drawing in place.
    pub fn special(&self) -> bool {
        let l = self.top();
        l.knockout || l.shape.is_some()
    }

    /// Fill a path with a solid color, normal blending.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_solid(&mut self, path: &UPath, m: &Matrix, bounds: IRect, even_odd: bool, rgb: [f32; 3], alpha: f32, smask: Option<&Arc<SoftMask>>) {
        self.fill_with(path, m, bounds, even_odd, alpha, smask, &|_| Ink::Solid(SolidBlend::new(rgb, alpha)));
    }

    /// Fill a path with premultiplied pixels that cover `area`, normal blending.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_pixels(&mut self, path: &UPath, m: &Matrix, area: IRect, even_odd: bool, data: Vec<u8>, alpha: f32, smask: Option<&Arc<SoftMask>>) {
        let px: Arc<dyn Texels> = Arc::new(data);
        self.fill_with(path, m, area, even_odd, alpha, smask, &|(ox, oy)| Ink::Pixels(Picture { px: px.clone(), rect: IRect { x: area.x - ox, y: area.y - oy, ..area }, alpha: opacity(alpha) }));
    }

    /// Fill a path with an image, normal blending. `to_device` is where its
    /// pixels go.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_image(&mut self, path: &UPath, m: &Matrix, px: Arc<dyn Texels>, size: (u32, u32), to_device: &Matrix, smooth: bool, alpha: f32, smask: Option<&Arc<SoftMask>>) {
        let Some(inv) = to_device.invert() else { return };
        let bounds = IRect::from_rect(&path.device_bounds(m));
        self.fill_with(path, m, bounds, false, alpha, smask, &|(ox, oy)| Ink::Image(Image { px: px.clone(), size, to_image: Matrix::translate(ox as f64, oy as f64).then(&inv), smooth, alpha: opacity(alpha), tint: None }));
    }

    /// The same for one that may not be decoded yet, on the unit square of
    /// `unit`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_later(&mut self, path: &UPath, m: &Matrix, img: &Arc<Later>, unit: &Matrix, tint: Option<[u8; 3]>, alpha: f32, smask: Option<&Arc<SoftMask>>) {
        let Some(inv) = unit.invert() else { return };
        let bounds = IRect::from_rect(&path.device_bounds(m));
        let sides = (unit.a.hypot(unit.b), unit.c.hypot(unit.d));
        self.fill_with(path, m, bounds, false, alpha, smask, &|(ox, oy)| Ink::Later(img.clone(), Place { to_unit: Matrix::translate(ox as f64, oy as f64).then(&inv), sides, tint, alpha: opacity(alpha) }));
    }

    /// `ink` is what to paint with, given the place of the surface.
    #[allow(clippy::too_many_arguments)]
    fn fill_with(&mut self, path: &UPath, m: &Matrix, bounds: IRect, even_odd: bool, alpha: f32, smask: Option<&Arc<SoftMask>>, ink: &dyn Fn((i32, i32)) -> Ink) {
        let Some((r, through)) = self.solid_target(bounds, smask) else { return };
        let fill = |s: &mut Surface, (ox, oy): (i32, i32), through| {
            let m = m.then(&Matrix::translate(-ox as f64, -oy as f64));
            s.fill(path, &m, IRect { x: r.x - ox, y: r.y - oy, ..r }, even_odd, ink((ox, oy)), through);
        };
        if self.special() {
            return self.element(r, alpha, BlendMode::SourceOver, smask, None, &|s, o, _, mask| fill(s, o, Through { clip: None, mask: mask.cloned().map(Veil::Whole) }));
        }
        let l = self.layers.last_mut().unwrap();
        fill(&mut l.pix, (l.rect.x, l.rect.y), through);
    }

    /// Draw a cached glyph mask at `rect` in a solid color, normal blending.
    pub(super) fn draw_glyph(&mut self, g: Arc<super::GlyphMask>, rect: IRect, rgb: [f32; 3], alpha: f32, smask: Option<&Arc<SoftMask>>) {
        let Some((r, mask)) = self.solid_target(rect, smask) else { return };
        let glyph = |s: &mut Surface, (ox, oy): (i32, i32), through| {
            s.glyph(g.clone(), (rect.x - ox, rect.y - oy), IRect { x: r.x - ox, y: r.y - oy, ..r }, Ink::Solid(SolidBlend::new(rgb, alpha)), through);
        };
        if self.special() {
            return self.element(r, alpha, BlendMode::SourceOver, smask, None, &|s, o, _, mask| glyph(s, o, Through { clip: None, mask: mask.cloned().map(Veil::Whole) }));
        }
        let l = self.layers.last_mut().unwrap();
        glyph(&mut l.pix, (l.rect.x, l.rect.y), mask);
    }

    /// The visible part of `bounds` and what to draw it through. A
    /// rectangular clip needs nothing.
    fn solid_target(&mut self, bounds: IRect, smask: Option<&Arc<SoftMask>>) -> Option<(IRect, Through)> {
        let r = bounds.intersect(&self.clip_rect()).intersect(&self.top().rect);
        if r.is_empty() {
            return None;
        }
        if self.special() {
            return Some((r, Through::default()));
        }
        let l = self.top();
        let through = Through { clip: l.clips.last().unwrap().path.clone(), mask: smask.map(|m| Veil::Soft(m.clone(), (l.rect.x, l.rect.y))) };
        Some((r, through))
    }

    pub fn fill_path(&mut self, path: &Path, rule: FillRule, paint: &Paint, smask: Option<&Arc<SoftMask>>, ts: Transform) {
        self.element(device_bounds(path, ts, 1.0), paint_opacity(paint), paint.blend_mode, smask, None, &|s, (ox, oy), blend, mask| {
            let paint = Paint { blend_mode: blend, ..paint.clone() };
            s.px().fill_path(path, &paint, rule, ts.post_translate(-ox as f32, -oy as f32), mask.map(|m| &**m));
        });
    }

    pub fn stroke_path(&mut self, path: &Path, paint: &Paint, stroke: &tiny_skia::Stroke, smask: Option<&Arc<SoftMask>>, ts: Transform) {
        let sc = (ts.sx.abs() + ts.kx.abs()).max(ts.sy.abs() + ts.ky.abs());
        let bounds = device_bounds(path, ts, stroke.width * sc * stroke.miter_limit.max(1.0) + 2.0);
        self.element(bounds, paint_opacity(paint), paint.blend_mode, smask, None, &|s, (ox, oy), blend, mask| {
            let paint = Paint { blend_mode: blend, ..paint.clone() };
            s.px().stroke_path(path, &paint, stroke, ts.post_translate(-ox as f32, -oy as f32), mask.map(|m| &**m));
        });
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
        if blend == BlendMode::SourceOver && !self.special() {
            return self.draw_pixels(r, r, Arc::new(data), alpha, smask);
        }
        let Some(pm) = Pixmap::from_vec(data, size) else { return };
        self.draw_pixmap(r, &pm, alpha, blend, smask, None);
    }

    /// The same with normal blending, whenever it is needed. Only `part` of
    /// it is not empty.
    fn draw_pixels(&mut self, r: IRect, part: IRect, px: Arc<dyn Texels>, alpha: f32, smask: Option<&Arc<SoftMask>>) {
        let Some((part, through)) = self.solid_target(part, smask) else { return };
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
        let rect = bounds.intersect(&clip).intersect(&self.layers[0].rect);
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
        self.layers.push(Layer { pix: Surface::new(pix), rect, kind, clips: vec![ClipState { rect: pc.rect.intersect(&rect), path: None, id }], parent_clip_depth: depth, knockout, backdrop: None, shape });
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
            if blend == BlendMode::SourceOver && !self.special() {
                let d = l.pix.into_drawn();
                let part = IRect { x: d.part.x + r.x, y: d.part.y + r.y, ..d.part };
                return self.draw_pixels(r, part, Arc::new(d), alpha, smask.as_ref());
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
        let mut l = self.layers.pop().unwrap();
        let LayerKind::MaskBuild { luminosity, backdrop, transfer } = l.kind else { return None };
        let below = self.layers.last_mut().unwrap();
        below.clips.truncate(l.parent_clip_depth.max(1));
        let px = l.pix.px().data();
        let mut data = Vec::with_capacity((l.rect.w * l.rect.h) as usize);
        let px = px.as_chunks::<4>().0;
        if luminosity {
            // The backdrop is already in the pixels: the layer was filled.
            let part = |v: u8, k: f32| v as u32 * (k * 65536.0) as u32;
            data.extend(px.iter().map(|p| ((part(p[0], 0.3) + part(p[1], 0.59) + part(p[2], 0.11) + 32768 + 255) >> 16) as u8));
        } else {
            data.extend(px.iter().map(|p| p[3]));
        }
        let mut outside = if luminosity {
            ((0.3 * backdrop[0] + 0.59 * backdrop[1] + 0.11 * backdrop[2]) * 255.0 + 0.5) as u8
        } else {
            0
        };
        if let Some(tr) = &transfer {
            for v in data.iter_mut() {
                *v = tr[*v as usize];
            }
            outside = tr[outside as usize];
        }
        self.next_id += 1;
        Some(SoftMask { rect: l.rect, data, outside, id: self.next_id })
    }

    /// Make the current layer a knockout group (for a group rendered on a
    /// canvas of its own).
    pub fn set_knockout(&mut self, on: bool) {
        self.layers.last_mut().unwrap().knockout = on;
    }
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

/// Constant opacity of a paint (solid colours; 1 for shaders).
fn paint_opacity(paint: &Paint) -> f32 {
    match &paint.shader {
        tiny_skia::Shader::SolidColor(c) => c.alpha(),
        _ => 1.0,
    }
}

/// Device-space bounds of `path` under `ts`, grown by `pad` pixels.
fn device_bounds(path: &Path, ts: Transform, pad: f32) -> IRect {
    let b = path.bounds();
    let pts = [(b.left(), b.top()), (b.right(), b.top()), (b.left(), b.bottom()), (b.right(), b.bottom())];
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (x, y) in pts {
        let px = ts.sx * x + ts.kx * y + ts.tx;
        let py = ts.ky * x + ts.sy * y + ts.ty;
        x0 = x0.min(px);
        y0 = y0.min(py);
        x1 = x1.max(px);
        y1 = y1.max(py);
    }
    let (x0, y0) = ((x0 - pad).floor(), (y0 - pad).floor());
    let (x1, y1) = ((x1 + pad).ceil(), (y1 + pad).ceil());
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
        return IRect { x: i32::MIN / 4, y: i32::MIN / 4, w: i32::MAX / 2, h: i32::MAX / 2 };
    }
    let c = |v: f32| v.clamp(i32::MIN as f32 / 4.0, i32::MAX as f32 / 4.0) as i32;
    IRect { x: c(x0), y: c(y0), w: c(x1) - c(x0), h: c(y1) - c(y0) }
}

/// If `path` is a single axis-aligned rectangle, return it.
pub fn path_as_rect(path: &Path) -> Option<crate::geom::Rect> {
    use tiny_skia::PathSegment;
    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(5);
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                if !pts.is_empty() {
                    return None;
                }
                pts.push((p.x, p.y));
            }
            PathSegment::LineTo(p) => pts.push((p.x, p.y)),
            PathSegment::Close => {}
            _ => return None,
        }
    }
    if pts.len() == 5 && pts[4] == pts[0] {
        pts.pop();
    }
    if pts.len() != 4 {
        return None;
    }
    let axis = |a: (f32, f32), b: (f32, f32)| a.0 == b.0 || a.1 == b.1;
    if !(axis(pts[0], pts[1]) && axis(pts[1], pts[2]) && axis(pts[2], pts[3]) && axis(pts[3], pts[0])) {
        return None;
    }
    let xs = pts.iter().map(|p| p.0 as f64);
    let ys = pts.iter().map(|p| p.1 as f64);
    let x0 = xs.clone().fold(f64::INFINITY, f64::min);
    let x1 = xs.fold(f64::NEG_INFINITY, f64::max);
    let y0 = ys.clone().fold(f64::INFINITY, f64::min);
    let y1 = ys.fold(f64::NEG_INFINITY, f64::max);
    Some(crate::geom::Rect::new(x0, y0, x1, y1))
}
