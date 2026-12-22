//! Markdown + LaTeX → PDF Exporter.
//!
//! Reuses Corpeti's native `markdown::MdLayout` + `math` + `md_highlight` + `md_media`
//! renderer with a crisp white-paper print palette, smart line-boundary pagination,
//! clickable PDF `/Link` URI annotations, and an invisible searchable text layer (`3 Tr`).

use crate::markdown::{self, MdLayout};
use crate::md_media::ImageStore;
use crate::paint::{Area, Fonts, Painter, Rgb};
use corpeti_core::edit::{build_pdf, pdf_from_rgb_image_with_overlay, PageSpec};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

const A4_W: f64 = 595.28;
const A4_H: f64 = 841.89;
const MARGIN: f32 = 46.0;
const PRINT_SCALE: f32 = 2.6; // ~187 DPI crisp print output

/// Map dark-mode viewer colors to a crisp, high-contrast white-paper print palette.
pub fn print_color(c: Rgb) -> Rgb {
    let [r, g, b] = c;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let sat = max.saturating_sub(min);
    let lum = ((r as u32 * 77 + g as u32 * 150 + b as u32 * 29) >> 8) as u8;

    // Neutral dark UI backgrounds -> light paper tints
    if sat < 24 && lum < 75 {
        if lum < 30 {
            return [255, 255, 255];
        } else if lum < 44 {
            return [244, 246, 249];
        } else if lum < 58 {
            return [234, 238, 244];
        } else {
            return [214, 219, 226];
        }
    }
    // Neutral light UI text -> crisp dark print ink
    if sat < 28 && lum > 140 {
        let inv = 255u8.saturating_sub(lum);
        let ink = inv.clamp(18, 92);
        return [ink, ink.saturating_add(2), ink.saturating_add(6)];
    }
    // Accent / syntax colors -> gently deepen bright highlights for contrast on white paper
    if lum > 170 {
        return [
            ((r as u32 * 72) / 100) as u8,
            ((g as u32 * 72) / 100) as u8,
            ((b as u32 * 72) / 100) as u8,
        ];
    }
    // Dark callout/highlight fills -> soft pastel print fills
    if lum < 72 && sat >= 24 {
        return [
            r.saturating_add(165).min(248),
            g.saturating_add(165).min(248),
            b.saturating_add(165).min(248),
        ];
    }
    c
}

/// Export Markdown + LaTeX source into a crisp multi-page A4 PDF (with searchable text & clickable links).
pub fn export_markdown_to_pdf(
    src: &str,
    fonts: &Fonts,
    images: Option<&Arc<ImageStore>>,
    base_dir: Option<&Path>,
    open_details: &HashSet<usize>,
) -> Result<(Vec<u8>, usize), String> {
    let blocks = markdown::parse(src);
    let total_lines = src.lines().count().max(1);
    let pane_w = A4_W as f32;
    let content_w = pane_w - MARGIN * 2.0;
    let layout = MdLayout::build_with(
        &blocks,
        fonts,
        pane_w,
        Some(content_w),
        0.88,
        total_lines,
        images,
        base_dir,
        open_details,
    );

    let page_body_h = A4_H as f32 - MARGIN * 2.0 - 14.0;
    let breaks = layout.compute_page_breaks(page_body_h);
    let total_pages = breaks.len().saturating_sub(1).max(1);

    let mut specs: Vec<PageSpec> = Vec::with_capacity(total_pages);
    for pi in 0..total_pages {
        let y_start = breaks[pi];
        let y_end = breaks.get(pi + 1).copied().unwrap_or(layout.total_h).max(y_start + 1.0);
        let slice_h = (y_end - y_start).min(page_body_h);

        let page_area = Area::new(0.0, 0.0, pane_w, A4_H as f32);
        let mut p = Painter::new(page_area, PRINT_SCALE, fonts);
        p.rect(page_area, 0.0, [255, 255, 255], 1.0);

        let clip = Area::new(0.0, MARGIN, pane_w, slice_h);
        let (inv_text, uri_links) = layout.draw_print_slice(&mut p, clip, y_start, A4_H as f32);

        // Subtle print page footer
        let foot = format!("{} / {}", pi + 1, total_pages);
        let fw = fonts.width(&foot, 9.0);
        p.text(&foot, (pane_w - fw) * 0.5, A4_H as f32 - 22.0, 9.0, [130, 134, 142]);

        let img_w = p.pix.width();
        let img_h = p.pix.height();
        let mut rgb = Vec::with_capacity((img_w as usize) * (img_h as usize) * 3);
        for px in p.pix.data().chunks_exact(4) {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        }
        let pdoc = pdf_from_rgb_image_with_overlay(A4_W, A4_H, img_w, img_h, &rgb, &inv_text, &uri_links)
            .map_err(|e| e.to_string())?;
        specs.push(PageSpec::new(pdoc, 0));
    }

    let bytes = build_pdf(&specs).map_err(|e| e.to_string())?;
    Ok((bytes, total_pages))
}

#[cfg(test)]
mod tests {
    use super::*;
    use corpeti_core::render::{Cancel, Renderer};
    use corpeti_core::Document;

    #[test]
    fn exports_markdown_and_latex_to_searchable_pdf() {
        let src = "# Corpeti Report\n\nHere is Euler's identity: $e^{i\\pi} + 1 = 0$.\n\nVisit [Example](https://example.com) for more.\n\n| Key | Value |\n| --- | --- |\n| Speed | Fast |\n";
        let fonts = Fonts::default();
        let (bytes, pages) = export_markdown_to_pdf(src, &fonts, None, None, &HashSet::new()).expect("export md->pdf");
        assert_eq!(pages, 1);
        let doc = Document::from_bytes(bytes).expect("valid PDF");
        assert_eq!(doc.pages.count(), 1);
        let p0 = doc.pages.page(&doc, 0).unwrap();
        let txt = Renderer::new(doc.clone()).text(&p0, &Cancel::default()).unwrap_or_default();
        assert!(txt.text.contains("Corpeti Report"), "searchable text layer should contain heading: {:?}", txt.text);
        let links = corpeti_core::nav::links(&doc, &p0);
        assert_eq!(links.len(), 1, "exported PDF should preserve clickable URI link");
    }
}
