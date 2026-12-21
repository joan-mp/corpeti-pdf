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
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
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
    pages: Vec<(u32, u32)>,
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
        self.flat.get_or_init(|| {
            let idx = build_flat(doc, self.root.get().cloned().flatten());
            if idx.pages.is_empty() && self.count.load(Ordering::Relaxed) > 0 && doc.do_repair() {
                build_flat(doc, self.root.get().cloned().flatten())
            } else {
                idx
            }
        })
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
        let &(num, ai) = flat.pages.get(index).ok_or(Error::Missing("page"))?;
        if let Some(p) = make_page(doc, index, Object::Ref(ObjRef::new(num, 0)), flat.attrs[ai as usize].clone()) {
            return Ok(p);
        }
        if doc.do_repair() {
            if let Some(p) = make_page(doc, index, Object::Ref(ObjRef::new(num, 0)), flat.attrs[ai as usize].clone()) {
                return Ok(p);
            }
        }
        Err(Error::Missing("page dict"))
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

/// Zero-allocation fast path for simple page/branch dictionaries when `tree`
/// is true. Returns true if handled completely; returns false on any unusual
/// construct (comments, escaped names, inheritable attributes, indirect /Kids,
/// >16 kids, unknown keys) so the caller falls back to the full parser.
fn fast_classify_dict(data: &[u8], mut pos: usize, num: u32, out: &mut Batch) -> bool {
    let n = data.len();
    while pos < n && crate::parse::is_ws(data[pos]) {
        pos += 1;
    }
    if pos + 2 > n || data[pos] != b'<' || data[pos + 1] != b'<' {
        return false;
    }
    let mut p = pos + 2;
    let skip_ws = |p: &mut usize| -> bool {
        while *p < n {
            let c = data[*p];
            if crate::parse::is_ws(c) {
                *p += 1;
            } else if c == b'%' {
                return false;
            } else {
                break;
            }
        }
        true
    };
    let read_name = |p: &mut usize| -> Option<&[u8]> {
        if *p >= n || data[*p] != b'/' {
            return None;
        }
        *p += 1;
        let s = *p;
        while *p < n && crate::parse::is_regular(data[*p]) {
            if data[*p] == b'#' {
                return None;
            }
            *p += 1;
        }
        Some(&data[s..*p])
    };
    let read_u32 = |p: &mut usize| -> Option<u32> {
        if !skip_ws(p) {
            return None;
        }
        let s = *p;
        let mut v = 0u64;
        while *p < n {
            let dig = data[*p].wrapping_sub(b'0');
            if dig >= 10 {
                break;
            }
            v = v * 10 + dig as u64;
            *p += 1;
        }
        if *p == s || *p - s > 9 || (*p < n && crate::parse::is_regular(data[*p])) {
            return None;
        }
        Some(v as u32)
    };
    let mut has_kids = false;
    let mut kids_buf = [0u32; 16];
    let mut kids_len = 0usize;
    loop {
        if !skip_ws(&mut p) || p >= n {
            return false;
        }
        if p + 1 < n && data[p] == b'>' && data[p + 1] == b'>' {
            break;
        }
        let Some(key) = read_name(&mut p) else { return false };
        match key {
            b"Type" => {
                if !skip_ws(&mut p) {
                    return false;
                }
                let Some(ty) = read_name(&mut p) else { return false };
                // /Type /Page is never a branch node (is_node returns false).
                if ty == b"Page" {
                    return true;
                }
            }
            b"Count" => {
                if read_u32(&mut p).is_none() {
                    return false;
                }
            }
            b"Parent" => {
                if read_u32(&mut p).is_none() || read_u32(&mut p).is_none() || !skip_ws(&mut p) || p >= n || data[p] != b'R' {
                    return false;
                }
                p += 1;
                if p < n && crate::parse::is_regular(data[p]) {
                    return false;
                }
            }
            b"Kids" => {
                if !skip_ws(&mut p) || p >= n || data[p] != b'[' {
                    return false;
                }
                p += 1;
                has_kids = true;
                kids_len = 0;
                loop {
                    if !skip_ws(&mut p) || p >= n {
                        return false;
                    }
                    if data[p] == b']' {
                        p += 1;
                        break;
                    }
                    if kids_len >= kids_buf.len() {
                        return false;
                    }
                    let Some(knum) = read_u32(&mut p) else { return false };
                    if read_u32(&mut p).is_none() || !skip_ws(&mut p) || p >= n || data[p] != b'R' {
                        return false;
                    }
                    p += 1;
                    if p < n && crate::parse::is_regular(data[p]) {
                        return false;
                    }
                    kids_buf[kids_len] = knum;
                    kids_len += 1;
                }
            }
            _ => return false,
        }
    }
    if has_kids {
        if kids_len == 2 {
            out.pairs.push((num, kids_buf[0], kids_buf[1]));
        } else {
            out.other.push(NodeRec { num, kids: kids_buf[..kids_len].to_vec(), attrs: None });
        }
    }
    true
}

/// Compact 8-byte branch record packed into a single `u64` (so it can be
/// populated in parallel via `&[AtomicU64]` with zero lock overhead).
///
/// Layout:
/// - bits  0..30: `a` (left child / leaf page, up to ~1B objects)
/// - bits 30..32: tag (0 = Leaf/Visited, 1 = Pair, 2 = Page, 3 = Other)
/// - bits 32..64: `b` (right child / `nodes` index / 1 for Visited)
#[derive(Clone, Copy)]
#[repr(transparent)]
struct Branch(u64);

impl Branch {
    const LEAF: Branch = Branch(0);
    const VISITED: Branch = Branch(1u64 << 32);
    const MASK: u32 = (1 << 30) - 1;
    const TAG_PAIR: u64 = 1 << 30;
    const TAG_PAGE: u64 = 2 << 30;
    const TAG_OTHER: u64 = 3 << 30;

    #[inline(always)]
    fn pair(a: u32, b: u32) -> Branch {
        Branch(Self::TAG_PAIR | (a as u64) | ((b as u64) << 32))
    }
    #[inline(always)]
    fn page(a: u32, b: u32) -> Branch {
        Branch(Self::TAG_PAGE | (a as u64) | ((b as u64) << 32))
    }
    #[inline(always)]
    fn other(idx: u32) -> Branch {
        Branch(Self::TAG_OTHER | ((idx as u64) << 32))
    }
    #[inline(always)]
    fn tag(self) -> u32 {
        ((self.0 >> 30) & 3) as u32
    }
    #[inline(always)]
    fn a(self) -> u32 {
        (self.0 as u32) & Self::MASK
    }
    #[inline(always)]
    fn b(self) -> u32 {
        (self.0 >> 32) as u32
    }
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
    // Allocate via `vec![0; n]` (alloc_zeroed -> OS-zeroed anonymous pages)
    // instead of a single-threaded `.map().collect()` loop.
    let owner_buf = vec![0u32; max as usize];
    // SAFETY: AtomicU32 has identical size, alignment, and validity as u32,
    // and `owner_buf` is exclusively owned here and only mutated via `owner`.
    let owner: &[AtomicU32] = unsafe { std::slice::from_raw_parts(owner_buf.as_ptr().cast(), owner_buf.len()) };
    let mut streams = Vec::new();
    let single = doc.with_xref(|x, data| {
        if let Some((w, subs, sdata)) = x.single_stream() {
            let esize = w[0] + w[1] + w[2];
            if esize > 0 {
                let seen_buf = vec![0u8; max as usize];
                // SAFETY: AtomicU8 has identical size, alignment, and validity as u8.
                let seen: &[AtomicU8] = unsafe { std::slice::from_raw_parts(seen_buf.as_ptr().cast(), seen_buf.len()) };
                const CHUNK: u32 = 32768;
                let tasks: Vec<(u32, u32, usize)> = subs
                    .iter()
                    .flat_map(|t| {
                        let cnt = t.count.min(max.saturating_sub(t.first));
                        let max_by_data = ((sdata.len().saturating_sub(t.data_off)) / esize) as u32;
                        let cnt = cnt.min(max_by_data);
                        (0..cnt).step_by(CHUNK as usize).map(move |off| (t.first + off, (cnt - off).min(CHUNK), t.data_off + off as usize * esize))
                    })
                    .collect();
                let parts: Vec<(Vec<(usize, u32)>, Vec<u32>)> = tasks
                    .into_par_iter()
                    .map(|(first, count, doff)| {
                        let mut d_local = Vec::new();
                        let mut s_local = Vec::new();
                        let mut p = doff;
                        let dlen = data.len() as u64;
                        for i in 0..count {
                            let num = first + i;
                            match crate::xref::Xref::decode_entry(&w, &sdata[p..p + esize]) {
                                Entry::Offset { offset, .. } if offset < dlen => d_local.push((offset as usize, num)),
                                Entry::InStream { stream, .. } if stream != 0 && stream < max => {
                                    owner[num as usize].store(stream, Ordering::Relaxed);
                                    if seen[stream as usize].swap(1, Ordering::Relaxed) == 0 {
                                        s_local.push(stream);
                                    }
                                }
                                _ => {}
                            }
                            p += esize;
                        }
                        (d_local, s_local)
                    })
                    .collect();
                for (mut d, mut s) in parts {
                    direct.append(&mut d);
                    streams.append(&mut s);
                }
                if !streams.is_empty() {
                    direct.retain(|&(_, num)| seen[num as usize].load(Ordering::Relaxed) == 0);
                }
                return true;
            }
        }
        let mut seen = vec![false; max as usize];
        x.for_each_live(data, max, |num, e| match e {
            Entry::Offset { offset, .. } if offset < data.len() as u64 => direct.push((offset as usize, num)),
            Entry::InStream { stream, .. } if stream != 0 && stream < max => {
                owner[num as usize].store(stream, Ordering::Relaxed);
                if !std::mem::replace(&mut seen[stream as usize], true) {
                    streams.push(stream);
                }
            }
            _ => {}
        });
        false
    });
    let _ = single;
    // Scan in file order so finished batches can discard their mmap pages.
    direct.par_sort_unstable();
    streams.par_sort_unstable_by_key(|&s| match doc.xref_entry(s) {
        Some(Entry::Offset { offset, .. }) => offset,
        _ => u64::MAX,
    });
    crate::trace("flat: xref scan", t0);

    let mut batches: Vec<Batch> = streams
        .par_chunks(16)
        .map(|chunk| {
            let mut out = Batch::default();
            for &sn in chunk {
                let Some(stm) = doc.decode_objstm(sn) else { continue };
                for (i, &(num, off)) in stm.index.iter().enumerate() {
                    if owner.get(num as usize).is_none_or(|o| o.load(Ordering::Relaxed) != sn) {
                        continue;
                    }
                    let pos = stm.first + off as usize;
                    // With a reachable tree the edges already identify the
                    // leaves. Only dictionaries that may contain /Kids matter.
                    // Escaped names (e.g. /#4Bids) need the full parser.
                    let end = stm.index.get(i + 1).map_or(stm.data.len(), |&(_, n)| stm.first + n as usize);
                    if tree {
                        if stm.data.get(pos..end).is_some_and(|b| memchr::memchr2(b'K', b'#', b).is_none()) {
                            continue;
                        }
                        if fast_classify_dict(&stm.data, pos, num, &mut out) {
                            continue;
                        }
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
                if tree && fast_classify_dict(data, p.pos, num, &mut out) {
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
    drop(owner_buf);
    drop(direct);
    crate::trace("flat: parallel parse", t0);

    let mut attrs = vec![inherited];
    if !tree {
        // No usable tree: every page object, in object-number order.
        let mut leaves: Vec<_> = batches.into_iter().flat_map(|b| b.leaves).collect();
        leaves.sort_unstable();
        let pages = leaves.into_iter().map(|n| (n, 0)).collect();
        return FlatIndex { pages, attrs };
    }
    let mut table = vec![Branch::LEAF; max as usize];
    let mut nodes = Vec::new();
    // To tell pages from branches without looking them up all over the table.
    let branch_buf = vec![0u64; (max as usize).div_ceil(64)];
    // SAFETY: AtomicU64 has identical size, alignment, and validity as u64.
    let branch: &[AtomicU64] = unsafe { std::slice::from_raw_parts(branch_buf.as_ptr().cast(), branch_buf.len()) };
    batches.par_iter().for_each(|b| {
        for n in b.pairs.iter().map(|p| p.0).chain(b.other.iter().map(|n| n.num)) {
            branch[n as usize / 64].fetch_or(1 << (n % 64), Ordering::Relaxed);
        }
    });
    // Populate pair entries in parallel (each object number is unique across batches).
    {
        // SAFETY: Branch is #[repr(transparent)] over u64; AtomicU64 has identical layout.
        let table_a: &[AtomicU64] = unsafe { std::slice::from_raw_parts(table.as_ptr().cast(), table.len()) };
        batches.par_iter().for_each(|batch| {
            for &(num, a, b) in &batch.pairs {
                if a <= Branch::MASK {
                    let page = branch.get(a as usize / 64).is_some_and(|w| w.load(Ordering::Relaxed) >> (a % 64) & 1 == 0) && a < max;
                    let entry = if page { Branch::page(a, b) } else { Branch::pair(a, b) };
                    table_a[num as usize].store(entry.0, Ordering::Relaxed);
                }
            }
        });
    }
    for batch in &mut batches {
        for &(num, a, b) in &batch.pairs {
            if a > Branch::MASK {
                table[num as usize] = Branch::other(nodes.len() as u32);
                nodes.push(NodeRec { num, kids: vec![a, b], attrs: None });
            }
        }
        for node in batch.other.drain(..) {
            table[node.num as usize] = Branch::other(nodes.len() as u32);
            nodes.push(node);
        }
    }
    batches.into_par_iter().for_each(drop);
    drop(branch_buf);
    crate::trace("flat: node table", t0);

    // Keep only pending siblings, not the entire path to the root. Mark
    // branches in place for cycle detection. Repeated leaves stay legal.
    let told = root_count.clamp(0, max as i64) as usize;
    let mut pages = Vec::with_capacity(told);
    while let Some((num, ai)) = stack.pop() {
        let Some(entry) = table.get_mut(num as usize) else { continue };
        let b = *entry;
        match b.tag() {
            0 => {
                if b.0 == 0 {
                    pages.push((num, ai));
                }
            }
            1 => {
                *entry = Branch::VISITED;
                stack.push((b.b(), ai));
                stack.push((b.a(), ai));
            }
            2 => {
                *entry = Branch::VISITED;
                pages.push((b.a(), ai));
                stack.push((b.b(), ai));
            }
            _ => {
                *entry = Branch::VISITED;
                let node = &nodes[b.b() as usize];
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

    #[test]
    fn parallel_chain_contraction_handles_cycles_and_shared_branches() {
        // Build >4096 pair branches so parallel chain contraction runs,
        // including a shared tail referenced twice (must only be emitted once)
        // and a cycle at the end (must terminate cleanly).
        let n = 4500usize;
        let mut pdf = String::from("%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        // Root points to chain head (obj 3) and also directly to an interior node (obj 2500).
        writeln!(pdf, "2 0 obj << /Type /Pages /Kids [3 0 R 2500 0 R] >> endobj").unwrap();
        for i in 0..n {
            let num = 3 + i;
            let leaf = 10000 + i;
            // Last node loops back into obj 3000 (cycle).
            let next = if i + 1 == n { 3000 } else { num + 1 };
            writeln!(pdf, "{num} 0 obj << /Type /Pages /Kids [{leaf} 0 R {next} 0 R] >> endobj").unwrap();
        }
        for i in 0..n {
            writeln!(pdf, "{} 0 obj << /Type /Page >> endobj", 10000 + i).unwrap();
        }
        let doc = Document::from_bytes(pdf.into_bytes()).unwrap();
        assert_eq!(doc.pages.count(), n);
        for i in [0, 1, 2496, 2497, 2498, 2997, n - 1] {
            assert_eq!(doc.pages.page(&doc, i).unwrap().id.unwrap().num as usize, 10000 + i, "page {i}");
        }
    }
}
