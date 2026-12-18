//! Content stream lexer. Works over a streaming decoder with a bounded
//! window, so a gigabyte content stream is interpreted in O(window) memory.

use crate::object::{Dict, Object};
use crate::parse::{is_regular, parse_num, Num, Parser};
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
}

/// One operation: operator bytes and its operands.
pub struct Op<'b> {
    pub op: &'b [u8],
    pub args: &'b [Object],
}

pub struct InlineImage {
    pub dict: Dict,
    pub data: Arc<[u8]>,
}

impl<'a> ContentLexer<'a> {
    pub fn new(src: Box<dyn Read + Send + 'a>) -> Self {
        ContentLexer { src: Some(src), buf: Vec::with_capacity(WINDOW), pos: 0, eof: false, consumed: 0 }
    }

    pub fn from_bytes(data: Vec<u8>) -> Self {
        ContentLexer { src: None, buf: data, pos: 0, eof: true, consumed: 0 }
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
        while self.buf.len() < target {
            let old = self.buf.len();
            self.buf.resize(target, 0);
            match src.read(&mut self.buf[old..]) {
                Ok(0) => {
                    self.buf.truncate(old);
                    self.eof = true;
                    break;
                }
                Ok(n) => self.buf.truncate(old + n),
                Err(_) => {
                    self.buf.truncate(old);
                    self.eof = true;
                    break;
                }
            }
        }
    }

    /// Read the next operator. Operands are pushed into `args` (cleared first).
    /// Returns the operator as a short byte string, or None at end.
    pub fn next(&mut self, args: &mut Vec<Object>, op: &mut [u8; 16]) -> Option<usize> {
        args.clear();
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
                self.consumed += (end - start) as u64;
                self.pos = end;
                match res {
                    Tok::Operand(o) => {
                        if args.len() < 4096 {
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

    /// After `BI`: parse the inline image dictionary, `ID`, data and `EI`.
    pub fn inline_image(&mut self) -> Option<InlineImage> {
        self.ensure(MIN_AHEAD * 4);
        let mut p = Parser::new(&self.buf, self.pos);
        let mut dict = Dict::new();
        loop {
            p.skip_ws();
            if p.at_end() {
                return None;
            }
            if self.buf[p.pos] == b'/' {
                let k = p.parse_name();
                let v = p.parse_object(0).ok()?;
                dict.entries.push((k, v));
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
    fn next_op(&mut self, args: &mut Vec<Object>, op: &mut [u8; 16]) -> Option<usize>;
    /// Called right after a `BI` operator.
    fn inline_image(&mut self) -> Option<InlineImage>;
}

impl OpStream for ContentLexer<'_> {
    fn next_op(&mut self, args: &mut Vec<Object>, op: &mut [u8; 16]) -> Option<usize> {
        self.next(args, op)
    }
    fn inline_image(&mut self) -> Option<InlineImage> {
        ContentLexer::inline_image(self)
    }
}

/// A batch of lexed operations, produced on another thread.
pub struct OpBatch {
    ops: Vec<(u8, [u8; 16], u32)>,
    args: Vec<Object>,
    images: std::collections::VecDeque<Option<InlineImage>>,
}

const BATCH_OPS: usize = 8192;

/// Lex `lex` to completion on the current thread, sending batches. Stops
/// early when the receiver hangs up.
pub fn produce(mut lex: ContentLexer<'_>, tx: std::sync::mpsc::SyncSender<OpBatch>) {
    let mut args = Vec::with_capacity(16);
    let mut opb = [0u8; 16];
    loop {
        let mut b = OpBatch { ops: Vec::with_capacity(BATCH_OPS), args: Vec::with_capacity(BATCH_OPS * 2), images: Default::default() };
        let mut done = false;
        while b.ops.len() < BATCH_OPS {
            let Some(n) = lex.next(&mut args, &mut opb) else {
                done = true;
                break;
            };
            b.ops.push((n as u8, opb, args.len() as u32));
            b.args.append(&mut args);
            if &opb[..n] == b"BI" {
                b.images.push_back(lex.inline_image());
            }
        }
        if (!b.ops.is_empty() && tx.send(b).is_err()) || done {
            return;
        }
    }
}

/// Consumer side of [`produce`].
pub struct PipedOps {
    rx: std::sync::mpsc::Receiver<OpBatch>,
    cur: Option<OpBatch>,
    i: usize,
    a: usize,
}

impl PipedOps {
    pub fn new(rx: std::sync::mpsc::Receiver<OpBatch>) -> Self {
        PipedOps { rx, cur: None, i: 0, a: 0 }
    }
}

impl OpStream for PipedOps {
    fn next_op(&mut self, args: &mut Vec<Object>, op: &mut [u8; 16]) -> Option<usize> {
        args.clear();
        loop {
            if let Some(b) = &mut self.cur {
                if self.i < b.ops.len() {
                    let (n, o, na) = b.ops[self.i];
                    self.i += 1;
                    *op = o;
                    let na = na as usize;
                    args.extend(b.args[self.a..self.a + na].iter_mut().map(std::mem::take));
                    self.a += na;
                    return Some(n as usize);
                }
            }
            self.cur = Some(self.rx.recv().ok()?);
            self.i = 0;
            self.a = 0;
        }
    }
    fn inline_image(&mut self) -> Option<InlineImage> {
        self.cur.as_mut()?.images.pop_front().flatten()
    }
}
