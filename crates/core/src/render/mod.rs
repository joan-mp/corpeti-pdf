//! Page rendering.

pub mod blends;
mod canvas;
mod clip;
mod interp;
pub mod path;
mod pen;
mod ahead;
pub(crate) use ahead::Ahead;
mod annots;
mod fill;
mod fork;
mod layers;
mod later;
mod pool;
mod sample;
mod surface;
mod tile;
pub mod raster;

pub(crate) use annots::text_string;
pub(crate) use path::{Piece, UPath};
#[cfg(test)]
pub(crate) use path::Seg;

use crate::document::Document;
use crate::geom::Matrix;
use crate::image::DecodedImage;
use crate::object::ObjRef;
use crate::pages::Page;
use parking_lot::Mutex;
use crate::hash::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Caches shared by all renders of one document.
pub use layers::LayerItem;

#[derive(Default)]
pub struct ResourceCache {
    pub(crate) fonts: Arc<ahead::Fonts>,
    pub(crate) images: Arc<Mutex<ImageCache>>,
    pub(crate) impostors: Mutex<ImpostorCache>,
    /// Forms that are known to have no text, when drawn at this depth of
    /// nesting or deeper.
    pub(crate) wordless: Mutex<HashMap<ObjRef, u32>>,
    pub(crate) glyphs: Glyphs,
    pub(crate) shadings: Mutex<ShadingCache>,
    pub(crate) tiles: Mutex<TileCache>,
    /// Mean color of each colored tiling pattern.
    pub(crate) averages: Mutex<HashMap<ObjRef, [u8; 4]>>,
    /// Whether each group form uses blend modes.
    pub(crate) blends: Mutex<HashMap<ObjRef, bool>>,
    layers: parking_lot::RwLock<Option<Arc<layers::Layers>>>,
}

impl ResourceCache {
    pub(crate) fn layers(&self, doc: &Document) -> Arc<layers::Layers> {
        if let Some(l) = self.layers.read().as_ref() {
            return l.clone();
        }
        let mut w = self.layers.write();
        w.get_or_insert_with(|| Arc::new(layers::Layers::new(doc))).clone()
    }
}

impl ResourceCache {
    /// Nobody is reading: keep only what was used last. Most of the rest is
    /// of pages and sizes that are gone from sight, and all can be made again.
    pub fn shrink(&self) {
        self.images.lock().shrink(IMAGE_BUDGET / REST);
        self.impostors.lock().shrink(IMPOSTOR_BUDGET / REST);
        self.shadings.lock().shrink(SHADING_BUDGET / REST);
        self.tiles.lock().shrink(TILE_BUDGET / REST);
        self.glyphs.shrink(GLYPH_BUDGET / REST);
        // Left there by drawings that were cancelled.
        pool::clear();
    }
}

/// At rest, caches keep this part of what they may otherwise.
const REST: usize = 8;

/// Rendered cells of colored tiling patterns.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TileKey {
    pub id: ObjRef,
    pub tw: u32,
    pub th: u32,
    pub fine: bool,
}

#[derive(Default)]
pub(crate) struct TileCache {
    /// Most recent last.
    list: Vec<(TileKey, Arc<tiny_skia::Pixmap>)>,
}

const TILE_BUDGET: usize = 64 << 20;

impl TileCache {
    pub(crate) fn get(&mut self, k: &TileKey) -> Option<Arc<tiny_skia::Pixmap>> {
        let i = self.list.iter().position(|e| e.0 == *k)?;
        let e = self.list.remove(i);
        let v = e.1.clone();
        self.list.push(e);
        Some(v)
    }
    pub(crate) fn put(&mut self, k: TileKey, v: Arc<tiny_skia::Pixmap>) {
        self.list.push((k, v));
        self.shrink(TILE_BUDGET);
    }
    fn shrink(&mut self, to: usize) {
        while self.list.len() > 256 || self.list.len() > 1 && self.list.iter().map(|e| e.1.data().len()).sum::<usize>() > to {
            self.list.remove(0);
        }
    }
}

/// Shadings that took long to draw, as drawn: a mesh is often used twice on
/// a page (as paint and as mask), or behind content that changes.
#[derive(Default)]
pub(crate) struct ShadingCache {
    /// Most recent last.
    list: Vec<(ShadingKey, Arc<Vec<u8>>)>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ShadingKey {
    pub shading: ObjRef,
    pub m: Matrix,
    pub area: [i32; 4],
    pub background: bool,
}

const SHADING_BUDGET: usize = 32 << 20;

impl ShadingCache {
    pub(crate) fn get(&mut self, k: &ShadingKey) -> Option<Arc<Vec<u8>>> {
        let i = self.list.iter().position(|e| e.0 == *k)?;
        let e = self.list.remove(i);
        let v = e.1.clone();
        self.list.push(e);
        Some(v)
    }
    pub(crate) fn put(&mut self, k: ShadingKey, v: Arc<Vec<u8>>) {
        if v.len() > SHADING_BUDGET {
            return;
        }
        self.list.push((k, v));
        self.shrink(SHADING_BUDGET);
    }
    fn shrink(&mut self, to: usize) {
        while self.list.iter().map(|e| e.1.len()).sum::<usize>() > to {
            self.list.remove(0);
        }
    }
}

/// Rasterized glyph coverage, keyed by font, glyph, quantized device matrix
/// (2x2 part) and quarter-pixel subpixel phase.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct GlyphKey {
    pub font: u64,
    pub glyph: u32,
    pub m: [i32; 4],
    pub phase: (u8, u8),
}

pub(crate) struct GlyphMask {
    /// Offset of the mask's top-left from the glyph origin's integer pixel.
    pub dx: i32,
    pub dy: i32,
    pub w: i32,
    pub h: i32,
    pub cov: Vec<u8>,
}

#[derive(Default)]
struct GlyphCache {
    map: HashMap<GlyphKey, Arc<GlyphMask>>,
    bytes: usize,
}

/// In parts, each with its own lock: many cores draw text at once.
#[derive(Default)]
pub(crate) struct Glyphs([parking_lot::RwLock<GlyphCache>; 16]);

const GLYPH_BUDGET: usize = 64 << 20;

impl Glyphs {
    fn part(&self, k: &GlyphKey) -> &parking_lot::RwLock<GlyphCache> {
        use std::hash::BuildHasher;
        // Bits that the tables have no use for.
        let h = std::hash::BuildHasherDefault::<crate::hash::Quick>::default().hash_one(k);
        &self.0[(h >> 40) as usize % self.0.len()]
    }
    pub(crate) fn get(&self, k: &GlyphKey) -> Option<Arc<GlyphMask>> {
        self.part(k).read().map.get(k).cloned()
    }
    pub(crate) fn put(&self, k: GlyphKey, v: Arc<GlyphMask>) {
        let mut c = self.part(&k).write();
        c.bytes += v.cov.len() + 64;
        if c.bytes > GLYPH_BUDGET / self.0.len() {
            c.map.clear();
            c.bytes = v.cov.len() + 64;
        }
        c.map.insert(k, v);
    }
    /// They are not told apart by age.
    fn shrink(&self, to: usize) {
        for p in &self.0 {
            let mut c = p.write();
            if c.bytes > to / self.0.len() {
                *c = GlyphCache::default();
            }
        }
    }
}

/// Rendered isolated groups, keyed by form, resolution and inherited state.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ImpostorKey {
    pub form: ObjRef,
    pub res: u64,
    pub fill: u64,
    pub stroke: u64,
    pub lw: u64,
}

#[derive(Default)]
pub(crate) struct ImpostorCache {
    map: HashMap<ImpostorKey, (Arc<sample::Coming>, u64)>,
    bytes: usize,
    tick: u64,
}

const IMPOSTOR_BUDGET: usize = 256 << 20;

impl ImpostorCache {
    /// If it is there or is being drawn for the same page.
    pub(crate) fn get(&mut self, k: &ImpostorKey, cancel: &Cancel) -> Option<Arc<sample::Coming>> {
        self.tick += 1;
        let t = self.tick;
        let e = self.map.get_mut(k)?;
        let good = e.0.soon.get().map_or_else(|| Arc::ptr_eq(&e.0.cancel.0, &cancel.0), |d| d.1);
        good.then(|| {
            e.1 = t;
            e.0.clone()
        })
    }
    pub(crate) fn put(&mut self, k: ImpostorKey, v: Arc<sample::Coming>) {
        self.tick += 1;
        self.bytes += v.memory();
        if let Some((old, _)) = self.map.insert(k, (v, self.tick)) {
            self.bytes -= old.memory();
        }
        self.shrink(IMPOSTOR_BUDGET);
    }
    fn shrink(&mut self, to: usize) {
        while self.bytes > to && self.map.len() > 1 {
            let (&key, _) = self.map.iter().min_by_key(|(_, v)| v.1).unwrap();
            let (v, _) = self.map.remove(&key).unwrap();
            self.bytes -= v.memory();
        }
    }
}

/// An image at a size, and which part of it (as f32 bits).
pub(crate) type ImageKey = (ObjRef, u32, u32, [u32; 4]);

#[derive(Default)]
pub(crate) struct ImageCache {
    map: HashMap<ImageKey, (Arc<DecodedImage>, u64)>,
    bytes: usize,
    tick: u64,
}

const IMAGE_BUDGET: usize = 256 << 20;

impl ImageCache {
    pub(crate) fn get(&mut self, k: &ImageKey) -> Option<Arc<DecodedImage>> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(k).map(|e| {
            e.1 = t;
            e.0.clone()
        })
    }
    pub(crate) fn put(&mut self, k: ImageKey, v: Arc<DecodedImage>) {
        self.tick += 1;
        self.bytes += v.rgba.len();
        // Two may have made the same one at a time.
        if let Some((old, _)) = self.map.insert(k, (v, self.tick)) {
            self.bytes -= old.rgba.len();
        }
        self.shrink(IMAGE_BUDGET);
    }
    fn shrink(&mut self, to: usize) {
        while self.bytes > to && self.map.len() > 1 {
            let (&key, _) = self.map.iter().min_by_key(|(_, v)| v.1).unwrap();
            let (v, _) = self.map.remove(&key).unwrap();
            self.bytes -= v.rgba.len();
        }
    }
}

/// A cancellation flag checked during rendering.
#[derive(Clone, Default)]
pub struct Cancel(pub Arc<AtomicBool>);

impl Cancel {
    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    pub fn set(&self) {
        self.0.store(true, Ordering::Relaxed)
    }
}

pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA (opaque: the page background is white).
    pub pixmap: tiny_skia::Pixmap,
}

/// Enumerate user-facing Optional Content Groups (layers) defined by `doc`.
pub fn list_layers(doc: &Document) -> Vec<LayerItem> {
    layers::Layers::list(doc)
}

/// Device matrix for a page rendered at `scale` pixels per point.
pub fn page_matrix(page: &Page, scale: f64) -> (Matrix, u32, u32) {
    let cb = page.crop_box;
    let uu = page.user_unit;
    let (w, h) = (cb.width(), cb.height());
    // User space -> y-down, origin at the crop box's top-left.
    let base = Matrix::new(1.0, 0.0, 0.0, -1.0, -cb.x0, cb.y1);
    let rot = match page.rotate {
        90 => Matrix::new(0.0, 1.0, -1.0, 0.0, h, 0.0),
        180 => Matrix::new(-1.0, 0.0, 0.0, -1.0, w, h),
        270 => Matrix::new(0.0, -1.0, 1.0, 0.0, 0.0, w),
        _ => Matrix::IDENTITY,
    };
    let s = scale * uu;
    let m = base.then(&rot).then(&Matrix::scale(s, s));
    let (pw, ph) = if page.rotate % 180 == 0 { (w, h) } else { (h, w) };
    let wpx = (pw * s).round().clamp(1.0, 1.0e6) as u32;
    let hpx = (ph * s).round().clamp(1.0, 1.0e6) as u32;
    (m, wpx, hpx)
}

pub struct Renderer {
    pub doc: Arc<Document>,
    pub cache: Arc<ResourceCache>,
}

impl Renderer {
    pub fn new(doc: Arc<Document>) -> Self {
        Renderer { doc, cache: Default::default() }
    }

    /// Enumerate user-facing Optional Content Groups (layers) defined by the document.
    pub fn layers(&self) -> Vec<LayerItem> {
        layers::Layers::list(&self.doc)
    }

    /// Override layer visibility and invalidate cached form impostors that may depend on OCGs.
    pub fn set_layers(&self, overrides: impl IntoIterator<Item = (ObjRef, bool)>) {
        let map: HashMap<ObjRef, bool> = overrides.into_iter().collect();
        let next = Arc::new(layers::Layers::with_overrides(&self.doc, &map));
        *self.cache.layers.write() = Some(next);
        let mut imp = self.cache.impostors.lock();
        imp.map.clear();
        imp.bytes = 0;
        drop(imp);
        self.cache.wordless.lock().clear();
    }

    /// Bytes kept of groups, images and glyphs, for looking into it.
    pub fn held(&self) -> [usize; 3] {
        let c = &self.cache;
        [c.impostors.lock().bytes, c.images.lock().bytes, c.glyphs.0.iter().map(|g| g.read().bytes).sum()]
    }

    /// Render a page so that it fits `w` x `h` pixels exactly.
    pub fn render(&self, page: &Page, w: u32, h: u32, cancel: &Cancel) -> Option<RenderedPage> {
        let (pw, ph) = page.size();
        let scale = (w as f64 / pw).min(h as f64 / ph);
        let (m, _, _) = page_matrix(page, scale);
        self.render_with(page, m, w, h, cancel)
    }

    /// Render with an explicit user->device matrix into a `w` x `h` canvas.
    /// Cancelled renders return None, never a partial page.
    pub fn render_with(&self, page: &Page, m: Matrix, w: u32, h: u32, cancel: &Cancel) -> Option<RenderedPage> {
        if cancel.is_set() {
            return None;
        }
        // A page is a group of its own: nothing blends with the paper.
        let apart = page.resources.as_ref().is_some_and(|r| interp::blends(&self.doc, r, &mut Default::default(), 0));
        let mut canvas = canvas::Canvas::new(w, h, (!apart).then_some([255; 4]))?;
        {
            let check = || cancel.is_set();
            let mut it = interp::Interp::new(&self.doc, &self.cache, &mut canvas, m, &check);
            it.images = Some(later::Decoder::new(self.doc.clone(), self.cache.clone(), cancel.clone()));
            it.run_page(page);
            it.draw_annotations(page);
        }
        if cancel.is_set() {
            return None;
        }
        let mut pixmap = canvas.into_pixmap();
        pool::clear();
        if apart {
            let mut paper = tiny_skia::Pixmap::new(w.max(1), h.max(1))?;
            paper.data_mut().fill(255);
            canvas::over(paper.data_mut(), pixmap.data());
            pixmap = paper;
        }
        Some(RenderedPage { width: w, height: h, pixmap })
    }

    /// The text of a page and where it is. Pages that take too long give the
    /// part found in time; cancelled ones, None.
    pub fn text(&self, page: &Page, cancel: &Cancel) -> Option<crate::text::PageText> {
        let (w, h) = page.size();
        // The canvas only keeps track of clips: no need for detail.
        let scale = (1000.0 / w.max(h)).min(1.0);
        let (m, w, h) = page_matrix(page, scale);
        let mut canvas = canvas::Canvas::new(w, h, None)?;
        canvas.boxes = true;
        let start = std::time::Instant::now();
        let check = || cancel.is_set() || start.elapsed().as_secs() >= 3;
        let mut it = interp::Interp::new(&self.doc, &self.cache, &mut canvas, m, &check);
        it.text = Some(crate::text::Collector::new(scale));
        it.run_page(page);
        it.draw_annotations(page);
        let text = it.text.take()?;
        (!cancel.is_set()).then(|| text.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_pages_are_not_delivered_and_content_streams_stay_separate() {
        let doc = Document::from_bytes(b"%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 4 4] /Contents [4 0 R 5 0 R 6 0 R] >> endobj
4 0 obj << /Length 10 >> stream
1 0 0 rg 0
endstream
endobj
5 0 obj << /Length 0 >> stream
endstream
endobj
6 0 obj << /Length 10 >> stream
0 4 4 re f
endstream
endobj".to_vec()).unwrap();
        let page = doc.pages.page(&doc, 0).unwrap();
        let renderer = Renderer::new(doc);
        let cancel = Cancel::default();
        cancel.set();
        assert!(renderer.render(&page, 4, 4, &cancel).is_none());
        let img = renderer.render(&page, 4, 4, &Cancel::default()).unwrap();
        assert!(img.pixmap.data().chunks_exact(4).all(|p| p == [255, 0, 0, 255]));
    }

    fn draw(objects: &str) -> Vec<[u8; 4]> {
        let doc = Document::from_bytes(format!("%PDF-1.7\n{objects}").into_bytes()).unwrap();
        let page = doc.pages.page(&doc, 0).unwrap();
        let r = Renderer::new(doc).render(&page, 8, 8, &Cancel::default()).unwrap();
        r.pixmap.data().as_chunks::<4>().0.to_vec()
    }

    /// Files that claim to have far more than they do: soon over, and what
    /// there is of them is there.
    #[test]
    fn claims_cost_nothing() {
        let t = std::time::Instant::now();
        let image = "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 8 8] /Resources << /XObject << /I 5 0 R >> >> /Contents 4 0 R >> endobj
4 0 obj << /Length 46 >> stream
q 8 0 0 8 0 0 cm /I Do Q 1 0 0 rg 0 0 4 8 re f
endstream
endobj
5 0 obj << /Type /XObject /Subtype /Image /Width 2147483647 /Height 2147483647 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Length 6 >> stream
abcdef
endstream
endobj
";
        let px = draw(image);
        assert!(px.chunks(8).all(|r| r[0] == [255, 0, 0, 255] && r[7] == [255; 4]));
        // The table says there are 2^32 - 1 objects, and has three.
        let mut file = "%PDF-1.5\n".to_string();
        let mut at = Vec::new();
        for o in ["1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n", "2 0 obj << /Type /Pages /Count 0 /Kids [] >> endobj\n"] {
            at.push(file.len());
            file += o;
        }
        let start = file.len();
        assert!(at[1] < 256);
        let hex = format!("000000 01{:02x}00 01{:02x}00>", at[0], at[1]);
        file += &format!("3 0 obj << /Type /XRef /Size 3 /W [1 1 1] /Index [0 4294967295] /Root 1 0 R /Filter /ASCIIHexDecode /Length {} >> stream\n{hex}\nendstream endobj\nstartxref\n{start}\n%%EOF", hex.len());
        let doc = Document::from_bytes(file.into_bytes()).unwrap();
        assert_eq!(doc.max_object_number(), 3);
        assert!(doc.pages.page(&doc, 0).is_err());
        assert!(t.elapsed().as_secs() < 5);
    }

    /// A page with a form for `F` and one for `G`.
    fn draw_with(page: &str, f: &str, g: &str) -> Vec<[u8; 4]> {
        let form = |n: u32, more: &str, c: &str| format!("{n} 0 obj << /Type /XObject /Subtype /Form /BBox [0 0 8 8] /Resources 9 0 R {more} /Length {} >> stream\n{c}\nendstream\nendobj\n", c.len());
        draw(&format!("1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 8 8] /Resources 9 0 R /Contents 4 0 R >> endobj
4 0 obj << /Length {} >> stream\n{page}\nendstream\nendobj
{}{}9 0 obj << /XObject << /F 5 0 R /G 6 0 R >> /ExtGState << /M << /BM /Multiply >> >> >> endobj", page.len(), form(5, "/Group << /S /Transparency /K true >>", f), form(6, "/Group << /S /Transparency >>", g)))
    }

    #[test]
    fn a_clip_goes_on_after_a_form() {
        let px = draw_with("q 0 0 4 8 re W n /F Do 1 0 0 rg 0 0 8 8 re f Q", "0 g 0 0 1 1 re f", "");
        assert_eq!((px[3], px[4]), (RED, WHITE));
    }

    /// Groups that need what is under them, with enough around them for
    /// parts to be drawn apart.
    #[test]
    fn parts_see_what_is_under_them() {
        let many = "1 0 0 rg 0 0 8 8 re f ".repeat(300);
        let group = "/M gs 0 0 1 rg 0 0 4 8 re f 0 1 0 rg 4 0 4 8 re f";
        for page in [format!("{many}/F Do {many}/F Do"), format!("{many}/F Do"), format!("/F Do {many} q /F Do Q 0 0 1 rg 0 0 1 1 re f")] {
            let px = draw_with(&page, "/M gs /G Do", group);
            // Red times blue, and times green.
            assert_eq!((px[0], px[7]), ([0, 0, 0, 255], [0, 0, 0, 255]), "{}", &page[page.len() - 20..]);
        }
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const WHITE: [u8; 4] = [255; 4];

    /// A cell is painted by itself, also where it goes straight to the page.
    #[test]
    fn patterns_of_one_cell_do_not_blend_with_the_page() {
        let cell = |res: &str, c: &str| {
            let page = "1 1 0 rg 0 0 8 8 re f /Pattern cs /P scn 2 2 4 4 re f 0 0 1 rg 0 0 1 1 re f";
            draw(&format!("1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 8 8] /Resources << /Pattern << /P 5 0 R >> >> /Contents 4 0 R >> endobj
4 0 obj << /Length {} >> stream\n{page}\nendstream\nendobj
5 0 obj << /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 8 8] /XStep 8 /YStep 8 /Resources << {res} >> /Length {} >> stream\n{c}\nendstream\nendobj", page.len(), c.len()))
        };
        // The left half of the cell is magenta, and nothing is in the other.
        let plain = cell("", "1 0 1 rg 0 0 4 8 re f");
        let (yellow, magenta) = ([255, 255, 0, 255], [255, 0, 255, 255]);
        for (i, p) in plain.iter().enumerate() {
            let (x, y) = (i % 8, 7 - i / 8);
            let want = if (x, y) == (0, 0) { [0, 0, 255, 255] } else if (2..4).contains(&x) && (2..6).contains(&y) { magenta } else { yellow };
            assert_eq!(*p, want, "{x} {y}");
        }
        assert!(plain == cell("/ExtGState << /M << /BM /Multiply >> >>", "/M gs 1 0 1 rg 0 0 4 8 re f"));
    }

    #[test]
    fn annotations_use_or_get_an_appearance() {
        let px = draw("1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 8 8] /Annots [4 0 R 6 0 R 7 0 R] >> endobj
4 0 obj << /Subtype /Stamp /Rect [0 4 4 8] /AP << /N 5 0 R >> >> endobj
5 0 obj << /Subtype /Form /BBox [0 0 1 1] /Length 19 >> stream
1 0 0 rg 0 0 1 1 re f
endstream endobj
6 0 obj << /Subtype /Square /Rect [4 0 8 4] /IC [1 0 0] /BS << /W 0 >> >> endobj
7 0 obj << /Subtype /Square /Rect [0 0 4 4] /IC [1 0 0] /F 2 >> endobj");
        assert_eq!([px[0], px[7], px[7 * 8], px[7 * 8 + 7]], [RED, WHITE, WHITE, RED]);
    }

    #[test]
    fn text_comes_with_its_place_and_reads_in_lines() {
        let text = |content: &str| {
            let doc = Document::from_bytes(format!("%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /Font << /F 5 0 R /U 6 0 R >> >> >> endobj
4 0 obj << /Length {} >> stream\n{content}\nendstream endobj
5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding << /Differences [1 /fi /eacute] >> >> endobj
6 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Courier /ToUnicode 7 0 R >> endobj
7 0 obj << /Length 62 >> stream
1 beginbfchar <41> <0058005900> endbfchar 1 beginbfrange <42>  
endstream endobj", content.len()).into_bytes()).unwrap();
            let page = doc.pages.page(&doc, 0).unwrap();
            Renderer::new(doc).text(&page, &Cancel::default()).unwrap()
        };
        // Kerned pieces join, gaps are spaces, lower lines are new ones,
        // invisible text counts and what is cut off does not.
        let t = text("BT /F 10 Tf 10 80 Td [(He) 20 (llo)] TJ 40 0 Td (big) Tj -40 -12 Td 3 Tr (\\001x\\002) Tj 0 500 Td (off) Tj ET");
        assert_eq!(t.text, "Hello big\nfixé");
        let h = t.chars[0];
        assert!((h.rect[0] - 10.0).abs() < 0.01 && (h.rect[2] - 16.0).abs() < 0.01, "{h:?}");
        assert!(h.rect[1] < 14.0 && h.rect[3] > 20.0 && h.rect[3] < 23.0, "{h:?}");
        assert_eq!(t.chars.iter().map(|c| c.line).max(), Some(1));
        // Drawn twice to look bold: there once. Codes that stand for several.
        let t = text("BT /F 10 Tf 10 80 Td (ab) Tj 0.3 0 Td (ab) Tj /U 10 Tf 30 0 Td (A) Tj ET");
        assert_eq!(t.text, "ab XY");
        assert_eq!(t.slice(1..4), "b XY");
        assert_eq!(t.find("B x"), vec![1..3]);
    }

    #[test]
    fn clips_of_the_page_do_not_cut_annotations() {
        let px = draw("1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 8 8] /Contents 4 0 R /Annots [5 0 R] >> endobj
4 0 obj << /Length 14 >> stream
0 0 1 1 re W n
endstream endobj
5 0 obj << /Subtype /Square /Rect [4 0 8 4] /IC [1 0 0] /BS << /W 0 >> >> endobj");
        assert_eq!(px[7 * 8 + 7], RED);
    }

    #[test]
    fn forms_without_text_are_gone_through_once() {
        // More levels than are followed, each drawing the next one twice, and
        // text beside them.
        let mut pdf = String::from("%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << /XObject << /X 10 0 R /W 6 0 R >> >> >> endobj
4 0 obj << /Length 36 >> stream
/X Do /W Do 1 0 0 1 0 40 cm /W Do   
endstream endobj
5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Courier >> endobj
6 0 obj << /Subtype /Form /BBox [0 0 100 100] /Resources << /Font << /F 5 0 R >> >> /Length 38 >> stream
BT /F 10 Tf 10 10 Td (word) Tj ET     
endstream endobj
");
        pdf += "7 0 obj << /Subtype /Form /BBox [0 0 9 9] /Resources << >> /Length 0 >> stream\n\nendstream endobj\n";
        for i in 10..100 {
            let next = if i < 99 { i + 1 } else { 7 };
            pdf += &format!("{i} 0 obj << /Subtype /Form /BBox [0 0 100 100] /Resources << /XObject << /X {next} 0 R >> >> /Length 11 >> stream\n/X Do /X Do\nendstream endobj\n");
        }
        let doc = Document::from_bytes(pdf.into_bytes()).unwrap();
        let page = doc.pages.page(&doc, 0).unwrap();
        let r = Renderer::new(doc);
        let t = std::time::Instant::now();
        for _ in 0..2 {
            assert_eq!(r.text(&page, &Cancel::default()).unwrap().text, "word\nword");
        }
        assert!(t.elapsed().as_secs() < 2);
    }

    #[test]
    fn text_of_bitmap_fonts_has_the_size_it_is_seen_at() {
        // Glyphs in pixels of a quarter of a point; the second font has no box.
        for (bbox, top) in [("0 -10 40 40", 10.0), ("0 0 0 0", 9.4)] {
            let doc = Document::from_bytes(format!("%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << /Font << /F 5 0 R >> >> >> endobj
4 0 obj << /Length 70 >> stream
BT /F 0.25 Tf 10 50 Td (Aa) Tj 20.5 0 Td (A) Tj 14 0 Td (a) Tj ET     
endstream endobj
5 0 obj << /Type /Font /Subtype /Type3 /FontMatrix [1 0 0 1 0 0] /FontBBox [{bbox}] /FirstChar 65 /Widths [40] /CharProcs << /A 6 0 R /a 6 0 R >>
 /Encoding << /Differences [65 /A 97 /a] >> /LastChar 65 >> endobj
6 0 obj << /Length 22 >> stream
40 0 d0 0 0 30 30 re f
endstream endobj").replace("/Widths [40]", &format!("/Widths [{}]", "40 ".repeat(33))).into_bytes()).unwrap();
            let page = doc.pages.page(&doc, 0).unwrap();
            let t = Renderer::new(doc).text(&page, &Cancel::default()).unwrap();
            assert_eq!(t.text, "AaA a");
            assert!((t.chars[0].rect[1] - (50.0 - top)).abs() < 0.1, "{:?}", t.chars[0]);
        }
    }

    #[test]
    fn hidden_layers_are_not_drawn() {
        let px = draw("1 0 obj << /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [5 0 R 6 0 R] /D << /OFF [5 0 R] >> >> >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 8 8] /Contents 4 0 R /Resources << /Properties << /A 5 0 R /B 6 0 R >> >> >> endobj
4 0 obj << /Length 91 >> stream
1 0 0 rg /OC /A BDC /X BMC 0 0 4 8 re f EMC 0 0 4 8 re f EMC /OC /B BDC 4 0 4 8 re f EMC
endstream endobj
5 0 obj << /Type /OCG >> endobj
6 0 obj << /Type /OCG >> endobj");
        assert_eq!([px[0], px[7]], [WHITE, RED]);
    }

    #[test]
    fn hairlines_stay_visible_and_streams_keep_outer_states() {
        let px = draw("1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 8 8] /Contents 4 0 R /Resources << /XObject << /F 5 0 R >> >> >> endobj
4 0 obj << /Length 46 >> stream
0 w 0 4 m 8 4 l S q 1 0 0 1 4 6 cm /F Do Q    
endstream endobj
5 0 obj << /Subtype /Form /BBox [0 0 4 2] /Length 25 >> stream
Q 1 0 0 rg 0 0 4 2 re f  
endstream endobj");
        // One sharp row, whatever the width.
        assert_eq!([px[3 * 8], px[4 * 8], px[5 * 8]], [WHITE, [0, 0, 0, 255], WHITE]);
        assert_eq!([px[0], px[7]], [WHITE, RED]);
    }
}
