//! The document: a memory-mapped file plus a lazy object loader.
//!
//! Opening reads only the trailer chain. Objects are parsed on first use and
//! cached; object streams are decoded on demand into a byte-bounded cache.

use crate::crypt::Decryptor;
use crate::error::{Error, Result};
use crate::filters::{self, apply_chain, FilterSpec};
use crate::object::{Dict, ObjRef, Object, Stream, StreamData};
use crate::pages::PageTree;
use crate::parse::{find, is_ws, rfind, Parser};
use crate::xref::{self, Entry, Section, StreamSub, Xref};
use parking_lot::{Mutex, RwLock};
use std::borrow::Cow;
use std::cell::Cell;
use crate::hash::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub enum Source {
    Mmap(memmap2::Mmap),
    Vec(Vec<u8>),
}

impl Source {
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        match self {
            Source::Mmap(m) => m,
            Source::Vec(v) => v,
        }
    }

    /// Hint that `part` (a sub-slice of this source) won't be read again soon:
    /// file-backed pages are dropped from the resident set (they re-fault
    /// from the file if needed). Keeps RSS flat while streaming huge files.
    pub fn release(&self, part: &[u8]) {
        #[cfg(unix)]
        if let Source::Mmap(m) = self {
            let base = m.as_ptr() as usize;
            let p = part.as_ptr() as usize;
            if p < base || p + part.len() > base + m.len() {
                return;
            }
            // 64 KiB alignment covers every page size in use (4K, 16K, 64K).
            const A: usize = 64 << 10;
            let from = (p - base).div_ceil(A) * A;
            let to = ((p - base + part.len()) / A) * A;
            if to > from {
                // SAFETY: read-only file mapping; MADV_DONTNEED only drops
                // clean page-cache pages from this process, contents stay.
                unsafe {
                    let _ = m.unchecked_advise_range(memmap2::UncheckedAdvice::DontNeed, from, to - from);
                }
            }
        }
        let _ = part;
    }
}

pub struct ObjStm {
    pub data: Vec<u8>,
    pub first: usize,
    pub index: Vec<(u32, u32)>,
}

impl ObjStm {
    pub fn parse(data: Vec<u8>, n: usize, first: usize) -> ObjStm {
        let mut index = Vec::with_capacity(n.min(1 << 20));
        let mut p = Parser::new(&data[..first.min(data.len())], 0);
        for _ in 0..n {
            let (Some(num), Some(off)) = (p.read_uint(), p.read_uint()) else { break };
            index.push((num as u32, off as u32));
        }
        ObjStm { data, first, index }
    }

    pub fn object_bytes_at(&self, i: usize) -> Option<(u32, usize)> {
        let (num, off) = *self.index.get(i)?;
        Some((num, self.first + off as usize))
    }

    pub fn find(&self, num: u32, hint: u32) -> Option<usize> {
        if let Some(&(n, off)) = self.index.get(hint as usize) {
            if n == num {
                return Some(self.first + off as usize);
            }
        }
        self.index.iter().find(|(n, _)| *n == num).map(|&(_, off)| self.first + off as usize)
    }

    pub fn parse_at(&self, pos: usize) -> Object {
        if pos >= self.data.len() {
            return Object::Null;
        }
        Parser::new(&self.data, pos).parse_object(0).unwrap_or(Object::Null)
    }
}

struct ObjStmCache {
    map: HashMap<u32, (Arc<ObjStm>, u64)>,
    bytes: usize,
    tick: u64,
    budget: usize,
}

impl ObjStmCache {
    fn get(&mut self, n: u32) -> Option<Arc<ObjStm>> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(&n).map(|e| {
            e.1 = t;
            e.0.clone()
        })
    }
    fn put(&mut self, n: u32, s: Arc<ObjStm>) {
        self.tick += 1;
        self.bytes += s.data.len();
        self.map.insert(n, (s, self.tick));
        while self.bytes > self.budget && self.map.len() > 1 {
            let (&k, _) = self.map.iter().min_by_key(|(_, v)| v.1).unwrap();
            let (v, _) = self.map.remove(&k).unwrap();
            self.bytes -= v.data.len();
        }
    }
}

const SHARDS: usize = 16;

/// Objects that were asked for. Those that nobody asked for again while
/// `KEPT` bytes of others came are forgotten, so going through all pages of a
/// long document does not keep all of it.
#[derive(Default)]
struct Kept {
    new: HashMap<u32, Object>,
    old: HashMap<u32, Object>,
    /// About what the new ones take.
    bytes: usize,
}

/// For all shards together; as much again may be old.
const KEPT: usize = 32 << 20;

impl Kept {
    fn put(shard: &RwLock<Kept>, num: u32, o: &Object) {
        // One that is larger than all that may be kept would have everything
        // else forgotten each time it is used.
        let size = (o.memory() + 64).min(KEPT / SHARDS / 8);
        let mut k = shard.write();
        if k.new.insert(num, o.clone()).is_none() {
            k.bytes += size;
        }
        if k.bytes > KEPT / SHARDS {
            let gone = std::mem::take(&mut k.new);
            let gone = std::mem::replace(&mut k.old, gone);
            k.bytes = 0;
            // Freeing them takes a while.
            drop(k);
            drop(gone);
        }
    }
}

thread_local! {
    static LOAD_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Raw stream bytes that can be handed to worker threads.
pub enum SharedBytes {
    File(Arc<Source>, usize, usize),
    Owned(Arc<[u8]>),
    Vec(Vec<u8>),
}

impl crate::inflate::Shared for SharedBytes {
    fn release(&self, part: &[u8]) {
        if let SharedBytes::File(s, _, _) = self {
            s.release(part);
        }
    }
}

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        match self {
            SharedBytes::File(s, a, b) => &s.bytes()[*a..*b],
            SharedBytes::Owned(v) => v,
            SharedBytes::Vec(v) => v,
        }
    }
}

/// Flate streams at least this large (compressed) are read through the
/// parallel inflater. Readers (content streams) are usually limited by their
/// consumer, and every chunk in flight holds its output, so only very large
/// streams qualify; images use the parallel sink path from 4 MiB up.
const PARALLEL_INFLATE_MIN: usize = 64 << 20;

pub struct Document {
    src: Arc<Source>,
    xref: RwLock<Xref>,
    pub trailer: Dict,
    cache: [RwLock<Kept>; SHARDS],
    objstms: Mutex<ObjStmCache>,
    crypt: Option<Decryptor>,
    repaired: AtomicBool,
    /// Color profiles by object (None: unusable).
    pub(crate) profiles: Mutex<HashMap<crate::object::ObjRef, Option<Arc<crate::icc::Icc>>>>,
    /// Parsed PDF functions by object (None: unusable).
    pub(crate) functions: Mutex<HashMap<crate::object::ObjRef, Option<Arc<crate::function::Function>>>>,
    pub pages: PageTree,
}

impl Document {
    pub fn open(path: impl AsRef<Path>) -> Result<Arc<Document>> {
        Self::open_with(path, "")
    }

    pub fn open_with(path: impl AsRef<Path>, password: &str) -> Result<Arc<Document>> {
        let f = std::fs::File::open(path)?;
        let len = f.metadata()?.len();
        let src = if len == 0 {
            Source::Vec(Vec::new())
        } else {
            // SAFETY: the file is opened read-only; if it changes under us we may
            // read garbage, which the parser tolerates.
            Source::Mmap(unsafe { memmap2::Mmap::map(&f)? })
        };
        Self::from_source(src, password)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Arc<Document>> {
        Self::from_source(Source::Vec(data), "")
    }

    pub fn from_bytes_with(data: Vec<u8>, password: &str) -> Result<Arc<Document>> {
        Self::from_source(Source::Vec(data), password)
    }

    fn from_source(src: Source, password: &str) -> Result<Arc<Document>> {
        let src = Arc::new(src);
        let data = src.bytes();
        if data.is_empty() {
            return Err(Error::Syntax("empty file"));
        }
        let t0 = std::time::Instant::now();
        let (xref, trailer, repaired) = match load_xref_chain(data, &|part| src.release(part)) {
            Some((x, t)) if t.get("Root").is_some() => (x, t, false),
            _ => {
                let (x, t) = repair_with(data, &|part| src.release(part));
                (x, t, true)
            }
        };
        crate::trace("xref chain", t0);
        let mut doc = Document {
            src: src.clone(),
            xref: RwLock::new(xref),
            trailer,
            cache: Default::default(),
            objstms: Mutex::new(ObjStmCache { map: HashMap::default(), bytes: 0, tick: 0, budget: 64 << 20 }),
            crypt: None,
            repaired: AtomicBool::new(repaired),
            profiles: Default::default(),
            functions: Default::default(),
            pages: PageTree::default(),
        };
        // A catalog that doesn't resolve means a lying xref: repair (wait until
        // after decryption is initialized if the document is encrypted).
        if doc.trailer.get("Encrypt").is_none() && !doc.catalog().and_then(|c| c.get("Pages").map(|p| doc.resolve(p).as_dict().is_some())).unwrap_or(false) && !repaired {
            doc.do_repair();
        }
        if let Some(enc) = doc.trailer.get("Encrypt").cloned() {
            let enc = doc.resolve(&enc);
            if let Some(ed) = enc.as_dict() {
                let id0 = doc
                    .trailer
                    .get("ID")
                    .map(|o| doc.resolve(o))
                    .and_then(|o| o.as_array().and_then(|a| a.first().cloned()))
                    .and_then(|o| o.as_str_bytes().map(|s| s.to_vec()))
                    .unwrap_or_default();
                match Decryptor::new(ed, &id0, password.as_bytes(), &|o| doc.resolve(o)) {
                    Ok(d) => {
                        doc.crypt = Some(d);
                        // Objects loaded before decryption was set up hold ciphertext.
                        for s in &doc.cache {
                            *s.write() = Kept::default();
                        }
                    }
                    Err(e) => return Err(Error::Encrypted(e)),
                }
            }
        }
        if !doc.catalog().and_then(|c| c.get("Pages").map(|p| doc.resolve(p).as_dict().is_some())).unwrap_or(false) && !repaired {
            doc.do_repair();
        }
        let doc = Arc::new(doc);
        let t1 = std::time::Instant::now();
        doc.pages.init(&doc);
        crate::trace("page tree init", t1);
        Ok(doc)
    }

    #[inline]
    pub fn data(&self) -> &[u8] {
        self.src.bytes()
    }

    /// Encrypted with a password other than the one given. Pages may still
    /// come out right: some writers get the check wrong.
    pub fn needs_password(&self) -> bool {
        self.crypt.as_ref().is_some_and(|c| !c.verified)
    }

    pub fn is_encrypted(&self) -> bool {
        self.crypt.is_some()
    }

    pub fn catalog(&self) -> Option<Arc<Dict>> {
        match self.resolve(self.trailer.get("Root")?) {
            Object::Dict(d) => Some(d),
            _ => None,
        }
    }

    pub fn max_object_number(&self) -> u32 {
        self.xref.read().max_num()
    }

    pub fn xref_entry(&self, num: u32) -> Option<Entry> {
        self.xref.read().get(self.data(), num)
    }

    /// Run `f` with the xref locked once (bulk lookups).
    pub fn with_xref<R>(&self, f: impl FnOnce(&Xref, &[u8]) -> R) -> R {
        let x = self.xref.read();
        f(&x, self.data())
    }

    /// Resolve a reference (once); other objects are returned as is.
    #[inline]
    pub fn resolve(&self, o: &Object) -> Object {
        match o {
            Object::Ref(r) => self.get(*r),
            _ => o.clone(),
        }
    }

    /// Resolve chains of references.
    pub fn resolve_deep(&self, o: &Object) -> Object {
        let mut cur = o.clone();
        for _ in 0..32 {
            match cur {
                Object::Ref(r) => cur = self.get(r),
                _ => return cur,
            }
        }
        Object::Null
    }

    pub fn get(&self, r: ObjRef) -> Object {
        let shard = &self.cache[r.num as usize % SHARDS];
        {
            let kept = shard.read();
            if let Some(o) = kept.new.get(&r.num) {
                return o.clone();
            }
            if let Some(o) = kept.old.get(&r.num).cloned() {
                drop(kept);
                Kept::put(shard, r.num, &o);
                return o;
            }
        }
        let depth = LOAD_DEPTH.with(|d| {
            d.set(d.get() + 1);
            d.get()
        });
        let o = if depth > 64 { Object::Null } else { self.load(r.num).unwrap_or(Object::Null) };
        LOAD_DEPTH.with(|d| d.set(d.get() - 1));
        // Chains of references are collapsed here.
        let o = if let Object::Ref(r2) = o { if r2 != r { self.get(r2) } else { Object::Null } } else { o };
        if depth <= 64 {
            Kept::put(shard, r.num, &o);
        }
        o
    }

    /// Load without touching the cache (bulk scans).
    pub fn load_uncached(&self, num: u32) -> Object {
        self.load(num).unwrap_or(Object::Null)
    }

    fn load(&self, num: u32) -> Result<Object> {
        let entry = self.xref.read().get(self.data(), num);
        match entry {
            None | Some(Entry::Free) => Ok(Object::Null),
            Some(Entry::Offset { offset, .. }) => match self.parse_indirect_at(offset as usize, num) {
                Ok(o) => Ok(o),
                Err(_) => {
                    if self.do_repair() {
                        return self.load(num);
                    }
                    Ok(Object::Null)
                }
            },
            Some(Entry::InStream { stream, index }) => {
                let can_repair = self.crypt.is_some() || self.trailer.get("Encrypt").is_none();
                let Some(stm) = self.objstm(stream) else {
                    if can_repair && self.do_repair() {
                        return self.load(num);
                    }
                    return Ok(Object::Null);
                };
                match stm.find(num, index) {
                    Some(pos) => Ok(stm.parse_at(pos)),
                    None => {
                        if can_repair && self.do_repair() {
                            return self.load(num);
                        }
                        Ok(Object::Null)
                    }
                }
            }
        }
    }

    pub fn objstm(&self, stream: u32) -> Option<Arc<ObjStm>> {
        if let Some(s) = self.objstms.lock().get(stream) {
            return Some(s);
        }
        let s = Arc::new(self.decode_objstm(stream)?);
        self.objstms.lock().put(stream, s.clone());
        Some(s)
    }

    /// Decode an object stream without caching it.
    pub fn decode_objstm(&self, stream: u32) -> Option<ObjStm> {
        let o = self.load_uncached(stream);
        let s = o.as_stream()?;
        let n = s.dict.get("N").and_then(|o| o.as_i64()).unwrap_or(0).max(0) as usize;
        let first = s.dict.get("First").and_then(|o| o.as_i64()).unwrap_or(0).max(0) as usize;
        let data = self.decode_stream(s).ok()?;
        Some(ObjStm::parse(data, n, first))
    }

    /// Parse `N G obj ...` at `off`.
    pub fn parse_indirect_at(&self, off: usize, expect: u32) -> Result<Object> {
        let data = self.data();
        let mut p = Parser::new(data, off);
        let (num, gen) = p.obj_header().ok_or(Error::Syntax("no object header at offset"))?;
        if num != expect {
            return Err(Error::Syntax("object number mismatch"));
        }
        let obj = p.parse_object(0).unwrap_or(Object::Null);
        let id = ObjRef::new(num, gen);
        let obj = match obj {
            Object::Dict(d) => {
                if p.expect_keyword(b"stream") {
                    let mut s = p.pos;
                    // EOL after the keyword: CRLF, LF, or (broken) CR.
                    while s < data.len() && data[s] == b' ' {
                        s += 1;
                    }
                    if data.get(s) == Some(&b'\r') {
                        s += 1;
                    }
                    if data.get(s) == Some(&b'\n') {
                        s += 1;
                    }
                    let len = self.stream_length(&d, data, s);
                    Object::Stream(Arc::new(Stream {
                        dict: (*d).clone(),
                        data: StreamData::File { offset: s as u64, len: len as u64 },
                        id: Some(id),
                    }))
                } else {
                    Object::Dict(d)
                }
            }
            o => o,
        };
        Ok(match &self.crypt {
            Some(c) => decrypt_strings(obj, c, id),
            None => obj,
        })
    }

    fn stream_length(&self, d: &Dict, data: &[u8], start: usize) -> usize {
        let declared = match d.get("Length") {
            Some(Object::Int(n)) => Some(*n),
            Some(Object::Ref(r)) => self.get(*r).as_i64(),
            Some(o) => o.as_i64(),
            None => None,
        };
        if let Some(n) = declared {
            if n >= 0 && start + n as usize <= data.len() {
                let mut q = start + n as usize;
                while q < data.len() && is_ws(data[q]) {
                    q += 1;
                }
                if data[q..].starts_with(b"endstream") || data[q..].starts_with(b"endobj") {
                    return n as usize;
                }
            }
        }
        // Search for the end marker.
        match find(data, b"endstream", start) {
            Some(e) => {
                let mut e2 = e;
                if e2 > start && data[e2 - 1] == b'\n' {
                    e2 -= 1;
                }
                if e2 > start && data[e2 - 1] == b'\r' {
                    e2 -= 1;
                }
                e2 - start
            }
            None => declared.map(|n| n.max(0) as usize).unwrap_or(0).min(data.len() - start),
        }
    }

    /// Run the repair scan once. Returns true if it ran now.
    pub(crate) fn do_repair(&self) -> bool {
        if self.repaired.swap(true, Ordering::SeqCst) {
            return false;
        }
        let (x, _t) = repair_with(self.data(), &|part| self.src.release(part));
        let mut xr = self.xref.write();
        let mut secs = x.sections;
        secs.append(&mut xr.sections);
        xr.sections = secs;
        drop(xr);
        for s in &self.cache {
            *s.write() = Kept::default();
        }
        true
    }

    // ------------------------------------------------------------ streams

    /// Raw stream bytes (after decryption, before filters).
    pub fn stream_raw<'a>(&'a self, s: &'a Stream) -> Cow<'a, [u8]> {
        let raw: &[u8] = match &s.data {
            StreamData::File { offset, len } => {
                let d = self.data();
                let a = (*offset as usize).min(d.len());
                let b = (a + *len as usize).min(d.len());
                &d[a..b]
            }
            StreamData::Owned(v) => return Cow::Borrowed(&v[..]),
        };
        if let (Some(c), Some(id)) = (&self.crypt, s.id) {
            if c.streams_encrypted() && !s.dict.is_type("XRef") {
                let is_meta = s.dict.is_type("Metadata");
                let identity = self.filter_chain(&s.dict).iter().any(|f| f.filter == filters::Filter::Crypt);
                if !(is_meta && !c.encrypt_metadata) && !identity {
                    return Cow::Owned(c.decrypt_stream(id, raw));
                }
            }
        }
        Cow::Borrowed(raw)
    }

    pub fn filter_chain(&self, d: &Dict) -> Vec<FilterSpec> {
        filters::filter_chain(d, &|o| self.resolve(o))
    }

    /// A streaming reader over the decoded stream. If the chain ends with an
    /// image codec, the reader yields the codec's input and the spec is returned.
    pub fn stream_reader<'a>(&'a self, s: &'a Stream) -> (Box<dyn Read + Send + 'a>, Option<FilterSpec>) {
        self.stream_reader_from(s, PARALLEL_INFLATE_MIN)
    }

    /// The operators of a form or the like. Small ones are decoded at once.
    pub fn content<'a>(&'a self, s: &'a Stream) -> crate::content::ContentLexer<'a> {
        let chain = self.filter_chain(&s.dict);
        let raw = self.stream_raw(s);
        if raw.len() < 64 << 10 && !chain.iter().any(|f| f.filter.is_image_codec()) {
            return crate::content::ContentLexer::from_bytes(filters::decode_bytes(&raw, &chain));
        }
        drop(raw);
        crate::content::ContentLexer::new(self.stream_reader(s).0)
    }

    /// As [`Self::stream_reader`] for consumers faster than one core can
    /// inflate: goes parallel from 1 MiB.
    pub(crate) fn stream_reader_eager<'a>(&'a self, s: &'a Stream) -> Box<dyn Read + Send + 'a> {
        self.stream_reader_from(s, 1 << 20).0
    }

    /// Decode a large plain Flate stream on all cores, straight into place.
    /// None if the stream is not of that kind, is cancelled, or decodes to
    /// more than `limit` bytes.
    pub(crate) fn decode_large(&self, s: &Stream, limit: usize, cancel: &(dyn Fn() -> bool + Sync)) -> Option<Vec<u8>> {
        use std::sync::atomic::AtomicUsize;
        let chain = self.filter_chain(&s.dict);
        let len = match &s.data {
            StreamData::File { len, .. } => *len as usize,
            StreamData::Owned(v) => v.len(),
        };
        let plain = chain.len() == 1
            && chain[0].filter == filters::Filter::Flate
            && chain[0].params.as_ref().and_then(|d| d.get("Predictor")).and_then(|o| o.as_i64()).unwrap_or(1) <= 1;
        if !plain || len < 1 << 20 || len > limit {
            return None;
        }
        let raw = self.stream_raw(s);
        // Untouched capacity costs address space, not memory.
        let mut out: Vec<u8> = Vec::with_capacity(limit);
        struct Dst(*mut u8);
        unsafe impl Sync for Dst {}
        let dst = Dst(out.as_mut_ptr());
        let over = AtomicBool::new(false);
        let written = AtomicUsize::new(0);
        let sink = |off: u64, b: &[u8]| {
            let dst = &dst;
            if off + b.len() as u64 > limit as u64 {
                over.store(true, Ordering::Relaxed);
                return;
            }
            // SAFETY: in bounds (checked above), and pieces never overlap.
            unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), dst.0.add(off as usize), b.len()) };
            written.fetch_add(b.len(), Ordering::Relaxed);
        };
        let total = crate::inflate::inflate_parallel_each(&raw, 256 << 10, &sink, &|p| self.release(p), &|| over.load(Ordering::Relaxed) || cancel());
        if over.load(Ordering::Relaxed) || cancel() || written.load(Ordering::Relaxed) as u64 != total {
            return None;
        }
        // SAFETY: the pieces cover 0..total, as their sizes add up to it.
        unsafe { out.set_len(total as usize) };
        Some(out)
    }

    fn stream_reader_from<'a>(&'a self, s: &'a Stream, parallel_min: usize) -> (Box<dyn Read + Send + 'a>, Option<FilterSpec>) {
        let chain = self.filter_chain(&s.dict);
        // Large Flate streams: parallel inflate over shared bytes.
        if let Some(first) = chain.first() {
            let big = match &s.data {
                StreamData::File { len, .. } => *len as usize >= parallel_min,
                StreamData::Owned(v) => v.len() >= parallel_min,
            };
            if first.filter == filters::Filter::Flate && big && std::env::var_os("CORPETI_NO_PINFLATE").is_none() {
                let shared = match self.stream_raw(s) {
                    Cow::Owned(v) => SharedBytes::Vec(v),
                    Cow::Borrowed(_) => match &s.data {
                        StreamData::File { offset, len } => {
                            let n = self.src.bytes().len();
                            let a = (*offset as usize).min(n);
                            SharedBytes::File(self.src.clone(), a, (a + *len as usize).min(n))
                        }
                        StreamData::Owned(v) => SharedBytes::Owned(v.clone()),
                    },
                };
                // Pieces are kept unpacked: make less of them if they swell.
                let swells = filters::swells(shared.as_ref());
                let r: Box<dyn Read + Send + 'a> = Box::new(crate::inflate::ParallelInflate::new(shared, if swells { 16 << 10 } else { 128 << 10 }));
                let r = filters::with_predictor(r, &first.params);
                return apply_chain(r, &chain[1..]);
            }
        }
        let src: Box<dyn Read + Send + 'a> = match self.stream_raw(s) {
            Cow::Borrowed(b) => Box::new(b),
            Cow::Owned(v) => Box::new(std::io::Cursor::new(v)),
        };
        apply_chain(src, &chain)
    }

    /// See [`Source::release`].
    pub fn release(&self, part: &[u8]) {
        self.src.release(part);
    }

    /// Fully decode a stream (stopping before any image codec).
    pub fn decode_stream(&self, s: &Stream) -> Result<Vec<u8>> {
        let chain = self.filter_chain(&s.dict);
        let raw = self.stream_raw(s);
        Ok(filters::decode_bytes(&raw, &chain))
    }
}

fn decrypt_dict(d: &Dict, c: &Decryptor, id: ObjRef) -> Dict {
    Dict::from_entries(d.iter().map(|(k, v)| (k.clone(), decrypt_strings(v.clone(), c, id))).collect())
}

fn decrypt_strings(o: Object, c: &Decryptor, id: ObjRef) -> Object {
    match o {
        Object::String(s) => Object::String(crate::object::Str::new(&c.decrypt_string(id, s.as_bytes()))),
        Object::Array(a) => Object::Array(Arc::new(a.iter().map(|x| decrypt_strings(x.clone(), c, id)).collect())),
        Object::Dict(d) => Object::Dict(Arc::new(decrypt_dict(&d, c, id))),
        Object::Stream(s) => {
            let mut ns = (*s).clone();
            ns.dict = decrypt_dict(&s.dict, c, id);
            Object::Stream(Arc::new(ns))
        }
        o => o,
    }
}

// ---------------------------------------------------------------- xref loading

fn find_startxref(data: &[u8]) -> Option<usize> {
    let tail_start = data.len().saturating_sub(4096);
    let pos = rfind(&data[tail_start..], b"startxref").map(|p| p + tail_start).or_else(|| {
        let s = data.len().saturating_sub(1 << 20);
        rfind(&data[s..], b"startxref").map(|p| p + s)
    })?;
    let mut p = Parser::new(data, pos + 9);
    p.read_uint().map(|v| v as usize)
}

fn load_xref_chain(data: &[u8], release: &dyn Fn(&[u8])) -> Option<(Xref, Dict)> {
    let start = find_startxref(data)?;
    let mut sections: Vec<Section> = Vec::new();
    let mut trailer = Dict::new();
    let mut next = Some(start);
    let mut seen: crate::hash::HashSet<usize> = crate::hash::HashSet::default();
    // Long update chains walk backwards through the whole file: pages behind
    // the walk are released as it goes.
    let mut low = data.len();
    let mut released_from = data.len();
    let merge = |trailer: &mut Dict, t: &Dict| {
        for (k, v) in t.iter() {
            if trailer.get(k.as_str()).is_none() {
                trailer.push(k.clone(), v.clone());
            }
        }
    };
    while let Some(off) = next.take() {
        if off >= data.len() || !seen.insert(off) || seen.len() > 50_000_000 {
            break;
        }
        low = low.min(off);
        if released_from > low + (64 << 20) {
            let from = low + (1 << 20);
            release(&data[from..released_from]);
            released_from = from;
        }
        let mut p = Parser::new(data, off);
        p.skip_ws();
        let pos = p.pos;
        if data[pos..].starts_with(b"xref") {
            let (subs, t) = xref::parse_table(data, pos)?;
            sections.push(Section::Table(subs));
            if let Some(xs) = t.get("XRefStm").and_then(|o| o.as_i64()) {
                if let Some((d, s, len)) = xref_stream_head(data, xs as usize) {
                    if let Some(sec) = xref_stream_section(data, &d, s, len) {
                        sections.push(sec);
                    }
                }
            }
            merge(&mut trailer, &t);
            next = t.get("Prev").and_then(|o| o.as_i64()).map(|v| v as usize);
        } else if let Some((d, s, len)) = xref_stream_head(data, pos) {
            merge(&mut trailer, &d);
            next = d.get("Prev").and_then(|o| o.as_i64()).map(|v| v as usize);
            if let Some(sec) = xref_stream_section(data, &d, s, len) {
                sections.push(sec);
            }
        } else {
            // Offset is off: look for a nearby "xref".
            let lo = off.saturating_sub(1024);
            let hi = (off + 1024).min(data.len());
            if let Some(q) = find(&data[lo..hi], b"xref", 0) {
                let q = lo + q;
                if q != off && !data[q.saturating_sub(5)..q].ends_with(b"start") {
                    next = Some(q);
                    continue;
                }
            }
            if sections.is_empty() {
                return None;
            }
        }
        // Keep lookups fast on very long chains.
        if sections.len() >= 4096 {
            let mut x = Xref { sections: std::mem::take(&mut sections) };
            x.compact(data);
            sections = x.sections;
        }
    }
    if sections.is_empty() {
        return None;
    }
    let mut x = Xref { sections };
    trailer.retain(|k| k.as_bytes() != b"Prev" && k.as_bytes() != b"XRefStm");
    x.compact(data);
    Some((x, trailer))
}

/// The dictionary and body range of an xref stream at `off` (no decoding).
fn xref_stream_head(data: &[u8], off: usize) -> Option<(Dict, usize, usize)> {
    let mut p = Parser::new(data, off);
    let _ = p.obj_header()?;
    let d = match p.parse_object(0).ok()? {
        Object::Dict(d) => d,
        _ => return None,
    };
    if !d.is_type("XRef") && d.get("W").is_none() {
        return None;
    }
    if !p.expect_keyword(b"stream") {
        return None;
    }
    let mut s = p.pos;
    if data.get(s) == Some(&b'\r') {
        s += 1;
    }
    if data.get(s) == Some(&b'\n') {
        s += 1;
    }
    let len = match d.get("Length") {
        Some(Object::Int(n)) if *n >= 0 && s + (*n as usize) <= data.len() => *n as usize,
        _ => find(data, b"endstream", s)? - s,
    };
    Some(((*d).clone(), s, len))
}

fn xref_stream_section(data: &[u8], d: &Dict, s: usize, len: usize) -> Option<Section> {
    // Xref streams are never encrypted and use no indirect filter params in practice.
    let chain = filters::filter_chain(d, &|o| o.clone());
    let w: Vec<usize> = d.get("W")?.as_array()?.iter().map(|o| o.as_i64().unwrap_or(0).clamp(0, 8) as usize).collect();
    if w.len() < 3 {
        return None;
    }
    let w = [w[0], w[1], w[2]];
    let size = d.get("Size").and_then(|o| o.as_i64()).unwrap_or(0).max(0) as u32;
    let index: Vec<i64> = match d.get("Index").and_then(|o| o.as_array()) {
        Some(a) => a.iter().filter_map(|o| o.as_i64()).collect(),
        None => vec![0, size as i64],
    };
    let esize = w[0] + w[1] + w[2];
    let mut subs = Vec::new();
    let mut doff = 0usize;
    for pair in index.chunks(2) {
        if pair.len() < 2 {
            break;
        }
        let (Ok(first), Ok(count)) = (u32::try_from(pair[0].max(0)), u32::try_from(pair[1].max(0))) else { break };
        subs.push(StreamSub { first, count, data_off: doff });
        doff = doff.checked_add((count as usize).checked_mul(esize)?)?;
    }
    subs.sort_by_key(|s| s.first);
    let raw = &data[s..s + len];
    let data = decode_xref(raw, &chain, doff);
    // As many as there are, whatever it says.
    for s in &mut subs {
        s.count = s.count.min((data.len().saturating_sub(s.data_off) / esize.max(1)) as u32);
    }
    Some(Section::Stream { w, subs, data })
}

/// Large xref streams are on the critical path to the first page. Decode
/// independent blocks into the final table, using the existing sequential
/// filters for predictors, small streams and unexpected output sizes.
fn decode_xref(raw: &[u8], chain: &[FilterSpec], expected: usize) -> Arc<Vec<u8>> {
    if raw.len() >= 1 << 20
        && matches!(chain, [FilterSpec { filter: filters::Filter::Flate, params: None }])
        && expected <= raw.len().saturating_mul(8)
        && std::env::var_os("CORPETI_NO_PINFLATE").is_none()
    {
        // Do not trust /Size or /Index to allocate beyond a reasonable
        // multiple of the compressed data. Workers write disjoint ranges
        // directly into an OS-zeroed buffer without a mutex or extra copy.
        let mut table = vec![0u8; expected];
        let base = table.as_mut_ptr() as usize;
        let cap = table.len();
        let written = crate::inflate::inflate_parallel_each(
            raw,
            256 << 10,
            &|offset, bytes| {
                let start = offset as usize;
                let end = start.saturating_add(bytes.len());
                if end <= cap {
                    // SAFETY: `inflate_parallel_each` delivers non-overlapping
                    // `[offset, offset + bytes.len())` chunks within `0..cap`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + start) as *mut u8, bytes.len());
                    }
                }
            },
            &|_| {},
            &|| false,
        );
        if written == expected as u64 {
            return Arc::new(table);
        }
    }
    Arc::new(filters::decode_bytes(raw, chain))
}

/// Rebuild the xref by scanning the whole file for `N G obj`.
pub fn repair(data: &[u8]) -> (Xref, Dict) {
    repair_with(data, &|_| {})
}

/// Rebuild the object map by scanning the file. Stream bodies with a direct,
/// verifiable /Length are jumped over (never read), so binary data neither
/// costs time nor produces false "N G obj" matches; `release` is told about
/// ranges the scan is done with.
pub fn repair_with(data: &[u8], release: &dyn Fn(&[u8])) -> (Xref, Dict) {
    let mut map: HashMap<u32, Entry> = HashMap::default();
    let mut objstms = Vec::new();
    let mut trailer = Dict::new();
    let take_trailers = |from: usize, to: usize, trailer: &mut Dict| {
        let mut j = from;
        while let Some(t) = find(&data[..to], b"trailer", j) {
            j = t + 7;
            let mut pp = Parser::new(data, t + 7);
            if let Ok(Object::Dict(d)) = pp.parse_object(0) {
                if d.get("Root").is_some() {
                    for (k, v) in d.iter() {
                        trailer.insert(k.as_str(), v.clone());
                    }
                }
            }
        }
    };
    let mut released = 0usize;
    let mut i = 0;
    loop {
        let next = find(data, b"obj", i);
        let gap_end = next.unwrap_or(data.len());
        if gap_end > i {
            take_trailers(i, gap_end, &mut trailer);
        }
        let Some(p) = next else { break };
        if p >= released + (64 << 20) {
            release(&data[released..p]);
            released = p;
        }
        i = p + 3;
        // Must be followed by a delimiter/whitespace.
        if let Some(&c) = data.get(p + 3) {
            if crate::parse::is_regular(c) {
                continue;
            }
        }
        // Walk back: ws gen ws num.
        let mut q = p;
        while q > 0 && is_ws(data[q - 1]) {
            q -= 1;
        }
        let ge = q;
        while q > 0 && data[q - 1].is_ascii_digit() {
            q -= 1;
        }
        if q == ge || ge - q > 5 {
            continue;
        }
        let gs = q;
        while q > 0 && is_ws(data[q - 1]) {
            q -= 1;
        }
        if q == gs {
            continue;
        }
        let ne = q;
        while q > 0 && data[q - 1].is_ascii_digit() {
            q -= 1;
        }
        if q == ne || ne - q > 10 {
            continue;
        }
        if q > 0 && crate::parse::is_regular(data[q - 1]) {
            continue;
        }
        let num: u64 = std::str::from_utf8(&data[q..ne]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        let gen: u64 = std::str::from_utf8(&data[gs..ge]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        if num == 0 || num > u32::MAX as u64 {
            continue;
        }
        map.insert(num as u32, Entry::Offset { offset: q as u64, gen: gen as u16 });
        // Peek at the object: object streams and xref-stream trailers matter,
        // and stream bodies are skipped.
        let mut pp = Parser::new(data, p + 3);
        pp.skip_ws();
        if data[pp.pos..].starts_with(b"<<") {
            if let Ok(Object::Dict(d)) = pp.parse_object(0) {
                if d.is_type("ObjStm") {
                    objstms.push(num as u32);
                }
                if d.get("Root").is_some() {
                    for (k, v) in d.iter() {
                        trailer.insert(k.as_str(), v.clone());
                    }
                }
                if pp.expect_keyword(b"stream") {
                    let mut st = pp.pos;
                    if data.get(st) == Some(&b'\r') {
                        st += 1;
                    }
                    if data.get(st) == Some(&b'\n') {
                        st += 1;
                    }
                    if let Some(Object::Int(len)) = d.get("Length") {
                        let e = st.saturating_add((*len).max(0) as usize);
                        if e < data.len() {
                            let mut k = e;
                            while k < data.len() && k < e + 4 && is_ws(data[k]) {
                                k += 1;
                            }
                            if data[k..].starts_with(b"endstream") {
                                i = k + 9;
                            }
                        }
                    }
                }
            }
        }
    }
    trailer.retain(|k| k.as_bytes() != b"Prev" && k.as_bytes() != b"XRefStm");
    let mut x = Xref { sections: vec![Section::Map(map)] };
    // Register objects living inside object streams.
    if !objstms.is_empty() {
        let mut extra: HashMap<_, _> = HashMap::default();
        if let Section::Map(m) = &x.sections[0] {
            for &sn in &objstms {
                if let Some(Entry::Offset { offset, .. }) = m.get(&sn) {
                    // Parse the stream object directly from the file.
                    let mut pp = Parser::new(data, *offset as usize);
                    if pp.obj_header().is_none() {
                        continue;
                    }
                    let Ok(Object::Dict(d)) = pp.parse_object(0) else { continue };
                    if !pp.expect_keyword(b"stream") {
                        continue;
                    }
                    let mut s = pp.pos;
                    if data.get(s) == Some(&b'\r') {
                        s += 1;
                    }
                    if data.get(s) == Some(&b'\n') {
                        s += 1;
                    }
                    let Some(e) = find(data, b"endstream", s) else { continue };
                    let chain = filters::filter_chain(&d, &|o| o.clone());
                    let (mut r, _) = apply_chain(Box::new(&data[s..e]), &chain);
                    let mut dec = Vec::new();
                    let _ = r.read_to_end(&mut dec);
                    let n = d.get("N").and_then(|o| o.as_i64()).unwrap_or(0).max(0) as usize;
                    let first = d.get("First").and_then(|o| o.as_i64()).unwrap_or(0).max(0) as usize;
                    let stm = ObjStm::parse(dec, n, first);
                    for (idx, &(num, _)) in stm.index.iter().enumerate() {
                        if !m.contains_key(&num) {
                            extra.insert(num, Entry::InStream { stream: sn, index: idx as u32 });
                        }
                    }
                }
            }
        }
        if let Section::Map(m) = &mut x.sections[0] {
            m.extend(extra);
        }
    }
    if trailer.get("Root").is_none() {
        // Find a catalog.
        if let Section::Map(m) = &x.sections[0] {
            let mut nums: Vec<_> = m.iter().filter_map(|(k, e)| matches!(e, Entry::Offset { .. }).then_some(*k)).collect();
            nums.sort();
            for n in nums {
                if let Some(Entry::Offset { offset, .. }) = m.get(&n) {
                    let mut pp = Parser::new(data, *offset as usize);
                    if pp.obj_header().is_some() {
                        if let Ok(Object::Dict(d)) = pp.parse_object(0) {
                            if d.is_type("Catalog") {
                                trailer.insert("Root", Object::Ref(ObjRef::new(n, 0)));
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    (x, trailer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn large_xref_decode_matches_sequential_even_with_bad_size() {
        let mut state = 23u32;
        let mut data = Vec::new();
        for _ in 0..1_200_000 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            data.push(1);
            data.extend_from_slice(&state.to_be_bytes());
            data.extend_from_slice(&[0, 0]);
        }
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&data).unwrap();
        let compressed = enc.finish().unwrap();
        assert!(compressed.len() >= 4 << 20);
        let chain = [FilterSpec { filter: filters::Filter::Flate, params: None }];
        for expected in [data.len(), data.len() - 7, data.len() + 7] {
            assert!(*decode_xref(&compressed, &chain, expected) == data);
        }
    }
}
