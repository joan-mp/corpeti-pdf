//! Pure-Rust lossless PDF page assembly: merge, split, extract, reorder,
//! duplicate, delete, and rotate pages without re-encoding streams or images.

use crate::document::Document;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::hash::HashMap;
use crate::nav::{self, Target};
use crate::object::{Dict, Name, ObjRef, Object, Stream};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::Arc;

/// One output page to write into a new PDF document.
#[derive(Clone)]
pub struct PageSpec {
    pub doc: Arc<Document>,
    /// 0-based page index in `doc`.
    pub page: usize,
    /// Additional clockwise rotation in degrees (normalized to 0, 90, 180, 270).
    pub rotate_delta: i32,
}

impl PageSpec {
    pub fn new(doc: Arc<Document>, page: usize) -> Self {
        PageSpec { doc, page, rotate_delta: 0 }
    }

    pub fn rotated(doc: Arc<Document>, page: usize, rotate_delta: i32) -> Self {
        PageSpec { doc, page, rotate_delta: rotate_delta.rem_euclid(360) }
    }
}

/// Assemble `specs` into a self-contained PDF 1.7 byte buffer.
///
/// Shared indirect objects (fonts, images, XObjects, color spaces) are copied
/// once per source document, raw compressed streams are preserved verbatim
/// without quality loss, and inherited page attributes (`/MediaBox`, `/CropBox`,
/// `/Resources`, `/Rotate`) are materialized on each output page.
pub fn write_pages(specs: &[PageSpec], out: &mut Vec<u8>) -> Result<()> {
    if specs.is_empty() {
        return Err(Error::Syntax("cannot write a PDF with zero pages"));
    }

    // Reserve:
    //   1 0 R -> /Catalog
    //   2 0 R -> /Pages
    //   3 .. 3 + specs.len() -> /Page objects
    let mut copier = Copier::new(3 + specs.len() as u32);
    let mut page_objs: Vec<(u32, Object)> = Vec::with_capacity(specs.len());

    // Pre-register each source page's original ObjRef -> its first output ObjRef
    // so internal links & annotations pointing to retained pages stay valid.
    for (i, spec) in specs.iter().enumerate() {
        let out_num = 3 + i as u32;
        let page = spec.doc.pages.page(&spec.doc, spec.page)?;
        if let Some(id) = page.id {
            let sid = doc_id(&spec.doc);
            copier.page_map.entry((sid, id.num)).or_insert(out_num);
        }
    }

    // Materialize every output /Page dictionary and enqueue all referenced objects.
    for (i, spec) in specs.iter().enumerate() {
        let out_num = 3 + i as u32;
        let page = spec.doc.pages.page(&spec.doc, spec.page)?;
        let sid = doc_id(&spec.doc);
        let mut dict = (*page.dict).clone();

        // Remove tree/structure pointers that would drag in unrelated pages.
        dict.retain(|k| {
            let b = k.as_bytes();
            b != b"Parent" && b != b"StructParents" && b != b"B"
        });
        dict.insert("Type", Object::Name(Name::new(b"Page")));
        dict.insert("Parent", Object::Ref(ObjRef::new(2, 0)));

        // Materialize inherited geometry & resources.
        if !dict.contains("MediaBox") {
            dict.insert("MediaBox", rect_obj(page.media_box));
        }
        if !dict.contains("CropBox") && page.crop_box != page.media_box {
            dict.insert("CropBox", rect_obj(page.crop_box));
        }
        if !dict.contains("Resources") {
            if let Some(res) = &page.resources {
                dict.insert("Resources", Object::Dict(res.clone()));
            }
        }
        let rot = (page.rotate + spec.rotate_delta).rem_euclid(360);
        if rot != 0 {
            dict.insert("Rotate", Object::Int(rot as i64));
        } else {
            dict.retain(|k| k.as_bytes() != b"Rotate");
        }

        // Rewrite /Annots so each annotation's /P points to this new page rather
        // than pulling in old pages or creating duplicate-page cross-links.
        let remapped_annots = dict.get("Annots").cloned().map(|ann| {
            copier.remap_annots(&spec.doc, sid, &ann, ObjRef::new(out_num, 0))
        });

        let mut new_dict = Dict::new();
        for (k, v) in dict.iter() {
            if k.as_bytes() == b"Parent" {
                new_dict.push(k.clone(), v.clone());
            } else if k.as_bytes() == b"Annots" {
                if let Some(ann) = &remapped_annots {
                    new_dict.push(k.clone(), ann.clone());
                }
            } else {
                let mapped = copier.remap_obj(&spec.doc, sid, v, 0);
                new_dict.push(k.clone(), mapped);
            }
        }
        page_objs.push((out_num, Object::Dict(Arc::new(new_dict))));
    }

    // Preserve Optional Content Groups (/OCProperties) from source documents
    // so merged or extracted layered maps retain interactive PDF layers.
    let oc_props = collect_oc_properties(specs, &mut copier);

    // Drain the transitive closure of all referenced indirect objects.
    let mut extra_objs: Vec<(u32, Object, Option<Vec<u8>>)> = Vec::new();
    while let Some((src_doc, sid, old_num, new_num)) = copier.queue.pop_front() {
        let obj = src_doc.get(ObjRef::new(old_num, 0));
        match obj {
            Object::Stream(ref stm) => {
                let raw = src_doc.stream_raw(stm).into_owned();
                let mut d = clean_stream_dict(&src_doc, stm, raw.len());
                let mut remapped = Dict::new();
                for (k, v) in d.iter() {
                    if k.as_bytes() == b"Length" {
                        remapped.push(k.clone(), v.clone());
                    } else {
                        remapped.push(k.clone(), copier.remap_obj(&src_doc, sid, v, 0));
                    }
                }
                d = remapped;
                extra_objs.push((new_num, Object::Dict(Arc::new(d)), Some(raw)));
            }
            other => {
                let mapped = copier.remap_obj(&src_doc, sid, &other, 0);
                extra_objs.push((new_num, mapped, None));
            }
        }
    }

    // Build /Catalog (1 0 R) and /Pages (2 0 R).
    let mut catalog = Dict::new();
    catalog.insert("Type", Object::Name(Name::new(b"Catalog")));
    catalog.insert("Pages", Object::Ref(ObjRef::new(2, 0)));
    if let Some(oc) = oc_props {
        catalog.insert("OCProperties", oc);
    }

    let kids: Vec<Object> = (0..specs.len())
        .map(|i| Object::Ref(ObjRef::new(3 + i as u32, 0)))
        .collect();
    let mut pages_dict = Dict::new();
    pages_dict.insert("Type", Object::Name(Name::new(b"Pages")));
    pages_dict.insert("Kids", Object::Array(Arc::new(kids)));
    pages_dict.insert("Count", Object::Int(specs.len() as i64));

    let total_objs = copier.next_num as usize;
    let mut offsets: Vec<usize> = vec![0; total_objs];

    // Header (PDF 1.7 + binary comment per ISO 32000-1 §7.5.2)
    out.clear();
    out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

    write_indirect(out, &mut offsets, 1, &Object::Dict(Arc::new(catalog)), None);
    write_indirect(out, &mut offsets, 2, &Object::Dict(Arc::new(pages_dict)), None);
    for (num, obj) in &page_objs {
        write_indirect(out, &mut offsets, *num, obj, None);
    }
    for (num, obj, stream_bytes) in &extra_objs {
        write_indirect(out, &mut offsets, *num, obj, stream_bytes.as_deref());
    }

    // Cross-reference table & trailer
    let xref_offset = out.len();
    let mut hdr = String::new();
    let _ = writeln!(hdr, "xref\n0 {total_objs}");
    let _ = writeln!(hdr, "0000000000 65535 f ");
    out.extend_from_slice(hdr.as_bytes());
    let mut line = String::with_capacity(24);
    for &off in offsets.iter().skip(1) {
        line.clear();
        if off == 0 {
            let _ = writeln!(line, "0000000000 65535 f ");
        } else {
            let _ = writeln!(line, "{off:010} 00000 n ");
        }
        out.extend_from_slice(line.as_bytes());
    }
    let mut tr = String::new();
    let _ = writeln!(tr, "trailer");
    let _ = writeln!(tr, "<< /Size {total_objs} /Root 1 0 R >>");
    let _ = writeln!(tr, "startxref");
    let _ = writeln!(tr, "{xref_offset}");
    let _ = writeln!(tr, "%%EOF");
    out.extend_from_slice(tr.as_bytes());
    Ok(())
}

/// Convenience helper: assemble `specs` and return the PDF bytes.
pub fn build_pdf(specs: &[PageSpec]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write_pages(specs, &mut out)?;
    Ok(out)
}

/// Parse a 1-based page range specification like `"1-3, 7, 10-12"`, `"5-1"`,
/// `"3-"`, `"-4"`, `"odd"`, `"even"`, or `"all"` into 0-based page indices.
pub fn parse_page_ranges(spec: &str, total: usize) -> Result<Vec<usize>> {
    if total == 0 {
        return Err(Error::Syntax("document has no pages"));
    }
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(Error::Syntax("page range is empty"));
    }
    let mut out = Vec::new();
    for raw_part in trimmed.split([',', ';']) {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "all" | "*" => {
                out.extend(0..total);
                continue;
            }
            "odd" => {
                out.extend((0..total).step_by(2));
                continue;
            }
            "even" => {
                out.extend((1..total).step_by(2));
                continue;
            }
            _ => {}
        }
        if let Some((a, b)) = part.split_once('-') {
            let start = if a.trim().is_empty() {
                1usize
            } else {
                a.trim().parse::<usize>().map_err(|_| Error::Syntax("invalid page number"))?
            };
            let end = if b.trim().is_empty() {
                total
            } else {
                b.trim().parse::<usize>().map_err(|_| Error::Syntax("invalid page number"))?
            };
            if start == 0 || end == 0 || start > total || end > total {
                return Err(Error::Syntax("page number out of bounds"));
            }
            if start <= end {
                for p in start..=end {
                    out.push(p - 1);
                }
            } else {
                for p in (end..=start).rev() {
                    out.push(p - 1);
                }
            }
        } else {
            let p = part.parse::<usize>().map_err(|_| Error::Syntax("invalid page number"))?;
            if p == 0 || p > total {
                return Err(Error::Syntax("page number out of bounds"));
            }
            out.push(p - 1);
        }
    }
    if out.is_empty() {
        return Err(Error::Syntax("page range matched no pages"));
    }
    Ok(out)
}

/// Format a list of 0-based page indices into a concise 1-based range string
/// (e.g., `[0, 1, 2, 6, 9, 10]` -> `"1-3, 7, 10-11"`).
pub fn format_page_ranges(pages: &[usize]) -> String {
    if pages.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    let mut i = 0;
    while i < pages.len() {
        let start = pages[i];
        let mut end = start;
        while i + 1 < pages.len() && pages[i + 1] == end + 1 {
            i += 1;
            end = pages[i];
        }
        if start == end {
            parts.push(format!("{}", start + 1));
        } else {
            parts.push(format!("{}-{}", start + 1, end + 1));
        }
        i += 1;
    }
    parts.join(", ")
}

/// Split a document into `(sanitized_title, 0-based page indices)` chunks using
/// top-level outline (bookmark) entries.
pub fn split_by_outline(doc: &Arc<Document>) -> Vec<(String, Vec<usize>)> {
    let total = doc.pages.count();
    if total == 0 {
        return Vec::new();
    }
    let items = nav::outline(doc);
    let mut chapters: Vec<(usize, String)> = Vec::new();
    for item in items.iter().filter(|i| i.level == 0) {
        if let Some(Target::Page { index, .. }) = item.target(doc) {
            if index < total {
                chapters.push((index, item.title.clone()));
            }
        }
    }
    if chapters.is_empty() {
        return Vec::new();
    }
    chapters.sort_by_key(|(idx, _)| *idx);
    // Keep the first title for any duplicate start page.
    let mut dedup: Vec<(usize, String)> = Vec::new();
    for (idx, title) in chapters {
        if dedup.last().is_none_or(|(prev, _)| *prev != idx) {
            dedup.push((idx, title));
        }
    }
    let mut out = Vec::new();
    if dedup[0].0 > 0 {
        out.push(("front_matter".into(), (0..dedup[0].0).collect()));
    }
    for w in 0..dedup.len() {
        let start = dedup[w].0;
        let end = dedup.get(w + 1).map_or(total, |n| n.0);
        if start < end {
            let slug = sanitize_filename(&dedup[w].1, w + 1);
            out.push((slug, (start..end).collect()));
        }
    }
    out
}

fn sanitize_filename(title: &str, fallback_num: usize) -> String {
    let mut s = String::new();
    let mut last_us = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch.to_ascii_lowercase());
            last_us = false;
        } else if !last_us && !s.is_empty() {
            s.push('_');
            last_us = true;
        }
        if s.len() >= 48 {
            break;
        }
    }
    let s = s.trim_matches('_');
    if s.is_empty() {
        format!("chapter_{fallback_num:02}")
    } else {
        s.to_string()
    }
}

// --------------------------------------------------------------- object copier

#[inline]
fn doc_id(doc: &Arc<Document>) -> usize {
    Arc::as_ptr(doc) as usize
}

fn rect_obj(r: Rect) -> Object {
    Object::Array(Arc::new(vec![
        Object::Real(r.x0),
        Object::Real(r.y0),
        Object::Real(r.x1),
        Object::Real(r.y1),
    ]))
}

struct Copier {
    next_num: u32,
    /// `(src_doc_ptr, old_obj_num) -> new_obj_num` for copied indirect objects.
    map: HashMap<(usize, u32), u32>,
    /// `(src_doc_ptr, old_page_obj_num) -> new_page_obj_num` for retained pages.
    page_map: HashMap<(usize, u32), u32>,
    queue: VecDeque<(Arc<Document>, usize, u32, u32)>,
}

impl Copier {
    fn new(next_num: u32) -> Self {
        Copier {
            next_num,
            map: HashMap::default(),
            page_map: HashMap::default(),
            queue: VecDeque::new(),
        }
    }

    fn alloc(&mut self) -> u32 {
        let n = self.next_num;
        self.next_num += 1;
        n
    }

    fn copy_ref(&mut self, doc: &Arc<Document>, sid: usize, old: ObjRef) -> Object {
        if let Some(&new_page) = self.page_map.get(&(sid, old.num)) {
            return Object::Ref(ObjRef::new(new_page, 0));
        }
        if let Some(&new_num) = self.map.get(&(sid, old.num)) {
            return Object::Ref(ObjRef::new(new_num, 0));
        }
        // Peek target to avoid pulling in dropped /Page, /Pages, /Catalog, or /StructTreeRoot trees.
        let target = doc.get(old);
        if let Object::Dict(ref d) = target {
            if let Some(t) = d.name("Type") {
                if matches!(t, b"Page" | b"Pages" | b"Catalog" | b"StructTreeRoot" | b"StructElem") {
                    return Object::Null;
                }
            }
        }
        if matches!(target, Object::Null) {
            return Object::Null;
        }
        let new_num = self.alloc();
        self.map.insert((sid, old.num), new_num);
        self.queue.push_back((doc.clone(), sid, old.num, new_num));
        Object::Ref(ObjRef::new(new_num, 0))
    }

    fn remap_obj(&mut self, doc: &Arc<Document>, sid: usize, obj: &Object, depth: u32) -> Object {
        if depth > 64 {
            return Object::Null;
        }
        match obj {
            Object::Ref(r) => self.copy_ref(doc, sid, *r),
            Object::Array(arr) => {
                let v: Vec<Object> = arr.iter().map(|o| self.remap_obj(doc, sid, o, depth + 1)).collect();
                Object::Array(Arc::new(v))
            }
            Object::Dict(d) => {
                let mut out = Dict::new();
                for (k, v) in d.iter() {
                    // Never follow /Parent or /StructTreeRoot links inside copied dicts.
                    let kb = k.as_bytes();
                    if kb == b"StructTreeRoot" {
                        continue;
                    }
                    out.push(k.clone(), self.remap_obj(doc, sid, v, depth + 1));
                }
                Object::Dict(Arc::new(out))
            }
            other => other.clone(),
        }
    }

    fn remap_annots(&mut self, doc: &Arc<Document>, sid: usize, annots: &Object, page_ref: ObjRef) -> Object {
        let resolved = doc.resolve(annots);
        let Some(arr) = resolved.as_array() else {
            return Object::Array(Arc::new(Vec::new()));
        };
        let mut out_arr = Vec::with_capacity(arr.len());
        for item in arr {
            let a = doc.resolve(item);
            let Some(d) = a.as_dict() else { continue };
            let mut nd = Dict::new();
            for (k, v) in d.iter() {
                let kb = k.as_bytes();
                if kb == b"P" {
                    nd.push(k.clone(), Object::Ref(page_ref));
                } else if kb == b"Popup" {
                    // Skip circular popup back-links unless needed
                    continue;
                } else {
                    nd.push(k.clone(), self.remap_obj(doc, sid, v, 0));
                }
            }
            out_arr.push(Object::Dict(Arc::new(nd)));
        }
        Object::Array(Arc::new(out_arr))
    }
}

fn collect_oc_properties(specs: &[PageSpec], copier: &mut Copier) -> Option<Object> {
    let mut seen_docs = Vec::new();
    let mut all_ocgs: Vec<Object> = Vec::new();
    let mut all_order: Vec<Object> = Vec::new();
    let mut all_off: Vec<Object> = Vec::new();
    let mut all_on: Vec<Object> = Vec::new();
    let mut all_locked: Vec<Object> = Vec::new();

    for spec in specs {
        let sid = doc_id(&spec.doc);
        if seen_docs.contains(&sid) {
            continue;
        }
        seen_docs.push(sid);
        let Some(cat) = spec.doc.catalog() else { continue };
        let Some(ocp) = cat.get("OCProperties").map(|o| spec.doc.resolve(o)) else { continue };
        let Some(ocp_d) = ocp.as_dict() else { continue };
        if let Some(ocgs) = ocp_d.get("OCGs").map(|o| spec.doc.resolve(o)) {
            if let Some(arr) = ocgs.as_array() {
                for g in arr {
                    let mapped = copier.remap_obj(&spec.doc, sid, g, 0);
                    if !matches!(mapped, Object::Null) {
                        all_ocgs.push(mapped);
                    }
                }
            }
        }
        if let Some(d_obj) = ocp_d.get("D").map(|o| spec.doc.resolve(o)) {
            if let Some(d_dict) = d_obj.as_dict() {
                if let Some(ord) = d_dict.get("Order").map(|o| spec.doc.resolve(o)) {
                    if let Some(arr) = ord.as_array() {
                        for item in arr {
                            all_order.push(copier.remap_obj(&spec.doc, sid, item, 0));
                        }
                    }
                }
                for (key, dst) in [("OFF", &mut all_off), ("ON", &mut all_on), ("Locked", &mut all_locked)] {
                    if let Some(list) = d_dict.get(key).map(|o| spec.doc.resolve(o)) {
                        if let Some(arr) = list.as_array() {
                            for item in arr {
                                let mapped = copier.remap_obj(&spec.doc, sid, item, 0);
                                if !matches!(mapped, Object::Null) {
                                    dst.push(mapped);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if all_ocgs.is_empty() {
        return None;
    }
    let mut d_dict = Dict::new();
    d_dict.insert("BaseState", Object::Name(Name::new(b"ON")));
    if !all_order.is_empty() {
        d_dict.insert("Order", Object::Array(Arc::new(all_order)));
    }
    if !all_off.is_empty() {
        d_dict.insert("OFF", Object::Array(Arc::new(all_off)));
    }
    if !all_on.is_empty() {
        d_dict.insert("ON", Object::Array(Arc::new(all_on)));
    }
    if !all_locked.is_empty() {
        d_dict.insert("Locked", Object::Array(Arc::new(all_locked)));
    }
    let mut ocp = Dict::new();
    ocp.insert("OCGs", Object::Array(Arc::new(all_ocgs)));
    ocp.insert("D", Object::Dict(Arc::new(d_dict)));
    Some(Object::Dict(Arc::new(ocp)))
}

fn clean_stream_dict(doc: &Document, stm: &Stream, raw_len: usize) -> Dict {
    let mut d = stm.dict.clone();
    d.insert("Length", Object::Int(raw_len as i64));
    // Strip /Crypt filter if present because `stream_raw()` already decrypted it.
    if let Some(f) = d.get("Filter") {
        let resolved = doc.resolve(f);
        if resolved.as_name() == Some(b"Crypt") {
            d.retain(|k| k.as_bytes() != b"Filter" && k.as_bytes() != b"DecodeParms");
        }
    }
    d
}

// --------------------------------------------------------------- PDF serializer

fn write_indirect(out: &mut Vec<u8>, offsets: &mut [usize], num: u32, obj: &Object, stream: Option<&[u8]>) {
    offsets[num as usize] = out.len();
    let _ = write!(out_str(out), "{num} 0 obj\n");
    write_obj(out, obj);
    if let Some(data) = stream {
        out.extend_from_slice(b"\nstream\n");
        out.extend_from_slice(data);
        out.extend_from_slice(b"\nendstream");
    }
    out.extend_from_slice(b"\nendobj\n");
}

struct VecWriter<'a>(&'a mut Vec<u8>);
impl std::fmt::Write for VecWriter<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}
fn out_str(v: &mut Vec<u8>) -> VecWriter<'_> {
    VecWriter(v)
}

fn write_obj(out: &mut Vec<u8>, obj: &Object) {
    match obj {
        Object::Null => out.extend_from_slice(b"null"),
        Object::Bool(true) => out.extend_from_slice(b"true"),
        Object::Bool(false) => out.extend_from_slice(b"false"),
        Object::Int(i) => {
            let _ = write!(out_str(out), "{i}");
        }
        Object::Real(r) => {
            if !r.is_finite() {
                out.push(b'0');
            } else if r.fract() == 0.0 && r.abs() < 1e15 {
                let _ = write!(out_str(out), "{}", *r as i64);
            } else {
                // PDF forbids scientific notation; format cleanly and trim trailing zeros.
                let mut s = format!("{r:.6}");
                if s.contains('.') {
                    while s.ends_with('0') {
                        s.pop();
                    }
                    if s.ends_with('.') {
                        s.pop();
                    }
                }
                if s == "-0" {
                    out.push(b'0');
                } else {
                    out.extend_from_slice(s.as_bytes());
                }
            }
        }
        Object::Name(n) => write_name(out, n.as_bytes()),
        Object::String(s) => write_string(out, s.as_bytes()),
        Object::Array(a) => {
            out.push(b'[');
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                write_obj(out, item);
            }
            out.push(b']');
        }
        Object::Dict(d) => {
            out.extend_from_slice(b"<<");
            for (k, v) in d.iter() {
                out.push(b' ');
                write_name(out, k.as_bytes());
                out.push(b' ');
                write_obj(out, v);
            }
            out.extend_from_slice(b" >>");
        }
        Object::Ref(r) => {
            let _ = write!(out_str(out), "{} {} R", r.num, r.gen);
        }
        Object::Stream(_) => out.extend_from_slice(b"null"),
    }
}

fn write_name(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b'/');
    for &b in bytes {
        let special = b < 0x21
            || b > 0x7e
            || matches!(b, b'#' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%');
        if special {
            let _ = write!(out_str(out), "#{b:02X}");
        } else {
            out.push(b);
        }
    }
}

fn write_string(out: &mut Vec<u8>, bytes: &[u8]) {
    let ascii = bytes.iter().all(|&b| (0x20..=0x7e).contains(&b) || b == b'\n' || b == b'\r' || b == b'\t');
    if ascii {
        out.push(b'(');
        for &b in bytes {
            match b {
                b'(' | b')' | b'\\' => {
                    out.push(b'\\');
                    out.push(b);
                }
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                b'\t' => out.extend_from_slice(b"\\t"),
                _ => out.push(b),
            }
        }
        out.push(b')');
    } else {
        out.push(b'<');
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        for &b in bytes {
            out.push(HEX[(b >> 4) as usize]);
            out.push(HEX[(b & 0xf) as usize]);
        }
        out.push(b'>');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pdf(pages: &[(f64, f64, &str)]) -> Arc<Document> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.7\n");
        let mut kids = String::new();
        let mut objs = String::new();
        let font_id = 3 + pages.len() * 2;
        for (i, (w, h, text)) in pages.iter().enumerate() {
            let pid = 3 + i * 2;
            let cid = pid + 1;
            kids.push_str(&format!("{pid} 0 R "));
            let stream = format!("BT /F1 18 Tf 40 40 Td ({text}) Tj ET");
            objs.push_str(&format!(
                "{pid} 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {cid} 0 R >> endobj\n"
            ));
            objs.push_str(&format!(
                "{cid} 0 obj << /Length {} >>\nstream\n{stream}\nendstream\nendobj\n",
                stream.len()
            ));
        }
        objs.push_str(&format!("{font_id} 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n"));
        let body = format!(
            "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count {} /Kids [{kids}] >> endobj\n{objs}",
            pages.len()
        );
        buf.extend_from_slice(body.as_bytes());
        Document::from_bytes(buf).unwrap()
    }

    #[test]
    fn merge_reorder_duplicate_and_rotate_roundtrip() {
        let a = sample_pdf(&[(600.0, 800.0, "Alpha 1"), (600.0, 800.0, "Alpha 2")]);
        let b = sample_pdf(&[(500.0, 700.0, "Beta 1")]);
        let specs = vec![
            PageSpec::new(a.clone(), 1),
            PageSpec::rotated(b.clone(), 0, 90),
            PageSpec::new(a.clone(), 0),
            PageSpec::rotated(a.clone(), 0, 180),
        ];
        let bytes = build_pdf(&specs).unwrap();
        let out = Document::from_bytes(bytes).unwrap();
        assert_eq!(out.pages.count(), 4);

        let p0 = out.pages.page(&out, 0).unwrap();
        let p1 = out.pages.page(&out, 1).unwrap();
        let p2 = out.pages.page(&out, 2).unwrap();
        let p3 = out.pages.page(&out, 3).unwrap();
        assert_eq!(p0.size(), (600.0, 800.0));
        assert_eq!(p1.rotate, 90);
        assert_eq!(p1.size(), (700.0, 500.0));
        assert_eq!(p2.rotate, 0);
        assert_eq!(p3.rotate, 180);

        let r = crate::render::Renderer::new(out.clone());
        let cancel = crate::render::Cancel::default();
        assert!(r.text(&p0, &cancel).unwrap().text.contains("Alpha 2"));
        assert!(r.text(&p1, &cancel).unwrap().text.contains("Beta 1"));
        assert!(r.text(&p2, &cancel).unwrap().text.contains("Alpha 1"));
        assert!(r.text(&p3, &cancel).unwrap().text.contains("Alpha 1"));
    }

    #[test]
    fn parses_and_formats_page_ranges() {
        assert_eq!(parse_page_ranges("1-3, 7, 10-12", 12).unwrap(), vec![0, 1, 2, 6, 9, 10, 11]);
        assert_eq!(parse_page_ranges("3-1, 5-", 6).unwrap(), vec![2, 1, 0, 4, 5]);
        assert_eq!(parse_page_ranges("odd", 6).unwrap(), vec![0, 2, 4]);
        assert_eq!(parse_page_ranges("even", 6).unwrap(), vec![1, 3, 5]);
        assert_eq!(format_page_ranges(&[0, 1, 2, 6, 9, 10, 11]), "1-3, 7, 10-12");
        assert!(parse_page_ranges("0-2", 5).is_err());
        assert!(parse_page_ranges("6", 5).is_err());
    }
}
