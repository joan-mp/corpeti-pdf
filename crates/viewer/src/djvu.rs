//! DjVu documents as the rest of the viewer wants them: pages drawn in points,
//! bookmarks, and text in reading order. The decoding is `corpeti_core::djvu`.

use corpeti_core::djvu::{Document, Info, Notes, Show, Zone, ZoneKind};
use corpeti_core::text::{PageText, TextChar};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

#[inline]
fn is_djvu_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "djvu" | "djv"))
}

/// Returns true if `path` has a `.djvu`/`.djv` extension or starts with the `AT&TFORM` DjVu magic.
pub fn is_djvu_file(path: &Path) -> bool {
    if is_djvu_ext(path) {
        return true;
    }
    if let Ok(mut f) = std::fs::File::open(path) {
        use std::io::Read;
        let mut head = [0u8; 8];
        if f.read_exact(&mut head).is_ok() && &head == b"AT&TFORM" {
            return true;
        }
    }
    false
}

/// `level` counts from 0, `page` too.
pub type DjvuOutline = corpeti_core::djvu::Bookmark;

pub struct DjvuDoc {
    path: PathBuf,
    /// Another one once more of the file has arrived.
    doc: RwLock<Arc<Document>>,
    show: Mutex<Show>,
    notes: Mutex<HashMap<usize, Arc<Notes>>>,
    /// The pages that were there when it was last looked at.
    whole: Mutex<Vec<bool>>,
    /// Some of it is not there yet.
    partial: AtomicBool,
    looking: AtomicBool,
    /// Whether our own download of it goes on, if it is one.
    pub loading: Mutex<Option<bool>>,
    /// More of it has come since it was opened.
    grew: AtomicBool,
    /// How long the file was and when it was written, and since when.
    stamp: Mutex<(Option<(u64, SystemTime)>, Instant)>,
}

fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

impl DjvuDoc {
    pub fn open(path: &Path) -> Result<Arc<Self>, String> {
        let stamp = stamp(path);
        let doc = Self::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (whole, partial) = Self::state(&doc);
        Ok(Arc::new(DjvuDoc {
            path: path.to_path_buf(),
            whole: Mutex::new(whole),
            partial: AtomicBool::new(partial),
            doc: RwLock::new(Arc::new(doc)),
            show: Mutex::new(Show::ALL),
            notes: Mutex::default(),
            looking: AtomicBool::new(false),
            loading: Mutex::new(None),
            grew: AtomicBool::new(false),
            stamp: Mutex::new((stamp, Instant::now())),
        }))
    }

    /// A file that is being written is never looked at in its place: if it
    /// got shorter, that would be the end of the program.
    fn read(path: &Path) -> corpeti_core::error::Result<Document> {
        let doc = Document::open(path)?;
        if doc.is_partial() { Document::open_copy(path) } else { Ok(doc) }
    }

    /// Which pages are there, and whether anything is missing. Pages in files
    /// of their own may arrive at any moment, so this is only asked once.
    fn state(doc: &Document) -> (Vec<bool>, bool) {
        let partial = doc.is_partial();
        let whole: Vec<bool> = (0..doc.page_count()).map(|p| !partial || doc.is_whole(p)).collect();
        let partial = partial || whole.contains(&false);
        (whole, partial)
    }

    pub fn doc(&self) -> Arc<Document> {
        self.doc.read().clone()
    }

    /// The names of the files that the document consists of beside its own.
    pub fn others(&self) -> Vec<String> {
        self.doc().others()
    }

    pub fn is_partial(&self) -> bool {
        self.partial.load(Ordering::Relaxed)
    }

    /// Whether more is likely to come, and it is not just an incomplete file.
    pub fn is_arriving(&self) -> bool {
        const LATELY: Duration = Duration::from_secs(60);
        let (stamp, since) = *self.stamp.lock();
        let lately = |t: SystemTime| t.elapsed().is_ok_and(|e| e < LATELY);
        let guess = || stamp.is_some_and(|s| lately(s.1)) || self.grew.load(Ordering::Relaxed) && since.elapsed() < LATELY;
        let loading = *self.loading.lock();
        self.is_partial() && loading.unwrap_or_else(guess)
    }

    /// Whether a page is still to come, or some of it.
    pub fn is_coming(&self, page: usize) -> bool {
        self.is_partial() && !self.whole.lock().get(page).copied().unwrap_or(false)
    }

    /// How long to wait before looking whether there is more: the longer
    /// nothing came, the longer.
    pub fn pause(&self) -> Duration {
        (self.stamp.lock().1.elapsed() / 10).clamp(Duration::from_millis(500), Duration::from_secs(30))
    }

    /// Look at the file again if it has changed. Gives the pages that did,
    /// which have to be drawn again.
    #[must_use]
    pub fn look_again(&self) -> Vec<usize> {
        if !self.is_partial() || self.looking.swap(true, Ordering::Acquire) {
            return Vec::new();
        }
        let changed = self.look();
        self.looking.store(false, Ordering::Release);
        changed
    }

    fn look(&self) -> Vec<usize> {
        let old = self.doc();
        let now = stamp(&self.path);
        // Pages may be in files of their own, which don't change this one.
        if self.stamp.lock().0 == now && old.others().is_empty() {
            return Vec::new();
        }
        let Ok(new) = Self::read(&self.path) else { return Vec::new() };
        let (whole, partial) = Self::state(&new);
        let before = self.whole.lock().clone();
        let changed: Vec<usize> = (0..new.page_count()).filter(|&p| !before.get(p).copied().unwrap_or(false) && (whole[p] || self.stamp.lock().0 != now)).collect();
        if new.page_count() < old.page_count() {
            return Vec::new(); // begun again
        }
        new.keep_from(&old);
        if self.stamp.lock().0 != now || !changed.is_empty() {
            *self.stamp.lock() = (now, Instant::now());
            self.grew.store(true, Ordering::Relaxed);
        }
        *self.whole.lock() = whole;
        *self.doc.write() = Arc::new(new);
        self.notes.lock().retain(|p, _| !changed.contains(p));
        self.partial.store(partial, Ordering::Relaxed);
        changed
    }

    pub fn show(&self) -> Show {
        *self.show.lock()
    }

    pub fn set_show(&self, show: Show) {
        *self.show.lock() = show;
    }

    /// Links and marks of a page.
    pub fn notes(&self, page: usize) -> Arc<Notes> {
        if let Some(n) = self.notes.lock().get(&page) {
            return n.clone();
        }
        let n = Arc::new(self.doc().notes(page));
        let mut all = self.notes.lock();
        if all.len() > 256 {
            all.clear();
        }
        all.insert(page, n.clone());
        n
    }

    /// Pixels in an inch.
    pub fn dpi(&self, page: usize) -> f64 {
        self.doc().info(page).map_or(300.0, |i| i.dpi as f64)
    }

    pub fn page_count(&self) -> usize {
        self.doc().page_count()
    }

    pub fn page_size_pt(&self, page: usize) -> (f64, f64) {
        let d = self.doc();
        // One that is still to come is most likely like the first one.
        d.info(page).or_else(|| d.info(0)).map_or((612.0, 792.0), |i| i.size())
    }

    /// The small picture that comes with the document, made to fit, if it is
    /// large enough for that.
    pub fn small_picture(&self, page: usize, most: (u32, u32), rotate_delta: i32) -> Option<(u32, u32, Vec<u32>)> {
        if self.show() != Show::ALL {
            return None;
        }
        let (w, h, px) = self.doc().thumbnail(page)?;
        // Turned to the right.
        let (tw, th, at): (usize, usize, Box<dyn Fn(usize, usize) -> usize>) = match rotate_delta.rem_euclid(360) {
            90 => (h, w, Box::new(move |x, y| (h - 1 - x) * w + y)),
            180 => (w, h, Box::new(move |x, y| (h - 1 - y) * w + w - 1 - x)),
            270 => (h, w, Box::new(move |x, y| x * w + w - 1 - y)),
            _ => (w, h, Box::new(move |x, y| y * w + x)),
        };
        let k = (most.0 as f64 / tw as f64).min(most.1 as f64 / th as f64);
        if k > 2.0 {
            return None;
        }
        let (fw, fh) = (((tw as f64 * k).round() as usize).max(1), ((th as f64 * k).round() as usize).max(1));
        let mut out = Vec::with_capacity(fw * fh);
        for y in 0..fh {
            for x in 0..fw {
                // The mean of what is there, or in between if it gets larger.
                let of = |i: usize, n: usize| {
                    let (a, b) = (i as f64 / k, (i + 1) as f64 / k);
                    let (a, b) = if k > 1.0 { let m = ((a + b) / 2.0).clamp(0.5, n as f64 - 0.5); (m - 0.5, m + 0.5) } else { (a, b.min(n as f64)) };
                    (a, b)
                };
                let ((x0, x1), (y0, y1)) = (of(x, tw), of(y, th));
                let mut sum = [0f64; 4];
                for v in y0 as usize..(y1.ceil() as usize).min(th) {
                    let q = y1.min(v as f64 + 1.0) - y0.max(v as f64);
                    for u in x0 as usize..(x1.ceil() as usize).min(tw) {
                        let part = q * (x1.min(u as f64 + 1.0) - x0.max(u as f64));
                        let c = px[at(u, v)];
                        (0..3).for_each(|i| sum[i] += part * (c >> (16 - 8 * i) & 255) as f64);
                        sum[3] += part;
                    }
                }
                out.push((0..3).fold(0, |v, i| v << 8 | (sum[i] / sum[3].max(1e-9)).round() as u32));
            }
        }
        Some((fw as u32, fh as u32, out))
    }

    /// Draw the part `[x, y, w, h]` of a page at `scale` pixels a point, all of
    /// it if `w` or `h` is 0. `rotate_delta` are degrees clockwise. Gives the
    /// pixels as 0x00RRGGBB and the size of the whole page.
    pub fn render_page(&self, page: usize, scale: f64, part: [i32; 4], rotate_delta: i32) -> Option<(Vec<u32>, (i32, i32))> {
        self.render_some(page, scale, part, rotate_delta, self.show())
    }

    fn render_some(&self, page: usize, scale: f64, part: [i32; 4], rotate_delta: i32, show: Show) -> Option<(Vec<u32>, (i32, i32))> {
        let decoded = self.doc().page(page)?;
        let (mut w, mut h) = decoded.info.size();
        let quarters = rotate_delta.div_euclid(90).rem_euclid(4) as u32;
        if quarters % 2 == 1 {
            (w, h) = (h, w);
        }
        let full = ((w * scale).round().max(1.0) as i32, (h * scale).round().max(1.0) as i32);
        let [x, y, w, h] = part;
        let part = if w <= 0 || h <= 0 {
            [0, 0, full.0, full.1]
        } else {
            let (x, y) = (x.clamp(0, full.0 - 1), y.clamp(0, full.1 - 1));
            if x + w > full.0 || y + h > full.1 {
                // Asked for before the page was there, whose size is another.
                return None;
            }
            [x, y, w, h]
        };
        let px = decoded.draw_some((full.0 as u32, full.1 as u32), part.map(|v| v as u32), (4 - quarters) % 4, show);
        Some((px, full))
    }

    /// A white page of its size.
    pub fn empty_pdf_doc(&self, page: usize) -> Option<Arc<corpeti_core::Document>> {
        let (w, h) = self.page_size_pt(page);
        corpeti_core::edit::pdf_from_rgb_image(w, h, 1, 1, &[255; 3]).ok()
    }

    /// Rasterize a page into a PDF of its own, to print or to edit it, with
    /// links to these places.
    pub fn page_as_pdf_doc(&self, page: usize, dpi: f64, links: &[(f64, f64, f64, f64, String)]) -> Option<Arc<corpeti_core::Document>> {
        let (pw, ph) = self.page_size_pt(page);
        let max_dim = pw.max(ph).max(1.0);
        let scale = (dpi / 72.0).min(2200.0 * dpi / 150.0 / max_dim).max(0.5);
        let w = (pw * scale).round().max(1.0) as i32;
        let h = (ph * scale).round().max(1.0) as i32;
        let (px, (rw, rh)) = self.render_some(page, scale, [0, 0, w, h], 0, Show::ALL)?;
        let mut rgb = Vec::with_capacity(px.len() * 3);
        for &c in &px {
            rgb.push(((c >> 16) & 0xff) as u8);
            rgb.push(((c >> 8) & 0xff) as u8);
            rgb.push((c & 0xff) as u8);
        }
        corpeti_core::edit::pdf_from_rgb_image_with_overlay(pw, ph, rw as u32, rh as u32, &rgb, "", links).ok()
    }

    pub fn outline(&self) -> Vec<DjvuOutline> {
        self.doc().outline()
    }

    /// The hidden text, with places in points from the top left.
    pub fn page_text(&self, page: usize) -> PageText {
        let mut out = PageText::default();
        if let (Some(info), Some((text, root))) = (self.doc().info(page), self.doc().text(page)) {
            Walk { info, text: &text, out: &mut out, line: 0 }.zone(&root);
        }
        out
    }
}

struct Walk<'a> {
    info: Info,
    text: &'a str,
    out: &'a mut PageText,
    line: u32,
}

impl Walk<'_> {
    /// Left, top, right and bottom of a zone once the page is turned.
    fn turned(&self, z: &Zone) -> [i32; 4] {
        let [x0, y0, x1, y1] = z.rect;
        let (w, h) = (self.info.w as i32, self.info.h as i32);
        match self.info.turns {
            0 => [x0, h - y1, x1, h - y0],
            1 => [h - y1, w - x1, h - y0, w - x0],
            2 => [w - x1, y0, w - x0, y1],
            _ => [y0, x0, y1, x1],
        }
    }

    fn words(&mut self, z: &Zone) {
        let Some(words) = self.text.get(z.text.clone()) else { return };
        // What ends columns, regions and paragraphs is no text.
        let words = words.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1d' | '\x1f' | '\0'));
        if words.is_empty() {
            return;
        }
        let out = &mut *self.out;
        if !out.text.is_empty() && !out.text.ends_with([' ', '\n']) {
            out.text.push(' ');
        }
        let [x0, top, x1, bottom] = self.turned(z).map(|v| (v as f64 * 72.0 / self.info.dpi as f64) as f32);
        let out = &mut *self.out;
        let (x1, bottom) = (x1.max(x0 + 1.0), bottom.max(top + 1.0));
        let wide = (x1 - x0) / words.chars().count() as f32;
        for (i, c) in words.chars().enumerate() {
            let at = out.text.len() as u32;
            out.text.push(if c.is_whitespace() { ' ' } else { c });
            out.chars.push(TextChar { at, line: self.line, rect: [x0 + wide * i as f32, top, x0 + wide * (i + 1) as f32, bottom] });
        }
    }

    fn zone(&mut self, z: &Zone) {
        let before = self.out.chars.len();
        if z.kind >= ZoneKind::Word || z.children.is_empty() {
            self.words(z);
        } else {
            for c in self.in_order(z) {
                self.zone(c);
            }
        }
        if matches!(z.kind, ZoneKind::Region | ZoneKind::Paragraph | ZoneKind::Line) && self.out.chars.len() > before {
            if !self.out.text.ends_with('\n') {
                self.out.text.push('\n');
            }
            self.line += 1;
        }
    }

    /// What a zone consists of as it is read. Files may have it in any order,
    /// many from the bottom to the top.
    fn in_order<'z>(&self, z: &'z Zone) -> Vec<&'z Zone> {
        let mut all: Vec<([i32; 4], &Zone)> = z.children.iter().map(|c| (self.turned(c), c)).collect();
        let zones = |all: Vec<([i32; 4], &'z Zone)>| all.into_iter().map(|c| c.1).collect();
        // A line that is on its side has its words in the order of the file.
        let [left, top, right, bottom] = self.turned(z);
        if z.kind == ZoneKind::Line && self.info.turns != 0 && bottom - top > right - left {
            return zones(all);
        }
        if z.kind == ZoneKind::Line || all.iter().all(|c| c.1.kind == ZoneKind::Column) {
            all.sort_by_key(|(r, _)| (r[0], r[1]));
            return zones(all);
        }
        all.sort_by_key(|(r, _)| (r[1] as i64 + r[3] as i64, r[0]));
        // Those next to each other, from left to right.
        let mut i = 0;
        while i < all.len() {
            let (mut top, mut bottom) = (all[i].0[1], all[i].0[3]);
            let mut j = i + 1;
            while let Some(&([_, y0, _, y1], _)) = all.get(j) {
                let least = (bottom - top).min(y1 - y0).max(1);
                if (bottom.min(y1) - top.max(y0)) * 2 <= least {
                    break;
                }
                (top, bottom) = (top.min(y0), bottom.max(y1));
                j += 1;
            }
            all[i..j].sort_by_key(|(r, _)| r[0]);
            i = j;
        }
        zones(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid single-page DjVu file (AT&TFORM..DJVU with INFO + TXTa chunks)
    /// so we can test `DjvuDoc::open`, page size, rendering, and hidden text extraction offline.
    fn minimal_djvu_bytes() -> Vec<u8> {
        // INFO chunk: width(2 BE) height(2 BE) minor(1) major(1) dpi_le(2) gamma(1) flags(1)
        let mut info = Vec::new();
        info.extend_from_slice(&600u16.to_be_bytes()); // width = 600 px
        info.extend_from_slice(&800u16.to_be_bytes()); // height = 800 px
        info.push(24); // minor version
        info.push(0); // major version
        info.extend_from_slice(&300u16.to_le_bytes()); // 300 dpi -> 144 x 192 pt
        info.push(22); // gamma 2.2
        info.push(1); // flags: rotation 0 (1 = 0 deg)

        // TXTa chunk: text_len(3 BE) + text + version(1) + zone tree
        // DjVuText::Zone::decode: type(1), x(2), y(2), w(2), h(2), text_start_delta(2), text_len(3), nchildren(3)
        let text = b"Hello DjVu";
        let mut txta = Vec::new();
        txta.extend_from_slice(&[0, 0, text.len() as u8]);
        txta.extend_from_slice(text);
        txta.push(1); // version 1
        let push_zone = |dst: &mut Vec<u8>, zt: u8, x: i16, y: i16, w: i16, h: i16, ts: i16, tl: u8, nc: u8| {
            dst.push(zt);
            for v in [x, y, w, h, ts] {
                dst.extend_from_slice(&((v as i32 + 0x8000) as u16).to_be_bytes());
            }
            dst.extend_from_slice(&[0, 0, tl, 0, 0, nc]);
        };
        push_zone(&mut txta, 1, 0, 0, 600, 800, 0, 10, 1); // page
        push_zone(&mut txta, 5, 40, 60, 200, 40, 0, 10, 2); // line (y relative to parent top)
        push_zone(&mut txta, 6, 0, 0, 90, 40, 0, 5, 0); // "Hello"
        push_zone(&mut txta, 6, 10, 0, 80, 40, 1, 4, 0); // "DjVu"

        let mut body = Vec::new();
        body.extend_from_slice(b"DJVU");
        let push_chunk = |dst: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]| {
            dst.extend_from_slice(tag);
            dst.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            dst.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                dst.push(0);
            }
        };
        push_chunk(&mut body, b"INFO", &info);
        push_chunk(&mut body, b"TXTa", &txta);

        let mut file = Vec::new();
        file.extend_from_slice(b"AT&TFORM");
        file.extend_from_slice(&(body.len() as u32).to_be_bytes());
        file.extend_from_slice(&body);
        file
    }

    #[test]
    fn text_is_in_reading_order_where_the_page_shows_it() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/data/small.djvu");
        let doc = DjvuDoc::open(&p).expect("opens");
        // The file has the lower line first.
        let t = doc.page_text(0);
        assert_eq!(t.text, "Corpeti reads\nreads reads\n");
        assert_eq!(t.chars[0].rect.map(|v| (v * 10.0).round()), [72.0, 108.0, 165.0, 324.0]);
        // Turned to the left, the line goes up.
        assert_eq!(doc.page_size_pt(1), (100.8, 144.0));
        let t = doc.page_text(1);
        assert_eq!(t.text, "Corpeti läuft\n");
        assert_eq!(t.chars[0].rect[1..].iter().map(|v| (v * 10.0).round()).collect::<Vec<_>>(), [720.0, 139.0, 1368.0]);
    }

    #[test]
    fn opens_renders_and_extracts_text_from_djvu() {
        let p = std::env::temp_dir().join("corpeti_test_sample.djvu");
        std::fs::write(&p, minimal_djvu_bytes()).unwrap();
        let doc = DjvuDoc::open(&p).expect("should open a minimal DjVu");
        assert_eq!(doc.page_count(), 1);
        let (w, h) = doc.page_size_pt(0);
        assert!((w - 144.0).abs() < 1.0 && (h - 192.0).abs() < 1.0, "got ({w}, {h})");
        let (px, (fw, fh)) = doc.render_page(0, 1.0, [0, 0, 0, 0], 0).expect("render page 0");
        assert_eq!((fw, fh), (144, 192));
        assert_eq!(px.len(), (fw * fh) as usize);
        let pt = doc.page_text(0);
        let pdf_doc = doc.page_as_pdf_doc(0, 150.0, &[]).expect("DjVu page should export to 1-page PDF");
        assert_eq!(pdf_doc.pages.count(), 1);
        drop(doc);
        let _ = std::fs::remove_file(&p);
        assert!(pt.text.contains("Hello") && pt.text.contains("DjVu"), "text was: {:?}", pt.text);
        assert!(!pt.chars.is_empty());

        // If the real multi-page Wikimedia DjVu sample is present, verify its bottom-up OCR lines
        // are normalized to strict top-to-bottom visual reading order (fixes backwards multi-line selection).
        let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/example_3pages.djvu");
        if sample.exists() {
            let sdoc = DjvuDoc::open(&sample).expect("open example_3pages.djvu");
            let p2 = sdoc.page_text(sdoc.page_count() - 1);
            let mut prev_line = None;
            let mut prev_top = -1.0f32;
            for ch in &p2.chars {
                if prev_line != Some(ch.line) {
                    assert!(
                        ch.rect[1] + 2.0 >= prev_top,
                        "DjVu lines must be in top-to-bottom order: line {} top={} < prev_top={}",
                        ch.line,
                        ch.rect[1],
                        prev_top
                    );
                    prev_line = Some(ch.line);
                    prev_top = ch.rect[1];
                }
            }
            assert!(prev_line.unwrap_or(0) >= 10, "expected multi-line page text on final page");
        }
    }
}
