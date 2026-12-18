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
use std::sync::atomic::{AtomicUsize, Ordering};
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

/// Walk down from the root. Returns None if the tree is too deep or inconsistent.
fn descend(doc: &Document, root: &Arc<Dict>, index: usize) -> Option<(Object, Inherited)> {
    let mut node = root.clone();
    let mut inh = Inherited::default();
    inh.absorb(&node);
    let mut remaining = index;
    for _ in 0..MAX_DESCENT {
        let kids_o = doc.resolve(node.get("Kids")?);
        let kids = kids_o.as_array()?;
        let count = node.get("Count").and_then(|c| doc.resolve(c).as_i64()).unwrap_or(-1);
        let mut next: Option<Arc<Dict>> = None;
        if count >= 0 && count as usize == kids.len() {
            // Every kid holds exactly one page: index directly.
            let kid = kids.get(remaining)?;
            let kd = doc.resolve(kid);
            let d = kd.as_dict()?;
            if is_node(d) {
                remaining = 0;
                next = Some(Arc::new(d.clone()));
            } else {
                return Some((kid.clone(), inh));
            }
        } else {
            for kid in kids {
                let kd = doc.resolve(kid);
                let Some(d) = kd.as_dict() else { continue };
                if is_node(d) {
                    let c = d.get("Count").and_then(|c| doc.resolve(c).as_i64()).unwrap_or(0).max(0) as usize;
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

/// Page-tree node found by the bulk scan: kids as object numbers.
struct NodeRec {
    num: u32,
    kids: Vec<u32>,
    attrs: Option<Inherited>,
}

enum Rec {
    Node(NodeRec),
    Leaf(u32),
}

fn classify(doc: &Document, num: u32, o: &Object) -> Option<Rec> {
    let d = o.as_dict()?;
    if is_node(d) {
        let kids = match d.get("Kids")? {
            Object::Array(a) => a.iter().filter_map(|k| k.as_ref().map(|r| r.num)).collect(),
            Object::Ref(r) => doc.get(*r).as_array().map(|a| a.iter().filter_map(|k| k.as_ref().map(|r| r.num)).collect())?,
            _ => return None,
        };
        let attrs = Inherited::defines_any(d).then(|| {
            let mut i = Inherited::default();
            i.absorb(d);
            i
        });
        Some(Rec::Node(NodeRec { num, kids, attrs }))
    } else if d.is_type("Page") {
        Some(Rec::Leaf(num))
    } else {
        None
    }
}

const NONE: u32 = u32::MAX;

fn build_flat(doc: &Document, root: Option<Arc<Dict>>) -> FlatIndex {
    let t0 = std::time::Instant::now();
    let max = doc.max_object_number();
    // Group live objects by location; owner[num] = object stream holding `num`.
    let mut direct: Vec<(u32, u64)> = Vec::new();
    let mut owner: Vec<u32> = vec![NONE; max as usize + 1];
    doc.with_xref(|x, data| {
        x.for_each_live(data, max, |num, e| match e {
            Entry::Offset { offset, .. } => direct.push((num, offset)),
            Entry::InStream { stream, .. } => owner[num as usize] = stream,
            Entry::Free => {}
        })
    });
    let mut streams: Vec<u32> = owner.iter().copied().filter(|&s| s != NONE).collect();
    streams.sort_unstable();
    streams.dedup();
    crate::trace("flat: xref scan", t0);

    let data = doc.data();
    let owner = &owner;
    let recs: Vec<Vec<Rec>> = streams
        .par_iter()
        .map(|&sn| {
            let mut out = Vec::new();
            if let Some(stm) = doc.decode_objstm(sn) {
                for &(num, off) in stm.index.iter() {
                    if owner.get(num as usize) != Some(&sn) {
                        continue;
                    }
                    let o = stm.parse_at(stm.first + off as usize);
                    if let Some(r) = classify(doc, num, &o) {
                        out.push(r);
                    }
                }
            }
            out
        })
        .chain(direct.par_chunks(4096).map(|chunk| {
            let mut out = Vec::new();
            for &(num, off) in chunk {
                let mut p = Parser::new(data, off as usize);
                if p.obj_header().is_none() {
                    continue;
                }
                p.skip_ws();
                if !data[p.pos..].starts_with(b"<<") {
                    continue;
                }
                if let Ok(o) = p.parse_object(0) {
                    if let Some(r) = classify(doc, num, &o) {
                        out.push(r);
                    }
                }
            }
            out
        }))
        .collect();
    crate::trace("flat: parallel parse", t0);

    // Dense node table indexed by object number: (kids start, kids len, attrs slot).
    let mut table: Vec<[u32; 3]> = vec![[NONE, 0, NONE]; max as usize + 1];
    let mut kids_flat: Vec<u32> = Vec::new();
    let mut node_attrs: Vec<Inherited> = Vec::new();
    let mut leaves: Vec<u32> = Vec::new();
    for batch in recs {
        for r in batch {
            match r {
                Rec::Node(n) => {
                    if let Some(slot) = table.get_mut(n.num as usize) {
                        let a = match n.attrs {
                            Some(a) => {
                                node_attrs.push(a);
                                (node_attrs.len() - 1) as u32
                            }
                            None => NONE,
                        };
                        *slot = [kids_flat.len() as u32, n.kids.len() as u32, a];
                        kids_flat.extend_from_slice(&n.kids);
                    }
                }
                Rec::Leaf(n) => leaves.push(n),
            }
        }
    }
    crate::trace("flat: node table", t0);

    let mut attrs: Vec<Inherited> = vec![Inherited::default()];
    let mut pages: Vec<(ObjRef, u32)> = Vec::new();
    let mut stack: Vec<(u32, u32, u32)> = Vec::new(); // (node num, next kid, attrs idx)
    let mut visited = vec![false; max as usize + 1];
    let root_kids: Option<Vec<u32>> = root.as_ref().map(|root| {
        let mut inh = Inherited::default();
        inh.absorb(root);
        attrs.push(inh);
        root.get("Kids")
            .map(|k| doc.resolve(k))
            .and_then(|k| k.as_array().map(|a| a.iter().filter_map(|x| x.as_ref().map(|r| r.num)).collect()))
            .unwrap_or_default()
    });
    let merge = |base: &Inherited, a: &Inherited| -> Inherited {
        let mut m = base.clone();
        if a.resources.is_some() {
            m.resources = a.resources.clone();
        }
        if a.media_box.is_some() {
            m.media_box = a.media_box.clone();
        }
        if a.crop_box.is_some() {
            m.crop_box = a.crop_box.clone();
        }
        if a.rotate.is_some() {
            m.rotate = a.rotate.clone();
        }
        m
    };
    match root_kids {
        Some(kids) if !kids.is_empty() => {
            let visit = |kid: u32, ai: u32, stack: &mut Vec<(u32, u32, u32)>, pages: &mut Vec<(ObjRef, u32)>,
                         attrs: &mut Vec<Inherited>, visited: &mut Vec<bool>| {
                let rec = table.get(kid as usize).copied().unwrap_or([NONE, 0, NONE]);
                if rec[0] == NONE {
                    pages.push((ObjRef::new(kid, 0), ai));
                    return;
                }
                if std::mem::replace(&mut visited[kid as usize], true) {
                    return; // cycle
                }
                let child_ai = if rec[2] != NONE {
                    let m = merge(&attrs[ai as usize], &node_attrs[rec[2] as usize]);
                    attrs.push(m);
                    (attrs.len() - 1) as u32
                } else {
                    ai
                };
                stack.push((kid, 0, child_ai));
            };
            for kid in kids {
                visit(kid, 1, &mut stack, &mut pages, &mut attrs, &mut visited);
                while let Some(top) = stack.last_mut() {
                    let (num, k, ai) = *top;
                    let rec = table[num as usize];
                    if k >= rec[1] {
                        stack.pop();
                        continue;
                    }
                    top.1 += 1;
                    let kid = kids_flat[(rec[0] + k) as usize];
                    visit(kid, ai, &mut stack, &mut pages, &mut attrs, &mut visited);
                }
            }
        }
        _ => {
            // No usable tree: every page object, in object-number order.
            leaves.sort_unstable();
            pages = leaves.into_iter().map(|n| (ObjRef::new(n, 0), 0)).collect();
        }
    }
    crate::trace("flat: dfs", t0);
    FlatIndex { pages, attrs }
}
