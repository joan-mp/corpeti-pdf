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
        // A short read (for example a /Contents separator) must not
        // zero-fill the entire remainder of the window on every retry.
        let mut filled = self.buf.len();
        self.buf.resize(target, 0);
        while filled < target {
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
                dict.push(k, v);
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
    /// A borrowed view lets the interpreter consume a pipelined batch in
    /// place. Streaming lexers use the caller's scratch buffers instead.
    fn next_view<'a>(&'a mut self, args: &'a mut Vec<Object>, op: &'a mut [u8; 16]) -> Option<Op<'a>> {
        let n = self.next_op(args, op)?;
        Some(Op { op: &op[..n], args })
    }

    /// Called right after a `BI` operator.
    fn inline_image(&mut self) -> Option<InlineImage>;

    /// The batch that the next operation is the first of, if that is so.
    fn fresh(&mut self) -> Option<&OpBatch> {
        None
    }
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

const BATCH_OPS: usize = 2048;

/// Lex `lex` to completion on the current thread, sending batches. Stops
/// early when the receiver hangs up.
pub fn produce(mut lex: ContentLexer<'_>, tx: std::sync::mpsc::SyncSender<OpBatch>) {
    loop {
        let (b, done) = batch(&mut lex);
        if (!b.ops.is_empty() && tx.send(b).is_err()) || done {
            return;
        }
    }
}

/// The next operations, and whether they are the last.
fn batch(lex: &mut ContentLexer<'_>) -> (OpBatch, bool) {
    let mut opb = [0u8; 16];
    {
        let mut b = OpBatch { ops: Vec::with_capacity(BATCH_OPS), args: Vec::with_capacity(BATCH_OPS * 2), images: Default::default() };
        let mut done = false;
        while b.ops.len() < BATCH_OPS {
            let start = b.args.len();
            let Some(n) = lex.next_append(&mut b.args, &mut opb) else {
                done = true;
                break;
            };
            b.ops.push((n as u8, opb, (b.args.len() - start) as u32));
            if &opb[..n] == b"BI" {
                b.images.push_back(lex.inline_image());
            }
        }
        (b, done)
    }
}

impl OpBatch {
    /// Its operators and their operands. Those already run have lost them.
    pub fn iter(&self) -> impl Iterator<Item = Op<'_>> {
        let mut a = 0;
        self.ops.iter().map(move |(n, op, c)| {
            let from = a;
            a += *c as usize;
            Op { op: &op[..*n as usize], args: &self.args[from..a] }
        })
    }
}

enum Batches<'a> {
    /// Lexed on another thread, see [`produce`].
    Sent(std::sync::mpsc::Receiver<OpBatch>),
    Lexed(Option<ContentLexer<'a>>),
}

/// Operations read a batch at a time, so that what comes next can be seen.
pub struct PipedOps<'a> {
    from: Batches<'a>,
    fresh: bool,
    cur: Option<OpBatch>,
    i: usize,
    a: usize,
}

impl<'a> PipedOps<'a> {
    pub fn new(rx: std::sync::mpsc::Receiver<OpBatch>) -> Self {
        PipedOps { from: Batches::Sent(rx), fresh: false, cur: None, i: 0, a: 0 }
    }

    /// Lex on this thread.
    pub fn lexing(lex: ContentLexer<'a>) -> Self {
        PipedOps { from: Batches::Lexed(Some(lex)), fresh: false, cur: None, i: 0, a: 0 }
    }

    /// Get another batch if this one is over.
    #[inline]
    fn load(&mut self) -> Option<()> {
        while self.cur.as_ref().is_none_or(|b| self.i >= b.ops.len()) {
            self.cur = Some(match &mut self.from {
                Batches::Sent(rx) => rx.recv().ok()?,
                Batches::Lexed(lex) => {
                    let (b, done) = batch(lex.as_mut()?);
                    if done {
                        *lex = None;
                    }
                    b
                }
            });
            self.fresh = true;
            self.i = 0;
            self.a = 0;
        }
        Some(())
    }

    fn advance(&mut self) -> Option<(&mut OpBatch, usize, std::ops::Range<usize>)> {
        self.load()?;
        let batch = self.cur.as_mut()?;
        let i = self.i;
        let start = self.a;
        self.i += 1;
        self.a += batch.ops[i].2 as usize;
        Some((batch, i, start..self.a))
    }
}

impl OpStream for PipedOps<'_> {
    fn fresh(&mut self) -> Option<&OpBatch> {
        self.load()?;
        std::mem::take(&mut self.fresh).then_some(self.cur.as_ref()?)
    }

    fn next_op(&mut self, args: &mut Vec<Object>, op: &mut [u8; 16]) -> Option<usize> {
        args.clear();
        let (batch, i, range) = self.advance()?;
        let (n, o, _) = batch.ops[i];
        *op = o;
        args.extend(batch.args[range].iter_mut().map(std::mem::take));
        Some(n as usize)
    }

    fn next_view<'a>(&'a mut self, _: &'a mut Vec<Object>, _: &'a mut [u8; 16]) -> Option<Op<'a>> {
        let (batch, i, range) = self.advance()?;
        let (n, op, _) = &batch.ops[i];
        Some(Op { op: &op[..*n as usize], args: &batch.args[range] })
    }

    fn inline_image(&mut self) -> Option<InlineImage> {
        self.cur.as_mut()?.images.pop_front().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_operands_and_inline_images_cross_batch_boundaries() {
        let mut bytes = b"1 2 m ".repeat(BATCH_OPS - 1);
        bytes.extend_from_slice(b"BI /W 1 /H 1 /CS /G /BPC 8 ID X EI (word) Tj Q");
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        produce(ContentLexer::from_bytes(bytes), tx);
        let mut stream = PipedOps::new(rx);
        let (mut args, mut op) = (Vec::new(), [0; 16]);
        for _ in 0..BATCH_OPS - 1 {
            let view = stream.next_view(&mut args, &mut op).unwrap();
            assert_eq!(view.op, b"m");
            assert!(matches!(view.args, [Object::Int(1), Object::Int(2)]));
        }
        assert_eq!(stream.next_view(&mut args, &mut op).unwrap().op, b"BI");
        assert_eq!(&*stream.inline_image().unwrap().data, b"X");
        let view = stream.next_view(&mut args, &mut op).unwrap();
        assert_eq!(view.op, b"Tj");
        assert_eq!(view.args[0].as_str_bytes().unwrap(), b"word");
        assert_eq!(stream.next_op(&mut args, &mut op), Some(1));
        assert_eq!(op[0], b'Q');
        assert!(args.is_empty());
        assert!(stream.next_view(&mut args, &mut op).is_none());
    }
}
