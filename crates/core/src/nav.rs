//! Ways to move around a document: outline, links and destinations.

use crate::document::Document;
use crate::geom::Rect;
use crate::object::{Dict, ObjRef, Object};
use crate::pages::Page;
use crate::render::text_string;
use crate::hash::HashSet;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A page (from 0) and the point of it to show, in its user space.
    Page { index: usize, x: Option<f64>, y: Option<f64> },
    Uri(String),
}

#[derive(Clone, Debug)]
pub struct OutlineItem {
    pub title: String,
    pub level: usize,
    /// Whether its children are shown at first.
    pub open: bool,
    /// Whether it has any.
    pub parent: bool,
    /// The entry itself, if it has a number.
    pub id: Option<ObjRef>,
    /// The first of them if they are not in the list: see [`below`].
    rest: Option<Object>,
    link: Dict,
}

#[derive(Clone, Debug)]
pub struct Link {
    /// In the page's user space.
    pub rect: Rect,
    link: Dict,
}

const MAX_OUTLINE: usize = 100_000;

/// Outline entries in reading order, but for those that are not shown at
/// first: there may be very many.
pub fn outline(doc: &Document) -> Vec<OutlineItem> {
    let root = doc.catalog().and_then(|c| c.get("Outlines").map(|o| doc.resolve(o)));
    let first = root.as_ref().and_then(|o| o.as_dict()).and_then(|r| r.get("First").cloned());
    first.map_or(Vec::new(), |f| entries(doc, f, 0))
}

/// What is right below an entry, if it was left out of the list.
pub fn below(doc: &Document, item: &OutlineItem) -> Vec<OutlineItem> {
    item.rest.clone().map_or(Vec::new(), |f| entries(doc, f, item.level + 1))
}

fn entries(doc: &Document, first: Object, level: usize) -> Vec<OutlineItem> {
    let mut out = Vec::new();
    let mut seen: HashSet<ObjRef> = HashSet::default();
    // Entries still to visit, the next one last.
    let mut todo: Vec<(Object, usize)> = vec![(first, level)];
    while let Some((o, level)) = todo.pop() {
        let id = o.as_ref();
        if out.len() >= MAX_OUTLINE || o.as_ref().is_some_and(|r| !seen.insert(r)) {
            continue;
        }
        let o = doc.resolve(&o);
        let Some(d) = o.as_dict() else { continue };
        let title = d.get("Title").map(|t| doc.resolve(t)).and_then(|t| t.as_str_bytes().map(text_string)).unwrap_or_default();
        let open = d.get("Count").map(|c| doc.resolve(c)).and_then(|c| c.as_i64()).is_some_and(|c| c > 0);
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let child = d.get("First").cloned();
        todo.extend(d.get("Next").map(|n| (n.clone(), level)));
        todo.extend(child.clone().filter(|_| open).map(|c| (c, level + 1)));
        out.push(OutlineItem { title, level, open, parent: child.is_some(), id, rest: child.filter(|_| !open), link: link_part(d) });
    }
    out
}

/// The page's links, the topmost last.
pub fn links(doc: &Document, page: &Page) -> Vec<Link> {
    let annots = page.dict.get("Annots").map(|a| doc.resolve(a));
    let mut out = Vec::new();
    for a in annots.as_ref().and_then(|a| a.as_array()).unwrap_or(&[]) {
        let a = doc.resolve(a);
        let Some(d) = a.as_dict() else { continue };
        let hidden = d.get("F").map(|f| doc.resolve(f)).and_then(|f| f.as_i64()).unwrap_or(0) & 2 != 0;
        if d.name("Subtype") != Some(b"Link") || hidden {
            continue;
        }
        let rect = d.get("Rect").map(|r| doc.resolve_deep(r)).and_then(|r| r.f64_array());
        if let Some(rect) = rect.and_then(|r| Rect::from_slice(&r)) {
            out.push(Link { rect, link: link_part(d) });
        }
    }
    out
}

fn link_part(d: &Dict) -> Dict {
    let mut l = Dict::new();
    for k in ["Dest", "A"] {
        if let Some(v) = d.get(k) {
            l.insert(k, v.clone());
        }
    }
    l
}

impl OutlineItem {
    pub fn target(&self, doc: &Document) -> Option<Target> {
        target(doc, &self.link)
    }
}

impl Link {
    pub fn target(&self, doc: &Document) -> Option<Target> {
        target(doc, &self.link)
    }

    /// Raw PDF named destination string (e.g. `"figure.1"`, `"cite.vaswani2017"`), if any.
    pub fn dest_name(&self, doc: &Document) -> Option<String> {
        let obj = if let Some(d) = self.link.get("Dest") {
            doc.resolve(d)
        } else {
            let a = doc.resolve(self.link.get("A")?);
            let a = a.as_dict()?;
            if doc.resolve(a.get("S")?).as_name()? != b"GoTo" {
                return None;
            }
            doc.resolve(a.get("D")?)
        };
        let bytes = obj.as_name().or(obj.as_str_bytes())?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn target(doc: &Document, link: &Dict) -> Option<Target> {
    if let Some(d) = link.get("Dest") {
        return dest(doc, d, 0);
    }
    let a = doc.resolve(link.get("A")?);
    let a = a.as_dict()?;
    match doc.resolve(a.get("S")?).as_name()? {
        b"GoTo" => dest(doc, a.get("D")?, 0),
        b"URI" => Some(Target::Uri(String::from_utf8_lossy(doc.resolve(a.get("URI")?).as_str_bytes()?).into_owned())),
        _ => None,
    }
}

fn dest(doc: &Document, d: &Object, depth: u32) -> Option<Target> {
    if depth > 8 {
        return None;
    }
    match doc.resolve(d) {
        Object::Array(a) => {
            let index = match a.first()? {
                Object::Ref(r) => page_index(doc, *r)?,
                o => usize::try_from(o.as_i64()?).ok()?,
            };
            let at = |i: usize| a.get(i).map(|o| doc.resolve(o)).and_then(|o| o.as_f64());
            let (x, y) = match a.get(1).and_then(|o| o.as_name()) {
                Some(b"XYZ") => (at(2), at(3)),
                Some(b"FitH" | b"FitBH") => (None, at(2)),
                Some(b"FitV" | b"FitBV") => (at(2), None),
                Some(b"FitR") => (at(2), at(5)),
                _ => (None, None),
            };
            (index < doc.pages.count()).then_some(Target::Page { index, x, y })
        }
        Object::Dict(d) => dest(doc, d.get("D")?, depth + 1),
        o => {
            let name = o.as_name().or(o.as_str_bytes())?;
            dest(doc, &named(doc, name)?, depth + 1)
        }
    }
}

/// Look a destination up by name.
fn named(doc: &Document, name: &[u8]) -> Option<Object> {
    let cat = doc.catalog()?;
    if let Some(d) = cat.get("Dests").map(|d| doc.resolve(d)) {
        if let Some(v) = d.as_dict().and_then(|d| d.iter().find(|(k, _)| k.as_bytes() == name)) {
            return Some(v.1.clone());
        }
    }
    let names = doc.resolve(cat.get("Names")?);
    let mut todo = vec![names.as_dict()?.get("Dests")?.clone()];
    let mut left = 10_000;
    while let (Some(n), true) = (todo.pop(), left > 0) {
        left -= 1;
        let n = doc.resolve(&n);
        let Some(n) = n.as_dict() else { continue };
        if let Some(l) = n.get("Limits").map(|l| doc.resolve_deep(l)) {
            if let Some([lo, hi]) = l.as_array() {
                if lo.as_str_bytes().is_some_and(|l| name < l) || hi.as_str_bytes().is_some_and(|h| name > h) {
                    continue;
                }
            }
        }
        if let Some(l) = n.get("Names").map(|l| doc.resolve(l)) {
            for kv in l.as_array().unwrap_or(&[]).chunks_exact(2) {
                if doc.resolve(&kv[0]).as_str_bytes() == Some(name) {
                    return Some(kv[1].clone());
                }
            }
        }
        if let Some(k) = n.get("Kids").map(|k| doc.resolve(k)) {
            todo.extend(k.as_array().unwrap_or(&[]).iter().rev().cloned());
        }
    }
    None
}

/// Where in the document a page object is, by climbing the page tree.
pub fn page_index(doc: &Document, page: ObjRef) -> Option<usize> {
    let count = |d: &Dict| d.get("Count").map(|c| doc.resolve(c)).and_then(|c| c.as_i64()).map(|c| c.max(0) as usize);
    let (mut index, mut at) = (0, page);
    for _ in 0..64 {
        let node = doc.get(at);
        let Some(parent) = node.as_dict()?.get("Parent").and_then(|p| p.as_ref()) else {
            return (at != page || doc.pages.count() == 1).then_some(index);
        };
        let up = doc.get(parent);
        let up = up.as_dict()?;
        let kids = doc.resolve(up.get("Kids")?);
        let kids = kids.as_array()?;
        let i = kids.iter().position(|k| k.as_ref() == Some(at))?;
        index += if count(up) == Some(kids.len()) {
            i // all of them pages, most likely
        } else {
            kids[..i].iter().map(|k| doc.resolve(k).as_dict().map_or(0, |d| if d.contains("Kids") { count(d).unwrap_or(0) } else { 1 })).sum()
        };
        at = parent;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R /Outlines 10 0 R /Names << /Dests << /Kids [13 0 R 14 0 R] >> >> >> endobj
2 0 obj << /Type /Pages /Count 3 /Kids [3 0 R 4 0 R] >> endobj
3 0 obj << /Type /Pages /Parent 2 0 R /Count 2 /Kids [5 0 R 6 0 R] >> endobj
4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 8 8] /Annots [
 << /Subtype /Link /Rect [4 4 0 0] /Dest (zeta) >>
 << /Subtype /Link /Rect [0 0 4 4] /F 2 /Dest (zeta) >>
 << /Subtype /Link /Rect [4 4 8 8] /A << /S /URI /URI (https://example.org/) >> >> ] >> endobj
5 0 obj << /Type /Page /Parent 3 0 R /MediaBox [0 0 8 8] >> endobj
6 0 obj << /Type /Page /Parent 3 0 R /MediaBox [0 0 8 8] >> endobj
10 0 obj << /First 11 0 R >> endobj
11 0 obj << /Title (One) /Count 1 /First 12 0 R /Next 15 0 R /Dest [6 0 R /XYZ 1 7 null] >> endobj
12 0 obj << /Title <FEFF00D1> /Next 11 0 R /A << /S /GoTo /D (alpha) >> >> endobj
13 0 obj << /Limits [(alpha) (beta)] /Names [(alpha) [4 0 R /FitH 3]] >> endobj
14 0 obj << /Limits [(gamma) (zeta)] /Names [(zeta) << /D [5 0 R /Fit] >>] >> endobj
15 0 obj << /Title (Last) /Dest [99 0 R /Fit] /First 16 0 R /Count -2 >> endobj
16 0 obj << /Title (Under) /Next 17 0 R >> endobj
17 0 obj << /Title (it) /Next 16 0 R >> endobj";

    #[test]
    fn outline_and_links_lead_to_pages() {
        let doc = Document::from_bytes(FILE.as_bytes().to_vec()).unwrap();
        let o = outline(&doc);
        let shape: Vec<_> = o.iter().map(|i| (i.title.as_str(), i.level, i.open)).collect();
        assert_eq!(shape, [("One", 0, true), ("Ñ", 1, false), ("Last", 0, false)]);
        assert!(below(&doc, &o[0]).is_empty());
        let under: Vec<_> = below(&doc, &o[2]).into_iter().map(|i| (i.title, i.level, i.parent)).collect();
        assert_eq!(under, [("Under".into(), 1, false), ("it".into(), 1, false)]);
        assert_eq!(o[0].target(&doc), Some(Target::Page { index: 1, x: Some(1.0), y: Some(7.0) }));
        assert_eq!(o[1].target(&doc), Some(Target::Page { index: 2, x: None, y: Some(3.0) }));
        assert_eq!(o[2].target(&doc), None);
        let l = links(&doc, &doc.pages.page(&doc, 2).unwrap());
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].rect.x0, l[0].rect.x1), (0.0, 4.0));
        assert_eq!(l[0].target(&doc), Some(Target::Page { index: 0, x: None, y: None }));
        assert_eq!(l[1].target(&doc), Some(Target::Uri("https://example.org/".into())));
    }
}
