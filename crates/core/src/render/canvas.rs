//! Raster device: a stack of layers (transparency groups, soft-mask builds)
//! over tiny-skia, with clip masks and soft masks combined lazily.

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
    /// Coverage mask sized to the owning layer (None = rectangular clip).
    mask: Option<Arc<Mask>>,
    id: u64,
}

pub enum LayerKind {
    Page,
    Group { blend: BlendMode, alpha: f32, smask: Option<Arc<SoftMask>>, knockout: bool },
    /// Rendering a soft mask's group.
    MaskBuild { luminosity: bool, backdrop: [f32; 3], transfer: Option<Vec<u8>> },
}

struct Layer {
    pix: Pixmap,
    rect: IRect,
    kind: LayerKind,
    clips: Vec<ClipState>,
    /// Clip-stack depth of the parent layer when this layer was pushed.
    parent_clip_depth: usize,
    /// Knockout group: each element composites with the group's initial
    /// backdrop (transparent) instead of the elements before it.
    knockout: bool,
}

/// Pixels under an element about to be drawn into a knockout layer.
struct KoSave {
    r: IRect,
    old: Vec<u8>,
}

pub struct Canvas {
    layers: Vec<Layer>,
    next_id: u64,
    /// Cached combined mask: (layer index, clip id, smask id) -> mask.
    combo: Option<((usize, u64, u64), Arc<Mask>)>,
}

impl Canvas {
    pub fn new(w: u32, h: u32, background: Option<[u8; 4]>) -> Option<Canvas> {
        let mut pix = Pixmap::new(w.max(1), h.max(1))?;
        if let Some(bg) = background {
            pix.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));
        }
        let rect = IRect { x: 0, y: 0, w: w as i32, h: h as i32 };
        Some(Canvas {
            layers: vec![Layer { pix, rect, kind: LayerKind::Page, clips: vec![ClipState { rect, mask: None, id: 0 }], parent_clip_depth: 0, knockout: false }],
            next_id: 1,
            combo: None,
        })
    }

    pub fn into_pixmap(mut self) -> Pixmap {
        self.layers.swap_remove(0).pix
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
            *l.clips.last_mut().unwrap() = ClipState { rect, mask: None, id };
            return;
        }
        // Rectangular axis-aligned clips need no mask.
        if let Some(r) = path_as_rect(path) {
            let pr = IRect::from_rect(&r);
            let exact = (r.x0 - r.x0.round()).abs() < 1e-3
                && (r.y0 - r.y0.round()).abs() < 1e-3
                && (r.x1 - r.x1.round()).abs() < 1e-3
                && (r.y1 - r.y1.round()).abs() < 1e-3;
            if exact && cur.mask.is_none() {
                let rect = cur.rect.intersect(&pr);
                *l.clips.last_mut().unwrap() = ClipState { rect, mask: None, id };
                return;
            }
        }
        let lw = l.pix.width();
        let lh = l.pix.height();
        let ts = Transform::from_translate(-l.rect.x as f32, -l.rect.y as f32);
        let mask = match &cur.mask {
            Some(m) => {
                let mut m2 = (**m).clone();
                m2.intersect_path(path, rule, aa, ts);
                m2
            }
            None => {
                let mut m = Mask::new(lw, lh).unwrap();
                // Start with the rectangular clip.
                let r = cur.rect.intersect(&l.rect);
                if !r.is_empty() {
                    if let Some(rr) = tiny_skia::Rect::from_xywh((r.x - l.rect.x) as f32, (r.y - l.rect.y) as f32, r.w as f32, r.h as f32) {
                        let p = tiny_skia::PathBuilder::from_rect(rr);
                        m.fill_path(&p, FillRule::Winding, false, Transform::identity());
                    }
                }
                m.intersect_path(path, rule, aa, ts);
                m
            }
        };
        *l.clips.last_mut().unwrap() = ClipState { rect, mask: Some(Arc::new(mask)), id };
    }

    /// The mask to use for drawing into the top layer: clip ∩ soft mask.
    fn draw_mask(&mut self, smask: Option<&Arc<SoftMask>>) -> Option<Arc<Mask>> {
        let li = self.layers.len() - 1;
        let clip = self.layers[li].clips.last().unwrap().clone();
        let need_rect_mask = {
            let l = &self.layers[li];
            let full = clip.rect.intersect(&l.rect) == l.rect;
            !full && clip.mask.is_none()
        };
        if smask.is_none() && !need_rect_mask {
            return clip.mask;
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
        let mut data: Vec<u8> = match &clip.mask {
            Some(m) => m.data().to_vec(),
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

    /// Transform from device space to the top layer's pixel space.
    pub fn layer_offset(&self) -> Transform {
        let r = self.top().rect;
        Transform::from_translate(-r.x as f32, -r.y as f32)
    }

    /// Source-over blend of a solid color (straight RGB 0..1, alpha 0..1)
    /// through a small coverage buffer over `rect` (device space). Honors the
    /// clip; the caller guarantees normal blending and no soft mask.
    pub fn blend_solid_coverage(&mut self, rect: IRect, cov: &[u8], rgb: [f32; 3], alpha: f32) {
        let ko = self.ko_begin(rect);
        self.blend_solid_coverage_raw(rect, cov, rgb, alpha);
        self.ko_end(ko, alpha);
    }

    fn blend_solid_coverage_raw(&mut self, rect: IRect, cov: &[u8], rgb: [f32; 3], alpha: f32) {
        let li = self.layers.len() - 1;
        let clip = self.layers[li].clips.last().unwrap().clone();
        let l = &mut self.layers[li];
        let r = rect.intersect(&clip.rect).intersect(&l.rect);
        if r.is_empty() {
            return;
        }
        let a = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let c = [
            (rgb[0].clamp(0.0, 1.0) * a as f32 + 0.5) as u32,
            (rgb[1].clamp(0.0, 1.0) * a as f32 + 0.5) as u32,
            (rgb[2].clamp(0.0, 1.0) * a as f32 + 0.5) as u32,
            a,
        ];
        let lw = l.pix.width() as i32;
        let cm = clip.mask.as_deref().map(|m| m.data());
        let px = l.pix.data_mut();
        let solid = u32::from_ne_bytes([c[0] as u8, c[1] as u8, c[2] as u8, c[3] as u8]);
        for y in r.y..r.y + r.h {
            let crow = ((y - rect.y) * rect.w) as usize;
            let lrow = ((y - l.rect.y) * lw) as usize;
            let covrow = &cov[crow + (r.x - rect.x) as usize..crow + (r.x - rect.x + r.w) as usize];
            if a == 255 && cm.is_none() {
                // Opaque color: fully covered runs are plain stores.
                let base = (lrow + (r.x - l.rect.x) as usize) * 4;
                let row = &mut px[base..base + r.w as usize * 4];
                let mut i = 0;
                while i < covrow.len() {
                    if covrow[i] == 255 {
                        let mut j = i + 1;
                        while j < covrow.len() && covrow[j] == 255 {
                            j += 1;
                        }
                        for d in row[i * 4..j * 4].chunks_exact_mut(4) {
                            d.copy_from_slice(&solid.to_ne_bytes());
                        }
                        i = j;
                        continue;
                    }
                    let k = covrow[i] as u32;
                    if k != 0 {
                        let d = &mut row[i * 4..i * 4 + 4];
                        let inv = 255 - k;
                        for ch in 0..4 {
                            let sv = (c[ch] * k + 127) / 255;
                            d[ch] = (sv + (d[ch] as u32 * inv + 127) / 255).min(255) as u8;
                        }
                    }
                    i += 1;
                }
                continue;
            }
            for x in r.x..r.x + r.w {
                let mut k = cov[crow + (x - rect.x) as usize] as u32;
                if k == 0 {
                    continue;
                }
                let li = lrow + (x - l.rect.x) as usize;
                if let Some(m) = cm {
                    k = (k * m[li] as u32 + 127) / 255;
                    if k == 0 {
                        continue;
                    }
                }
                let d = &mut px[li * 4..li * 4 + 4];
                // src' = c * k; out = src' + dst * (1 - src'.a)
                let sa = (c[3] * k + 127) / 255;
                let inv = 255 - sa;
                for ch in 0..4 {
                    let sv = (c[ch] * k + 127) / 255;
                    d[ch] = (sv + (d[ch] as u32 * inv + 127) / 255).min(255) as u8;
                }
            }
        }
    }

    /// Fill `rect` (device space) with `paint`, modulated by a coverage
    /// buffer of rect.w x rect.h (and the clip and soft mask).
    pub fn fill_coverage(&mut self, rect: IRect, cov: &[u8], paint: &Paint, smask: Option<&Arc<SoftMask>>) {
        let ko = self.ko_begin(rect);
        self.fill_coverage_raw(rect, cov, paint, smask);
        self.ko_end(ko, paint_opacity(paint));
    }

    fn fill_coverage_raw(&mut self, rect: IRect, cov: &[u8], paint: &Paint, smask: Option<&Arc<SoftMask>>) {
        let r = rect.intersect(&self.clip_rect()).intersect(&self.top().rect);
        if r.is_empty() {
            return;
        }
        let base = self.draw_mask(smask);
        let l = self.layers.last_mut().unwrap();
        let (lw, lh) = (l.pix.width() as i32, l.pix.height() as i32);
        let mut data = vec![0u8; (lw * lh) as usize];
        for y in r.y..r.y + r.h {
            let src = ((y - rect.y) * rect.w + (r.x - rect.x)) as usize;
            let dst = ((y - l.rect.y) * lw + (r.x - l.rect.x)) as usize;
            let n = r.w as usize;
            match &base {
                Some(b) => {
                    let bm = &b.data()[dst..dst + n];
                    for ((d, &c), &m) in data[dst..dst + n].iter_mut().zip(&cov[src..src + n]).zip(bm) {
                        *d = ((c as u32 * m as u32 + 127) / 255) as u8;
                    }
                }
                None => data[dst..dst + n].copy_from_slice(&cov[src..src + n]),
            }
        }
        let mask = Mask::from_vec(data, tiny_skia::IntSize::from_wh(lw as u32, lh as u32).unwrap()).unwrap();
        if let Some(rr) = tiny_skia::Rect::from_xywh((r.x - l.rect.x) as f32, (r.y - l.rect.y) as f32, r.w as f32, r.h as f32) {
            l.pix.fill_rect(rr, paint, Transform::identity(), Some(&mask));
        }
    }

    pub fn fill_path(&mut self, path: &Path, rule: FillRule, paint: &Paint, smask: Option<&Arc<SoftMask>>, ts: Transform) {
        if self.clip_is_empty() {
            return;
        }
        let ko = if self.top().knockout { self.ko_begin(device_bounds(path, ts, 1.0)) } else { None };
        let mask = self.draw_mask(smask);
        let off = self.layer_offset();
        let l = self.layers.last_mut().unwrap();
        l.pix.fill_path(path, paint, rule, ts.post_concat(off), mask.as_deref());
        self.ko_end(ko, paint_opacity(paint));
    }

    pub fn stroke_path(&mut self, path: &Path, paint: &Paint, stroke: &tiny_skia::Stroke, smask: Option<&Arc<SoftMask>>, ts: Transform) {
        if self.clip_is_empty() {
            return;
        }
        let ko = if self.top().knockout {
            let sc = (ts.sx.abs() + ts.kx.abs()).max(ts.sy.abs() + ts.ky.abs());
            self.ko_begin(device_bounds(path, ts, stroke.width * sc * stroke.miter_limit.max(1.0) + 2.0))
        } else {
            None
        };
        let mask = self.draw_mask(smask);
        let off = self.layer_offset();
        let l = self.layers.last_mut().unwrap();
        l.pix.stroke_path(path, paint, stroke, ts.post_concat(off), mask.as_deref());
        self.ko_end(ko, paint_opacity(paint));
    }

    /// Composite a premultiplied RGBA buffer covering device rect `r`.
    pub fn draw_buffer(&mut self, r: IRect, data: Vec<u8>, alpha: f32, blend: BlendMode, smask: Option<&Arc<SoftMask>>) {
        if r.is_empty() || self.clip_is_empty() {
            return;
        }
        let Some(size) = tiny_skia::IntSize::from_wh(r.w as u32, r.h as u32) else { return };
        let Some(pm) = Pixmap::from_vec(data, size) else { return };
        let ko = self.ko_begin(r);
        let mask = self.draw_mask(smask);
        let l = self.layers.last_mut().unwrap();
        let paint = PixmapPaint { opacity: alpha, blend_mode: blend, quality: tiny_skia::FilterQuality::Nearest };
        l.pix.draw_pixmap(r.x - l.rect.x, r.y - l.rect.y, pm.as_ref(), &paint, Transform::identity(), mask.as_deref());
        self.ko_end(ko, alpha);
    }

    /// Begin a transparency group (or a soft-mask build) covering `bounds`.
    pub fn push_layer(&mut self, bounds: IRect, kind: LayerKind) {
        let clip = self.clip_rect();
        let rect = bounds.intersect(&clip).intersect(&self.layers[0].rect);
        let rect = if rect.is_empty() { IRect { x: 0, y: 0, w: 1, h: 1 } } else { rect };
        let mut pix = Pixmap::new(rect.w as u32, rect.h as u32).unwrap();
        if let LayerKind::MaskBuild { luminosity: true, backdrop, .. } = &kind {
            pix.fill(tiny_skia::Color::from_rgba(backdrop[0], backdrop[1], backdrop[2], 1.0).unwrap_or(tiny_skia::Color::BLACK));
        }
        // The new layer's clip: parent clip cropped to the layer.
        let parent = self.layers.last().unwrap();
        let pc = parent.clips.last().unwrap().clone();
        let mask = pc.mask.as_ref().map(|m| {
            let mut d = vec![0u8; (rect.w * rect.h) as usize];
            let pw = parent.pix.width() as i32;
            for y in 0..rect.h {
                let py = rect.y + y - parent.rect.y;
                if py < 0 || py >= parent.pix.height() as i32 {
                    continue;
                }
                for x in 0..rect.w {
                    let px = rect.x + x - parent.rect.x;
                    if px >= 0 && px < pw {
                        d[(y * rect.w + x) as usize] = m.data()[(py * pw + px) as usize];
                    }
                }
            }
            Arc::new(Mask::from_vec(d, tiny_skia::IntSize::from_wh(rect.w as u32, rect.h as u32).unwrap()).unwrap())
        });
        let depth = parent.clips.len();
        let id = self.new_id();
        let knockout = matches!(kind, LayerKind::Group { knockout: true, .. });
        self.layers.push(Layer { pix, rect, kind, clips: vec![ClipState { rect: pc.rect.intersect(&rect), mask, id }], parent_clip_depth: depth, knockout });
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
        let ko = self.ko_begin(l.rect);
        let mask = self.draw_mask(smask.as_ref());
        let below = self.layers.last_mut().unwrap();
        let paint = PixmapPaint { opacity: alpha, blend_mode: blend, quality: tiny_skia::FilterQuality::Nearest };
        below.pix.draw_pixmap(l.rect.x - below.rect.x, l.rect.y - below.rect.y, l.pix.as_ref(), &paint, Transform::identity(), mask.as_deref());
        self.ko_end(ko, alpha);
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
        let px = l.pix.data();
        let mut data = Vec::with_capacity((l.rect.w * l.rect.h) as usize);
        for p in px.chunks_exact(4) {
            let v = if luminosity {
                // Composite over the backdrop is already in the pixels (layer was filled).
                let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
                (0.3 * r + 0.59 * g + 0.11 * b + 0.5) as u8
            } else {
                p[3]
            };
            data.push(v);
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

    /// Before drawing an element bounded by `region` into a knockout layer:
    /// save the pixels it may touch and reset them to the initial backdrop.
    fn ko_begin(&mut self, region: IRect) -> Option<KoSave> {
        let clip = self.clip_rect();
        let l = self.layers.last_mut().unwrap();
        if !l.knockout {
            return None;
        }
        let r = region.intersect(&clip).intersect(&l.rect);
        let lw = l.pix.width() as usize;
        let mut old = Vec::with_capacity((r.w.max(0) * r.h.max(0) * 4) as usize);
        if !r.is_empty() {
            let px = l.pix.data_mut();
            for y in r.y..r.y + r.h {
                let a = (((y - l.rect.y) as usize) * lw + (r.x - l.rect.x) as usize) * 4;
                let row = &mut px[a..a + r.w as usize * 4];
                old.extend_from_slice(row);
                row.fill(0);
            }
        }
        Some(KoSave { r, old })
    }

    /// After the element is drawn: where it has shape, it replaces what was
    /// there. Shape is recovered from alpha over the element's constant
    /// opacity; at anti-aliased edges the two blend in proportion.
    fn ko_end(&mut self, save: Option<KoSave>, opacity: f32) {
        let Some(KoSave { r, old }) = save else { return };
        if r.is_empty() {
            return;
        }
        let l = self.layers.last_mut().unwrap();
        let lw = l.pix.width() as usize;
        let px = l.pix.data_mut();
        let op = opacity.clamp(0.0, 1.0);
        let inv_op = if op > 0.0 { 1.0 / op } else { 0.0 };
        let mut k = 0;
        for y in r.y..r.y + r.h {
            let a = (((y - l.rect.y) as usize) * lw + (r.x - l.rect.x) as usize) * 4;
            for (d, o) in px[a..a + r.w as usize * 4].chunks_exact_mut(4).zip(old[k..k + r.w as usize * 4].chunks_exact(4)) {
                let f = if op >= 1.0 { d[3] as u32 } else { ((d[3] as f32 * inv_op + 0.5) as u32).min(255) };
                if f >= 255 {
                    continue;
                }
                for c in 0..4 {
                    // d = o + (d - o) * f  (premultiplied lerp)
                    let v = o[c] as i32 + ((d[c] as i32 - o[c] as i32) * f as i32 + 127) / 255;
                    d[c] = v.clamp(0, 255) as u8;
                }
            }
            k += r.w as usize * 4;
        }
    }

    pub fn layer_count(&self) -> usize {
        self.layers.len()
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
