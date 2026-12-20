//! Content stream lexer. Works over a streaming decoder with a bounded
//! window, so a gigabyte content stream is interpreted in O(window) memory.

use crate::object::{Dict, Object};
use crate::parse::{is_regular, parse_num, Num, Parser};
use crate::plan::{Atom, Kind, Place, Planner};
use crate::render::{Piece, UPath};
use std::io::Read;
use std::sync::Arc;

const WINDOW: usize = 1 << 20;
const MIN_AHEAD: usize = 64 * 1024;

pub struct ContentLexer<'a> {
    src: Option<Box<dyn Read + Send + 'a>>,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
    /// Bytes of decoded content consumed so far (for progress/budgets).
    pub consumed: u64,
    /// Something went up to the very end: it may have been cut there.
    hit_end: bool,
}

/// One operation: operator bytes and its operands.
pub struct Op<'b> {
    pub op: &'b [u8],
    pub args: &'b [Object],
    /// In place of an operator: a path, put together already.
    pub path: Option<(&'b UPath, &'b Piece)>,
}

pub struct InlineImage {
    pub dict: Dict,
    pub data: Arc<[u8]>,
}

impl<'a> ContentLexer<'a> {
    pub fn new(src: Box<dyn Read + Send + 'a>) -> Self {
        ContentLexer { src: Some(src), buf: Vec::new(), pos: 0, eof: false, consumed: 0, hit_end: false }
    }

    pub fn from_bytes(data: Vec<u8>) -> Self {
        ContentLexer { src: None, buf: data, pos: 0, eof: true, consumed: 0, hit_end: false }
    }

    /// Make sure at least `want` bytes are buffered past `pos` (unless EOF).
    fn ensure(&mut self, want: usize) {
        if self.eof || self.buf.len() - self.pos >= want {
            return;
        }
        // Compact.
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        let target = (want.max(WINDOW)).max(self.buf.len() + MIN_AHEAD);
        let Some(src) = self.src.as_mut() else {
            self.eof = true;
            return;
        };
        // A short read (for example a /Contents separator) must not
        // zero-fill the entire remainder of the window on every retry.
        let mut filled = self.buf.len();
        // Most forms are tiny: don't clear a large buffer for each.
        let mut step = 4096;
        while filled < target {
            if filled == self.buf.len() {
                self.buf.resize((filled + step).min(target), 0);
                step *= 2;
            }
            match src.read(&mut self.buf[filled..]) {
                Ok(0) | Err(_) => {
                    self.eof = true;
                    break;
                }
                Ok(n) => filled += n,
            }
        }
        self.buf.truncate(filled);
    }

    /// Read the next operator. Operands are pushed into `args` (cleared first).
    /// Returns the operator as a short byte string, or None at end.
    pub fn next(&mut self, args: &mut Vec<Object>, op: &mut [u8; 16]) -> Option<usize> {
        args.clear();
        self.next_append(args, op)
    }

    /// Append directly to a batch without copying each operator's operands
    /// through a second Vec. Keep the operand limit local to this operator.
    fn next_append(&mut self, args: &mut Vec<Object>, op: &mut [u8; 16]) -> Option<usize> {
        let start_args = args.len();
        loop {
            self.ensure(MIN_AHEAD);
            let mut lookahead = MIN_AHEAD;
            loop {
                // Parse one token from the window; if it runs into the end of a
                // non-final window, grow the window and retry.
                let start = self.pos;
                let mut p = Parser::new(&self.buf, self.pos);
                p.skip_ws();
                if p.at_end() {
                    self.consumed += (p.pos - start) as u64;
                    self.pos = p.pos;
                    if self.eof {
                        return None;
                    }
                    break;
                }
                let c = self.buf[p.pos];
                let tok_start = p.pos;
                let res: Tok = match c {
                    b'/' | b'(' | b'<' | b'[' => match p.parse_object(0) {
                        Ok(o) => Tok::Operand(o),
                        Err(_) => Tok::Skip,
                    },
                    b']' | b'>' | b')' | b'{' | b'}' => {
                        p.pos += 1;
                        Tok::Skip
                    }
                    _ => {
                        let t = p.token();
                        if t.is_empty() {
                            p.pos += 1;
                            Tok::Skip
                        } else if matches!(t[0], b'0'..=b'9' | b'+' | b'-' | b'.') {
                            match parse_num(t) {
                                Some(Num::Int(i)) => Tok::Operand(Object::Int(i)),
                                Some(Num::Real(r)) => Tok::Operand(Object::Real(r)),
                                None => Tok::Skip,
                            }
                        } else {
                            match t {
                                b"true" => Tok::Operand(Object::Bool(true)),
                                b"false" => Tok::Operand(Object::Bool(false)),
                                b"null" => Tok::Operand(Object::Null),
                                _ => Tok::Op(tok_start, p.pos),
                            }
                        }
                    }
                };
                let end = p.pos;
                if end >= self.buf.len() && !self.eof {
                    // Possibly truncated token: grow and retry.
                    lookahead *= 4;
                    self.ensure(self.buf.len() - self.pos + lookahead);
                    continue;
                }
                self.hit_end |= end >= self.buf.len();
                self.consumed += (end - start) as u64;
                self.pos = end;
                match res {
                    Tok::Operand(o) => {
                        if args.len() - start_args < 4096 {
                            args.push(o);
                        }
                    }
                    Tok::Skip => {}
                    Tok::Op(s, e) => {
                        let n = (e - s).min(16);
                        op[..n].copy_from_slice(&self.buf[s..s + n]);
                        return Some(n);
                    }
                }
                if self.buf.len() - self.pos < 4096 && !self.eof {
                    break; // refill
                }
            }
        }
    }

    /// Feed operations directly into `each` using the SIMD fast path until
    /// `each` returns false or an unsupported token is encountered.
    #[inline(always)]
    fn quick_each(&mut self, mut each: impl FnMut(&[u8], crate::quick::Numbers) -> bool) {
        let end = crate::quick::read(&self.buf, self.pos, &mut each);
        self.consumed += (end - self.pos) as u64;
        self.pos = end;
    }

    /// After `BI`: parse the inline image dictionary, `ID`, data and `EI`.
    pub fn inline_image(&mut self) -> Option<InlineImage> {
        self.ensure(MIN_AHEAD * 4);
        let mut p = Parser::new(&self.buf, self.pos);
        let mut dict = Dict::new();
        loop {
            p.skip_ws();
            if p.at_end() {
                self.hit_end = true;
                return None;
            }
            if self.buf[p.pos] == b'/' {
                let k = p.parse_name();
                let v = p.parse_object(0);
                self.hit_end |= p.at_end();
                dict.push(k, v.ok()?);
            } else {
                let t = p.token();
                if t == b"ID" {
                    break;
                }
                if t.is_empty() {
                    p.pos += 1;
                }
            }
        }
        // One whitespace byte after ID.
        if p.pos < self.buf.len() && crate::parse::is_ws(self.buf[p.pos]) {
            p.pos += 1;
        }
        let data_start = p.pos;
        self.consumed += (data_start - self.pos) as u64;
        self.pos = data_start;
        let expected = inline_len(&dict);
        // Search for EI.
        let mut window = MIN_AHEAD * 4;
        loop {
            self.ensure(window);
            let buf = &self.buf;
            let from = self.pos + expected.unwrap_or(0).min(buf.len() - self.pos);
            let mut found = None;
            let mut i = from;
            while i + 2 <= buf.len() {
                if buf[i] == b'E' && buf[i + 1] == b'I' {
                    let before_ok = i == self.pos || crate::parse::is_ws(buf[i - 1]) || expected.is_some();
                    let after_ok = i + 2 == buf.len() || !is_regular(buf[i + 2]);
                    if before_ok && after_ok {
                        found = Some(i);
                        break;
                    }
                }
                i += 1;
            }
            match found {
                Some(e) => {
                    let mut end = e;
                    if let Some(n) = expected {
                        end = (self.pos + n).min(e);
                    } else if end > self.pos && crate::parse::is_ws(buf[end - 1]) {
                        end -= 1;
                    }
                    let data: Arc<[u8]> = Arc::from(&buf[self.pos..end]);
                    self.consumed += (e + 2 - self.pos) as u64;
                    self.pos = e + 2;
                    return Some(InlineImage { dict, data });
                }
                None => {
                    if self.eof {
                        self.hit_end = true;
                        let data: Arc<[u8]> = Arc::from(&self.buf[self.pos..]);
                        self.pos = self.buf.len();
                        return Some(InlineImage { dict, data });
                    }
                    window *= 4;
                }
            }
        }
    }
}

enum Tok {
    Operand(Object),
    Op(usize, usize),
    Skip,
}

/// Exact byte length of an unfiltered inline image, if computable.
fn inline_len(d: &Dict) -> Option<usize> {
    if d.get2("F", "Filter").is_some() {
        return None;
    }
    let w = d.get2("W", "Width")?.as_i64()? as usize;
    let h = d.get2("H", "Height")?.as_i64()? as usize;
    let mask = d.get2("IM", "ImageMask").and_then(|o| o.as_bool()).unwrap_or(false);
    let bpc = if mask { 1 } else { d.get2("BPC", "BitsPerComponent").and_then(|o| o.as_i64()).unwrap_or(8) as usize };
    let n = if mask {
        1
    } else {
        match d.get2("CS", "ColorSpace").and_then(|o| o.as_name()) {
            Some(b"G") | Some(b"DeviceGray") | Some(b"CalGray") => 1,
            Some(b"RGB") | Some(b"DeviceRGB") | Some(b"CalRGB") => 3,
            Some(b"CMYK") | Some(b"DeviceCMYK") => 4,
            Some(b"I") | Some(b"Indexed") => 1,
            None => {
                if let Some(a) = d.get2("CS", "ColorSpace").and_then(|o| o.as_array()) {
                    if matches!(a.first().and_then(|o| o.as_name()), Some(b"I") | Some(b"Indexed")) {
                        1
                    } else {
                        return None;
                    }
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    };
    Some((w * n * bpc).div_ceil(8) * h)
}

/// A source of content-stream operations.
pub trait OpStream {
    /// The next one, in place in its batch. Lexers use the caller's buffers.
    fn next_view<'a>(&'a mut self, args: &'a mut Vec<Object>, op: &'a mut [u8; 16]) -> Option<Op<'a>>;

    /// Called right after a `BI` operator.
    fn inline_image(&mut self) -> Option<Arc<InlineImage>>;

    /// What comes next, as far as it is known: once for each batch, before
    /// anything in it.
    fn coming(&mut self) -> Option<&OpBatch> {
        None
    }

    /// See [`PipedOps::segment`].
    fn segment(&mut self, _light: &mut dyn FnMut(Ask) -> bool) -> Result<Segment, u32> {
        Err(u32::MAX)
    }

    /// The operator it is at in its batch.
    fn at(&self) -> u32 {
        0
    }
}

impl OpStream for ContentLexer<'_> {
    fn next_view<'a>(&'a mut self, args: &'a mut Vec<Object>, op: &'a mut [u8; 16]) -> Option<Op<'a>> {
        let n = self.next(args, op)?;
        Some(Op { op: &op[..n], args, path: None })
    }
    fn inline_image(&mut self) -> Option<Arc<InlineImage>> {
        ContentLexer::inline_image(self).map(Arc::new)
    }
}

/// Optimistic precomputed segment built on a `read_ahead` worker thread
/// (assuming all `gs` / `Do` ops inside are light).
struct PreSeg {
    from_atom: u32,
    last_atom: u32,
    from: Place,
    to: Place,
    needed: Arc<[u32]>,
    has_gs: bool,
    has_dos: bool,
}

/// A batch of lexed operations, produced on another thread.
#[derive(Default)]
pub struct OpBatch {
    ops: Vec<(u8, [u8; 16], u32)>,
    args: Vec<Object>,
    images: Vec<Option<Arc<InlineImage>>>,
    /// Paths, whose places among the operators are marked with `PATH`.
    paths: UPath,
    pieces: Vec<Piece>,
    /// Where XObjects are drawn: how many operators there are up to there, and
    /// where the name is in `args`.
    dos: Vec<(u32, u32)>,
    /// Where graphics states are applied: how many operators there are up to
    /// there, and where the first operand is in `args`.
    states: Vec<(u32, u32)>,
    /// Whether colors are set by name, as patterns are.
    patterns: bool,
    plan: Planner,
    /// Optimistically precomputed segments (populated on `read_ahead` threads).
    pre_segs: Vec<PreSeg>,
    /// Where the names of its fonts are in `args`, each once or a few times.
    fonts: Vec<u32>,
}

const PATH: u8 = 0;

const BATCH_OPS: usize = 2048;
const LONG_PATH: usize = 1 << 20;

/// A piece of content, read by itself.
pub struct Lexed {
    batches: std::collections::VecDeque<OpBatch>,
    /// It ended between two operations, so what follows was right to start
    /// where it did.
    clean: bool,
    text: Vec<u8>,
    pool: Option<Arc<parking_lot::Mutex<Vec<Vec<u8>>>>>,
}

impl Drop for Lexed {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            if self.text.capacity() >= PIECE && self.text.capacity() <= PIECE * 2 && Arc::strong_count(&pool) > 1 {
                let mut g = pool.lock();
                if g.len() < 16 {
                    g.push(std::mem::take(&mut self.text));
                }
            }
        }
    }
}

impl Lexed {
    fn new(text: Vec<u8>, pool: Option<Arc<parking_lot::Mutex<Vec<Vec<u8>>>>>) -> Lexed {
        let mut lex = ContentLexer::from_bytes(text);
        let mut batches = std::collections::VecDeque::new();
        let mut loose = false;
        loop {
            let mut b = OpBatch::with_capacity();
            let done = b.fill(&mut lex);
            if done {
                loose = b.args.len() != b.ops.iter().map(|o| o.2 as usize).sum::<usize>();
            }
            if !b.ops.is_empty() {
                b.preplan();
                batches.push_back(b);
            }
            if done {
                break;
            }
        }
        Lexed { batches, clean: !lex.hit_end && !loose, text: lex.buf, pool }
    }
}

pub type Pieces = std::sync::mpsc::Receiver<std::sync::mpsc::Receiver<Lexed>>;

const PIECE: usize = 512 << 10;
/// No more of it is read if there is nowhere to cut in so much.
const ENDLESS: usize = 256 << 20;

fn is_operator(w: &[u8]) -> bool {
    matches!(
        w,
        b"b" | b"B" | b"b*" | b"B*" | b"BMC" | b"BT" | b"BX" | b"c" | b"cm" | b"CS" | b"cs" | b"d" | b"d0" | b"d1" | b"Do" | b"DP" | b"EI" | b"EMC" | b"ET" | b"EX" | b"f" | b"F" | b"f*" | b"G" | b"g"
            | b"gs" | b"h" | b"i" | b"j" | b"J" | b"K" | b"k" | b"l" | b"m" | b"M" | b"MP" | b"n" | b"q" | b"Q" | b"re" | b"RG" | b"rg" | b"ri" | b"s" | b"S" | b"SC" | b"sc" | b"SCN" | b"scn" | b"sh"
            | b"T*" | b"Tc" | b"Td" | b"TD" | b"Tf" | b"Tj" | b"TJ" | b"TL" | b"Tm" | b"Tr" | b"Ts" | b"Tw" | b"Tz" | b"v" | b"w" | b"W" | b"W*" | b"y" | b"BDC"
    )
}

fn is_boundary_op(w: &[u8]) -> bool {
    matches!(w, b"Q" | b"ET" | b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" | b"Do" | b"sh")
}

/// Where content can be cut near the end: after a line that ends with what
/// looks like an operator. Prefers path/group-closing boundaries so paths are
/// rarely sliced in half across pieces.
fn cut(text: &[u8]) -> Option<usize> {
    let from = text.len() - text.len() / 4;
    let check = |i: usize, pred: fn(&[u8]) -> bool| {
        let word = text[..i].iter().rev().take(4).take_while(|c| c.is_ascii_alphabetic() || matches!(c, b'*' | b'0' | b'1')).count();
        // Not a name, or the end of something else.
        let alone = i == word || crate::parse::is_ws(text[i - word - 1]) || matches!(text[i - word - 1], b')' | b']' | b'>');
        (alone && pred(&text[i - word..i])).then_some(i + 1)
    };
    let after = |i: usize| check(i, is_operator);
    // Nothing but blanks there: cut before them.
    let last = text.iter().rposition(|&c| !crate::parse::is_ws(c));
    if let Some(i) = last.filter(|&i| i + 1 < from) {
        return after(i + 1).filter(|_| !text.contains(&b'%'));
    }
    let line = (from..text.len()).rev().filter(|&i| matches!(text[i], b'\n' | b'\r')).find_map(|i| check(i, is_boundary_op))
        .or_else(|| (from..text.len()).rev().filter(|&i| matches!(text[i], b'\n' | b'\r')).find_map(after));
    // All in one line. A comment would hide that its end was cut off.
    line.or_else(|| (from..text.len()).rev().filter(|&i| text[i] == b' ').find_map(|i| check(i, is_boundary_op)).filter(|_| !text.contains(&b'%')))
        .or_else(|| (from..text.len()).rev().filter(|&i| text[i] == b' ').find_map(after).filter(|_| !text.contains(&b'%')))
}

/// What the names in some content stand for.
pub struct Names<'a> {
    pub doc: &'a crate::document::Document,
    /// Looked at from the last to the first.
    pub res: Vec<Arc<crate::object::Dict>>,
}

impl Names<'_> {
    /// XObjects and graphics states that are used, each once.
    fn used(&self, l: &Lexed) -> Vec<crate::object::ObjRef> {
        let mut all = Vec::new();
        for (kind, xobjects) in [("XObject", true), ("ExtGState", false)] {
            let dicts: Vec<_> = self.res.iter().rev().filter_map(|r| Some(self.doc.resolve(r.get(kind)?))).collect();
            let find = |n: &[u8]| {
                let n = std::str::from_utf8(n).ok()?;
                dicts.iter().find_map(|d| d.as_dict()?.get(n))?.as_ref()
            };
            for b in &l.batches {
                match xobjects {
                    true => all.extend(b.xobjects_in(0, u32::MAX).filter_map(find)),
                    false => all.extend(b.states.iter().filter_map(|&(_, i)| find(b.args[i as usize].as_name()?))),
                }
            }
        }
        all.sort_unstable_by_key(|r| (r.num, r.gen));
        all.dedup();
        all
    }

    /// Have it at hand, with what is asked of every form.
    fn load(&self, r: crate::object::ObjRef) {
        let o = self.doc.get(r);
        if let Some(s) = o.as_stream() {
            for k in ["Resources", "Group", "OC"] {
                if let Some(Object::Ref(r)) = s.dict.get(k) {
                    self.doc.get(*r);
                }
            }
        }
    }
}

/// Read content on other threads: one decodes it and cuts it up, the rest
/// read the pieces, and then the objects used there: if they are late, whoever
/// draws reads those too. They stop when the receiver is dropped.
pub fn read_ahead<'s, 'e: 's>(sc: &'s std::thread::Scope<'s, 'e>, mut src: Box<dyn Read + Send + 'e>, names: Option<&'e Names<'e>>) -> Pieces {
    use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
    let readers = (std::thread::available_parallelism().map_or(2, |n| n.get()) * 3 / 5).clamp(1, 12);
    let (tx, pieces) = sync_channel(readers + 2);
    let (work_tx, work) = sync_channel::<(Vec<u8>, SyncSender<Lexed>)>(1);
    let work: std::sync::Arc<std::sync::Mutex<Receiver<_>>> = Arc::new(work.into());
    // Recycle raw text buffers once a clean piece has been lexed, avoiding
    // repeated 512 KiB allocations, zeroing, and page faults on huge streams.
    let free_bufs: Arc<parking_lot::Mutex<Vec<Vec<u8>>>> = Arc::new(parking_lot::Mutex::new(Vec::new()));
    for _ in 0..readers {
        let work = work.clone();
        let free_bufs = free_bufs.clone();
        sc.spawn(move || loop {
            let Ok((text, done)) = work.lock().unwrap().recv() else { return };
            let l = Lexed::new(text, Some(free_bufs.clone()));
            let used = names.map(|n| n.used(&l));
            if done.send(l).is_err() {
                continue;
            }
            if let Some((n, used)) = names.zip(used) {
                used.into_iter().for_each(|r| n.load(r));
            }
        });
    }
    sc.spawn(move || {
        let mut rest = Vec::new();
        loop {
            let want = (rest.len() * 2).max(PIECE);
            let mut text = free_bufs.lock().pop().unwrap_or_else(|| Vec::with_capacity(want));
            let mut n = rest.len();
            if text.len() < want {
                text.resize(want, 0);
            }
            if n > 0 {
                text[..n].copy_from_slice(&rest);
                rest.clear();
            }
            while n < want {
                match src.read(&mut text[n..want]) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => n += k,
                }
            }
            text.truncate(n);
            let full = n >= want;
            if full {
                match cut(&text) {
                    Some(at) => {
                        rest.extend_from_slice(&text[at..]);
                        text.truncate(at);
                    }
                    // Nothing can be made of blanks alone.
                    None if text.iter().all(|&c| crate::parse::is_ws(c)) => {
                        if text.capacity() <= PIECE * 2 {
                            let mut pool = free_bufs.lock();
                            if pool.len() < readers + 4 {
                                pool.push(text);
                            }
                        }
                        continue;
                    }
                    None if text.len() >= ENDLESS => return,
                    None => {
                        rest = text;
                        continue;
                    }
                }
            }
            let (done, slot) = sync_channel(1);
            if tx.send(slot).is_err() || work_tx.send((text, done)).is_err() || !full {
                return;
            }
        }
    });
    pieces
}

impl OpBatch {
    fn with_capacity() -> Self {
        OpBatch {
            ops: Vec::with_capacity(BATCH_OPS),
            args: Vec::with_capacity(BATCH_OPS * 2),
            plan: Planner::with_capacity(BATCH_OPS),
            ..Default::default()
        }
    }

    /// The names of the fonts it uses.
    pub fn fonts(&self) -> impl Iterator<Item = &[u8]> {
        self.fonts.iter().filter_map(|&i| self.args[i as usize].as_name())
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// How many XObjects it draws.
    pub fn xobjects(&self) -> usize {
        self.dos.len()
    }

    /// The names of those after operator `from` up to `to`.
    fn xobjects_in(&self, from: u32, to: u32) -> impl Iterator<Item = &[u8]> {
        let i = self.dos.partition_point(|d| d.0 <= from);
        self.dos[i..].iter().take_while(move |d| d.0 <= to).filter_map(|d| self.args[d.1 as usize].as_name())
    }

    /// Read operations into it, in place of what it had. True if those are
    /// the last.
    pub fn fill(&mut self, lex: &mut ContentLexer<'_>) -> bool {
        self.ops.clear();
        self.args.clear();
        self.paths.clear();
        self.pieces.clear();
        self.dos.clear();
        self.states.clear();
        self.patterns = false;
        self.fonts.clear();
        self.images.clear();
        self.plan.clear();
        self.pre_segs.clear();
        let mut op = [0u8; 16];
        // Path being put together. It has to start with a point: what goes
        // on from before is left to whoever knows what that was.
        let mut open: Option<Piece> = None;
        // Not within a path, unless it is endless: what is left of it would
        // have to be put together one point at a time.
        let mut left = LONG_PATH;
        while left > 0 {
            if self.ops.len() >= BATCH_OPS || left <= LONG_PATH - BATCH_OPS * 4 && open.is_none() {
                break;
            }
            // Fast SIMD path: consume whole runs of path and non-path ops
            // (including `/Name` and simple `(string)` operands) without
            // leaving the 64-byte SIMD window until the batch fills or a
            // complex token (array, dict, escape, BI) is encountered.
            lex.quick_each(|name, a| {
                if open.is_none() && a.all_numbers() && matches!(name, b"m" | b"re") {
                    open = Some(self.paths.begin());
                }
                if open.is_some() && a.all_numbers() && self.paths.op_with(name, |i| a.get(i)) {
                    left -= 1;
                    return left > 0;
                }
                if let Some(p) = open.take() {
                    self.close(Some(p));
                }
                left -= 1;
                let start = self.args.len();
                a.push_objects(&mut self.args);
                let mut op_buf = [0u8; 16];
                op_buf[..name.len()].copy_from_slice(name);
                self.ops.push((name.len() as u8, op_buf, (self.args.len() - start) as u32));
                self.record_op(name, start);
                left > 0 && self.ops.len() < BATCH_OPS && (left > LONG_PATH - BATCH_OPS * 4 || open.is_some())
            });
            if left == 0 || self.ops.len() >= BATCH_OPS || (left <= LONG_PATH - BATCH_OPS * 4 && open.is_none()) {
                break;
            }
            let start = self.args.len();
            left -= 1;
            let Some(n) = lex.next_append(&mut self.args, &mut op) else {
                self.close(open);
                self.plan.end();
                return true;
            };
            let name = &op[..n];
            if open.is_none() && matches!(name, b"m" | b"re") {
                open = Some(self.paths.begin());
            }
            if open.is_some() {
                if self.paths.op(name, &self.args[start..]) {
                    self.args.truncate(start);
                    continue;
                }
                self.close(open.take());
            }
            self.ops.push((n as u8, op, (self.args.len() - start) as u32));
            if name == b"BI" {
                self.images.push(lex.inline_image().map(Arc::new));
            }
            self.record_op(name, start);
        }
        self.close(open);
        self.plan.end();
        false
    }

    #[inline(always)]
    fn record_op(&mut self, name: &[u8], start: usize) {
        match name {
            b"Do" if self.args.len() > start => self.dos.push((self.ops.len() as u32, start as u32)),
            b"gs" if self.args.len() > start => self.states.push((self.ops.len() as u32, start as u32)),
            b"scn" | b"SCN" => self.patterns |= matches!(self.args.last(), Some(Object::Name(_))),
            b"Tf" if start < self.args.len() => {
                let known = |&i: &u32| self.args[i as usize].as_name() == self.args[start].as_name();
                if !self.fonts.iter().rev().take(4).any(known) {
                    self.fonts.push(start as u32);
                }
            }
            _ => {}
        }
        let weight = match name {
            b"Do" => 16,
            b"sh" | b"BI" => 32,
            b"Tj" | b"TJ" | b"'" => 4,
            _ => 1,
        };
        let first = if name == b"Tr" { self.args.get(start).and_then(|o| o.as_f64()) } else { None };
        let role = crate::plan::Role::of(name, &self.args[start..]);
        self.plan.add(name, false, role, first, weight, self.here());
    }

    /// Where it ends so far.
    fn here(&self) -> Place {
        Place { op: self.ops.len() as u32, arg: self.args.len() as u32, piece: self.pieces.len() as u32, image: self.images.len() as u32 }
    }

    /// Whether much of it can be drawn elsewhere.
    pub fn parts(&self) -> bool {
        self.atoms().iter().filter(|a| a.kind != Kind::Direct).map(|a| a.weight).sum::<u32>() >= LEAST
    }

    pub fn atoms(&self) -> &[Atom] {
        &self.plan.atoms
    }

    /// Precompute optimistic segments (assuming all `gs` and `Do` ops are light)
    /// off the main thread so `next_segment` avoids scanning atoms and running
    /// `plan::needed` on the main thread.
    fn preplan(&mut self) {
        self.pre_segs.clear();
        let atoms = &self.plan.atoms;
        let mut atom = 0usize;
        let mut needed = Vec::new();
        while atom < atoms.len() {
            if atoms[atom].kind == Kind::Direct {
                atom += 1;
                while atom < atoms.len() && atoms[atom - 1].open {
                    atom += 1;
                }
                continue;
            }
            let from_place = if atom == 0 { Place::default() } else { atoms[atom - 1].end };
            let (mut weight, mut good) = (0u32, None);
            let mut has_gs = false;
            let mut next_atom = atoms.len();
            for (i, a) in atoms.iter().enumerate().skip(atom) {
                if a.kind == Kind::Direct {
                    next_atom = i + 1;
                    break;
                }
                has_gs |= a.kind == Kind::Gs;
                weight += a.weight;
                if !a.open {
                    good = Some((i, weight, has_gs));
                    if weight >= SEGMENT {
                        next_atom = i + 1;
                        break;
                    }
                }
            }
            if let Some((last, w, gs)) = good.filter(|g| g.1 >= LEAST) {
                crate::plan::needed(&atoms[atom..=last], atom, &mut needed);
                let again = needed.len() as u32;
                if w - again >= LEAST.max(2 * again) {
                    let to = atoms[last].end;
                    let has_dos = self.dos.partition_point(|d| d.0 <= from_place.op) < self.dos.partition_point(|d| d.0 <= to.op);
                    self.pre_segs.push(PreSeg {
                        from_atom: atom as u32,
                        last_atom: last as u32,
                        from: from_place,
                        to,
                        needed: needed[..].into(),
                        has_gs: gs,
                        has_dos,
                    });
                    atom = last + 1;
                    continue;
                }
            }
            atom = next_atom;
            while atom < atoms.len() && atoms[atom - 1].open {
                atom += 1;
            }
        }
    }

    fn close(&mut self, open: Option<Piece>) {
        if let Some(p) = open {
            let p = self.paths.piece(p);
            let weight = 1 + p.len() as u32 / 8;
            // Before the operator that ended it, whose operands are in.
            self.pieces.push(p);
            self.ops.push((PATH, [0; 16], 0));
            let arg = self.atoms().last().map_or(0, |a| a.end.arg);
            self.plan.add(b"", true, Default::default(), None, weight, Place { arg, ..self.here() });
        }
    }

    fn op(&self, i: usize, args: std::ops::Range<usize>, piece: &mut usize) -> Op<'_> {
        let (n, op, _) = &self.ops[i];
        let path = (*n == PATH).then(|| {
            *piece += 1;
            (&self.paths, &self.pieces[*piece - 1])
        });
        Op { op: &op[..*n as usize], args: &self.args[args], path }
    }

    /// Its operators and their operands. Those already run have lost them.
    pub fn iter(&self) -> impl Iterator<Item = Op<'_>> {
        let (mut a, mut piece) = (0, 0);
        (0..self.ops.len()).map(move |i| {
            let from = a;
            a += self.ops[i].2 as usize;
            self.op(i, from..a, &mut piece)
        })
    }
}

enum Batches<'a> {
    /// Read on other threads, see [`read_ahead`].
    Sent(Pieces, std::collections::VecDeque<OpBatch>),
    Lexed(Option<ContentLexer<'a>>),
    Ahead(std::sync::Arc<crate::render::Ahead>),
    /// Only what there is.
    Part,
}

/// Operations read a batch at a time, so that what comes next can be seen.
pub struct PipedOps<'a> {
    from: Batches<'a>,
    cur: Option<Arc<OpBatch>>,
    /// How far it is through that batch, and where that ends.
    at: Place,
    end: u32,
    /// The step of its plan it is in, if it has got there.
    atom: usize,
    pre_idx: usize,
    needed: Vec<u32>,
}

/// Part of a batch that can be drawn elsewhere.
#[derive(Clone)]
pub struct Segment {
    pub batch: Arc<OpBatch>,
    pub from: Place,
    pub to: Place,
    /// The steps that matter to the state after it, see `plan::needed`.
    needed: Arc<[u32]>,
}

/// What has to be known of a step to hand it over.
pub enum Ask<'a> {
    /// The operands of a `gs`.
    State(&'a [Object]),
    /// The name of one.
    XObject(&'a [u8]),
}

/// With more XObjects than this in a batch, nobody asks about each.
pub const MANY: usize = 256;

/// About how much work to hand over at once, and how little is not worth it.
const SEGMENT: u32 = 1024;
const LEAST: u32 = 192;

impl Segment {
    /// What has to be done to have the state there is after it.
    pub fn states(&self) -> impl Iterator<Item = Op<'_>> {
        let b = &self.batch;
        self.needed.iter().rev().map(move |&i| {
            let e = b.atoms()[i as usize].end;
            let n = b.ops[e.op as usize - 1].2;
            b.op(e.op as usize - 1, (e.arg - n) as usize..e.arg as usize, &mut 0)
        })
    }

    /// The names of XObjects it draws.
    pub fn xobjects(&self) -> impl Iterator<Item = &[u8]> {
        self.batch.xobjects_in(self.from.op, self.to.op)
    }

    /// Whether any pattern color is set anywhere in this batch.
    pub fn has_patterns(&self) -> bool {
        self.batch.patterns
    }

    /// The names of patterns, each time one is chosen.
    pub fn patterns(&self) -> impl Iterator<Item = &[u8]> {
        self.ops(self.batch.patterns).filter(|o| matches!(o.0, b"scn" | b"SCN")).filter_map(|o| o.1.last()?.as_name())
    }

    /// All of its operators but for paths, if `any`.
    fn ops(&self, any: bool) -> impl Iterator<Item = (&[u8], &[Object])> {
        let b = &self.batch;
        let mut arg = self.from.arg as usize;
        let ops = if any { &b.ops[self.from.op as usize..self.to.op as usize] } else { &[] };
        ops.iter().filter(|o| o.0 != PATH).map(move |(n, op, args)| {
            let first = arg;
            arg += *args as usize;
            (&op[..*n as usize], &b.args[first..arg])
        })
    }
}

impl<'a> PipedOps<'a> {
    pub fn new(pieces: Pieces) -> Self {
        PipedOps { from: Batches::Sent(pieces, Default::default()), cur: None, at: Place::default(), end: 0, atom: 0, pre_idx: 0, needed: Vec::new() }
    }

    /// Being read on another thread.
    pub(crate) fn ahead(a: std::sync::Arc<crate::render::Ahead>) -> Self {
        PipedOps { from: Batches::Ahead(a), cur: None, at: Place::default(), end: 0, atom: 0, pre_idx: 0, needed: Vec::new() }
    }

    /// Lex on this thread.
    pub fn lexing(lex: ContentLexer<'a>) -> Self {
        PipedOps { from: Batches::Lexed(Some(lex)), cur: None, at: Place::default(), end: 0, atom: 0, pre_idx: 0, needed: Vec::new() }
    }

    pub fn part(s: &Segment) -> Self {
        PipedOps { from: Batches::Part, cur: Some(s.batch.clone()), at: s.from, end: s.to.op, atom: 0, pre_idx: 0, needed: Vec::new() }
    }

    /// What comes next, if it can be drawn elsewhere and is enough for that.
    /// It goes on after it. `light` tells if a `gs` is, or an XObject. If
    /// there is none, it says from which operator on there may be one.
    fn next_segment(&mut self, light: &mut dyn FnMut(Ask) -> bool) -> Result<Segment, u32> {
        let Some(b) = self.cur.as_ref().filter(|_| !matches!(self.from, Batches::Part) && self.at.op < self.end) else { return Err(0) };
        let atoms = b.atoms();
        while atoms.get(self.atom).is_some_and(|a| a.end.op <= self.at.op) {
            self.atom += 1;
        }
        // Fast path: accept precomputed segment built on a reader thread if its
        // `gs` and `Do` entries are all light.
        while b.pre_segs.get(self.pre_idx).is_some_and(|p| p.from_atom < self.atom as u32) {
            self.pre_idx += 1;
        }
        if let Some(p) = b.pre_segs.get(self.pre_idx).filter(|p| p.from_atom == self.atom as u32 && p.from.op == self.at.op) {
            let gs_ok = !p.has_gs || {
                let i = b.states.partition_point(|s| s.0 <= p.from.op);
                b.states[i..]
                    .iter()
                    .take_while(|s| s.0 <= p.to.op)
                    .all(|&(op_i, a0)| {
                        let n = b.ops[op_i as usize - 1].2 as usize;
                        light(Ask::State(&b.args[a0 as usize..a0 as usize + n]))
                    })
            };
            let do_ok = gs_ok && (!p.has_dos || b.dos.len() > MANY || b.xobjects_in(p.from.op, p.to.op).all(|n| light(Ask::XObject(n))));
            if do_ok {
                let s = Segment { batch: b.clone(), from: p.from, to: p.to, needed: p.needed.clone() };
                (self.at, self.atom, self.pre_idx) = (p.to, p.last_atom as usize + 1, self.pre_idx + 1);
                return Ok(s);
            }
        }
        // Where a step begins, or nowhere.
        let before = self.atom.checked_sub(1).map(|i| &atoms[i]);
        if before.map_or(0, |a| a.end.op) != self.at.op || before.is_some_and(|a| a.open) {
            return Err(atoms.iter().skip(self.atom).find(|a| !a.open).map_or(self.end, |a| a.end.op));
        }
        let few = b.dos.len() <= MANY;
        let (mut weight, mut good) = (0, None);
        let (mut from, mut upto) = (self.at.op, self.end);
        for (i, a) in atoms.iter().enumerate().skip(self.atom) {
            let here = std::mem::replace(&mut from, a.end.op);
            let fits = match a.kind {
                Kind::Direct => false,
                Kind::Gs => light(Ask::State(&b.args[a.end.arg as usize - b.ops[a.end.op as usize - 1].2 as usize..a.end.arg as usize])),
                Kind::Skip => !few || b.xobjects_in(here, a.end.op).all(|n| light(Ask::XObject(n))),
                Kind::State => true,
            };
            if !fits {
                upto = a.end.op;
                break;
            }
            weight += a.weight;
            if !a.open {
                good = Some((i, weight));
                if weight >= SEGMENT {
                    upto = a.end.op;
                    break;
                }
            }
        }
        let Some((last, weight)) = good.filter(|g| g.1 >= LEAST) else { return Err(upto) };
        // Those changes of state are gone through here as well.
        crate::plan::needed(&atoms[self.atom..=last], self.atom, &mut self.needed);
        let again = self.needed.len() as u32;
        if weight - again < LEAST.max(2 * again) {
            return Err(upto);
        }
        let s = Segment { batch: b.clone(), from: self.at, to: atoms[last].end, needed: self.needed[..].into() };
        (self.at, self.atom) = (s.to, last + 1);
        Ok(s)
    }

    /// Get another batch if this one is over.
    #[inline(always)]
    fn load(&mut self) -> Option<()> {
        if self.at.op < self.end { Some(()) } else { self.load_next() }
    }

    #[cold]
    fn load_next(&mut self) -> Option<()> {
        while self.at.op >= self.end {
            self.cur = Some(Arc::new(match &mut self.from {
                Batches::Part => return None,
                Batches::Sent(rx, ready) => {
                    let next = || rx.recv().ok()?.recv().ok();
                    while ready.is_empty() {
                        let mut p = next()?;
                        let mut more = 1;
                        while !p.clean {
                            // It was cut in the wrong place: join it with
                            // what follows, more each time.
                            let len = p.text.len();
                            (0..more).map_while(|_| next()).for_each(|n| p.text.extend_from_slice(&n.text));
                            if p.text.len() == len {
                                break; // that was all
                            }
                            let text = std::mem::take(&mut p.text);
                            let pool = p.pool.take();
                            p = Lexed::new(text, pool);
                            more *= 2;
                        }
                        *ready = std::mem::take(&mut p.batches);
                    }
                    ready.pop_front()?
                }
                Batches::Ahead(a) => a.next()?,
                Batches::Lexed(lex) => {
                    let mut b = self.cur.take().and_then(Arc::into_inner).or_else(|| SPARE.with_borrow_mut(|s| s.pop())).unwrap_or_default();
                    if b.fill(lex.as_mut()?) {
                        *lex = None;
                    }
                    b
                }
            }));
            self.end = self.cur.as_ref().map_or(0, |b| b.ops.len() as u32);
            self.at = Place::default();
            self.atom = 0;
            self.pre_idx = 0;
        }
        Some(())
    }
}

thread_local! {
    /// Batches of forms that are through. Pages can have tens of thousands.
    static SPARE: std::cell::RefCell<Vec<OpBatch>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl Drop for PipedOps<'_> {
    fn drop(&mut self) {
        let Some(mut b) = self.cur.take().and_then(Arc::into_inner).filter(|b| b.args.capacity() < 1 << 16 && matches!(self.from, Batches::Lexed(_))) else { return };
        b.args.clear();
        b.images.clear();
        // The thread may be ending.
        let _ = SPARE.try_with(|s| {
            let mut s = s.borrow_mut();
            if s.len() < 8 {
                s.push(b);
            }
        });
    }
}

impl OpStream for PipedOps<'_> {
    fn next_view<'a>(&'a mut self, _: &'a mut Vec<Object>, _: &'a mut [u8; 16]) -> Option<Op<'a>> {
        self.load()?;
        let batch = self.cur.as_ref()?;
        let (i, start) = (self.at.op as usize, self.at.arg as usize);
        self.at.op += 1;
        self.at.arg += batch.ops[i].2;
        let mut piece = self.at.piece as usize;
        let op = batch.op(i, start..self.at.arg as usize, &mut piece);
        self.at.piece = piece as u32;
        Some(op)
    }

    fn inline_image(&mut self) -> Option<Arc<InlineImage>> {
        self.at.image += 1;
        self.cur.as_ref()?.images.get(self.at.image as usize - 1)?.clone()
    }

    #[inline(always)]
    fn coming(&mut self) -> Option<&OpBatch> {
        if self.at.op != 0 && self.at.op < self.end || matches!(self.from, Batches::Part) {
            return None;
        }
        self.load()?;
        self.cur.as_deref()
    }

    fn segment(&mut self, light: &mut dyn FnMut(Ask) -> bool) -> Result<Segment, u32> {
        self.next_segment(light)
    }

    #[inline(always)]
    fn at(&self) -> u32 {
        self.at.op
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::Seg;

    #[test]
    fn borrowed_operands_and_inline_images_cross_batch_boundaries() {
        let mut bytes = b"1 2 w ".repeat(BATCH_OPS - 1);
        bytes.extend_from_slice(b"BI /W 1 /H 1 /CS /G /BPC 8 ID X EI (word) Tj Q");
        let mut stream = PipedOps::lexing(ContentLexer::from_bytes(bytes));
        let (mut args, mut op) = (Vec::new(), [0; 16]);
        for _ in 0..BATCH_OPS - 1 {
            let view = stream.next_view(&mut args, &mut op).unwrap();
            assert_eq!(view.op, b"w");
            assert!(matches!(view.args, [Object::Int(1), Object::Int(2)]));
        }
        assert_eq!(stream.next_view(&mut args, &mut op).unwrap().op, b"BI");
        assert_eq!(&*stream.inline_image().unwrap().data, b"X");
        let view = stream.next_view(&mut args, &mut op).unwrap();
        assert_eq!(view.op, b"Tj");
        assert_eq!(view.args[0].as_str_bytes().unwrap(), b"word");
        assert_eq!(stream.next_view(&mut args, &mut op).unwrap().op, b"Q");
        assert!(stream.next_view(&mut args, &mut op).is_none());
    }

    /// Blanks for longer than a piece, and what comes after them.
    #[test]
    fn blanks_are_let_go() {
        let mut text = b"1 w\n".to_vec();
        text.resize(5 * PIECE, 0);
        text.extend_from_slice(b"\n2 w\n");
        let pieces = std::thread::scope(|sc| {
            let all = read_ahead(sc, Box::new(&text[..]), None);
            all.iter().map(|p| p.recv().unwrap()).map(|l| (l.text.len(), l.batches.iter().map(|b| b.len()).sum::<usize>())).collect::<Vec<_>>()
        });
        assert_eq!(pieces.iter().map(|p| p.1).sum::<usize>(), 2);
        assert!(pieces.iter().map(|p| p.0).sum::<usize>() < 3 * PIECE, "{pieces:?}");
    }

    /// Paths put together in batches are those of their operators one by one.
    #[test]
    fn paths_are_the_same_put_together_or_not() {
        let mut text = String::from("5 5 l 1 2 m 3 4 m 5 6 l h 7 8 l S 1 1 m n 2 2 m 9 9 re W n ");
        for i in 0..3000 {
            text += &format!("{i} 1 m {i} 2 l 1 2 3 4 5 6 c 1 2 3 4 v 5 6 7 8 y {}", ["", "h ", "f ", "1 w ", "0 0 4 4 re B "][i % 5]);
        }
        let run = |stream: &mut dyn OpStream| {
            let (mut args, mut op) = (Vec::new(), [0; 16]);
            let (mut path, mut out) = (UPath::default(), Vec::new());
            while let Some(v) = stream.next_view(&mut args, &mut op) {
                if let Some((all, p)) = v.path {
                    path.append(all, p);
                } else if !path.op(v.op, v.args) {
                    out.push((v.op.to_vec(), path.segments().collect::<Vec<_>>(), path.current()));
                    if v.op != b"w" && v.op != b"W" {
                        path.clear();
                    }
                }
            }
            out
        };
        let one = run(&mut ContentLexer::from_bytes(text.clone().into_bytes()));
        assert_eq!(one.len(), 3 + 1 + 1800);
        assert!(one == run(&mut PipedOps::lexing(ContentLexer::from_bytes(text.into_bytes()))));
    }

    /// Whatever is written there, both ways to read it agree on every bit.
    #[test]
    fn reading_quickly_changes_nothing() {
        let mut seed = 1u64;
        let mut any = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let odd = [
            "-0", "-0.0", "-.0", "0.", ".", "-", "+", "--5", "+3.5", "-+2", "1.2.3", "12-3", "1e5", "-.5", "00012.500", "5abc", "true", "null", "/N", "/N#20x",
            "(a 1 l)", "[1 2 (x)]", "<41>", "<</A 1>>", "% 1 2 l\n", "999999999999999", "1234567890123456", "0.123456789012345", "0.1234567890123456",
            "000000000000000000000001", "123456789012345678901234567890.5", "\u{b}", "\u{b}7", "]", ">", "}", "é", "7/N", "8[1]", "9(x)",
        ];
        let ops = ["m", "l", "c", "v", "y", "h", "re", "m", "l", "c", "S", "f*", "q", "Q", "cm", "w", "rg", "'", "\"", "d0", "BT", "scn", "BDC", "l/N", "long", "n"];
        let spaces = [" ", " ", " ", " ", "\n", "\r\n", "\t", "  ", "\0", "\u{c}", "                                                                       "];
        for round in 0..400 {
            let mut text = String::new();
            for _ in 0..600 {
                for _ in 0..[0, 2, 2, 2, 6, 4, 9, 1][any(8)] {
                    if round % 4 > 0 && any([1, 400, 40, 8][round % 4]) == 0 {
                        text += odd[any(odd.len())];
                    } else {
                        let most = 10usize.pow(1 + any(7) as u32);
                        let whole = any(most);
                        let sign = ["", "-"][any(2)];
                        match any(3) {
                            0 => text += &format!("{sign}{whole}"),
                            1 => text += &format!("{sign}{whole}.{:0w$}", any(1000), w = 1 + any(8)),
                            _ => text += &format!("{sign}.{whole}"),
                        }
                    }
                    text += spaces[any(spaces.len())];
                }
                text += ops[any(ops.len())];
                text += spaces[any(spaces.len())];
            }
            let show = |a: &[Object]| a.iter().map(|o| match o {
                Object::Real(r) => format!("{:x} ", r.to_bits()),
                o => format!("{o:?} "),
            }).collect::<String>();
            let points = |p: &UPath| p.segments().map(|s| match s {
                Seg::M(x, y) | Seg::L(x, y) => format!("{:x} {:x} ", x.to_bits(), y.to_bits()),
                s => format!("{s:?} "),
            }).collect::<String>();
            let run = |stream: &mut dyn OpStream| {
                let (mut args, mut op) = (Vec::new(), [0; 16]);
                let (mut path, mut out) = (UPath::default(), Vec::new());
                while let Some(v) = stream.next_view(&mut args, &mut op) {
                    if let Some((all, p)) = v.path {
                        path.append(all, p);
                    } else if !path.op(v.op, v.args) {
                        out.push(format!("{} {}| {}", String::from_utf8_lossy(v.op), show(v.args), points(&path)));
                        path.clear();
                    }
                }
                out
            };
            let slow = run(&mut ContentLexer::from_bytes(text.clone().into_bytes()));
            let quick = run(&mut PipedOps::lexing(ContentLexer::from_bytes(text.clone().into_bytes())));
            let part = run(&mut PipedOps::lexing(ContentLexer::new(Box::new(text.as_bytes()))));
            for (i, s) in slow.iter().enumerate() {
                assert_eq!(Some(s), quick.get(i), "round {round}, operation {i}");
            }
            assert!(slow.len() == quick.len() && quick == part, "round {round}");
        }
    }

    /// Cut anywhere, content reads the same: in strings, images, comments.
    #[test]
    fn content_read_in_pieces_is_the_same() {
        let hard = [
            "(a line S\n that ) Tj (goes\n\\) on f\n) Tj ",
            "BI /W 2 /H 1 /CS /G /BPC 8 ID f\nEI ",
            "[(x) 3\n (y S\n)] TJ ",
            "/Name S\n 12 Tf ",
            "BI /W 900 /H 1 /CS /G /F f\n /BPC 8 ID abc f\n EI\n",
            "BI /W f\n ",
            "% comment f\n1 0 0 rg\n",
            "1 2 m\n3 4 l\nS\n",
        ];
        for mix in 0..5usize {
            let mut text = String::new();
            let mut i = mix;
            while text.len() < 3 * PIECE {
                text += hard[if mix == 3 { i % 2 } else { (i * 7 + i / 5) % [6, 7, 6, 2, 8][mix] }];
                i += 1;
            }
            if mix == 1 {
                text.insert_str(PIECE / 2, &format!(" ({}) Tj ", "in S\n".repeat(PIECE / 2)));
            } else if mix == 2 {
                text = text.replace('\n', " ").replace('%', "");
            }
            // What an interpreter sees: where a path is cut doesn't matter.
            let all = |s: &mut dyn OpStream| {
                let (mut args, mut op, mut out) = (Vec::new(), [0; 16], Vec::new());
                let mut path = UPath::default();
                while let Some(v) = s.next_view(&mut args, &mut op) {
                    if let Some((all, p)) = v.path {
                        path.append(all, p);
                        continue;
                    }
                    if path.op(v.op, v.args) {
                        continue;
                    }
                    let bi = v.op == b"BI";
                    let points = path.segments().collect::<Vec<_>>();
                    path.clear();
                    out.push(format!("{:?} {:?} {points:?}", String::from_utf8_lossy(v.op), v.args));
                    if bi {
                        out.push(format!("{:?}", s.inline_image().map(|i| i.data.to_vec())));
                    }
                }
                out
            };
            let one = all(&mut PipedOps::lexing(ContentLexer::from_bytes(text.clone().into_bytes())));
            let many = std::thread::scope(|sc| all(&mut PipedOps::new(read_ahead(sc, Box::new(text.as_bytes()), None))));
            if let Some(i) = (0..one.len().max(many.len())).find(|&i| one.get(i) != many.get(i)) {
                let short = |v: &Vec<String>| v.get(i).map(|s| s.chars().take(200).collect::<String>());
                panic!("mix {mix}, operation {i} of {}: {:?} in one go, {:?} in pieces", one.len(), short(&one), short(&many));
            }
        }
    }
}
