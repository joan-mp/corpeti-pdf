//! Writing documents: new pages, and pages of other documents as they are.

use super::iw44;
use super::notes::{self, Node};
use super::{chunks, jb2, zp, Bits, Bookmark, Document, Info, Kind, Pixels, Tag, Zone, ZoneKind, MOST_BYTES};
use crate::error::{Error, Result};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// What the mask of a new page is painted with.
#[derive(Clone)]
pub enum Ink {
    Plain([u8; 3]),
    /// One pixel for a square of up to 12.
    Picture(Pixels),
}

/// A page made from nothing.
#[derive(Clone)]
pub struct NewPage {
    /// In pixels.
    pub w: u16,
    pub h: u16,
    pub dpi: u16,
    pub gamma: u8,
    /// Quarter turns to the left to show it.
    pub turns: u32,
    pub mask: Option<Bits>,
    pub ink: Ink,
    pub paper: Option<Pixels>,
    /// How precise the pictures are: slices for each chunk.
    pub slices: Vec<u8>,
    pub text: Option<(String, Zone)>,
    /// Annotations as they are written in the file: see [`super::Area::text`].
    pub notes: String,
}

pub enum Leaf {
    New(Box<NewPage>),
    /// A page of another document, turned this many quarters more to the left
    /// and with more annotations.
    Copy { doc: Arc<Document>, page: usize, turns: u32, notes: String },
}

#[derive(Default)]
pub enum Thumbnails {
    #[default]
    None,
    /// Drawn, with this many pixels at the longer side.
    Drawn(u32),
    /// One for each page.
    Given(Vec<Pixels>),
}

/// A document to be written.
#[derive(Default)]
pub struct Book {
    pub leaves: Vec<Leaf>,
    /// Those with a page go there, the others to their address.
    pub outline: Vec<Bookmark>,
    pub thumbnails: Thumbnails,
    /// Leaves made anew from a page of another document: links to that page
    /// lead to them.
    pub instead: Vec<(usize, Arc<Document>, usize)>,
}

impl NewPage {
    pub fn new(w: u16, h: u16, dpi: u16) -> NewPage {
        NewPage { w, h, dpi, gamma: 22, turns: 0, mask: None, ink: Ink::Plain([0; 3]), paper: None, slices: vec![74, 15, 10], text: None, notes: String::new() }
    }

    /// From rows that begin at the top, three bytes a pixel: as a mask if it
    /// is black on white, whatever the edges, or else as a photograph.
    pub fn from_picture(w: usize, h: usize, dpi: u16, rgb: &[u8]) -> Result<NewPage> {
        let (Ok(pw), Ok(ph)) = (u16::try_from(w), u16::try_from(h)) else { return Err(Error::Unsupported("a page this large in DjVu".into())) };
        if w == 0 || h == 0 || rgb.len() != 3 * w * h {
            return Err(Error::Syntax("empty picture"));
        }
        let mut p = NewPage::new(pw, ph, dpi);
        let px = rgb.as_chunks::<3>().0;
        if is_black_on_white(px, w, h) {
            p.mask = Some(Bits::draw(w, h, |x, y| px[y * w + x][1] < 128));
        } else {
            p.paper = Some(Pixels::from_top(w, h, rgb));
        }
        Ok(p)
    }

    fn chunks(&self) -> Result<Vec<(Tag, Vec<u8>)>> {
        let bad = || Error::Unsupported("a picture this large in DjVu".into());
        let (w, h) = (self.w as usize, self.h as usize);
        let mut info = Vec::new();
        info.extend(self.w.to_be_bytes());
        info.extend(self.h.to_be_bytes());
        info.extend([26, 0]);
        info.extend(self.dpi.to_le_bytes());
        info.extend([self.gamma, flag(self.turns)]);
        let mut out = vec![(*b"INFO", info)];
        // The mask first: it is what one wants to see.
        if let Some(m) = &self.mask {
            if (m.w, m.h) != (w, h) {
                return Err(Error::Syntax("a mask of another size than the page"));
            }
            let (data, shapes) = jb2::encode(m);
            out.push((*b"Sjbz", data));
            match &self.ink {
                Ink::Plain([0, 0, 0]) => {}
                Ink::Plain([r, g, b]) => {
                    // One colour, and for each shape which one it has.
                    let mut d = vec![0x80, 0, 1, *b, *g, *r];
                    d.extend((shapes as u32).to_be_bytes().into_iter().skip(1));
                    d.extend(zp::pack(&vec![0; 2 * shapes]));
                    out.push((*b"FGbz", d));
                }
                Ink::Picture(p) => out.push((*b"FG44", iw44::encode(p, &[100]).ok_or_else(bad)?.swap_remove(0))),
            }
        }
        // Without any paper DjVuLibre draws ink in black.
        let blank = Pixels { w: w.div_ceil(12), h: h.div_ceil(12), px: vec![255; 3 * w.div_ceil(12) * h.div_ceil(12)] };
        let coloured = self.mask.is_some() && !matches!(self.ink, Ink::Plain([0, 0, 0]));
        if let Some(p) = self.paper.as_ref().or(coloured.then_some(&blank)) {
            out.extend(iw44::encode(p, &self.slices).ok_or_else(bad)?.into_iter().map(|c| (*b"BG44", c)));
        }
        if let Some((text, zones)) = &self.text {
            out.push((*b"TXTz", zp::pack(&text_chunk(text, zones))));
        }
        if !self.notes.is_empty() {
            out.push((*b"ANTz", zp::pack(self.notes.as_bytes())));
        }
        Ok(out)
    }
}

/// Whether there is nothing in between but at edges.
fn is_black_on_white(px: &[[u8; 3]], w: usize, h: usize) -> bool {
    let mut others = 0;
    for y in 0..h {
        for x in 0..w {
            let c = px[y * w + x];
            let (low, high) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
            if high - low < 48 && !(24..232).contains(&low) {
                continue;
            }
            let near = (y.saturating_sub(1)..(y + 2).min(h)).flat_map(|b| (x.saturating_sub(1)..(x + 2).min(w)).map(move |a| px[b * w + a][1]));
            let (min, max) = near.fold((255, 0), |(a, b), v| (v.min(a), v.max(b)));
            others += (high - low >= 48 || max - min < 96) as usize;
        }
    }
    others * 2000 <= w * h
}

fn flag(turns: u32) -> u8 {
    [1, 6, 2, 5][turns as usize % 4]
}

fn text_chunk(text: &str, z: &Zone) -> Vec<u8> {
    let mut out: Vec<u8> = (text.len() as u32).to_be_bytes().into_iter().skip(1).collect();
    out.extend(text.as_bytes());
    out.push(1);
    fn put(z: &Zone, parent: Option<&Zone>, before: Option<&Zone>, out: &mut Vec<u8>) {
        let [x0, y0, x1, y1] = z.rect;
        // The way back of `zone`.
        let (x, y, start) = match (before, parent) {
            (Some(b), _) if matches!(z.kind, ZoneKind::Page | ZoneKind::Paragraph | ZoneKind::Line) => (x0 - b.rect[0], b.rect[1] - y1, b.text.end),
            (Some(b), _) => (x0 - b.rect[2], y0 - b.rect[1], b.text.end),
            (None, Some(p)) => (x0 - p.rect[0], p.rect[3] - y1, p.text.start),
            _ => (x0, y0, 0),
        };
        out.push(z.kind as u8);
        for v in [x, y, x1 - x0, y1 - y0, z.text.start as i32 - start as i32] {
            out.extend(((v.clamp(-0x8000, 0x7FFF) + 0x8000) as u16).to_be_bytes());
        }
        for n in [z.text.len(), z.children.len()] {
            out.extend((n as u32).to_be_bytes().into_iter().skip(1));
        }
        let mut before = None;
        for c in &z.children {
            put(c, Some(z), before, out);
            before = Some(c);
        }
    }
    put(z, None, None, &mut out);
    out
}

/// A file within the document.
struct Part {
    id: String,
    kind: Kind,
    /// Its chunks, one after the other.
    data: Vec<u8>,
}

fn put(out: &mut Vec<u8>, tag: &[u8], data: &[u8]) {
    out.extend(tag);
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

struct Writer<'a> {
    book: &'a Book,
    names: HashSet<String>,
    /// Names of the pages.
    pages: Vec<String>,
    parts: Vec<Part>,
    /// New names of what pages share, by document and file.
    shared: HashMap<(usize, usize), String>,
}

impl Writer<'_> {
    /// The name, or one like it that is not taken.
    fn name(&mut self, like: &str, other: &str) -> String {
        let like = if like.is_empty() { other } else { like };
        let (stem, end) = like.rsplit_once('.').map_or((like, String::new()), |(a, b)| (a, format!(".{b}")));
        let mut name = like.to_string();
        let mut n = 1;
        while !self.names.insert(name.clone()) {
            n += 1;
            name = format!("{stem}_{n}{end}");
        }
        name
    }

    /// The address of a page of `doc` in the new document.
    fn moved(&self, doc: &Arc<Document>, url: &str, page: Option<usize>, own: usize) -> Option<String> {
        let to = url.trim().strip_prefix('#')?;
        // Those relative to the page stay, if they still are right.
        let target = doc.target(url, page)?;
        let is = |i: usize| {
            matches!(&self.book.leaves[i], Leaf::Copy { doc: d, page: p, .. } if Arc::ptr_eq(d, doc) && *p == target)
                || self.book.instead.iter().any(|(leaf, d, p)| *leaf == i && Arc::ptr_eq(d, doc) && *p == target)
        };
        if to.starts_with(['+', '-']) {
            let there = to.trim_start_matches('+').parse().ok().and_then(|n| own.checked_add_signed(n)).filter(|&i| i < self.pages.len());
            if there.is_some_and(is) {
                return None;
            }
        }
        // The one that follows, if there are more.
        let all = || (0..self.pages.len()).filter(|&i| is(i));
        let i = all().find(|&i| i >= own).or(all().last());
        Some(i.map_or(String::new(), |i| format!("#{}", self.pages[i])))
    }

    /// The chunks of a file of another document, with new names in them.
    fn copy(&mut self, doc: &Arc<Document>, file: usize, page: Option<usize>, own: usize, turns: u32, extra: &str, deep: usize) -> Result<Vec<u8>> {
        let (data, _) = doc.load(file).ok_or(Error::Missing("a file of the document"))?;
        let mut out = Vec::new();
        let all: Vec<_> = chunks(data.bytes()).collect();
        let info = page.and_then(|p| doc.info(p));
        if let Some(i) = info.filter(|_| !all.iter().any(|c| &c.0 == b"INFO")) {
            // A picture on its own.
            let mut d = vec![(i.w >> 8) as u8, i.w as u8, (i.h >> 8) as u8, i.h as u8, 26, 0];
            d.extend((i.dpi as u16).to_le_bytes());
            d.extend([i.gamma, flag(i.turns + turns)]);
            put(&mut out, b"INFO", &d);
        }
        for (tag, r) in all {
            let d = &data.bytes()[r];
            match &tag {
                b"INFO" if turns % 4 != 0 && d.len() >= 5 => {
                    let i = Info::read(d).ok_or(Error::Syntax("a page without a size"))?;
                    let mut new = d.to_vec();
                    new.resize(d.len().max(10), 0);
                    new[6..8].copy_from_slice(&(i.dpi as u16).to_le_bytes());
                    (new[8], new[9]) = (i.gamma, flag(i.turns + turns));
                    put(&mut out, b"INFO", &new);
                }
                b"PM44" | b"BM44" => put(&mut out, b"BG44", d),
                b"INCL" => {
                    let Some(i) = doc.included(d).filter(|_| deep < 32) else { continue };
                    let key = (Arc::as_ptr(doc) as usize, i);
                    let name = match self.shared.get(&key) {
                        Some(n) => n.clone(),
                        None => {
                            let name = self.name(&doc.files[i].id, "shared.djvi");
                            self.shared.insert(key, name.clone());
                            let data = self.copy(doc, i, None, own, 0, "", deep + 1)?;
                            self.parts.push(Part { id: name.clone(), kind: Kind::Shared, data });
                            name
                        }
                    };
                    put(&mut out, b"INCL", name.as_bytes());
                }
                b"ANTa" | b"ANTz" => {
                    let text = if &tag == b"ANTz" { zp::unpack(d, MOST_BYTES) } else { d.to_vec() };
                    match self.renewed(doc, &String::from_utf8_lossy(&text), page, own, info, turns) {
                        Some(t) => put(&mut out, b"ANTz", &zp::pack(t.as_bytes())),
                        None => put(&mut out, &tag, d),
                    }
                }
                _ => put(&mut out, &tag, d),
            }
        }
        if !extra.is_empty() {
            put(&mut out, b"ANTz", &zp::pack(format!("\n{extra}").as_bytes()));
        }
        Ok(out)
    }

    /// Annotations for a page that was moved and turned, if that changes them.
    fn renewed(&self, doc: &Arc<Document>, text: &str, page: Option<usize>, own: usize, info: Option<Info>, turns: u32) -> Option<String> {
        let (mut nodes, whole): (Vec<Node>, bool) = notes::parse(text);
        if !whole {
            return None;
        }
        let before = nodes.clone();
        for url in notes::urls(&mut nodes) {
            if let Some(new) = self.moved(doc, url, page, own) {
                *url = new;
            }
        }
        if let Some(i) = info {
            for t in 0..turns % 4 {
                notes::turn(&mut nodes, if (i.turns + t) % 2 == 1 { i.w } else { i.h } as i32);
            }
        }
        (nodes != before).then(|| notes::format(&nodes))
    }
}

impl Book {
    pub fn write(&self) -> Result<Vec<u8>> {
        if self.leaves.is_empty() {
            return Err(Error::Missing("pages"));
        }
        let mut w = Writer { book: self, names: HashSet::new(), pages: Vec::new(), parts: Vec::new(), shared: HashMap::new() };
        for (i, l) in self.leaves.iter().enumerate() {
            let own = match l {
                Leaf::Copy { doc, page, .. } => doc.pages.get(*page).map_or("", |&f| &doc.files[f].id),
                Leaf::New(_) => "",
            };
            let name = w.name(own, &format!("p{:04}.djvu", i + 1));
            w.pages.push(name);
        }
        for (i, l) in self.leaves.iter().enumerate() {
            let data = match l {
                Leaf::New(p) => {
                    let mut data = Vec::new();
                    p.chunks()?.iter().for_each(|(tag, d)| put(&mut data, tag, d));
                    data
                }
                Leaf::Copy { doc, page, turns, notes } => {
                    let file = *doc.pages.get(*page).ok_or(Error::Missing("page"))?;
                    if !doc.is_whole(*page) {
                        return Err(Error::Missing("part of a page"));
                    }
                    w.copy(doc, file, Some(*page), i, *turns, notes, 0)?
                }
            };
            w.parts.push(Part { id: w.pages[i].clone(), kind: Kind::Page, data });
        }
        let nav = self.bookmarks(&w.pages);
        let small = match &self.thumbnails {
            Thumbnails::None => Vec::new(),
            Thumbnails::Given(p) => p.iter().map(small).collect::<Option<_>>().ok_or(Error::Syntax("empty picture"))?,
            Thumbnails::Drawn(size) => draw(&Document::from_bytes(join(&w.parts, &[])?)?, *size, &self.leaves),
        };
        if small.len() != self.leaves.len() {
            if !small.is_empty() {
                return Err(Error::Syntax("not as many thumbnails as pages"));
            }
        } else {
            // Before the pages they are of, so that they come first when the
            // document is loaded, but not all before the first page.
            let mut parts = Vec::new();
            let mut page = 0;
            for p in w.parts.drain(..) {
                if p.kind == Kind::Page {
                    if page % 16 == 0 {
                        let mut data = Vec::new();
                        small[page..].iter().take(16).for_each(|t| put(&mut data, b"TH44", t));
                        let mut id = format!("t{:04}.thumb", page + 1);
                        while !w.names.insert(id.clone()) {
                            id.insert(0, 't');
                        }
                        parts.push(Part { id, kind: Kind::Thumbnails, data });
                    }
                    page += 1;
                }
                parts.push(p);
            }
            w.parts = parts;
        }
        if let ([p], None) = (&w.parts[..], &nav) {
            let mut out = b"AT&T".to_vec();
            put(&mut out, b"FORM", &[b"DJVU", &p.data[..]].concat());
            return Ok(out);
        }
        join(&w.parts, nav.as_deref().unwrap_or(&[]))
    }

    fn bookmarks(&self, pages: &[String]) -> Option<Vec<u8>> {
        let all = &self.outline[..self.outline.len().min(0xFFFF)];
        if all.is_empty() {
            return None;
        }
        let mut out = (all.len() as u16).to_be_bytes().to_vec();
        for (i, b) in all.iter().enumerate() {
            let below = all[i + 1..].iter().take_while(|c| c.level > b.level);
            out.push(below.filter(|c| c.level == b.level + 1).count().min(255) as u8);
            let url = b.page.and_then(|p| pages.get(p)).map_or(b.url.clone(), |p| format!("#{p}"));
            for s in [&b.title, &url] {
                out.extend((s.len() as u32).to_be_bytes().into_iter().skip(1));
                out.extend(s.as_bytes());
            }
        }
        Some(zp::pack(&out))
    }
}

fn small(p: &Pixels) -> Option<Vec<u8>> {
    Some(iw44::encode(p, &[90])?.swap_remove(0))
}

fn draw(d: &Document, size: u32, leaves: &[Leaf]) -> Vec<Vec<u8>> {
    use rayon::prelude::*;
    // Few at once: pages are large.
    let pages: Vec<usize> = (0..d.page_count()).collect();
    let one = |&i: &usize| {
        // Those that are there already, if the page is as it was.
        if let Leaf::Copy { doc, page, turns: 0, .. } = &leaves[i] {
            if let Some(t) = doc.thumbnail_data(*page) {
                return Some(t.bytes().to_vec());
            }
        }
        let p = d.page(i)?;
        let (w, h) = if p.info.turns % 2 == 1 { (p.info.h, p.info.w) } else { (p.info.w, p.info.h) };
        let k = size as f64 / w.max(h) as f64;
        let of = |n: u32| ((n as f64 * k).round() as u32).max(1);
        let (w, h) = (of(w), of(h));
        let rgb: Vec<u8> = p.draw((w, h), [0, 0, w, h], 0).into_iter().flat_map(|c| [(c >> 16) as u8, (c >> 8) as u8, c as u8]).collect();
        small(&Pixels::from_top(w as usize, h as usize, &rgb))
    };
    let blank = small(&Pixels { w: 8, h: 8, px: vec![255; 192] }).unwrap_or_default();
    pages.chunks(8).flat_map(|c| c.par_iter().map(|i| one(i).unwrap_or_else(|| blank.clone())).collect::<Vec<_>>()).collect()
}

fn join(parts: &[Part], nav: &[u8]) -> Result<Vec<u8>> {
    let n = parts.len();
    let count = u16::try_from(n).map_err(|_| Error::Unsupported("this many pages in DjVu".into()))?;
    let forms: Vec<Vec<u8>> = parts
        .iter()
        .map(|p| {
            let kind: &Tag = match p.kind {
                Kind::Page => b"DJVU",
                Kind::Shared => b"DJVI",
                Kind::Thumbnails => b"THUM",
            };
            let mut f = Vec::with_capacity(p.data.len() + 13);
            put(&mut f, b"FORM", &[&kind[..], &p.data].concat());
            f
        })
        .collect();
    let mut about = Vec::new();
    forms.iter().for_each(|f| about.extend((f.len().min(0xFF_FFFF) as u32).to_be_bytes().into_iter().skip(1)));
    about.extend(parts.iter().map(|p| match p.kind {
        Kind::Page => 1u8,
        Kind::Shared => 0,
        Kind::Thumbnails => 2,
    }));
    for p in parts {
        about.extend(p.id.as_bytes());
        about.push(0);
    }
    let about = zp::pack(&about);
    let mut dir = vec![0x81];
    dir.extend(count.to_be_bytes());
    // Counted from the beginning of the file.
    let mut nav_chunk = Vec::new();
    if !nav.is_empty() {
        put(&mut nav_chunk, b"NAVM", nav);
    }
    let len = 3 + 4 * n + about.len();
    let mut at = 16 + 8 + len + len % 2 + nav_chunk.len();
    for f in &forms {
        dir.extend(u32::try_from(at).map_err(|_| Error::Unsupported("DjVu files this large".into()))?.to_be_bytes());
        at += f.len();
    }
    u32::try_from(at).map_err(|_| Error::Unsupported("DjVu files this large".into()))?;
    dir.extend(about);
    let mut out = Vec::with_capacity(at);
    out.extend(b"AT&TFORM");
    out.extend((at as u32 - 12).to_be_bytes());
    out.extend(b"DJVM");
    put(&mut out, b"DIRM", &dir);
    out.extend(nav_chunk);
    forms.iter().for_each(|f| out.extend(f));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn sample() -> Arc<Document> {
        Arc::new(Document::from_bytes(include_bytes!("../../tests/data/sample.djvu").to_vec()).expect("opens"))
    }

    fn draw(d: &Document, page: usize, turns: u32) -> Vec<u32> {
        let p = d.page(page).expect("page");
        let (w, h) = if (p.info.turns + turns) % 2 == 1 { (165, 117) } else { (117, 165) };
        let (w, h) = if p.info.w > p.info.h { (h, w) } else { (w, h) };
        p.draw((w, h), [0, 0, w, h], turns)
    }

    fn copy(doc: &Arc<Document>, page: usize, turns: u32) -> Leaf {
        Leaf::Copy { doc: doc.clone(), page, turns, notes: String::new() }
    }

    #[test]
    fn pages_can_be_moved_turned_and_left_out() {
        let d = sample();
        let mut b = Book { leaves: vec![copy(&d, 1, 0), copy(&d, 2, 1), copy(&d, 1, 2), copy(&d, 4, 0)], thumbnails: Thumbnails::Drawn(64), ..Default::default() };
        b.keep_outline(&d);
        let n = Document::from_bytes(b.write().expect("written")).expect("opens");
        assert_eq!(n.page_count(), 4);
        for (new, old, turns) in [(0, 1, 0), (1, 2, 1), (2, 1, 2), (3, 4, 0)] {
            assert!(draw(&n, new, 0) == draw(&d, old, turns), "page {new}");
            assert_eq!(n.text(new).expect("text").0, d.text(old).expect("text").0);
            assert!(n.thumbnail(new).is_some());
        }
        // Links go where they went, or nowhere if that is gone.
        let (was, is) = (d.notes(1), n.notes(0));
        assert_eq!(n.target(&is.areas[0].url, Some(0)), Some(1));
        assert_eq!(n.target(&is.areas[1].url, Some(0)), Some(1));
        assert_eq!((is.areas[2].url.as_str(), &is.areas[3].url), ("", &was.areas[3].url));
        assert_eq!(n.target(&n.notes(1).areas[0].url, Some(1)), Some(2));
        // Their places turn with the page.
        let (Shape::Rect(a), Shape::Rect(b)) = (&was.areas[0].shape, &n.notes(2).areas[0].shape) else { panic!("rects") };
        assert_eq!([1167 - a[2], 1650 - a[3], 1167 - a[0], 1650 - a[1]], *b);
        assert_eq!(n.notes(2).areas.len(), was.areas.len());
        let marks: Vec<_> = n.outline().into_iter().map(|b| (b.title, b.level, b.page)).collect();
        let want = [("What is seen", 0, None), ("Links and marks", 1, Some(0)), ("What is not", 0, Some(1)), ("A page on its side", 1, Some(1)), ("Bit by bit", 1, Some(3)), ("About DjVu (web)", 0, None)];
        assert_eq!(marks, want.map(|(t, l, p)| (t.to_string(), l, p)));
    }

    /// What pages share comes along once, and documents can be mixed.
    #[test]
    fn documents_are_combined() {
        let one = Arc::new(Document::from_bytes(include_bytes!("../../tests/data/nested.djvu").to_vec()).expect("opens"));
        let d = sample();
        let mut new = NewPage::new(100, 60, 100);
        new.mask = Some(Bits::draw(100, 60, |x, y| x > 10 && x < 40 && y > 5 && y < 9));
        new.ink = Ink::Plain([200, 0, 0]);
        let b = Book { leaves: vec![copy(&one, 0, 0), copy(&d, 0, 0), copy(&one, 0, 0), Leaf::New(Box::new(new))], ..Default::default() };
        let n = Document::from_bytes(b.write().expect("written")).expect("opens");
        assert_eq!(n.files.iter().filter(|f| f.kind == Kind::Shared).count(), one.files.iter().filter(|f| f.kind == Kind::Shared).count());
        for p in [0, 2] {
            assert!(n.page(p).expect("page").draw((20, 12), [0, 0, 20, 12], 0) == one.page(0).expect("page").draw((20, 12), [0, 0, 20, 12], 0));
        }
        let px = n.page(3).expect("page").draw((100, 60), [0, 0, 100, 60], 0);
        assert_eq!((px[7 * 100 + 20], px[30 * 100 + 20]), (0xC80000, 0xFFFFFF));
    }

    /// All of the sample is needed: see examples/djvu_sample.rs.
    #[test]
    fn the_sample_is_seen_as_it_should() {
        let d = sample();
        let p = d.page(0).expect("page");
        let (w, h) = (583, 825);
        let mean = |show: Show, [x, y, w2, h2]: [u32; 4]| {
            let px = p.draw_some((w, h), [x, y, w2, h2], 0, show);
            [16, 8, 0].map(|s| px.iter().map(|c| (c >> s & 255) as f64).sum::<f64>() / px.len() as f64)
        };
        // Two squares, light and dark pixels in turn and a grey one.
        let (a, b) = (mean(Show::ALL, [180, 240, 90, 90]), mean(Show::ALL, [310, 240, 90, 90]));
        assert!((0..3).all(|k| (a[k] - b[k]).abs() < 8.0), "{a:?} {b:?}");
        // The message is only on the paper.
        let message = [110, 545, 300, 60];
        assert!(mean(Show::ALL, message)[0] < 160.0);
        assert!(mean(Show::PAPER, message)[0] > 225.0 && mean(Show::PAPER, message)[1] < 230.0);
        assert!(mean(Show::BLACK, message)[0] < 1.0);
        assert!(mean(Show::INK, [10, 780, 50, 40]) == [255.0; 3]);
        for i in 0..5 {
            let (w, h, px) = d.thumbnail(i).expect("thumbnail");
            let c = px[(h - 12) * w + 2];
            assert_eq!((w, h), (136, 192));
            assert!(c >> 16 > 220 && (90..150).contains(&(c >> 8 & 255)) && c & 255 < 50, "{c:06x}");
        }
        let n = d.notes(1);
        assert_eq!((n.background, n.zoom, n.align, n.areas.len()), (Some([0x20, 0x30, 0x4A]), Some(Zoom::Page), Some((0, -1)), 8));
        // On the frame that is drawn on the page as it is shown.
        let link = d.notes(2).areas[0].shape.bounds();
        let p = d.page(2).expect("page");
        let px = p.draw((1167, 1650), [0, 0, 1167, 1650], 0);
        let dark = |x: i32, y: i32| px[(1649 - y) as usize * 1167 + x as usize] >> 16 < 120;
        let (x, y) = ((link[0] + link[2]) / 2, (link[1] + link[3]) / 2);
        assert!(dark(link[0], y) && dark(link[2] - 1, y) && dark(x, link[1]) && dark(x, link[3] - 1));
        assert!(!dark(link[0] - 6, y) && !dark(x, link[3] + 6));
        assert!(d.has_layers() && !d.is_partial());
        assert_eq!(d.outline()[7].url, "https://en.wikipedia.org/wiki/DjVu");
    }

    #[test]
    fn pages_without_a_directory() {
        let d = Document::from_bytes(include_bytes!("../../tests/data/no_directory.djvu").to_vec()).expect("opens");
        assert_eq!(d.page_count(), 2);
        assert!(d.text(1).expect("text").0.starts_with("Page 2 of 2"));
        assert!(d.page(1).is_some() && !d.is_partial());
    }

    /// As much as has been downloaded can be read.
    #[test]
    fn the_beginning_of_a_document() {
        let all = include_bytes!("../../tests/data/sample.djvu");
        let mut before = 0;
        let mut blurred = None;
        for len in (400..all.len()).step_by(1777).chain([all.len()]) {
            let d = Document::from_bytes(all[..len].to_vec()).expect("opens");
            assert_eq!((d.page_count(), d.is_partial(), d.outline().len()), (5, len < all.len(), 8));
            let whole = (0..5).filter(|&p| d.is_whole(p)).count();
            assert!(whole >= before && (0..whole).all(|p| d.page(p).is_some()));
            before = whole;
            if whole == 4 {
                blurred = d.page(4).map(|p| (len, p.draw((117, 165), [0, 0, 117, 165], 0))).or(blurred);
            }
        }
        assert_eq!(before, 5);
        // The last page is there before it is complete, and nearly right.
        let (len, early) = blurred.expect("seen early");
        let late = draw(&sample(), 4, 0);
        let off = early.iter().zip(&late).map(|(a, b)| (a >> 8 & 255).abs_diff(b >> 8 & 255) as f64).sum::<f64>() / late.len() as f64;
        assert!(len < all.len() && off > 0.0 && off < 5.0, "{off}");
    }

    #[test]
    fn dark_photographs_are_not_ink() {
        let grey = |f: &dyn Fn(usize, usize) -> u8| (0..120 * 90).flat_map(|i| [f(i % 120, i / 120); 3]).collect::<Vec<u8>>();
        let night = grey(&|x, y| (20 + (x + y) / 10) as u8);
        assert!(NewPage::from_picture(120, 90, 100, &night).expect("page").paper.is_some());
        let text = grey(&|x, y| if x % 9 < 4 && y % 7 < 4 { 10 } else if x % 9 == 4 { 130 } else { 250 });
        assert!(NewPage::from_picture(120, 90, 100, &text).expect("page").mask.is_some());
        assert!(NewPage::from_picture(120, 90, 100, &night[1..]).is_err());
    }
}
