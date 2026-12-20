//! Page tree access.
//!
//! Page N is found by descending the tree with each node's /Count: O(depth),
//! never touching unrelated pages. Pathological trees (very deep chains, lying
//! counts, broken catalogs) fall back to a flat index built once by parsing
//! every object in parallel; after that every page is O(1).

use crate::document::Document;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::object::{Dict, ObjRef, Object};
use crate::parse::Parser;
use crate::xref::Entry;
use rayon::prelude::*;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Inheritable page attributes.
#[derive(Clone, Default, Debug)]
pub struct Inherited {
    pub resources: Option<Object>,
    pub media_box: Option<Object>,
    pub crop_box: Option<Object>,
    pub rotate: Option<Object>,
}

impl Inherited {
    fn absorb(&mut self, d: &Dict) {
        if let Some(v) = d.get("Resources") {
            self.resources = Some(v.clone());
        }
        if let Some(v) = d.get("MediaBox") {
            self.media_box = Some(v.clone());
        }
        if let Some(v) = d.get("CropBox") {
            self.crop_box = Some(v.clone());
        }
        if let Some(v) = d.get("Rotate") {
            self.rotate = Some(v.clone());
        }
    }
    fn defines_any(d: &Dict) -> bool {
        d.contains("Resources") || d.contains("MediaBox") || d.contains("CropBox") || d.contains("Rotate")
    }
}

#[derive(Clone, Debug)]
pub struct Page {
    pub index: usize,
    pub id: Option<ObjRef>,
    pub dict: Arc<Dict>,
    pub media_box: Rect,
    pub crop_box: Rect,
    /// Normalized to 0, 90, 180 or 270.
    pub rotate: i32,
    pub user_unit: f64,
    pub resources: Option<Arc<Dict>>,
}

impl Page {
    /// Visible size in points (after /Rotate and /UserUnit).
    pub fn size(&self) -> (f64, f64) {
        let (w, h) = (self.crop_box.width() * self.user_unit, self.crop_box.height() * self.user_unit);
        if self.rotate % 180 == 0 {
            (w, h)
        } else {
            (h, w)
        }
    }
}

struct FlatIndex {
    pages: Vec<(ObjRef, u32)>,
    attrs: Vec<Inherited>,
}

#[derive(Default)]
pub struct PageTree {
    root: OnceLock<Option<Arc<Dict>>>,
    count: AtomicUsize,
    flat: OnceLock<FlatIndex>,
}

const MAX_DESCENT: usize = 64;
/// Levels after which it shows whether the way is too long.
const LEVELS: usize = 8;
/// Kids up to which each is looked at, to see how many pages it has.
const EACH: usize = 64;

impl PageTree {
    pub(crate) fn init(&self, doc: &Document) {
        let root = doc.catalog().and_then(|c| c.get("Pages").map(|p| doc.resolve(p))).and_then(|p| match p {
            Object::Dict(d) => Some(d),
            _ => None,
        });
        let count = root.as_ref().and_then(|r| r.get("Count")).and_then(|c| doc.resolve(c).as_i64()).unwrap_or(-1);
        let _ = self.root.set(root);
        if count > 0 && count < (1 << 40) {
            self.count.store(count as usize, Ordering::Relaxed);
        } else {
            let n = self.flat(doc).pages.len();
            self.count.store(n, Ordering::Relaxed);
        }
    }

    fn flat(&self, doc: &Document) -> &FlatIndex {
        self.flat.get_or_init(|| build_flat(doc, self.root.get().cloned().flatten()))
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }

    /// True once the flat index exists (every page is then O(1)).
    pub fn is_indexed(&self) -> bool {
        self.flat.get().is_some()
    }

    pub fn page(&self, doc: &Document, index: usize) -> Result<Page> {
        if index >= self.count() {
            return Err(Error::Missing("page"));
        }
        if self.flat.get().is_none() {
            if let Some(root) = self.root.get().cloned().flatten() {
                if let Some((obj, inh)) = descend(doc, &root, index) {
                    if let Some(p) = make_page(doc, index, obj, inh) {
                        return Ok(p);
                    }
                }
            }
        }
        let flat = self.flat(doc);
        // The tree lied about its count: trust the index.
        if flat.pages.len() != self.count() {
            self.count.store(flat.pages.len(), Ordering::Relaxed);
        }
        let &(r, ai) = flat.pages.get(index).ok_or(Error::Missing("page"))?;
        make_page(doc, index, Object::Ref(r), flat.attrs[ai as usize].clone()).ok_or(Error::Missing("page dict"))
    }
}

fn is_node(d: &Dict) -> bool {
    d.is_type("Pages") || (d.contains("Kids") && !d.is_type("Page"))
}

fn told_pages(doc: &Document, node: &Dict) -> i64 {
    node.get("Count").and_then(|c| doc.resolve(c).as_i64()).unwrap_or(0)
}

/// Walk down from the root. Returns None if the tree is too deep or inconsistent.
fn descend(doc: &Document, root: &Arc<Dict>, index: usize) -> Option<(Object, Inherited)> {
    let mut node = root.clone();
    let mut inh = Inherited::default();
    inh.absorb(&node);
    let mut remaining = index;
    for level in 0..MAX_DESCENT {
        // Each level is to leave a part of the pages behind. If they go one
        // by one, the end is out of reach, and every step can take long.
        if level == LEVELS && remaining > (index - remaining).div_ceil(LEVELS).max(1) * MAX_DESCENT && told_pages(doc, &node) > told_pages(doc, root) / 2 {
            return None;
        }
        let kids_o = doc.resolve(node.get("Kids")?);
        let kids = kids_o.as_array()?;
        let count = node.get("Count").and_then(|c| doc.resolve(c).as_i64()).unwrap_or(-1);
        let mut next: Option<Arc<Dict>> = None;
        // With as many kids as pages, each should be one. There may be empty
        // branches and others with more, though. A long list is not gone
        // through to find out if it begins and ends with pages.
        let is_page = |i: usize| kids.get(i).is_some_and(|k| doc.resolve(k).as_dict().is_some_and(|d| !is_node(d)));
        if kids.len() > EACH && count == kids.len() as i64 && is_page(remaining) && is_page(0) && is_page(kids.len() - 1) {
            return Some((kids[remaining].clone(), inh));
        } else {
            for kid in kids {
                let kd = doc.resolve(kid);
                let Some(d) = kd.as_dict() else { continue };
                if is_node(d) {
                    // Without a number only the index of all pages can tell.
                    let c = d.get("Count").and_then(|c| doc.resolve(c).as_i64()).filter(|c| *c >= 0)? as usize;
                    if remaining < c {
                        next = Some(Arc::new(d.clone()));
                        break;
                    }
                    remaining -= c;
                } else {
                    if remaining == 0 {
                        return Some((kid.clone(), inh));
                    }
                    remaining -= 1;
                }
            }
        }
        node = next?;
        inh.absorb(&node);
    }
    None
}

fn rect_of(doc: &Document, o: Option<&Object>) -> Option<Rect> {
    let o = doc.resolve(o?);
    let a = o.as_array()?;
    let v: Vec<f64> = a.iter().map(|x| doc.resolve(x).as_f64()).collect::<Option<_>>()?;
    let r = Rect::from_slice(&v)?;
    (r.width() > 0.0 && r.height() > 0.0 && r.x0.is_finite() && r.x1.is_finite()).then_some(r)
}

fn make_page(doc: &Document, index: usize, obj: Object, mut inh: Inherited) -> Option<Page> {
    let id = obj.as_ref();
    let o = doc.resolve(&obj);
    let dict = match o {
        Object::Dict(d) => d,
        _ => return None,
    };
    inh.absorb(&dict);
    let media_box = rect_of(doc, inh.media_box.as_ref()).unwrap_or(Rect::new(0.0, 0.0, 612.0, 792.0));
    let crop_box = rect_of(doc, inh.crop_box.as_ref())
        .map(|c| c.intersect(&media_box))
        .filter(|c| !c.is_empty())
        .unwrap_or(media_box);
    let rotate = inh.rotate.as_ref().and_then(|r| doc.resolve(r).as_i64()).unwrap_or(0);
    let rotate = (((rotate / 90) * 90) % 360 + 360) % 360;
    let user_unit = dict.get("UserUnit").and_then(|u| doc.resolve(u).as_f64()).filter(|u| *u > 0.0).unwrap_or(1.0);
    let resources = inh.resources.as_ref().and_then(|r| match doc.resolve(r) {
        Object::Dict(d) => Some(d),
        _ => None,
    });
    Some(Page { index, id, dict, media_box, crop_box, rotate: rotate as i32, user_unit, resources })
}

// ---------------------------------------------------------------- flat index

/// Keep small branches inline. A deep binary tree can have as many branches
/// as pages, and its object numbers need not have any relation to page order.
#[derive(Clone, Copy)]
enum Branch {
    Leaf,
    Visited,
    Pair(u32, u32),
    /// The same if the first is a page, as in trees that are lists.
    Page(u32, u32),
    Other(u32),
}

struct NodeRec {
    num: u32,
    kids: Vec<u32>,
    attrs: Option<Inherited>,
}

#[derive(Default)]
struct Batch {
    pairs: Vec<(u32, u32, u32)>,
    other: Vec<NodeRec>,
    leaves: Vec<u32>,
}

impl Batch {
    fn classify(&mut self, doc: &Document, num: u32, o: &Object, tree: bool) {
        let Some(d) = o.as_dict() else { return };
        if !tree {
            if d.is_type("Page") {
                self.leaves.push(num);
            }
            return;
        }
        let Some(kids) = d.get("Kids").filter(|_| is_node(d)) else { return };
        let kids = doc.resolve(kids);
        let Some(kids) = kids.as_array() else { return };
        let attrs = Inherited::defines_any(d).then(|| {
            let mut i = Inherited::default();
            i.absorb(d);
            i
        });
        if attrs.is_none() {
            if let [Object::Ref(a), Object::Ref(b)] = kids {
                self.pairs.push((num, a.num, b.num));
                return;
            }
        }
        let kids = kids.iter().filter_map(|k| k.as_ref().map(|r| r.num)).collect();
        self.other.push(NodeRec { num, kids, attrs });
    }
}

fn build_flat(doc: &Document, root: Option<Arc<Dict>>) -> FlatIndex {
    let t0 = std::time::Instant::now();
    let mut inherited = Inherited::default();
    let mut stack = Vec::new();
    let root_count = root.as_ref().map_or(0, |r| told_pages(doc, r));
    if let Some(root) = root {
        inherited.absorb(&root);
        if let Some(kids) = root.get("Kids").map(|k| doc.resolve(k)) {
            if let Some(kids) = kids.as_array() {
                stack.extend(kids.iter().rev().filter_map(|k| Some((k.as_ref()?.num, 0u32))));
            }
        }
    }
    let tree = !stack.is_empty();
    let max = doc.max_object_number();
    let data = doc.data();
    let mut direct = Vec::new();
    let mut owner = vec![0u32; max as usize];
    let mut seen = vec![false; max as usize];
    let mut streams = Vec::new();
    doc.with_xref(|x, data| {
        x.for_each_live(data, max, |num, e| match e {
            Entry::Offset { offset, .. } if offset < data.len() as u64 => direct.push((offset as usize, num)),
            Entry::InStream { stream, .. } if stream != 0 && stream < max => {
                owner[num as usize] = stream;
                if !std::mem::replace(&mut seen[stream as usize], true) {
                    streams.push(stream);
                }
            }
            _ => {}
        })
    });
    drop(seen);
    // Scan in file order so finished batches can discard their mmap pages.
    direct.par_sort_unstable();
    streams.sort_unstable_by_key(|&s| match doc.xref_entry(s) {
        Some(Entry::Offset { offset, .. }) => offset,
        _ => u64::MAX,
    });
    crate::trace("flat: xref scan", t0);

    let batches: Vec<Batch> = streams
        .par_chunks(16)
        .map(|chunk| {
            let mut out = Batch::default();
            for &sn in chunk {
                let Some(stm) = doc.decode_objstm(sn) else { continue };
                for (i, &(num, off)) in stm.index.iter().enumerate() {
                    if owner.get(num as usize) != Some(&sn) {
                        continue;
                    }
                    let pos = stm.first + off as usize;
                    // With a reachable tree the edges already identify the
                    // leaves. Only dictionaries that may contain /Kids matter.
                    // Escaped names (e.g. /#4Bids) need the full parser.
                    let end = stm.index.get(i + 1).map_or(stm.data.len(), |&(_, n)| stm.first + n as usize);
                    if tree && stm.data.get(pos..end).is_some_and(|b| memchr::memchr2(b'K', b'#', b).is_none()) {
                        continue;
                    }
                    out.classify(doc, num, &stm.parse_at(pos), tree);
                }
            }
            if let (Some(Entry::Offset { offset: a, .. }), Some(Entry::Offset { offset: b, .. })) =
                (doc.xref_entry(chunk[0]), doc.xref_entry(chunk[chunk.len() - 1]))
            {
                if let Some(part) = data.get(a as usize..b as usize) {
                    doc.release(part);
                }
            }
            out
        })
        .chain(direct.par_chunks(4096).map(|chunk| {
            let mut out = Batch::default();
            for &(off, num) in chunk {
                let mut p = Parser::new(data, off);
                if p.obj_header().is_none() {
                    continue;
                }
                p.skip_ws();
                if !data[p.pos..].starts_with(b"<<") {
                    continue;
                }
                if let Ok(o) = p.parse_object(0) {
                    out.classify(doc, num, &o, tree);
                }
            }
            doc.release(&data[chunk[0].0..chunk[chunk.len() - 1].0]);
            out
        }))
        .collect();
    drop(owner);
    drop(direct);
    crate::trace("flat: parallel parse", t0);

    let mut attrs = vec![inherited];
    if !tree {
        // No usable tree: every page object, in object-number order.
        let mut leaves: Vec<_> = batches.into_iter().flat_map(|b| b.leaves).collect();
        leaves.sort_unstable();
        let pages = leaves.into_iter().map(|n| (ObjRef::new(n, 0), 0)).collect();
        return FlatIndex { pages, attrs };
    }
    let mut table = vec![Branch::Leaf; max as usize];
    let mut nodes = Vec::new();
    // To tell pages from branches without looking them up all over the table.
    let branch: Vec<AtomicU64> = (0..(max as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
    batches.par_iter().for_each(|b| {
        for n in b.pairs.iter().map(|p| p.0).chain(b.other.iter().map(|n| n.num)) {
            branch[n as usize / 64].fetch_or(1 << (n % 64), Ordering::Relaxed);
        }
    });
    for batch in batches {
        for (num, a, b) in batch.pairs {
            let page = branch.get(a as usize / 64).is_some_and(|w| w.load(Ordering::Relaxed) >> (a % 64) & 1 == 0) && a < max;
            table[num as usize] = if page { Branch::Page(a, b) } else { Branch::Pair(a, b) };
        }
        for node in batch.other {
            table[node.num as usize] = Branch::Other(nodes.len() as u32);
            nodes.push(node);
        }
    }
    crate::trace("flat: node table", t0);

    // Keep only pending siblings, not the entire path to the root. Mark
    // branches in place for cycle detection. Repeated leaves stay legal.
    let told = root_count.clamp(0, max as i64) as usize;
    let mut pages = Vec::with_capacity(told);
    while let Some((num, ai)) = stack.pop() {
        let Some(branch) = table.get_mut(num as usize) else { continue };
        match *branch {
            Branch::Leaf => pages.push((ObjRef::new(num, 0), ai)),
            Branch::Visited => continue,
            Branch::Pair(a, b) => {
                *branch = Branch::Visited;
                stack.push((b, ai));
                stack.push((a, ai));
            }
            Branch::Page(a, b) => {
                *branch = Branch::Visited;
                pages.push((ObjRef::new(a, 0), ai));
                stack.push((b, ai));
            }
            Branch::Other(i) => {
                *branch = Branch::Visited;
                let node = &nodes[i as usize];
                let child_ai = if let Some(a) = &node.attrs {
                    let base = &attrs[ai as usize];
                    attrs.push(Inherited {
                        resources: a.resources.as_ref().or(base.resources.as_ref()).cloned(),
                        media_box: a.media_box.as_ref().or(base.media_box.as_ref()).cloned(),
                        crop_box: a.crop_box.as_ref().or(base.crop_box.as_ref()).cloned(),
                        rotate: a.rotate.as_ref().or(base.rotate.as_ref()).cloned(),
                    });
                    (attrs.len() - 1) as u32
                } else {
                    ai
                };
                stack.extend(node.kids.iter().rev().map(|&k| (k, child_ai)));
            }
        }
    }
    crate::trace("flat: dfs", t0);
    FlatIndex { pages, attrs }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    #[test]
    fn deep_tree_preserves_order_and_inheritance() {
        let n = MAX_DESCENT + 12;
        let mut pdf = String::from("%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        for i in 0..n {
            let attrs = match i {
                0 => "/MediaBox [0 0 120 80] /Rotate 90",
                5 => "/Rotate 180",
                9 => "/CropBox [0 0 50 40]",
                _ => "",
            };
            let next = if i + 1 == n { 1000 + n } else { i + 3 };
            writeln!(pdf, "{} 0 obj << /Type /Pages /Count {} /Kids [{} 0 R {next} 0 R] {attrs} >> endobj",
                i + 2, n + 1 - i, i + 1000).unwrap();
        }
        for i in 0..=n {
            writeln!(pdf, "{} 0 obj << /Type /Page >> endobj", 1000 + i).unwrap();
        }
        let doc = Document::from_bytes(pdf.into_bytes()).unwrap();
        assert_eq!(doc.pages.page(&doc, 0).unwrap().size(), (80.0, 120.0));
        assert!(!doc.pages.is_indexed());
        doc.pages.page(&doc, n).unwrap();
        assert!(doc.pages.is_indexed());
        assert_eq!(doc.pages.count(), n + 1);
        for i in 0..=n {
            let page = doc.pages.page(&doc, i).unwrap();
            assert_eq!(page.id.unwrap().num as usize, 1000 + i);
            assert_eq!(page.rotate, if i < 5 { 90 } else { 180 });
            assert_eq!(page.size(), match i {
                0..=4 => (80.0, 120.0),
                5..=8 => (120.0, 80.0),
                _ => (50.0, 40.0),
            });
        }
    }

    /// As many kids as pages, but not one in each.
    #[test]
    fn empty_branches_hold_no_page() {
        for leaves in [1, EACH + 10] {
            // An empty branch, pages of its own, and a branch with two more.
            let mut pdf = format!("%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
3 0 obj << /Type /Pages /Count 0 /Kids [] >> endobj
4 0 obj << /Type /Pages /Count 2 /Kids [5 0 R 6 0 R] >> endobj
5 0 obj << /Type /Page >> endobj
6 0 obj << /Type /Page >> endobj
2 0 obj << /Type /Pages /Count {} /Kids [3 0 R", leaves + 2);
            (0..leaves).for_each(|i| write!(pdf, " {} 0 R", 100 + i).unwrap());
            pdf += " 4 0 R] >> endobj\n";
            (0..leaves).for_each(|i| writeln!(pdf, "{} 0 obj << /Type /Page >> endobj", 100 + i).unwrap());
            let want: Vec<usize> = (100..100 + leaves).chain([5, 6]).collect();
            for (i, id) in want.into_iter().enumerate() {
                // Each in a document of its own: the first way to a page counts.
                let doc = Document::from_bytes(pdf.clone().into_bytes()).unwrap();
                assert_eq!(doc.pages.page(&doc, i).unwrap().id.unwrap().num as usize, id, "page {i} of {leaves} + 2");
            }
        }
    }

    #[test]
    fn flat_handles_escaped_keys_indirect_kids_cycles_and_repeated_pages() {
        // Missing /Count forces the fallback. The branch in the object
        // stream references an indirect array and points back to itself.
        let body = "3 0 << /Type /Pages /#4Bids 4 0 R >>";
        let pdf = format!("%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R 5 0 R] >> endobj
4 0 obj [6 0 R 3 0 R 6 0 R] endobj
5 0 obj << /Type /Page >> endobj
6 0 obj << /Type /Page >> endobj
7 0 obj << /Type /ObjStm /N 1 /First 4 /Length {} >>
stream
{body}
endstream
endobj", body.len());
        let doc = Document::from_bytes(pdf.into_bytes()).unwrap();
        assert_eq!(doc.pages.count(), 3);
        for (i, id) in [6, 6, 5].into_iter().enumerate() {
            assert_eq!(doc.pages.page(&doc, i).unwrap().id.unwrap().num, id);
        }
    }

    #[test]
    fn without_a_root_only_live_page_objects_count() {
        let doc = Document::from_bytes(b"%PDF-1.7
5 0 obj << /Type /Page >> endobj
4 0 obj << /Type /Pages /Kids [5 0 R] >> endobj
3 0 obj << /Type /Page >> endobj".to_vec()).unwrap();
        assert_eq!(doc.pages.count(), 2);
        assert_eq!(doc.pages.page(&doc, 0).unwrap().id.unwrap().num, 3);
        assert_eq!(doc.pages.page(&doc, 1).unwrap().id.unwrap().num, 5);
    }
}
