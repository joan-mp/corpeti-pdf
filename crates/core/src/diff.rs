//! Visual pixel diff and structured line-level text diff between two PDF documents.

use crate::document::Document;
use crate::render::{Cancel, Renderer};
use crate::text::PageText;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffLine {
    Same(String),
    Removed(String),
    Added(String),
}

#[derive(Clone, Debug, Default)]
pub struct PageTextDiff {
    pub page: usize,
    pub lines: Vec<DiffLine>,
    pub added: usize,
    pub removed: usize,
    pub unchanged: usize,
}

impl PageTextDiff {
    pub fn has_changes(&self) -> bool {
        self.added > 0 || self.removed > 0
    }
}

#[derive(Clone, Debug, Default)]
pub struct DiffSummary {
    pub total_pages: usize,
    pub changed_pages: Vec<usize>,
    pub total_added: usize,
    pub total_removed: usize,
    pub per_page: Vec<PageTextDiff>,
}

/// Extract clean trimmed lines from `PageText` for diff comparison.
fn text_lines(pt: &PageText) -> Vec<String> {
    pt.text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Fast LCS line diff between two slices of lines (bounded cleanly for large pages).
pub fn diff_lines(a: &[String], b: &[String]) -> (Vec<DiffLine>, usize, usize, usize) {
    // Trim common prefix and suffix first so identical pages run in O(N) with zero DP table!
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut out = Vec::with_capacity(a.len().max(b.len()));
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut unchanged = 0usize;

    for s in &a[..prefix] {
        out.push(DiffLine::Same(s.clone()));
        unchanged += 1;
    }

    let ma = &a[prefix..a.len() - suffix];
    let mb = &b[prefix..b.len() - suffix];

    if ma.is_empty() {
        for s in mb {
            out.push(DiffLine::Added(s.clone()));
            added += 1;
        }
    } else if mb.is_empty() {
        for s in ma {
            out.push(DiffLine::Removed(s.clone()));
            removed += 1;
        }
    } else if ma.len() * mb.len() <= 250_000 {
        let m = ma.len();
        let n = mb.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        let idx = |i: usize, j: usize| i * (n + 1) + j;
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[idx(i, j)] = if ma[i] == mb[j] {
                    dp[idx(i + 1, j + 1)] + 1
                } else {
                    dp[idx(i + 1, j)].max(dp[idx(i, j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < m && j < n {
            if ma[i] == mb[j] {
                out.push(DiffLine::Same(ma[i].clone()));
                unchanged += 1;
                i += 1;
                j += 1;
            } else if dp[idx(i + 1, j)] >= dp[idx(i, j + 1)] {
                out.push(DiffLine::Removed(ma[i].clone()));
                removed += 1;
                i += 1;
            } else {
                out.push(DiffLine::Added(mb[j].clone()));
                added += 1;
                j += 1;
            }
        }
        while i < m {
            out.push(DiffLine::Removed(ma[i].clone()));
            removed += 1;
            i += 1;
        }
        while j < n {
            out.push(DiffLine::Added(mb[j].clone()));
            added += 1;
            j += 1;
        }
    } else {
        for s in ma {
            out.push(DiffLine::Removed(s.clone()));
            removed += 1;
        }
        for s in mb {
            out.push(DiffLine::Added(s.clone()));
            added += 1;
        }
    }

    for s in &a[a.len() - suffix..] {
        out.push(DiffLine::Same(s.clone()));
        unchanged += 1;
    }

    (out, added, removed, unchanged)
}

/// Compare text across all pages of two PDF documents.
pub fn diff_documents_text(doc_a: &Arc<Document>, doc_b: &Arc<Document>, cancel: &Cancel) -> DiffSummary {
    let na = doc_a.pages.count();
    let nb = doc_b.pages.count();
    let total_pages = na.max(nb);
    let ra = Renderer::new(doc_a.clone());
    let rb = Renderer::new(doc_b.clone());
    let mut sum = DiffSummary { total_pages, ..Default::default() };

    for p in 0..total_pages {
        if cancel.is_set() {
            break;
        }
        let la = if p < na {
            doc_a.pages.page(doc_a, p).ok().and_then(|pg| ra.text(&pg, cancel)).map(|t| text_lines(&t)).unwrap_or_default()
        } else {
            Vec::new()
        };
        let lb = if p < nb {
            doc_b.pages.page(doc_b, p).ok().and_then(|pg| rb.text(&pg, cancel)).map(|t| text_lines(&t)).unwrap_or_default()
        } else {
            Vec::new()
        };
        let (lines, added, removed, unchanged) = diff_lines(&la, &lb);
        if added > 0 || removed > 0 {
            sum.changed_pages.push(p);
            sum.total_added += added;
            sum.total_removed += removed;
        }
        sum.per_page.push(PageTextDiff { page: p, lines, added, removed, unchanged });
    }
    sum
}

/// Render a high-contrast visual pixel diff of page `page` between `doc_a` (original) and `doc_b` (updated).
///
/// - Identical regions render as gentle faded paper-gray (30% contrast) so changes pop out cleanly.
/// - Removed ink (present in A, gone in B) highlights in crimson red (`#dc3838`).
/// - Added ink (present in B, new vs A) highlights in emerald green (`#1b9e56`).
/// - Modified colors highlight in warm amber (`#e08a1e`).
///
/// Returns `(width, height, 0x00RRGGBB pixels, fraction_of_changed_pixels)`.
pub fn render_visual_diff(
    doc_a: &Arc<Document>,
    doc_b: &Arc<Document>,
    page: usize,
    max_w: u32,
    max_h: u32,
    cancel: &Cancel,
) -> Option<(u32, u32, Vec<u32>, f32)> {
    let pa = doc_a.pages.page(doc_a, page).ok();
    let pb = doc_b.pages.page(doc_b, page).ok();
    let (w_pt, h_pt) = pa.as_ref().or(pb.as_ref()).map(|p| p.size())?;
    let scale = (max_w as f64 / w_pt.max(1.0)).min(max_h as f64 / h_pt.max(1.0)).clamp(0.2, 3.0);
    let w = (w_pt * scale).round().max(1.0) as u32;
    let h = (h_pt * scale).round().max(1.0) as u32;

    let img_a = pa.and_then(|p| Renderer::new(doc_a.clone()).render(&p, w, h, cancel));
    let img_b = pb.and_then(|p| Renderer::new(doc_b.clone()).render(&p, w, h, cancel));
    if cancel.is_set() {
        return None;
    }

    let n = (w as usize) * (h as usize);
    let mut out = vec![0x00ff_ffffu32; n];
    let mut diff_px = 0usize;

    let white = [255u8; 4];
    for i in 0..n {
        let a = img_a.as_ref().map_or(&white[..], |im| &im.pixmap.data()[i * 4..i * 4 + 4]);
        let b = img_b.as_ref().map_or(&white[..], |im| &im.pixmap.data()[i * 4..i * 4 + 4]);
        let dr = (a[0] as i32 - b[0] as i32).abs();
        let dg = (a[1] as i32 - b[1] as i32).abs();
        let db = (a[2] as i32 - b[2] as i32).abs();
        if dr + dg + db <= 22 {
            // Unchanged: soft muted grayscale pushed toward white so diff markers stand out
            let lum = ((a[0] as u32 * 77 + a[1] as u32 * 150 + a[2] as u32 * 29) >> 8) as u32;
            let muted = 185 + (lum * 70) / 255;
            out[i] = (muted << 16) | (muted << 8) | muted;
        } else {
            diff_px += 1;
            let lum_a = (a[0] as i32 * 77 + a[1] as i32 * 150 + a[2] as i32 * 29) >> 8;
            let lum_b = (b[0] as i32 * 77 + b[1] as i32 * 150 + b[2] as i32 * 29) >> 8;
            out[i] = if lum_a + 18 < lum_b {
                0x00dc_3838 // Removed (was darker in A)
            } else if lum_b + 18 < lum_a {
                0x001b_9e56 // Added (now darker in B)
            } else {
                0x00e0_8a1e // Color/hue changed
            };
        }
    }
    Some((w, h, out, diff_px as f32 / n.max(1) as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_text_lines_and_visual_pixels() {
        let a = vec!["Title".into(), "Old line".into(), "Shared footer".into()];
        let b = vec!["Title".into(), "New line".into(), "Extra line".into(), "Shared footer".into()];
        let (lines, added, removed, unchanged) = diff_lines(&a, &b);
        assert_eq!((added, removed, unchanged), (2, 1, 2));
        assert!(lines.contains(&DiffLine::Removed("Old line".into())));
        assert!(lines.contains(&DiffLine::Added("New line".into())));

        let mk = |txt: &str| {
            let s = format!(
                "%PDF-1.7\n\
                1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
                2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
                3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 150] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n\
                4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
                5 0 obj << /Length {} >> stream\nBT /F1 20 Tf 30 70 Td ({txt}) Tj ET\nendstream endobj\n",
                31 + txt.len()
            );
            Document::from_bytes(s.into_bytes()).unwrap()
        };
        let d1 = mk("Version ONE");
        let d2 = mk("Version TWO");
        let sum = diff_documents_text(&d1, &d2, &Cancel::default());
        assert_eq!(sum.changed_pages, vec![0]);
        let (w, h, px, ratio) = render_visual_diff(&d1, &d2, 0, 300, 150, &Cancel::default()).unwrap();
        assert_eq!((w, h), (300, 150));
        assert!(ratio > 0.001 && px.contains(&0x00dc_3838) && px.contains(&0x001b_9e56));
    }
}
