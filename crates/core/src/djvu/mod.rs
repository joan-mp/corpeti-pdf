//! DjVu: scanned pages as a black and white mask over two pictures, one for
//! the ink and one for the paper. Written after the public specification of
//! the format (DjVu 3, LizardTech 2005); section numbers are its.

mod from_pdf;
mod iw44;
mod jb2;
mod notes;
mod page;
mod write;
mod zp;

pub use from_pdf::{from_pdf, from_pdf_as, zones};
pub use jb2::Bits;
pub use notes::{Area, Border, Notes, Shape, Show, Zoom};
pub use page::Page;
pub use write::{Book, Ink, Leaf, NewPage, Thumbnails};

use crate::error::{Error, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// The most pixels of a mask, and of a picture, that are not taken for damage.
const MOST_BITS: i64 = 1 << 30;
const MOST_PIXELS: usize = 1 << 27;
/// The most that text, bookmarks and the like may unpack to.
const MOST_BYTES: usize = 64 << 20;

/// Colours, rows from the bottom.
#[derive(Clone)]
pub struct Pixels {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Pixels {
    /// From rows that begin at the top, three bytes a pixel.
    pub fn from_top(w: usize, h: usize, rgb: &[u8]) -> Pixels {
        Pixels { w, h, px: rgb.chunks_exact((3 * w).max(1)).take(h).rev().flatten().copied().collect() }
    }
}

enum Source {
    Map(memmap2::Mmap),
    Bytes(Vec<u8>),
}

impl Source {
    fn bytes(&self) -> &[u8] {
        match self {
            Source::Map(m) => m,
            Source::Bytes(b) => b,
        }
    }
}

/// Part of a file.
#[derive(Clone)]
struct Blob {
    src: Arc<Source>,
    at: Range<usize>,
}

impl Blob {
    fn bytes(&self) -> &[u8] {
        &self.src.bytes()[self.at.clone()]
    }

    fn part(&self, r: Range<usize>) -> Blob {
        Blob { src: self.src.clone(), at: self.at.start + r.start..self.at.start + r.end }
    }
}

type Tag = [u8; 4];

/// The chunks one after the other in `data`: what they are and where.
fn chunks(data: &[u8]) -> impl Iterator<Item = (Tag, Range<usize>)> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let head = data.get(at..at + 8)?;
        let tag = [head[0], head[1], head[2], head[3]];
        let len = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let from = at + 8;
        // One that is cut off is read as far as it goes.
        let to = from.saturating_add(len).min(data.len());
        at = to + (to & 1);
        Some((tag, from..to))
    })
}

/// Whether a chunk goes on after the end of the data it was found in.
fn cut(data: &[u8], r: &Range<usize>) -> bool {
    data[r.start - 4..r.start].iter().fold(0usize, |n, &b| n << 8 | b as usize) > r.len()
}

fn u16_at(d: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u24_at(d: &[u8], at: usize) -> Option<usize> {
    let b = d.get(at..at + 3)?;
    Some((b[0] as usize) << 16 | (b[1] as usize) << 8 | b[2] as usize)
}

/// A part of a document: a page, or what pages share.
struct File {
    id: String,
    name: String,
    title: String,
    kind: Kind,
    /// The chunks in it, after its kind. If None, in a file of its own.
    data: Option<Blob>,
    /// Whether all of it is there, as far as it is in this file.
    whole: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Page,
    Shared,
    Thumbnails,
}

/// What the INFO chunk says (8.3.11).
#[derive(Clone, Copy, Debug)]
pub struct Info {
    /// In pixels, before it is turned.
    pub w: u32,
    pub h: u32,
    pub dpi: u32,
    /// Quarter turns to the left to be made to show it.
    pub turns: u32,
    /// Ten times the gamma of the screen it was made for: 22 for most.
    pub gamma: u8,
}

impl Info {
    fn read(d: &[u8]) -> Option<Info> {
        let (w, h) = (u16_at(d, 0)? as u32, u16_at(d, 2)? as u32);
        let dpi = d.get(6..8).map_or(300, |b| u16::from_le_bytes([b[0], b[1]]) as u32);
        let turns = match d.get(9).map_or(1, |f| f & 7) {
            6 => 1,
            2 => 2,
            5 => 3,
            _ => 0,
        };
        (w > 0 && h > 0).then_some(Info { w, h, dpi: if (25..=6000).contains(&dpi) { dpi } else { 300 }, turns, gamma: d.get(8).copied().unwrap_or(22) })
    }

    /// What values become on a screen of today.
    fn light(&self) -> Option<Box<[f32; 256]>> {
        let g = self.gamma.clamp(3, 50) as f64 / 22.0;
        (self.gamma != 22).then(|| Box::new(std::array::from_fn(|i| (255.0 * (i as f64 / 255.0).powf(g)).round() as f32)))
    }

    /// In points as it is shown.
    pub fn size(&self) -> (f64, f64) {
        let of = |n: u32| n as f64 / self.dpi as f64 * 72.0;
        if self.turns % 2 == 1 { (of(self.h), of(self.w)) } else { (of(self.w), of(self.h)) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub title: String,
    pub level: usize,
    /// Counted from 0.
    pub page: Option<usize>,
    /// The address as it is in the file.
    pub url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ZoneKind {
    Page = 1,
    Column,
    Region,
    Paragraph,
    Line,
    Word,
    Character,
}

/// A piece of the text of a page (8.3.5).
#[derive(Clone, Debug)]
pub struct Zone {
    pub kind: ZoneKind,
    /// Left, bottom, right and top in pixels, from the lower left of the page
    /// before it is turned.
    pub rect: [i32; 4],
    pub text: Range<usize>,
    pub children: Vec<Zone>,
}

type Shapes = Arc<Vec<Arc<Bits>>>;
type Later<T> = Arc<OnceLock<Option<T>>>;

pub struct Document {
    files: Vec<File>,
    /// Which of the files are pages.
    pages: Vec<usize>,
    /// The document goes on after the end of the file.
    cut: bool,
    /// For each page, the file with its thumbnail and which one it is there.
    thumbnails: OnceLock<Vec<Option<(usize, usize)>>>,
    by_id: HashMap<String, usize>,
    /// Where the other files are.
    dir: Option<PathBuf>,
    outline: Option<Blob>,
    /// Shapes that pages share, by the file they are in and where.
    shapes: Mutex<HashMap<(usize, usize), Later<Shapes>>>,
    /// Pages decoded lately, the last one first.
    recent: Mutex<Vec<(usize, Later<Arc<Page>>)>>,
    /// Those of them that were decoded before all of them was there.
    partly: Mutex<Vec<usize>>,
}

/// How many bytes of decoded pages are kept, and how many pages at least.
const RECENT: usize = 64 << 20;
const RECENT_PAGES: usize = 2;

impl Document {
    pub fn open(path: impl AsRef<Path>) -> Result<Document> {
        let path = path.as_ref();
        Self::read(map(path)?, path.parent().map(Path::to_path_buf))
    }

    /// The same with the file in memory, not looked at in its place: it may
    /// still be changing.
    pub fn open_copy(path: impl AsRef<Path>) -> Result<Document> {
        let path = path.as_ref();
        Self::read(Source::Bytes(std::fs::read(path)?), path.parent().map(Path::to_path_buf))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Document> {
        Self::read(Source::Bytes(data), None)
    }

    fn read(src: Source, dir: Option<PathBuf>) -> Result<Document> {
        let (kind, all, cut_off) = form(src).ok_or(Error::Syntax("not a DjVu file"))?;
        let mut d = Document {
            files: Vec::new(),
            pages: Vec::new(),
            cut: cut_off,
            thumbnails: OnceLock::new(),
            by_id: HashMap::new(),
            dir,
            outline: None,
            shapes: Default::default(),
            recent: Default::default(),
            partly: Default::default(),
        };
        match &kind {
            b"DJVU" | b"PM44" | b"BM44" => d.files.push(File { id: String::new(), name: String::new(), title: String::new(), kind: Kind::Page, data: Some(all), whole: !cut_off }),
            b"DJVM" => {
                let inner = all.bytes();
                for (tag, r) in chunks(inner) {
                    match &tag {
                        b"DIRM" if !cut(inner, &r) => d.files = directory(&all, r).unwrap_or_default(),
                        b"NAVM" => d.outline = Some(all.part(r)),
                        b"FORM" => break,
                        _ => {}
                    }
                }
                if !d.files.iter().any(|f| f.kind == Kind::Page) {
                    // None, or one of a kind that is not used any more: the
                    // pages are there one after the other.
                    d.files = in_a_row(&all);
                }
            }
            _ => return Err(Error::Unsupported("this kind of DjVu file".into())),
        }
        d.pages = (0..d.files.len()).filter(|&i| d.files[i].kind == Kind::Page).collect();
        // The first of those with the same name counts.
        for (i, f) in d.files.iter().enumerate().rev() {
            d.by_id.insert(f.id.clone(), i);
        }
        if d.pages.is_empty() {
            return Err(Error::Missing("pages"));
        }
        Ok(d)
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// What is in a file.
    fn load(&self, file: usize) -> Option<(Blob, bool)> {
        let f = self.files.get(file)?;
        if let Some(d) = &f.data {
            return Some((d.clone(), f.whole));
        }
        let (_, data, cut) = form(map(&self.dir.as_ref()?.join(f.beside()?)).ok()?)?;
        Some((data, !cut))
    }

    /// The names of the files next to this one that are part of it.
    pub fn others(&self) -> Vec<String> {
        self.files.iter().filter(|f| f.data.is_none()).filter_map(|f| f.beside().map(str::to_string)).collect()
    }

    /// The file an INCL chunk is for.
    fn included(&self, data: &[u8]) -> Option<usize> {
        let id = String::from_utf8_lossy(data).trim_matches(['\0', '\n', '\r', ' ']).to_string();
        self.by_id.get(&id).copied().or_else(|| {
            // Without a directory they have no names.
            let mut all = (0..self.files.len()).filter(|&i| self.files[i].kind == Kind::Shared && self.files[i].id.is_empty());
            all.next().filter(|_| all.next().is_none())
        })
    }

    /// Whether some of the document is not there yet, as while it is still
    /// being downloaded.
    pub fn is_partial(&self) -> bool {
        self.cut || (0..self.files.len()).any(|i| !self.load(i).is_some_and(|f| f.1))
    }

    /// Whether all is there of what a page needs.
    pub fn is_whole(&self, page: usize) -> bool {
        let Some(&file) = self.pages.get(page) else { return false };
        let mut todo = vec![file];
        let mut at = 0;
        while let Some(&i) = todo.get(at) {
            at += 1;
            let Some((data, true)) = self.load(i) else { return false };
            for (_, r) in chunks(data.bytes()).filter(|c| &c.0 == b"INCL") {
                todo.extend(self.included(&data.bytes()[r]).filter(|i| !todo.contains(i)));
            }
        }
        true
    }

    /// Take over what an earlier look at the same document has decoded.
    pub fn keep_from(&self, old: &Document) {
        let mut mine = self.recent.lock();
        let partly = old.partly.lock().clone();
        for (page, slot) in old.recent.lock().iter().filter(|r| r.1.get().is_some() && !partly.contains(&r.0)) {
            if !mine.iter().any(|r| r.0 == *page) && self.pages.get(*page) == old.pages.get(*page) {
                mine.push((*page, slot.clone()));
            }
        }
    }

    /// The chunks of a file, those it includes in their place. Each file only
    /// once, or a small one could ask for a lot.
    fn collect(&self, file: usize, seen: &mut Vec<usize>, out: &mut Vec<(usize, Tag, Blob)>) -> Option<()> {
        seen.push(file);
        let data = self.load(file)?.0;
        for (tag, r) in chunks(data.bytes()) {
            let part = data.part(r);
            if &tag == b"INCL" {
                if let Some(i) = self.included(part.bytes()).filter(|i| seen.len() < 64 && !seen.contains(i)) {
                    let _ = self.collect(i, seen, out);
                }
            } else {
                out.push((file, tag, part));
            }
        }
        Some(())
    }

    fn page_chunks(&self, page: usize) -> Option<Vec<(usize, Tag, Blob)>> {
        let mut out = Vec::new();
        self.collect(*self.pages.get(page)?, &mut Vec::new(), &mut out)?;
        Some(out)
    }

    pub fn info(&self, page: usize) -> Option<Info> {
        let f = &self.files[*self.pages.get(page)?];
        // It comes first: no need to look for the rest.
        if let Some(d) = &f.data {
            if let Some((_, r)) = chunks(d.bytes()).next().filter(|c| &c.0 == b"INFO") {
                return Info::read(&d.bytes()[r]);
            }
        }
        info_of(&self.page_chunks(page)?)
    }

    /// A page decoded, or None if there is nothing to show of it.
    pub fn page(&self, page: usize) -> Option<Arc<Page>> {
        let slot = {
            let mut recent = self.recent.lock();
            let slot = match recent.iter().position(|r| r.0 == page) {
                Some(i) => recent.remove(i).1,
                None => Later::default(),
            };
            recent.insert(0, (page, slot.clone()));
            let mut size = 0;
            let mut n = 0;
            recent.retain(|r| {
                n += 1;
                size += r.1.get().and_then(|p| p.as_ref()).map_or(0, |p| p.size());
                n <= RECENT_PAGES || size <= RECENT
            });
            slot
        };
        // Others wait here for the one who decodes it, which therefore must
        // not wait for rayon: that could give it one of the others to do.
        slot.get_or_init(|| {
            // Asked first: files of their own may arrive at any time.
            if !self.is_whole(page) {
                self.partly.lock().push(page);
            }
            let all = self.page_chunks(page)?;
            let info = info_of(&all)?;
            let shared: Vec<_> = all.iter().filter(|c| &c.1 == b"Djbz").collect();
            Page::read(info, &all, self.shared_shapes(&shared)).map(Arc::new)
        })
        .clone()
    }

    /// The shapes in the last of these. It may build on those before it.
    fn shared_shapes(&self, all: &[&(usize, Tag, Blob)]) -> Option<Shapes> {
        let ((file, _, data), before) = all.split_last()?;
        let slot = self.shapes.lock().entry((*file, data.at.start)).or_default().clone();
        slot.get_or_init(|| {
            let before = if jb2::builds_on_others(data.bytes()) { self.shared_shapes(before) } else { None };
            Some(Arc::new(jb2::decode(data.bytes(), before.as_ref().map(|s| &s[..]), true)?.shapes))
        })
        .clone()
    }

    /// The text of a page and how it is laid out.
    pub fn text(&self, page: usize) -> Option<(String, Zone)> {
        let all = self.page_chunks(page)?;
        let (_, tag, data) = all.iter().find(|c| matches!(&c.1, b"TXTa" | b"TXTz"))?;
        let unpacked;
        let d = if tag == b"TXTz" {
            unpacked = zp::unpack(data.bytes(), MOST_BYTES);
            &unpacked[..]
        } else {
            data.bytes()
        };
        let len = u24_at(d, 0)?;
        let raw = d.get(3..3 + len)?;
        let mut at = 3 + len + 1;
        let root = zone(d, &mut at, None, None, 0)?;
        match std::str::from_utf8(raw) {
            Ok(s) => Some((s.to_string(), root)),
            // Zones count bytes: each bad one gets one in its place.
            Err(_) => {
                let mut good = String::with_capacity(len);
                for part in raw.utf8_chunks() {
                    good.push_str(part.valid());
                    part.invalid().iter().for_each(|_| good.push('?'));
                }
                Some((good, root))
            }
        }
    }

    /// The text of the annotations of a page.
    fn notes_text(&self, page: usize) -> Option<String> {
        let mut out = String::new();
        for (_, tag, data) in self.page_chunks(page)? {
            match &tag {
                b"ANTa" => out += &String::from_utf8_lossy(data.bytes()),
                b"ANTz" => out += &String::from_utf8_lossy(&zp::unpack(data.bytes(), MOST_BYTES)),
                _ => {}
            }
        }
        Some(out)
    }

    /// Links and marks of a page.
    pub fn notes(&self, page: usize) -> Notes {
        self.notes_text(page).map_or(Notes::default(), |t| Notes::read(&t))
    }

    /// Whether pages have both something on them and something under it.
    pub fn has_layers(&self) -> bool {
        (0..self.page_count().min(12)).any(|p| {
            let all = self.page_chunks(p).unwrap_or_default();
            let has = |tags: &[&Tag]| all.iter().any(|c| tags.contains(&&c.1));
            has(&[b"Sjbz", b"Smmr"]) && has(&[b"BG44", b"BGjp", b"FG44", b"FGjp", b"FGbz"])
        })
    }

    /// The small picture of a page that comes with the document, as it is
    /// shown: width, height and rows from the top as 0x00RRGGBB.
    pub fn thumbnail(&self, page: usize) -> Option<(usize, usize, Vec<u32>)> {
        let data = self.thumbnail_data(page)?;
        let p = iw44::Wavelets::new(data.bytes()).filter(|w| w.count() <= 1 << 22)?.pixels();
        let rows = p.px.chunks_exact(3 * p.w).rev().flatten().copied().collect::<Vec<u8>>();
        Some((p.w, p.h, rows.as_chunks::<3>().0.iter().map(|c| u32::from_be_bytes([0, c[0], c[1], c[2]])).collect()))
    }

    fn thumbnail_data(&self, page: usize) -> Option<Blob> {
        let all = self.thumbnails.get_or_init(|| {
            let mut out = Vec::new();
            // Those of the pages that come next.
            let mut next = std::collections::VecDeque::new();
            for (i, f) in self.files.iter().enumerate() {
                match f.kind {
                    Kind::Page => out.push(next.pop_front()),
                    Kind::Thumbnails => {
                        let n = self.load(i).map_or(0, |(d, _)| chunks(d.bytes()).filter(|c| &c.0 == b"TH44").count());
                        next = (0..n).map(|n| (i, n)).collect();
                    }
                    Kind::Shared => {}
                }
            }
            out
        });
        let (file, n) = (*all.get(page)?)?;
        let data = self.load(file)?.0;
        let (_, r) = chunks(data.bytes()).filter(|c| &c.0 == b"TH44").nth(n)?;
        (!cut(data.bytes(), &r)).then(|| data.part(r))
    }

    pub fn outline(&self) -> Vec<Bookmark> {
        let Some(data) = &self.outline else { return Vec::new() };
        let d = zp::unpack(data.bytes(), MOST_BYTES);
        let mut out = Vec::new();
        let mut at = 2;
        // How many are still to come on each level.
        let mut open: Vec<usize> = Vec::new();
        for _ in 0..u16_at(&d, 0).unwrap_or(0) {
            while open.last() == Some(&0) {
                open.pop();
            }
            if let Some(n) = open.last_mut() {
                *n -= 1;
            }
            let Some(&children) = d.get(at) else { break };
            at += 1;
            let mut string = || {
                let len = u24_at(&d, at)?;
                let s = d.get(at + 3..at + 3 + len)?;
                at += 3 + len;
                Some(String::from_utf8_lossy(s).into_owned())
            };
            let (Some(title), Some(url)) = (string(), string()) else { break };
            out.push(Bookmark { title: title.split_whitespace().collect::<Vec<_>>().join(" "), level: open.len(), page: self.target(&url, None), url });
            open.push(children as usize);
        }
        out
    }

    /// The page an address within the document is for: a name or a number.
    /// `from`: the page it is on, for those like `#+1`.
    pub fn target(&self, url: &str, from: Option<usize>) -> Option<usize> {
        let to = url.trim().strip_prefix('#')?;
        let named = |f: &File| f.id == to || f.name == to || f.title == to;
        self.pages.iter().position(|&i| !to.is_empty() && named(&self.files[i])).or_else(|| {
            let far = to.strip_prefix('+').or(to.strip_prefix('-').and(Some(to)))?.parse::<isize>().ok()?;
            from?.checked_add_signed(far).filter(|&p| p < self.pages.len())
        }).or_else(|| to.parse::<usize>().ok()?.checked_sub(1).filter(|&p| p < self.pages.len()))
    }
}

fn info_of(all: &[(usize, Tag, Blob)]) -> Option<Info> {
    if let Some(c) = all.iter().find(|c| &c.1 == b"INFO") {
        return Info::read(c.2.bytes());
    }
    // A picture on its own.
    let d = all.iter().find(|c| matches!(&c.1, b"PM44" | b"BM44"))?.2.bytes();
    let (w, h) = (u16_at(d, 4)? as u32, u16_at(d, 6)? as u32);
    (w > 0 && h > 0).then_some(Info { w, h, dpi: 100, turns: 0, gamma: 22 })
}

fn map(path: &Path) -> std::io::Result<Source> {
    let f = std::fs::File::open(path)?;
    if f.metadata()?.len() == 0 {
        return Ok(Source::Bytes(Vec::new()));
    }
    // SAFETY: only read. If the file changes meanwhile, what is read may be
    // garbage, which is expected of any file.
    Ok(Source::Map(unsafe { memmap2::Mmap::map(&f)? }))
}

/// The kind of the one chunk a file consists of, the chunks in it, and whether
/// they should go on.
fn form(src: Source) -> Option<(Tag, Blob, bool)> {
    let data = src.bytes();
    let skip = if data.starts_with(b"AT&T") { 4 } else { 0 };
    let (tag, r) = chunks(&data[skip..]).next()?;
    let kind = data[skip..].get(r.start..r.start + 4).filter(|_| &tag == b"FORM" && r.len() >= 4)?.try_into().ok()?;
    let cut = cut(&data[skip..], &r);
    let at = skip + r.start + 4..skip + r.end;
    Some((kind, Blob { src: Arc::new(src), at }, cut))
}

/// The files of a document without a directory: what they are says what for.
fn in_a_row(all: &Blob) -> Vec<File> {
    let d = all.bytes();
    let forms = chunks(d).filter(|(tag, r)| tag == b"FORM" && r.len() >= 4);
    forms
        .filter_map(|(_, r)| {
            let kind = match &d[r.start..r.start + 4] {
                b"DJVU" | b"PM44" | b"BM44" => Kind::Page,
                b"DJVI" => Kind::Shared,
                b"THUM" => Kind::Thumbnails,
                _ => return None,
            };
            let whole = !cut(d, &r);
            Some(File { id: String::new(), name: String::new(), title: String::new(), kind, data: Some(all.part(r.start + 4..r.end)), whole })
        })
        .collect()
}

impl File {
    /// Its name next to the document. Only there, whatever the name says.
    fn beside(&self) -> Option<&str> {
        let name = if self.name.is_empty() { &self.id } else { &self.name };
        let plain = !name.is_empty() && !name.contains(['/', '\\', ':', '\0']) && name != "." && name != "..";
        plain.then_some(name)
    }
}

/// The files a document consists of (8.3.2). `all`: what comes after "DJVM".
fn directory(all: &Blob, r: Range<usize>) -> Option<Vec<File>> {
    let d = &all.bytes()[r];
    let bundled = d.first()? & 0x80 != 0;
    let n = u16_at(d, 1)?;
    let names = 3 + if bundled { 4 * n } else { 0 };
    let u = zp::unpack(d.get(names..)?, MOST_BYTES);
    let mut strings = u.get(4 * n..)?.split(|&b| b == 0).map(|s| String::from_utf8_lossy(s).into_owned());
    let whole = all.src.bytes();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let flags = u[3 * n + i];
        let id = strings.next()?;
        let name = if flags & 0x80 != 0 { strings.next()? } else { String::new() };
        let title = if flags & 0x40 != 0 { strings.next()? } else { String::new() };
        let data = bundled.then(|| {
            // Counted from the beginning of the file.
            let at = u32::from_be_bytes(d[3 + 4 * i..][..4].try_into().ok()?) as usize;
            let (tag, r) = chunks(whole.get(at..)?).next()?;
            let good = !cut(&whole[at..], &r);
            (&tag == b"FORM" && r.len() >= 4).then(|| (Blob { src: all.src.clone(), at: at + r.start + 4..at + r.end }, good))
        });
        // One that is not where it should be is a page with nothing on it.
        let (data, whole) = data.map_or((None, false), |b| b.map_or((Some(all.part(0..0)), false), |(d, w)| (Some(d), w)));
        let kind = match flags & 0x3F {
            1 => Kind::Page,
            2 => Kind::Thumbnails,
            _ => Kind::Shared,
        };
        out.push(File { id, name, title, kind, data, whole });
    }
    Some(out)
}

fn zone(d: &[u8], at: &mut usize, parent: Option<&Zone>, before: Option<&Zone>, depth: usize) -> Option<Zone> {
    let b = d.get(*at..*at + 17)?;
    *at += 17;
    let kind = match b[0] {
        1 => ZoneKind::Page,
        2 => ZoneKind::Column,
        3 => ZoneKind::Region,
        4 => ZoneKind::Paragraph,
        5 => ZoneKind::Line,
        6 => ZoneKind::Word,
        7 => ZoneKind::Character,
        _ => return None,
    };
    let n = |i: usize| u16::from_be_bytes([b[i], b[i + 1]]) as i32 - 0x8000;
    let (mut x, mut y, w, h) = (n(1), n(3), n(5), n(7));
    let mut start = n(9) as i64;
    let (len, count) = (u24_at(b, 11)?, u24_at(b, 14)?);
    if let Some(z) = before {
        if matches!(kind, ZoneKind::Page | ZoneKind::Paragraph | ZoneKind::Line) {
            // Down from the lower left corner.
            (x, y) = (x.saturating_add(z.rect[0]), z.rect[1].saturating_sub(y + h));
        } else {
            // From the lower right corner.
            (x, y) = (x.saturating_add(z.rect[2]), y.saturating_add(z.rect[1]));
        }
        start += z.text.end as i64;
    } else if let Some(z) = parent {
        (x, y) = (x.saturating_add(z.rect[0]), z.rect[3].saturating_sub(y + h));
        start += z.text.start as i64;
    }
    let start = start.max(0) as usize;
    let mut z = Zone { kind, rect: [x, y, x.saturating_add(w), y.saturating_add(h)], text: start..start + len, children: Vec::new() };
    if depth < 16 {
        for _ in 0..count {
            let Some(c) = zone(d, at, Some(&z), z.children.last(), depth + 1) else { break };
            z.children.push(c);
        }
    }
    Some(z)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made for this with DjVuLibre's tools: a mask with pictures for the ink
    /// and the paper, the same turned, shapes with colours, and a photograph.
    static SMALL: &[u8] = include_bytes!("../../tests/data/small.djvu");

    fn small() -> Document {
        Document::from_bytes(SMALL.to_vec()).expect("opens")
    }

    fn whole(p: &Page) -> (u32, u32) {
        if p.info.turns % 2 == 1 { (p.info.h, p.info.w) } else { (p.info.w, p.info.h) }
    }

    #[test]
    fn draws_the_same_pixels_as_djvulibre() {
        let d = small();
        let want = [
            (200, 140, 0x0f47deee24ab5144),
            (140, 200, 0x1209c16154de03da),
            (200, 140, 0xfbb6b4ab475f410d),
            (131, 37, 0xd78155e064a79876),
        ];
        assert_eq!(d.page_count(), want.len());
        for (i, &(w, h, hash)) in want.iter().enumerate() {
            let p = d.page(i).expect("page");
            assert_eq!(whole(&p), (w, h));
            let bytes = p.draw((w, h), [0, 0, w, h], 0).into_iter().flat_map(|c| c.to_be_bytes().into_iter().skip(1));
            let got = bytes.fold(0xcbf29ce484222325u64, |x, b| (x ^ b as u64).wrapping_mul(0x100000001b3));
            assert_eq!(got, hash, "page {}", i + 1);
        }
    }

    /// Tiles have to fit together at any size and however the page is turned.
    #[test]
    fn parts_are_as_in_the_whole() {
        let d = small();
        for i in 0..d.page_count() {
            let p = d.page(i).expect("page");
            for turns in 0..4 {
                for scale in [0.37, 1.0, 2.6] {
                    let (w, h) = whole(&p);
                    let (w, h) = if turns % 2 == 1 { (h, w) } else { (w, h) };
                    let full = ((w as f64 * scale) as u32, (h as f64 * scale) as u32);
                    let all = p.draw(full, [0, 0, full.0, full.1], turns);
                    let [x, y, w, h] = [full.0 / 3, full.1 / 4, full.0 / 2, full.1 / 2];
                    let part = p.draw(full, [x, y, w, h], turns);
                    for (k, &got) in part.iter().enumerate() {
                        let (cx, cy) = (x as usize + k % w as usize, y as usize + k / w as usize);
                        let want = all[cy * full.0 as usize + cx];
                        let near = (0..3).all(|c| (got >> (8 * c) & 255).abs_diff(want >> (8 * c) & 255) <= 1);
                        assert!(near, "page {i} turns {turns} scale {scale} at {cx},{cy}: {got:06x} {want:06x}");
                    }
                }
            }
        }
    }

    #[test]
    fn turning_is_to_the_left() {
        let d = small();
        let p = d.page(0).expect("page");
        let (a, b) = (p.draw((200, 140), [0, 0, 200, 140], 0), p.draw((140, 200), [0, 0, 140, 200], 1));
        for y in 0..140 {
            for x in 0..200 {
                assert_eq!(a[y * 200 + x], b[(199 - x) * 140 + y]);
            }
        }
    }

    #[test]
    fn text_and_bookmarks() {
        let d = small();
        let (text, page) = d.text(1).expect("text");
        let line = &page.children[0];
        let words: Vec<_> = line.children.iter().map(|w| (text[w.text.clone()].trim(), w.rect)).collect();
        assert_eq!(words, [("Corpeti", [10, 95, 100, 125]), ("läuft", [110, 95, 180, 125])]);
        assert_eq!(d.text(0).expect("text").1.children[1].rect, [10, 95, 180, 125]);
        assert!(d.text(3).is_none());
        let b: Vec<_> = d.outline().into_iter().map(|b| (b.title, b.level, b.page)).collect();
        let want = [("One", 0, Some(0)), ("Two turned", 1, Some(1)), ("Deep", 2, Some(2)), ("Four", 0, Some(3))];
        assert_eq!(b, want.map(|(t, l, p)| (t.to_string(), l, p)));
    }

    /// A shape from a dictionary, one from another that builds on it.
    #[test]
    fn dictionaries_build_on_others() {
        let d = Document::from_bytes(include_bytes!("../../tests/data/nested.djvu").to_vec()).expect("opens");
        let px = d.page(0).expect("page").draw((20, 12), [3, 2, 12, 8], 0);
        let rows: Vec<String> = px.chunks(12).map(|r| r.iter().map(|&p| if p == 0 { '#' } else { '.' }).collect()).collect();
        let want = [
            "####........",
            "#..#........",
            "####...#...#",
            "#.......#.#.",
            "#........#..",
            "........#.#.",
            ".......#...#",
            ".......#####",
        ];
        assert_eq!(rows, want);
    }

    /// Files that include each other and themselves, again and again.
    #[test]
    fn including_in_circles_ends() {
        let d = Document::from_bytes(include_bytes!("../../tests/data/loop.djvu").to_vec()).expect("opens");
        assert!(d.page(0).expect("page").draw((20, 12), [0, 0, 20, 12], 0).iter().all(|&p| p == 0xFFFFFF));
    }

    /// Tiles of one page are asked for at once, by threads of rayon as well.
    #[test]
    fn many_can_ask_for_a_page() {
        use rayon::prelude::*;
        for _ in 0..50 {
            let d = small();
            let n: usize = (0..64).into_par_iter().map(|i| d.page(i % 4).expect("page").draw((40, 30), [0, 0, 40, 30], 0).len()).sum();
            assert_eq!(n, 64 * 1200);
        }
    }

    /// Damaged files give less, never a crash.
    #[test]
    fn damage_is_survived() {
        let look = |data: Vec<u8>| {
            let Ok(d) = Document::from_bytes(data) else { return };
            d.outline();
            d.is_partial();
            for i in 0..d.page_count().min(8) {
                d.text(i);
                d.notes(i);
                d.thumbnail(i);
                if let Some(p) = d.page(i) {
                    p.draw((50, 40), [0, 0, 50, 40], 0);
                }
            }
        };
        for cut in (0..SMALL.len()).step_by(97) {
            look(SMALL[..cut].to_vec());
        }
        let mut n = 1u64;
        for i in 0..90 {
            let mut data = if i % 3 == 0 { include_bytes!("../../tests/data/sample.djvu").to_vec() } else { SMALL.to_vec() };
            for _ in 0..3 {
                n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let at = (n >> 33) as usize % data.len();
                data[at] = (n >> 25) as u8;
            }
            look(data);
        }
    }
}
