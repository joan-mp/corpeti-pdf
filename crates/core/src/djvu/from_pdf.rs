//! Pages of PDF documents as new ones for DjVu: a picture of each, with its
//! text and its links.

use super::{Area, Border, Book, Bookmark, Document, Leaf, NewPage, Shape, Zone, ZoneKind};
use crate::error::{Error, Result};
use crate::nav::{self, OutlineItem, Target};
use crate::pages::Page;
use crate::render::{page_matrix, Cancel, Renderer};
use crate::text::PageText;
use std::sync::Arc;

/// Draw a page. `to` is told a page of the PDF and gives its place in the new
/// document, both from 0.
pub fn from_pdf(r: &Renderer, page: &Page, dpi: u16, to: &dyn Fn(usize) -> Option<usize>) -> Result<NewPage> {
    from_pdf_as(r, page, dpi, to, &r.doc, page)
}

/// The same with the links of another page, which this one was made of.
pub fn from_pdf_as(r: &Renderer, page: &Page, dpi: u16, to: &dyn Fn(usize) -> Option<usize>, doc: &crate::Document, links: &Page) -> Result<NewPage> {
    let cancel = Cancel::default();
    let failed = || Error::Unsupported("this page in DjVu".into());
    let draw = |dpi: u16| {
        let (m, w, h) = page_matrix(page, dpi as f64 / 72.0);
        let img = r.render_with(page, m, w, h, &cancel).ok_or_else(failed)?;
        let rgb: Vec<u8> = img.pixmap.data().as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        NewPage::from_picture(w as usize, h as usize, dpi, &rgb)
    };
    // Large pages have as many pixels as others, not more.
    let (wide, high) = page.size();
    let dpi = (dpi as f64).min(8000.0 * 72.0 / wide.max(high).max(1.0)).max(25.0) as u16;
    let mut p = draw(dpi)?;
    if p.mask.is_none() && dpi > 150 {
        // Photographs need less.
        p = draw(150.max(dpi / 2))?;
    }
    let k = p.dpi as f64 / 72.0;
    let text = r.text(page, &cancel).unwrap_or_default();
    p.text = zones(&text, p.w as i32, p.h as i32, k);
    let m = page_matrix(page, k).0;
    for l in nav::links(doc, links) {
        let url = match l.target(doc) {
            Some(Target::Uri(u)) => u,
            Some(Target::Page { index, .. }) => match to(index) {
                Some(n) => format!("#{}", n + 1),
                None => continue,
            },
            None => continue,
        };
        let q = m.transform_rect(&l.rect);
        let rect = [q.x0, p.h as f64 - q.y1, q.x1, p.h as f64 - q.y0].map(|v| v.round() as i32);
        p.notes += &Area::new(url, Shape::Rect(rect)).text();
    }
    Ok(p)
}

/// Text as DjVu has it, words in lines. `k`: pixels in a point.
pub fn zones(t: &PageText, w: i32, h: i32, k: f64) -> Option<(String, Zone)> {
    let mut out = String::new();
    let mut lines: Vec<Zone> = Vec::new();
    let mut line = None;
    let mut in_word = false;
    for (i, c) in t.chars.iter().enumerate() {
        let end = t.chars.get(i + 1).map_or(t.text.len(), |n| n.at as usize);
        let s = t.text.get(c.at as usize..end).unwrap_or("").trim_end();
        let gap = t.text.get(c.at as usize..end).is_some_and(|s| s.ends_with(char::is_whitespace));
        let new_line = line != Some(c.line);
        if (gap && s.is_empty()) || new_line {
            in_word = false;
        }
        if s.is_empty() {
            continue;
        }
        let of = |v: f32| (v as f64 * k).round() as i32;
        let [x0, top, x1, bottom] = c.rect.map(of);
        let rect = [x0.clamp(0, w), (h - bottom).clamp(0, h), x1.clamp(0, w), (h - top).clamp(0, h)];
        if new_line {
            line = Some(c.line);
            if !out.is_empty() {
                out.push('\n');
            }
            lines.push(Zone { kind: ZoneKind::Line, rect, text: out.len()..out.len(), children: Vec::new() });
        }
        let l = lines.last_mut()?;
        if !in_word {
            if !l.children.is_empty() {
                out.push(' ');
            }
            l.children.push(Zone { kind: ZoneKind::Word, rect, text: out.len()..out.len(), children: Vec::new() });
        }
        out.push_str(s);
        let word = l.children.last_mut()?;
        word.rect = around(word.rect, rect);
        word.text.end = out.len();
        l.rect = around(l.rect, rect);
        l.text.end = out.len();
        in_word = !gap;
    }
    if lines.is_empty() || out.len() >= 1 << 24 {
        return None;
    }
    let len = out.len();
    Some((out, Zone { kind: ZoneKind::Page, rect: [0, 0, w, h], text: 0..len, children: lines }))
}

fn around(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

impl Area {
    pub fn new(url: String, shape: Shape) -> Area {
        Area {
            url,
            comment: String::new(),
            shape,
            border: Border::None,
            always: false,
            marked: None,
            arrow: false,
            width: 1,
            line: [0; 3],
            back: None,
            text: [0; 3],
            pin: false,
        }
    }

    /// For the same page with `k` times as many pixels a side.
    pub fn scaled(&self, k: f64) -> Area {
        let of = |v: i32| (v as f64 * k).round() as i32;
        let point = |p: &(i32, i32)| (of(p.0), of(p.1));
        let shape = match &self.shape {
            Shape::Rect(r) => Shape::Rect(r.map(of)),
            Shape::Oval(r) => Shape::Oval(r.map(of)),
            Shape::Text(r) => Shape::Text(r.map(of)),
            Shape::Poly(p) => Shape::Poly(p.iter().map(point).collect()),
            Shape::Line(a, b) => Shape::Line(point(a), point(b)),
        };
        Area { shape, width: of(self.width).max(1), ..self.clone() }
    }
}

impl Book {
    /// Add bookmarks, `to` giving the new place of each page. Those for pages
    /// that are not there go, unless there are others below them.
    fn add_outline(&mut self, mut all: Vec<Bookmark>, to: impl Fn(usize) -> Option<usize>) {
        let mut out: Vec<Bookmark> = Vec::new();
        while let Some(mut b) = all.pop() {
            let gone = b.page.is_some();
            b.page = b.page.and_then(&to);
            if gone && b.page.is_none() {
                if out.last().is_none_or(|l| l.level <= b.level) {
                    continue;
                }
                b.url.clear();
            }
            out.push(b);
        }
        self.outline.extend(out.into_iter().rev());
    }

    /// Take over the bookmarks of a document for the pages that are here.
    pub fn keep_outline(&mut self, doc: &Arc<Document>) {
        let of: Vec<Option<usize>> = self.leaves.iter().map(|l| if let Leaf::Copy { doc: d, page, .. } = l { Arc::ptr_eq(d, doc).then_some(*page) } else { None }).collect();
        self.add_outline(doc.outline(), |p| of.iter().position(|&o| o == Some(p)));
    }

    /// The same, `to` giving the new place of each page.
    pub fn keep_outline_as(&mut self, doc: &Document, to: &dyn Fn(usize) -> Option<usize>) {
        self.add_outline(doc.outline(), to);
    }

    /// The same for a PDF document.
    pub fn keep_pdf_outline(&mut self, doc: &crate::Document, to: &dyn Fn(usize) -> Option<usize>) {
        fn add(doc: &crate::Document, items: Vec<OutlineItem>, out: &mut Vec<Bookmark>) {
            for i in items {
                if out.len() >= 0xFFFF || i.level > 64 {
                    return;
                }
                let (page, url) = match i.target(doc) {
                    Some(Target::Page { index, .. }) => (Some(index), String::new()),
                    Some(Target::Uri(u)) => (None, u),
                    None => (None, String::new()),
                };
                out.push(Bookmark { title: i.title.clone(), level: i.level, page, url });
                add(doc, nav::below(doc, &i), out);
            }
        }
        let mut all = Vec::new();
        add(doc, nav::outline(doc), &mut all);
        self.add_outline(all, to);
    }
}
