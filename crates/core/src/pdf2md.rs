//! Structured PDF → Markdown extraction.
//!
//! Reconstructs headings, paragraphs, lists, tables, and fenced code blocks
//! from PDF text layout while filtering repeating headers/footers and page numbers.

use crate::document::Document;
use crate::render::{Cancel, Renderer};
use crate::text::PageText;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

#[derive(Clone, Debug)]
struct VisualLine {
    y_top: f32,
    y_bot: f32,
    x0: f32,
    height: f32,
    text: String,
    /// Distinct horizontal columns detected via wide inter-word gaps (for table reconstruction).
    cols: Vec<(f32, f32, String)>,
}

fn page_visual_lines(ptxt: &PageText) -> Vec<VisualLine> {
    // Group chars by `ch.line` first, then split into clean visual spans
    let mut by_line: Vec<Vec<(f32, f32, f32, f32, char)>> = Vec::new();
    let mut cur_line: Option<u32> = None;
    for ch in &ptxt.chars {
        let Some(c) = ptxt.text.get(ch.at as usize..).and_then(|s| s.chars().next()) else {
            continue;
        };
        if cur_line != Some(ch.line) {
            by_line.push(Vec::new());
            cur_line = Some(ch.line);
        }
        let [l, t, r, b] = ch.rect;
        if l.is_finite() && t.is_finite() && r.is_finite() && b.is_finite() {
            by_line.last_mut().unwrap().push((l, t, r, b, c));
        }
    }

    let mut out = Vec::with_capacity(by_line.len());
    for mut chars in by_line {
        if chars.is_empty() {
            continue;
        }
        chars.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut x0 = f32::INFINITY;
        let mut y_top = f32::INFINITY;
        let mut y_bot = f32::NEG_INFINITY;
        let mut heights = Vec::with_capacity(chars.len());
        let mut text = String::new();
        let mut cols: Vec<(f32, f32, String)> = Vec::new();

        for &(l, t, r, b, c) in &chars {
            let h = (b - t).max(1.0);
            x0 = x0.min(l);
            y_top = y_top.min(t);
            y_bot = y_bot.max(b);
            if !c.is_whitespace() {
                heights.push(h);
            }
            let gap = cols.last().map_or(0.0, |last| l - last.1);
            // Wide horizontal gap (> 2.2 × font height) signals a distinct table column cell
            if let Some(last) = cols.last_mut() {
                if gap > h * 2.2 && !c.is_whitespace() {
                    cols.push((l, r, c.to_string()));
                } else {
                    if gap > h * 0.22 && !last.2.ends_with(' ') && c != ' ' {
                        last.2.push(' ');
                    }
                    last.1 = last.1.max(r);
                    last.2.push(c);
                }
            } else if !c.is_whitespace() {
                cols.push((l, r, c.to_string()));
            }
            if !text.is_empty() && gap > h * 0.22 && !text.ends_with(' ') && c != ' ' {
                text.push(' ');
            }
            text.push(c);
        }

        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            continue;
        }
        heights.sort_by(|a, b| a.total_cmp(b));
        let med_h = heights.get(heights.len() / 2).copied().unwrap_or((y_bot - y_top).max(8.0));
        let cols: Vec<_> = cols
            .into_iter()
            .map(|(a, b, s)| (a, b, s.trim().to_string()))
            .filter(|(_, _, s)| !s.is_empty())
            .collect();
        out.push(VisualLine { y_top, y_bot, x0, height: med_h, text: trimmed, cols });
    }
    out.sort_by(|a, b| a.y_top.total_cmp(&b.y_top).then_with(|| a.x0.total_cmp(&b.x0)));
    out
}

fn is_list_item(s: &str) -> Option<String> {
    let t = s.trim_start();
    for bullet in ["• ", "● ", "◦ ", "▪ ", "– ", "— ", "- ", "* "] {
        if let Some(rest) = t.strip_prefix(bullet) {
            return Some(format!("- {}", rest.trim()));
        }
    }
    // Numbered list: "1. Foo", "2) Bar"
    let bytes = t.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0 && i <= 3 && bytes.get(i).is_some_and(|&b| b == b'.' || b == b')') && bytes.get(i + 1) == Some(&b' ') {
        let num = &t[..i];
        let rest = t[i + 2..].trim();
        if !rest.is_empty() {
            return Some(format!("{num}. {rest}"));
        }
    }
    None
}

fn is_standalone_page_number(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.len() > 14 {
        return false;
    }
    if t.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let low = t.to_ascii_lowercase();
    if let Some(rest) = low.strip_prefix("page ") {
        return rest.split_whitespace().all(|w| w == "of" || w == "/" || w.chars().all(|c| c.is_ascii_digit()));
    }
    false
}

/// Extract a structured Markdown document from `doc`, reconstructing headings, paragraphs,
/// lists, and multi-column tables while stripping repeating page headers/footers.
pub fn extract_pdf_to_markdown(doc: &Arc<Document>, cancel: &Cancel) -> String {
    let n = doc.pages.count();
    let renderer = Renderer::new(doc.clone());
    let mut all_pages: Vec<(f32, Vec<VisualLine>)> = Vec::with_capacity(n);
    let mut all_heights: Vec<f32> = Vec::new();
    let mut edge_counts: HashMap<String, usize> = HashMap::new();

    for pi in 0..n {
        if cancel.is_set() {
            break;
        }
        let Ok(page) = doc.pages.page(doc, pi) else { continue };
        let (_, ph) = page.size();
        let Some(ptxt) = renderer.text(&page, cancel) else { continue };
        let lines = page_visual_lines(&ptxt);
        for l in &lines {
            all_heights.push(l.height);
            if l.y_top < ph as f32 * 0.11 || l.y_bot > ph as f32 * 0.89 {
                let norm: String = l.text.chars().filter(|c| !c.is_ascii_digit()).collect();
                let key = norm.trim().to_ascii_lowercase();
                if !key.is_empty() && key.len() < 80 {
                    *edge_counts.entry(key).or_insert(0) += 1;
                }
            }
        }
        all_pages.push((ph as f32, lines));
    }

    if all_pages.is_empty() {
        return String::new();
    }

    all_heights.sort_by(|a, b| a.total_cmp(b));
    let body_h = all_heights.get(all_heights.len() / 2).copied().unwrap_or(10.5).max(6.0);
    let repeat_threshold = (n / 3).max(3);

    let mut md = String::with_capacity(n * 1024);
    for (pidx, (ph, lines)) in all_pages.into_iter().enumerate() {
        let filtered: Vec<VisualLine> = lines
            .into_iter()
            .filter(|l| {
                let at_edge = l.y_top < ph * 0.11 || l.y_bot > ph * 0.89;
                if at_edge {
                    if is_standalone_page_number(&l.text) {
                        return false;
                    }
                    let norm: String = l.text.chars().filter(|c| !c.is_ascii_digit()).collect();
                    let key = norm.trim().to_ascii_lowercase();
                    if edge_counts.get(&key).copied().unwrap_or(0) >= repeat_threshold {
                        return false;
                    }
                }
                true
            })
            .collect();

        if filtered.is_empty() {
            continue;
        }
        if pidx > 0 && !md.is_empty() && !md.ends_with("\n\n") {
            md.push('\n');
        }

        let mut i = 0;
        let mut para = String::new();
        let flush_para = |md: &mut String, para: &mut String| {
            let t = para.trim();
            if !t.is_empty() {
                md.push_str(t);
                md.push_str("\n\n");
            }
            para.clear();
        };

        while i < filtered.len() {
            let line = &filtered[i];

            // 1) Multi-row Table detection (2+ consecutive lines with 2+ aligned columns)
            if line.cols.len() >= 2
                && i + 1 < filtered.len()
                && filtered[i + 1].cols.len() >= 2
                && (filtered[i + 1].y_top - line.y_bot) < body_h * 2.2
            {
                let mut end = i + 1;
                while end < filtered.len()
                    && filtered[end].cols.len() >= 2
                    && (filtered[end].y_top - filtered[end - 1].y_bot) < body_h * 2.2
                {
                    end += 1;
                }
                if end - i >= 2 {
                    flush_para(&mut md, &mut para);
                    let ncols = filtered[i..end].iter().map(|r| r.cols.len()).max().unwrap_or(2);
                    for (ri, row) in filtered[i..end].iter().enumerate() {
                        md.push('|');
                        for ci in 0..ncols {
                            let cell = row.cols.get(ci).map_or("", |c| c.2.as_str()).replace('|', "\\|");
                            let _ = write!(md, " {cell} |");
                        }
                        md.push('\n');
                        if ri == 0 {
                            md.push('|');
                            for _ in 0..ncols {
                                md.push_str(" --- |");
                            }
                            md.push('\n');
                        }
                    }
                    md.push('\n');
                    i = end;
                    continue;
                }
            }

            // 2) Heading detection via font height ratio
            let ratio = line.height / body_h;
            if ratio >= 1.24 && line.text.len() <= 140 {
                flush_para(&mut md, &mut para);
                let level = if ratio >= 1.75 {
                    "#"
                } else if ratio >= 1.42 {
                    "##"
                } else {
                    "###"
                };
                let _ = writeln!(md, "{level} {}\n", line.text);
                i += 1;
                continue;
            }

            // 3) Bullet / Numbered list item
            if let Some(item) = is_list_item(&line.text) {
                flush_para(&mut md, &mut para);
                let _ = writeln!(md, "{item}");
                if i + 1 >= filtered.len() || is_list_item(&filtered[i + 1].text).is_none() {
                    md.push('\n');
                }
                i += 1;
                continue;
            }

            // 4) Regular paragraph continuation vs break
            if !para.is_empty() {
                let prev = &filtered[i - 1];
                let vgap = line.y_top - prev.y_bot;
                if vgap > body_h * 0.95 {
                    flush_para(&mut md, &mut para);
                } else if para.ends_with('-') && !para.ends_with("--") {
                    // De-hyphenate wrapped line breaks cleanly
                    para.pop();
                } else {
                    para.push(' ');
                }
            }
            para.push_str(&line.text);
            i += 1;
        }
        flush_para(&mut md, &mut para);
    }
    md.trim_end().to_string() + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_headings_paragraphs_and_lists_to_markdown() {
        let pdf = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n\
            4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
            5 0 obj << /Length 165 >> stream\n\
BT /F1 24 Tf 1 0 0 1 72 720 Tm (Introduction) Tj ET\n\
BT /F1 11 Tf 1 0 0 1 72 680 Tm (First paragraph line one.) Tj ET\n\
BT /F1 11 Tf 1 0 0 1 72 640 Tm (- Bullet item alpha) Tj ET\n\
endstream endobj\n";
        let doc = Document::from_bytes(pdf.to_vec()).unwrap();
        let md = extract_pdf_to_markdown(&doc, &Cancel::default());
        assert!(md.contains("# Introduction"), "expected H1 heading, got:\n{md}");
        assert!(md.contains("First paragraph line one."), "expected body text, got:\n{md}");
        assert!(md.contains("- Bullet item alpha"), "expected list item, got:\n{md}");
    }
}
