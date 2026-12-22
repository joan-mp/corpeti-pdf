//! Vector PDF Watermarks, Page Numbers, and Headers/Footers.

use crate::geom::Rect;
use std::fmt::Write as _;

#[derive(Clone, Debug)]
pub struct WatermarkConfig {
    pub text: String,
    /// Alpha transparency (`0.05..=1.0`, default `0.18`).
    pub opacity: f64,
    /// Counter-clockwise angle in degrees (default `45.0`).
    pub angle_deg: f64,
    /// Font size in points (`0.0` = auto-fit across page width).
    pub font_size: f64,
    /// RGB color (`0.0..=1.0`).
    pub color: [f64; 3],
    /// Optional 0-based page subset (`None` = all pages).
    pub pages: Option<Vec<usize>>,
}

impl Default for WatermarkConfig {
    fn default() -> Self {
        WatermarkConfig {
            text: "CONFIDENTIAL".into(),
            opacity: 0.18,
            angle_deg: 45.0,
            font_size: 0.0,
            color: [0.55, 0.14, 0.14],
            pages: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HeaderFooterConfig {
    pub header_left: String,
    pub header_center: String,
    pub header_right: String,
    pub footer_left: String,
    pub footer_center: String,
    pub footer_right: String,
    pub font_size: f64,
    pub color: [f64; 3],
    pub margin_pt: f64,
    /// 0-based page index where numbering/headers begin (default `0`, i.e. page 1).
    pub start_page: usize,
    /// Optional title substituted for `{title}`.
    pub title: String,
}

impl Default for HeaderFooterConfig {
    fn default() -> Self {
        HeaderFooterConfig {
            header_left: String::new(),
            header_center: String::new(),
            header_right: String::new(),
            footer_left: String::new(),
            footer_center: "Page {page} of {total}".into(),
            footer_right: String::new(),
            font_size: 9.5,
            color: [0.35, 0.37, 0.42],
            margin_pt: 28.0,
            start_page: 0,
            title: String::new(),
        }
    }
}

impl HeaderFooterConfig {
    pub fn is_empty(&self) -> bool {
        self.header_left.trim().is_empty()
            && self.header_center.trim().is_empty()
            && self.header_right.trim().is_empty()
            && self.footer_left.trim().is_empty()
            && self.footer_center.trim().is_empty()
            && self.footer_right.trim().is_empty()
    }
}

fn escape_pdf_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('(');
    for ch in s.chars() {
        let b = if (ch as u32) <= 0xFF { ch as u8 } else { b'?' };
        match b {
            b'\\' => out.push_str("\\\\"),
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            0x20..=0x7E => out.push(b as char),
            _ => {
                let _ = write!(out, "\\{:03o}", b);
            }
        }
    }
    out.push(')');
    out
}

/// Approximate width of Latin text in Helvetica / Helvetica-Bold (in `em` units).
fn approx_text_width(s: &str, font_size: f64, bold: bool) -> f64 {
    let factor = if bold { 0.58 } else { 0.53 };
    let units: f64 = s
        .chars()
        .map(|c| match c {
            'i' | 'l' | 'I' | '.' | ',' | ':' | ';' | '!' | '|' => 0.30,
            'f' | 'j' | 'r' | 't' | ' ' => 0.34,
            'm' | 'w' | 'M' | 'W' => 0.86,
            'A'..='Z' => 0.68,
            _ => factor,
        })
        .sum();
    units * font_size
}

fn expand_tokens(template: &str, page_1based: usize, total: usize, title: &str) -> String {
    if template.is_empty() {
        return String::new();
    }
    template
        .replace("{page}", &page_1based.to_string())
        .replace("{total}", &total.to_string())
        .replace("{title}", title)
}

/// Generate pure-vector PDF content stream operators for a diagonal/angled watermark on `crop`.
/// Uses font `/F_CRP_WM` (Helvetica-Bold) and graphics state `/GS_CRP_WM` (alpha = `opacity`).
pub fn build_watermark_ops(wm: &WatermarkConfig, crop: Rect, page_idx: usize) -> Option<String> {
    let txt = wm.text.trim();
    if txt.is_empty() {
        return None;
    }
    if let Some(pages) = &wm.pages {
        if !pages.contains(&page_idx) {
            return None;
        }
    }
    let w = crop.width().max(72.0);
    let h = crop.height().max(72.0);
    let cx = crop.x0 + w * 0.5;
    let cy = crop.y0 + h * 0.5;

    let fs = if wm.font_size > 1.0 {
        wm.font_size.clamp(8.0, 240.0)
    } else {
        let diag = w.hypot(h);
        let unit_w = approx_text_width(txt, 1.0, true).max(1.0);
        ((diag * 0.52) / unit_w).clamp(24.0, 96.0)
    };
    let tw = approx_text_width(txt, fs, true);
    let rad = wm.angle_deg.to_radians();
    let (cos, sin) = (rad.cos(), rad.sin());
    // Center rotated text right on `(cx, cy)`
    let dx = -tw * 0.5;
    let dy = -fs * 0.34;
    let tx = cx + dx * cos - dy * sin;
    let ty = cy + dx * sin + dy * cos;

    let [r, g, b] = wm.color;
    let mut ops = String::with_capacity(256);
    let _ = writeln!(ops, "q");
    let _ = writeln!(ops, "/GS_CRP_WM gs");
    let _ = writeln!(ops, "{r:.3} {g:.3} {b:.3} rg");
    let _ = writeln!(ops, "BT /F_CRP_WM {fs:.2} Tf {cos:.5} {sin:.5} {:.5} {cos:.5} {tx:.2} {ty:.2} Tm {} Tj ET", -sin, escape_pdf_literal(txt));
    let _ = writeln!(ops, "Q");
    Some(ops)
}

/// Generate pure-vector PDF content stream operators for Headers, Footers, and Page Numbers.
/// Uses font `/F_CRP_HF` (Helvetica).
pub fn build_header_footer_ops(
    hf: &HeaderFooterConfig,
    crop: Rect,
    page_idx: usize,
    total_pages: usize,
) -> Option<String> {
    if hf.is_empty() || page_idx < hf.start_page {
        return None;
    }
    let pnum = page_idx + 1;
    let fs = hf.font_size.clamp(6.0, 36.0);
    let m = hf.margin_pt.clamp(10.0, 96.0);
    let [r, g, b] = hf.color;
    let left_x = crop.x0 + m;
    let right_x = crop.x1 - m;
    let mid_x = (crop.x0 + crop.x1) * 0.5;
    let top_y = crop.y1 - m;
    let bot_y = crop.y0 + m * 0.72;

    let mut ops = String::new();
    let mut emit = |raw: &str, align: u8, y: f64| {
        let s = expand_tokens(raw.trim(), pnum, total_pages, &hf.title);
        if s.is_empty() {
            return;
        }
        let tw = approx_text_width(&s, fs, false);
        let x = match align {
            0 => left_x,
            1 => mid_x - tw * 0.5,
            _ => right_x - tw,
        };
        let _ = writeln!(ops, "BT /F_CRP_HF {fs:.2} Tf 1 0 0 1 {x:.2} {y:.2} Tm {} Tj ET", escape_pdf_literal(&s));
    };

    emit(&hf.header_left, 0, top_y);
    emit(&hf.header_center, 1, top_y);
    emit(&hf.header_right, 2, top_y);
    emit(&hf.footer_left, 0, bot_y);
    emit(&hf.footer_center, 1, bot_y);
    emit(&hf.footer_right, 2, bot_y);

    if ops.is_empty() {
        return None;
    }
    Some(format!("q\n{r:.3} {g:.3} {b:.3} rg\n{ops}Q\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_watermark_and_page_number_ops() {
        let crop = Rect::new(0.0, 0.0, 612.0, 792.0);
        let wm = WatermarkConfig::default();
        let ops = build_watermark_ops(&wm, crop, 0).expect("watermark ops");
        assert!(ops.contains("/GS_CRP_WM gs"));
        assert!(ops.contains("(CONFIDENTIAL) Tj"));

        let hf = HeaderFooterConfig { title: "Thesis".into(), header_right: "{title}".into(), ..Default::default() };
        let hf_ops = build_header_footer_ops(&hf, crop, 2, 10).expect("hf ops");
        assert!(hf_ops.contains("(Page 3 of 10) Tj"));
        assert!(hf_ops.contains("(Thesis) Tj"));
    }
}
