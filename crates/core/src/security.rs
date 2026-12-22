//! Privacy, Metadata Inspection/Scrubbing, and True Permanent Redaction.

use crate::document::Document;
use crate::edit::pdf_from_rgb_image;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::object::{ObjRef, Object};
use crate::render::{page_matrix, Cancel, Renderer};
use std::sync::Arc;

/// Summary of privacy-relevant metadata found inside a PDF document.
#[derive(Clone, Debug, Default)]
pub struct MetadataReport {
    /// Key/value entries in the trailer `/Info` dictionary (`Author`, `Creator`, `Producer`, etc.).
    pub info: Vec<(String, String)>,
    /// Uncompressed byte length of the Catalog `/Metadata` (XMP XML) stream, if present.
    pub xmp_bytes: usize,
    /// Number of embedded JPEG images containing EXIF/XMP/IPTC/comment metadata segments.
    pub exif_images: usize,
    /// Whether the document is currently encrypted.
    pub is_encrypted: bool,
}

impl MetadataReport {
    pub fn total_items(&self) -> usize {
        self.info.len() + usize::from(self.xmp_bytes > 0) + self.exif_images
    }
}

/// Decode a PDF text string (UTF-16BE with BOM, UTF-8 with BOM, or PDFDocEncoding/Latin-1).
pub fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else if let Ok(s) = std::str::from_utf8(bytes) {
        s.to_string()
    } else {
        bytes.iter().map(|&b| b as char).collect()
    }
}

/// Inspect a PDF document for `/Info` metadata, XMP `/Metadata` streams, and JPEG EXIF/IPTC/COM blocks.
pub fn inspect_metadata(doc: &Document) -> MetadataReport {
    let mut rep = MetadataReport { is_encrypted: doc.is_encrypted(), ..Default::default() };

    // 1) Trailer /Info dictionary
    if let Some(info_obj) = doc.trailer.get("Info").map(|o| doc.resolve(o)) {
        if let Some(d) = info_obj.as_dict() {
            for (k, v) in d.iter() {
                let rv = doc.resolve(v);
                let val = match &rv {
                    Object::String(s) => decode_pdf_string(s.as_bytes()),
                    Object::Name(n) => String::from_utf8_lossy(n.as_bytes()).into_owned(),
                    Object::Int(i) => i.to_string(),
                    Object::Real(f) => format!("{f}"),
                    Object::Bool(b) => b.to_string(),
                    _ => continue,
                };
                let key = String::from_utf8_lossy(k.as_bytes()).into_owned();
                if !val.trim().is_empty() {
                    rep.info.push((key, val));
                }
            }
        }
    }

    // 2) Catalog /Metadata (XMP XML)
    if let Some(cat) = doc.catalog() {
        if let Some(meta) = cat.get("Metadata").map(|o| doc.resolve(o)) {
            if let Some(stm) = meta.as_stream() {
                if let Ok(raw) = doc.decode_stream(stm) {
                    rep.xmp_bytes = raw.len();
                } else {
                    rep.xmp_bytes = doc.stream_raw(stm).len();
                }
            }
        }
    }

    // 3) Scan page XObject JPEG images for EXIF / XMP / IPTC / COM metadata segments (fast header scan)
    let mut seen_objs: crate::hash::HashSet<u32> = Default::default();
    let max_pages = doc.pages.count().min(200);
    for pi in 0..max_pages {
        let Ok(page) = doc.pages.page(doc, pi) else { continue };
        let Some(res) = &page.resources else { continue };
        let Some(xobjs) = res.get("XObject").map(|o| doc.resolve(o)) else { continue };
        let Some(xd) = xobjs.as_dict() else { continue };
        for (_, v) in xd.iter() {
            if let Object::Ref(r) = v {
                if !seen_objs.insert(r.num) {
                    continue;
                }
            }
            let obj = doc.resolve(v);
            if let Some(stm) = obj.as_stream() {
                if stm.dict.name("Subtype") == Some(b"Image") && is_dct_stream(doc, &stm.dict) {
                    let raw = doc.stream_raw(stm);
                    if jpeg_has_metadata(&raw) {
                        rep.exif_images += 1;
                    }
                }
            }
        }
    }

    rep
}

pub(crate) fn is_dct_stream(doc: &Document, dict: &crate::object::Dict) -> bool {
    let Some(f) = dict.get("Filter").map(|o| doc.resolve(o)) else { return false };
    match &f {
        Object::Name(n) => n.as_bytes() == b"DCTDecode" || n.as_bytes() == b"DCT",
        Object::Array(a) => a.len() == 1 && doc.resolve(&a[0]).as_name().is_some_and(|n| n == b"DCTDecode" || n == b"DCT"),
        _ => false,
    }
}

/// Fast check whether a JPEG byte stream contains APP1 (EXIF/XMP/GPS), APP13 (IPTC/Photoshop), or COM segments.
pub fn jpeg_has_metadata(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }
    let mut i = 2usize;
    while i + 3 < data.len() {
        if data[i] != 0xFF {
            break;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xDA || marker == 0xD9 {
            break; // Start of Scan / End of Image
        }
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        if i + 1 >= data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            break;
        }
        if matches!(marker, 0xE1 | 0xED | 0xFE) {
            return true;
        }
        i += seg_len;
    }
    false
}

/// Losslessly strip APP1 (EXIF/XMP/GPS), APP13 (IPTC/Photoshop), and COM comment segments
/// from a JPEG byte stream without re-encoding pixels. Returns `Some(stripped)` if any segment was removed.
pub fn strip_jpeg_metadata(data: &[u8]) -> Option<Vec<u8>> {
    if !jpeg_has_metadata(data) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..2]); // SOI
    let mut i = 2usize;
    let mut removed = false;
    while i < data.len() {
        if data[i] != 0xFF {
            out.extend_from_slice(&data[i..]);
            break;
        }
        let m_start = i;
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            out.extend_from_slice(&data[m_start..]);
            break;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xDA || marker == 0xD9 {
            // SOS or EOI: copy the entire rest of the stream verbatim
            out.extend_from_slice(&data[m_start..]);
            break;
        }
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            out.extend_from_slice(&data[m_start..i]);
            continue;
        }
        if i + 1 >= data.len() {
            out.extend_from_slice(&data[m_start..]);
            break;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            out.extend_from_slice(&data[m_start..]);
            break;
        }
        if matches!(marker, 0xE1 | 0xED | 0xFE) {
            removed = true;
        } else {
            out.extend_from_slice(&data[m_start..i + seg_len]);
        }
        i += seg_len;
    }
    removed.then_some(out)
}

// ------------------------------------------------------------ True Permanent Redaction

/// One permanent redaction region in PDF page user-space (origin bottom-left of `crop_box`).
#[derive(Clone, Debug)]
pub struct RedactionRect {
    pub rect: Rect,
    pub color: [f64; 3],
    pub label: Option<String>,
}

/// Permanently redact `rects` on `page_idx` of `doc` by rasterizing the page at high DPI,
/// overwriting every pixel inside the redacted rectangles, and replacing the page content stream
/// so ZERO underlying text glyphs, vector paths, annotations, or pixels remain in the output PDF.
pub fn redact_page_to_pdf_doc(
    doc: &Arc<Document>,
    page_idx: usize,
    rotate_delta: i32,
    rects: &[RedactionRect],
) -> Result<Arc<Document>> {
    let mut page = doc.pages.page(doc, page_idx)?;
    let eff_rot = (page.rotate + rotate_delta).rem_euclid(360);
    page.rotate = eff_rot;
    let (pw, ph) = page.size();
    let crop = page.crop_box;
    let max_dim = pw.max(ph).max(1.0);
    // 200 DPI capped cleanly at 2400 px on long side for crisp text & fast output
    let scale = (200.0f64 / 72.0).min(2400.0 / max_dim).max(1.0);
    let w_px = (pw * scale).round().max(1.0) as u32;
    let h_px = (ph * scale).round().max(1.0) as u32;

    let renderer = Renderer::new(doc.clone());
    let cancel = Cancel::default();
    let img = renderer
        .render(&page, w_px, h_px, &cancel)
        .ok_or(Error::Syntax("failed to rasterize page for permanent redaction"))?;

    let mut rgb = Vec::with_capacity((w_px as usize) * (h_px as usize) * 3);
    for px in img.pixmap.data().chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }

    // Permanently overwrite every pixel inside each redacted rectangle (zero original pixels remain).
    let mat = page_matrix(&page, scale).0;
    for rr in rects {
        let b = Rect::new(rr.rect.x0, rr.rect.y0, rr.rect.x1, rr.rect.y1);
        let tr = mat.transform_rect(&b);
        let x0 = (tr.x0.floor() as i32).clamp(0, w_px as i32) as u32;
        let y0 = (tr.y0.floor() as i32).clamp(0, h_px as i32) as u32;
        let x1 = (tr.x1.ceil() as i32).clamp(0, w_px as i32) as u32;
        let y1 = (tr.y1.ceil() as i32).clamp(0, h_px as i32) as u32;
        let cr = (rr.color[0].clamp(0.0, 1.0) * 255.0).round() as u8;
        let cg = (rr.color[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        let cb = (rr.color[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        for y in y0..y1 {
            let row = (y as usize) * (w_px as usize) * 3;
            for x in x0..x1 {
                let off = row + (x as usize) * 3;
                rgb[off] = cr;
                rgb[off + 1] = cg;
                rgb[off + 2] = cb;
            }
        }
    }

    // Suppress unused `crop` warning while keeping coordinate mapping explicit
    let _ = crop;
    let base_doc = pdf_from_rgb_image(pw, ph, w_px, h_px, &rgb)?;
    let _ = ObjRef::new(1, 0);
    Ok(base_doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_jpeg_exif_and_com_segments_losslessly() {
        // Minimal valid JPEG SOI + APP1(EXIF) + COM + DQT + SOS + data + EOI
        let mut jpg = vec![0xFF, 0xD8];
        jpg.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x0A, b'E', b'x', b'i', b'f', 0, 0, 1, 2]);
        jpg.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x06, b'h', b'i', b'!', 0]);
        jpg.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x04, 0x00, 0x10]); // DQT kept
        jpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x03, 0x01, 0xAA, 0xBB, 0xFF, 0xD9]);

        assert!(jpeg_has_metadata(&jpg));
        let clean = strip_jpeg_metadata(&jpg).expect("should strip EXIF and COM");
        assert!(!jpeg_has_metadata(&clean));
        assert!(clean.starts_with(&[0xFF, 0xD8, 0xFF, 0xDB]));
        assert!(clean.ends_with(&[0xFF, 0xD9]));
    }

    #[test]
    fn permanent_redaction_removes_text_and_paints_black_pixels() {
        let pdf = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R /Metadata 6 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n\
            4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
            5 0 obj << /Length 55 >> stream\nBT /F1 18 Tf 40 100 Td (TOP SECRET SSN 123-45) Tj ET\nendstream endobj\n\
            6 0 obj << /Type /Metadata /Subtype /XML /Length 14 >> stream\n<xmp>test</xmp>\nendstream endobj\n\
            7 0 obj << /Author (Jane Doe) /Producer (SecretTool) >> endobj\n\
            trailer << /Root 1 0 R /Info 7 0 R >>\n";
        let doc = Document::from_bytes(pdf.to_vec()).unwrap();

        let meta = inspect_metadata(&doc);
        assert_eq!(meta.info.len(), 2);
        assert!(meta.xmp_bytes >= 14);

        let redacted = redact_page_to_pdf_doc(
            &doc,
            0,
            0,
            &[RedactionRect { rect: Rect::new(30.0, 90.0, 320.0, 130.0), color: [0.0, 0.0, 0.0], label: None }],
        )
        .unwrap();

        // Zero original text remains in the redacted PDF!
        let r = Renderer::new(redacted.clone());
        let p0 = redacted.pages.page(&redacted, 0).unwrap();
        let txt = r.text(&p0, &Cancel::default()).unwrap_or_default();
        assert!(!txt.text.contains("SECRET") && !txt.text.contains("123-45"), "redacted text must be completely gone: {:?}", txt.text);

        // And pixels in the redacted region are solid black!
        let img = r.render(&p0, 400, 200, &Cancel::default()).unwrap();
        let center = (100 * 400 + 150) * 4;
        assert!(img.pixmap.data()[center] < 5 && img.pixmap.data()[center + 1] < 5 && img.pixmap.data()[center + 2] < 5);
    }
}
