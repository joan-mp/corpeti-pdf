//! Stream filters. Flate (the one that carries gigabytes) and predictors are
//! true streaming `Read` adapters so huge streams never need to be resident;
//! the rare legacy filters decode in one go.

use crate::object::{Dict, Object};
use flate2::{Decompress, FlushDecompress, Status};
use std::io::{self, Read};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Flate,
    Brotli,
    Lzw,
    Ascii85,
    AsciiHex,
    RunLength,
    Dct,
    Jpx,
    Jbig2,
    Ccitt,
    Crypt,
    Unknown,
}

impl Filter {
    pub fn from_name(n: &[u8]) -> Filter {
        match n {
            b"FlateDecode" | b"Fl" => Filter::Flate,
            b"BrotliDecode" => Filter::Brotli,
            b"LZWDecode" | b"LZW" => Filter::Lzw,
            b"ASCII85Decode" | b"A85" => Filter::Ascii85,
            b"ASCIIHexDecode" | b"AHx" => Filter::AsciiHex,
            b"RunLengthDecode" | b"RL" => Filter::RunLength,
            b"DCTDecode" | b"DCT" => Filter::Dct,
            b"JPXDecode" => Filter::Jpx,
            b"JBIG2Decode" => Filter::Jbig2,
            b"CCITTFaxDecode" | b"CCF" => Filter::Ccitt,
            b"Crypt" => Filter::Crypt,
            _ => Filter::Unknown,
        }
    }
    /// Image codecs terminate a filter chain: their output is pixels.
    pub fn is_image_codec(self) -> bool {
        matches!(self, Filter::Dct | Filter::Jpx | Filter::Jbig2 | Filter::Ccitt)
    }
}

#[derive(Clone, Debug)]
pub struct FilterSpec {
    pub filter: Filter,
    pub params: Option<Dict>,
}

/// Extract the filter chain of a stream dictionary. `resolve` turns references into objects.
pub fn filter_chain(dict: &Dict, resolve: &dyn Fn(&Object) -> Object) -> Vec<FilterSpec> {
    let f = dict.get2("Filter", "F").map(resolve).unwrap_or(Object::Null);
    let p = dict.get2("DecodeParms", "DP").map(resolve).unwrap_or(Object::Null);
    let names: Vec<Object> = match &f {
        Object::Name(_) => vec![f.clone()],
        Object::Array(a) => a.iter().map(resolve).collect(),
        _ => vec![],
    };
    let params: Vec<Object> = match &p {
        Object::Array(a) => a.iter().map(resolve).collect(),
        Object::Dict(_) => vec![p.clone()],
        _ => vec![],
    };
    names
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let filter = Filter::from_name(n.as_name()?);
            let params = params.get(i).and_then(|o| o.as_dict()).cloned();
            Some(FilterSpec { filter, params })
        })
        .collect()
}

fn param_i(p: &Option<Dict>, k: &str, def: i64) -> i64 {
    p.as_ref().and_then(|d| d.get(k)).and_then(|o| o.as_i64()).unwrap_or(def)
}

/// Whether what is packed here begins as something a hundred times as long.
pub fn swells(packed: &[u8]) -> bool {
    let mut d = Decompress::new(true);
    let mut out = vec![0; 400 << 10];
    let _ = d.decompress(&packed[..packed.len().min(4 << 10)], &mut out, FlushDecompress::None);
    d.total_out() as usize == out.len()
}

/// Wrap `src` with the non-image filters of `chain`. Returns the reader and,
/// if the chain ends with an image codec, that codec's spec.
pub fn apply_chain<'a>(
    mut src: Box<dyn Read + Send + 'a>,
    chain: &[FilterSpec],
) -> (Box<dyn Read + Send + 'a>, Option<FilterSpec>) {
    for (i, spec) in chain.iter().enumerate() {
        if spec.filter.is_image_codec() {
            // Anything after an image codec is meaningless; hand the codec back.
            return (src, Some(spec.clone()));
        }
        src = match spec.filter {
            Filter::Flate => with_predictor(Box::new(FlateReader::new(src)), &spec.params),
            Filter::Brotli => with_predictor(Box::new(brotli_decompressor::Decompressor::new(src, 4096)), &spec.params),
            Filter::Lzw => {
                let early = param_i(&spec.params, "EarlyChange", 1) != 0;
                with_predictor(Box::new(WholeReader::new(src, move |d| lzw_decode(d, early))), &spec.params)
            }
            Filter::Ascii85 => Box::new(WholeReader::new(src, ascii85_decode)),
            Filter::AsciiHex => Box::new(WholeReader::new(src, asciihex_decode)),
            Filter::RunLength => Box::new(WholeReader::new(src, runlength_decode)),
            Filter::Crypt => src, // identity crypt filter (decryption already applied)
            _ => {
                let _ = i;
                src
            }
        };
    }
    (src, None)
}

pub fn with_predictor<'a>(r: Box<dyn Read + Send + 'a>, params: &Option<Dict>) -> Box<dyn Read + Send + 'a> {
    let pred = param_i(params, "Predictor", 1);
    if pred <= 1 {
        return r;
    }
    let colors = param_i(params, "Colors", 1).clamp(1, 64) as usize;
    let bpc = param_i(params, "BitsPerComponent", 8).clamp(1, 16) as usize;
    let columns = param_i(params, "Columns", 1).clamp(1, 1 << 24) as usize;
    Box::new(PredictorReader::new(r, pred as u32, colors, bpc, columns))
}

// ---------------------------------------------------------------- Flate

pub struct FlateReader<R: Read> {
    inner: R,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    eof_in: bool,
    dec: Option<Decompress>,
    done: bool,
}

impl<R: Read> FlateReader<R> {
    pub fn new(inner: R) -> Self {
        FlateReader { inner, buf: vec![0; 64 * 1024], pos: 0, len: 0, eof_in: false, dec: None, done: false }
    }
    fn fill(&mut self) -> io::Result<()> {
        if self.pos > 0 && self.pos < self.len {
            self.buf.copy_within(self.pos..self.len, 0);
        }
        self.len -= self.pos;
        self.pos = 0;
        while self.len < self.buf.len() && !self.eof_in {
            match self.inner.read(&mut self.buf[self.len..]) {
                Ok(0) => self.eof_in = true,
                Ok(n) => {
                    self.len += n;
                    if self.len >= 2 {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

impl<R: Read> Read for FlateReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.done || out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.pos >= self.len && !self.eof_in {
                self.fill()?;
            }
            if self.dec.is_none() {
                if self.len - self.pos < 2 && !self.eof_in {
                    self.fill()?;
                }
                let b = &self.buf[self.pos..self.len];
                // zlib header check: CM=8 and FCHECK.
                let zlib = b.len() >= 2 && (b[0] & 0x0F) == 8 && ((b[0] as u16) << 8 | b[1] as u16) % 31 == 0;
                // Past the header: some streams reach further back than the
                // window it declares.
                self.pos += if zlib { 2 } else { 0 };
                self.dec = Some(Decompress::new(false));
            }
            let dec = self.dec.as_mut().unwrap();
            let in_before = dec.total_in();
            let out_before = dec.total_out();
            let flush = if self.eof_in { FlushDecompress::Finish } else { FlushDecompress::None };
            let res = dec.decompress(&self.buf[self.pos..self.len], out, flush);
            let consumed = (dec.total_in() - in_before) as usize;
            let produced = (dec.total_out() - out_before) as usize;
            self.pos += consumed;
            match res {
                Ok(Status::StreamEnd) => {
                    self.done = true;
                    return Ok(produced);
                }
                Ok(_) => {
                    if produced > 0 {
                        return Ok(produced);
                    }
                    if consumed == 0 && self.eof_in && self.pos >= self.len {
                        // Truncated stream: deliver what we have.
                        self.done = true;
                        return Ok(0);
                    }
                    if consumed == 0 && self.pos < self.len && self.eof_in {
                        self.done = true;
                        return Ok(0);
                    }
                }
                Err(_) => {
                    // Corrupt data: keep whatever was decoded.
                    self.done = true;
                    return Ok(produced);
                }
            }
        }
    }
}

// ---------------------------------------------------------------- Predictors

pub struct PredictorReader<R: Read> {
    inner: R,
    png: bool,
    bpp: usize,
    colors: usize,
    bpc: usize,
    rowlen: usize,
    prev: Vec<u8>,
    cur: Vec<u8>,
    out_pos: usize,
    out_len: usize,
    eof: bool,
}

impl<R: Read> PredictorReader<R> {
    fn new(inner: R, pred: u32, colors: usize, bpc: usize, columns: usize) -> Self {
        let rowlen = (colors * bpc * columns + 7) / 8;
        PredictorReader {
            inner,
            png: pred >= 10,
            bpp: ((colors * bpc) + 7) / 8,
            colors,
            bpc,
            rowlen,
            prev: vec![0; rowlen],
            cur: vec![0; rowlen + 1],
            out_pos: 0,
            out_len: 0,
            eof: false,
        }
    }

    fn next_row(&mut self) -> io::Result<bool> {
        let need = if self.png { self.rowlen + 1 } else { self.rowlen };
        let mut got = 0;
        while got < need {
            match self.inner.read(&mut self.cur[got..need]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        if got == 0 || (self.png && got < 2) {
            return Ok(false);
        }
        for b in &mut self.cur[got..need] {
            *b = 0;
        }
        if self.png {
            let ft = self.cur[0];
            let bpp = self.bpp;
            let (row, prev) = (&mut self.cur[1..need], &self.prev[..]);
            match ft {
                1 => {
                    for i in bpp..row.len() {
                        row[i] = row[i].wrapping_add(row[i - bpp]);
                    }
                }
                2 => {
                    for i in 0..row.len() {
                        row[i] = row[i].wrapping_add(prev[i]);
                    }
                }
                3 => {
                    for i in 0..row.len() {
                        let left = if i >= bpp { row[i - bpp] as u16 } else { 0 };
                        row[i] = row[i].wrapping_add(((left + prev[i] as u16) / 2) as u8);
                    }
                }
                4 => {
                    for i in 0..row.len() {
                        let a = if i >= bpp { row[i - bpp] as i16 } else { 0 };
                        let b = prev[i] as i16;
                        let c = if i >= bpp { prev[i - bpp] as i16 } else { 0 };
                        let p = a + b - c;
                        let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                        let pr = if pa <= pb && pa <= pc {
                            a
                        } else if pb <= pc {
                            b
                        } else {
                            c
                        };
                        row[i] = row[i].wrapping_add(pr as u8);
                    }
                }
                _ => {}
            }
            self.prev.copy_from_slice(&self.cur[1..need]);
            self.out_pos = 1;
            self.out_len = need;
        } else {
            // TIFF predictor 2: horizontal differencing.
            let row = &mut self.cur[..need];
            if self.bpc == 8 {
                for i in self.colors..row.len() {
                    row[i] = row[i].wrapping_add(row[i - self.colors]);
                }
            } else if self.bpc == 16 {
                let n = row.len() / 2;
                for i in self.colors..n {
                    let a = u16::from_be_bytes([row[2 * i], row[2 * i + 1]]);
                    let b = u16::from_be_bytes([row[2 * (i - self.colors)], row[2 * (i - self.colors) + 1]]);
                    let v = a.wrapping_add(b).to_be_bytes();
                    row[2 * i] = v[0];
                    row[2 * i + 1] = v[1];
                }
            } else {
                // Generic sub-byte components.
                let bpc = self.bpc;
                let total = row.len() * 8 / bpc;
                let mask = (1u32 << bpc) - 1;
                let get = |r: &[u8], i: usize| -> u32 {
                    let bit = i * bpc;
                    let byte = bit / 8;
                    let shift = 8 - bpc - (bit % 8);
                    ((r[byte] as u32) >> shift) & mask
                };
                for i in self.colors..total {
                    let v = (get(row, i) + get(row, i - self.colors)) & mask;
                    let bit = i * bpc;
                    let byte = bit / 8;
                    let shift = 8 - bpc - (bit % 8);
                    row[byte] = (row[byte] & !((mask << shift) as u8)) | ((v << shift) as u8);
                }
            }
            self.out_pos = 0;
            self.out_len = need;
        }
        Ok(true)
    }
}

impl<R: Read> Read for PredictorReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < out.len() {
            if self.out_pos >= self.out_len {
                if self.eof || !self.next_row()? {
                    self.eof = true;
                    break;
                }
            }
            let k = (self.out_len - self.out_pos).min(out.len() - n);
            out[n..n + k].copy_from_slice(&self.cur[self.out_pos..self.out_pos + k]);
            self.out_pos += k;
            n += k;
        }
        Ok(n)
    }
}

// ---------------------------------------------------------------- whole-buffer filters

/// Reads all of `inner`, decodes it with `f`, and serves the result.
pub struct WholeReader<'a, F: FnOnce(&[u8]) -> Vec<u8>> {
    inner: Option<Box<dyn Read + Send + 'a>>,
    f: Option<F>,
    out: Vec<u8>,
    pos: usize,
}

impl<'a, F: FnOnce(&[u8]) -> Vec<u8>> WholeReader<'a, F> {
    pub fn new(inner: Box<dyn Read + Send + 'a>, f: F) -> Self {
        WholeReader { inner: Some(inner), f: Some(f), out: Vec::new(), pos: 0 }
    }
}

impl<'a, F: FnOnce(&[u8]) -> Vec<u8>> Read for WholeReader<'a, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(mut r) = self.inner.take() {
            let mut data = Vec::new();
            let _ = r.read_to_end(&mut data);
            self.out = (self.f.take().unwrap())(&data);
        }
        let k = (self.out.len() - self.pos).min(buf.len());
        buf[..k].copy_from_slice(&self.out[self.pos..self.pos + k]);
        self.pos += k;
        Ok(k)
    }
}

pub fn asciihex_decode(d: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len() / 2);
    let mut hi: Option<u8> = None;
    for &c in d {
        let v = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            b'>' => break,
            _ => continue,
        };
        match hi {
            None => hi = Some(v),
            Some(h) => {
                out.push(h << 4 | v);
                hi = None;
            }
        }
    }
    if let Some(h) = hi {
        out.push(h << 4);
    }
    out
}

pub fn ascii85_decode(d: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len() * 4 / 5);
    let mut tuple = [0u32; 5];
    let mut n = 0;
    let mut i = 0;
    // Skip optional "<~" prefix.
    if d.starts_with(b"<~") {
        i = 2;
    }
    while i < d.len() {
        let c = d[i];
        i += 1;
        match c {
            b'~' => break,
            b'z' if n == 0 => out.extend_from_slice(&[0, 0, 0, 0]),
            b'!'..=b'u' => {
                tuple[n] = (c - b'!') as u32;
                n += 1;
                if n == 5 {
                    let v = tuple.iter().fold(0u32, |a, &t| a.wrapping_mul(85).wrapping_add(t));
                    out.extend_from_slice(&v.to_be_bytes());
                    n = 0;
                }
            }
            _ => {}
        }
    }
    if n > 1 {
        for t in tuple.iter_mut().skip(n) {
            *t = 84;
        }
        let v = tuple.iter().fold(0u32, |a, &t| a.wrapping_mul(85).wrapping_add(t));
        out.extend_from_slice(&v.to_be_bytes()[..n - 1]);
    }
    out
}

pub fn runlength_decode(d: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len() * 2);
    let mut i = 0;
    while i < d.len() {
        let l = d[i];
        i += 1;
        if l == 128 {
            break;
        }
        if l < 128 {
            let n = l as usize + 1;
            let e = (i + n).min(d.len());
            out.extend_from_slice(&d[i..e]);
            i = e;
        } else if i < d.len() {
            let n = 257 - l as usize;
            out.extend(std::iter::repeat_n(d[i], n));
            i += 1;
        }
    }
    out
}

pub fn lzw_decode(d: &[u8], early: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len() * 3);
    // Table entries: (prefix index, last byte, length).
    let mut prefix: Vec<u16> = Vec::with_capacity(4096);
    let mut suffix: Vec<u8> = Vec::with_capacity(4096);
    let mut lens: Vec<u32> = Vec::with_capacity(4096);
    let reset = |p: &mut Vec<u16>, s: &mut Vec<u8>, l: &mut Vec<u32>| {
        p.clear();
        s.clear();
        l.clear();
        for i in 0..256 {
            p.push(u16::MAX);
            s.push(i as u8);
            l.push(1);
        }
        // 256 = clear, 257 = EOD
        p.push(u16::MAX);
        s.push(0);
        l.push(0);
        p.push(u16::MAX);
        s.push(0);
        l.push(0);
    };
    reset(&mut prefix, &mut suffix, &mut lens);
    let mut bits = 9u32;
    let mut acc: u32 = 0;
    let mut nacc = 0u32;
    let mut prev: Option<u16> = None;
    let mut tmp = Vec::new();
    let emit = |code: u16, prefix: &Vec<u16>, suffix: &Vec<u8>, out: &mut Vec<u8>, tmp: &mut Vec<u8>| -> u8 {
        tmp.clear();
        let mut c = code;
        loop {
            tmp.push(suffix[c as usize]);
            let p = prefix[c as usize];
            if p == u16::MAX {
                break;
            }
            c = p;
        }
        let first = *tmp.last().unwrap();
        out.extend(tmp.iter().rev());
        first
    };
    for &byte in d {
        acc = (acc << 8) | byte as u32;
        nacc += 8;
        while nacc >= bits {
            let code = ((acc >> (nacc - bits)) & ((1 << bits) - 1)) as u16;
            nacc -= bits;
            if code == 256 {
                reset(&mut prefix, &mut suffix, &mut lens);
                bits = 9;
                prev = None;
                continue;
            }
            if code == 257 {
                return out;
            }
            let next = prefix.len() as u16;
            match prev {
                None => {
                    if (code as usize) < prefix.len() {
                        emit(code, &prefix, &suffix, &mut out, &mut tmp);
                    }
                }
                Some(p) => {
                    if (code as usize) < prefix.len() {
                        let first = emit(code, &prefix, &suffix, &mut out, &mut tmp);
                        if prefix.len() < 4096 {
                            prefix.push(p);
                            suffix.push(first);
                            lens.push(lens[p as usize] + 1);
                        }
                    } else if code == next && prefix.len() < 4096 {
                        // KwKwK case.
                        let first = {
                            let mut c = p;
                            while prefix[c as usize] != u16::MAX {
                                c = prefix[c as usize];
                            }
                            suffix[c as usize]
                        };
                        prefix.push(p);
                        suffix.push(first);
                        lens.push(lens[p as usize] + 1);
                        emit(code, &prefix, &suffix, &mut out, &mut tmp);
                    } else {
                        return out;
                    }
                }
            }
            prev = Some(code);
            let size = prefix.len() as u32 + early as u32;
            bits = if size >= 2048 {
                12
            } else if size >= 1024 {
                11
            } else if size >= 512 {
                10
            } else {
                9
            };
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn flate_roundtrip_and_truncation() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(&data).unwrap();
        let comp = e.finish().unwrap();
        let mut out = Vec::new();
        FlateReader::new(&comp[..]).read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
        // Truncated input yields a prefix of the data, not an error.
        let mut out = Vec::new();
        FlateReader::new(&comp[..comp.len() / 2]).read_to_end(&mut out).unwrap();
        assert!(!out.is_empty() && out.len() < data.len());
        assert_eq!(&data[..out.len()], &out[..]);
    }

    #[test]
    fn a85() {
        assert_eq!(ascii85_decode(b"87cURD]i,\"Ebo7~>"), b"Hello World");
    }

    #[test]
    fn lzw() {
        // Example from the PDF spec.
        let enc = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        assert_eq!(lzw_decode(&enc, true), vec![45, 45, 45, 45, 45, 65, 45, 45, 45, 66]);
    }
}

/// One-shot inflate of a whole buffer (zlib or raw deflate), tolerant of
/// truncation and bad checksums. Much faster than going through `Read`.
pub fn inflate_all(data: &[u8], size_hint: usize) -> Vec<u8> {
    // Small streams: our decoder needs no per-call state allocation.
    if data.len() < (64 << 10) {
        return crate::inflate::inflate_small(data, size_hint);
    }
    let zlib = data.len() >= 2 && (data[0] & 0x0F) == 8 && ((data[0] as u16) << 8 | data[1] as u16) % 31 == 0;
    let data = if zlib { &data[2..] } else { data };
    let mut d = Decompress::new(false);
    let mut out: Vec<u8> = Vec::with_capacity(size_hint.max(data.len() * 4).max(4096));
    loop {
        let before_in = d.total_in() as usize;
        let before_out = out.len();
        let res = d.decompress_vec(&data[before_in.min(data.len())..], &mut out, FlushDecompress::Finish);
        match res {
            Ok(Status::StreamEnd) => break,
            Ok(_) => {
                if out.len() == out.capacity() {
                    out.reserve(out.capacity());
                    continue;
                }
                if d.total_in() as usize == before_in && out.len() == before_out {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    out
}

/// Decode a whole buffer through `chain`, stopping before an image codec.
/// The common single-Flate case goes through the fast one-shot inflater.
pub fn decode_bytes(raw: &[u8], chain: &[FilterSpec]) -> Vec<u8> {
    if let Some(first) = chain.first() {
        if first.filter == Filter::Flate {
            let inflated = inflate_all(raw, 0);
            let pred = param_i(&first.params, "Predictor", 1);
            let rest = &chain[1..];
            if pred <= 1 && rest.iter().all(|s| s.filter.is_image_codec() || s.filter == Filter::Crypt) {
                return inflated;
            }
            let src: Box<dyn Read + Send> = with_predictor(Box::new(io::Cursor::new(inflated)), &first.params);
            let (mut r, _) = apply_chain(src, rest);
            let mut out = Vec::new();
            let _ = r.read_to_end(&mut out);
            return out;
        }
    }
    let (mut r, _) = apply_chain(Box::new(raw), chain);
    let mut out = Vec::new();
    let _ = r.read_to_end(&mut out);
    out
}
