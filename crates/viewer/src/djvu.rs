//! DjVu documents as the rest of the viewer wants them: pages drawn in points,
//! bookmarks, and text in reading order. The decoding is `corpeti_core::djvu`.

use corpeti_core::djvu::{Document, Info, Zone, ZoneKind};
use corpeti_core::text::{PageText, TextChar};
use std::path::Path;
use std::sync::Arc;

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
    doc: Document,
}

impl DjvuDoc {
    pub fn open(path: &Path) -> Result<Arc<Self>, String> {
        let doc = Document::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Arc::new(DjvuDoc { doc }))
    }

    pub fn page_count(&self) -> usize {
        self.doc.page_count()
    }

    pub fn page_size_pt(&self, page: usize) -> (f64, f64) {
        self.doc.info(page).map_or((612.0, 792.0), |i| i.size())
    }

    /// Draw the part `[x, y, w, h]` of a page at `scale` pixels a point, all of
    /// it if `w` or `h` is 0. `rotate_delta` are degrees clockwise. Gives the
    /// pixels as 0x00RRGGBB and the size of the whole page.
    pub fn render_page(&self, page: usize, scale: f64, part: [i32; 4], rotate_delta: i32) -> Option<(Vec<u32>, (i32, i32))> {
        let decoded = self.doc.page(page)?;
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
            [x, y, w.min(full.0 - x), h.min(full.1 - y)]
        };
        let px = decoded.draw((full.0 as u32, full.1 as u32), part.map(|v| v as u32), (4 - quarters) % 4);
        Some((px, full))
    }

    /// Rasterize a page into a PDF of its own, to print or to edit it.
    pub fn page_as_pdf_doc(&self, page: usize) -> Option<Arc<corpeti_core::Document>> {
        let (pw, ph) = self.page_size_pt(page);
        let max_dim = pw.max(ph).max(1.0);
        let scale = (150.0f64 / 72.0).min(2200.0 / max_dim).max(0.5);
        let w = (pw * scale).round().max(1.0) as i32;
        let h = (ph * scale).round().max(1.0) as i32;
        let (px, (rw, rh)) = self.render_page(page, scale, [0, 0, w, h], 0)?;
        let mut rgb = Vec::with_capacity(px.len() * 3);
        for &c in &px {
            rgb.push(((c >> 16) & 0xff) as u8);
            rgb.push(((c >> 8) & 0xff) as u8);
            rgb.push((c & 0xff) as u8);
        }
        corpeti_core::edit::pdf_from_rgb_image(pw, ph, rw as u32, rh as u32, &rgb).ok()
    }

    pub fn outline(&self) -> Vec<DjvuOutline> {
        self.doc.outline()
    }

    /// The hidden text, with places in points from the top left.
    pub fn page_text(&self, page: usize) -> PageText {
        let mut out = PageText::default();
        if let (Some(info), Some((text, root))) = (self.doc.info(page), self.doc.text(page)) {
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
        let pdf_doc = doc.page_as_pdf_doc(0).expect("DjVu page should export to 1-page PDF");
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
