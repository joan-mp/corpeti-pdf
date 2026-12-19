//! Deflate decoder with parallel decompression of large streams.
//!
//! Deflate is sequential by construction: block boundaries are not byte
//! aligned and back-references reach 32 KiB into earlier output. Large
//! streams are still decoded in parallel (the technique of pugz/rapidgzip):
//!
//! 1. The compressed stream is cut into chunks at nominal bit offsets.
//! 2. Each worker searches its chunk for the first plausible dynamic-Huffman
//!    block header, and decodes from there with an *unknown* window: output is
//!    16-bit, and the window is pre-filled with markers `0x8000 + i` standing
//!    for "byte i of the previous 32 KiB". Back-references simply copy
//!    markers. Once the trailing 32 KiB of output holds no markers the worker
//!    switches to plain byte decoding.
//! 3. Workers stop at the first block boundary at or past the next chunk's
//!    nominal offset. In stream order, a chunk is accepted when its start is
//!    exactly where the previous chunk stopped; its markers are then replaced
//!    from the previous chunk's last 32 KiB. A false start (vanishingly rare)
//!    is redone sequentially, so the result is always exact.

use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, OnceLock};

const WSIZE: usize = 32768;
const MARK: u16 = 0x8000;

// ------------------------------------------------------------------ bits

struct Bits<'a> {
    data: &'a [u8],
    /// Next byte to load into `buf`.
    pos: usize,
    buf: u64,
    n: u32,
    /// Zero bytes fed past the end of the data.
    over: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], bit: u64) -> Self {
        let mut b = Bits { data, pos: (bit / 8) as usize, buf: 0, n: 0, over: 0 };
        b.refill();
        b.consume((bit % 8) as u32);
        b
    }
    #[inline(always)]
    fn refill(&mut self) {
        if self.pos + 8 <= self.data.len() {
            let v = u64::from_le_bytes(self.data[self.pos..self.pos + 8].try_into().unwrap());
            self.buf |= v << self.n;
            let k = (63 - self.n) >> 3;
            self.pos += k as usize;
            self.n |= 56;
        } else {
            while self.n < 56 {
                let byte = if self.pos < self.data.len() {
                    self.data[self.pos]
                } else {
                    self.over += 1;
                    0
                };
                self.pos += 1;
                self.buf |= (byte as u64) << self.n;
                self.n += 8;
            }
        }
    }
    #[inline(always)]
    fn peek(&self) -> u64 {
        self.buf
    }
    #[inline(always)]
    fn consume(&mut self, k: u32) {
        self.buf >>= k;
        self.n -= k;
    }
    #[inline(always)]
    fn take(&mut self, k: u32) -> u32 {
        let v = (self.buf & ((1u64 << k) - 1)) as u32;
        self.consume(k);
        v
    }
    /// Absolute bit position of the next unread bit.
    fn bitpos(&self) -> u64 {
        self.pos as u64 * 8 - self.n as u64
    }
    fn seek(&mut self, bit: u64) {
        *self = Bits::new(self.data, bit);
    }
}

// ---------------------------------------------------------------- tables

// Entry: bits 0-3 code length, 4-7 extra bits, 8-10 kind, 16-31 value.
const K_LIT: u32 = 0;
const K_LEN: u32 = 1;
const K_EOB: u32 = 2;
const K_SUB: u32 = 3;
const K_BAD: u32 = 4;

#[inline(always)]
fn ent(len: u32, extra: u32, kind: u32, value: u32) -> u32 {
    len | extra << 4 | kind << 8 | value << 16
}

const LEN_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] =
    [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DIST_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

#[derive(Clone, Copy, PartialEq)]
enum TKind {
    Lit,
    Dist,
    Code,
}

struct Table {
    bits: u32,
    t: Vec<u32>,
}

impl Table {
    /// Canonical Huffman table. Rejects over-subscribed codes and incomplete
    /// ones (except a single code, as zlib allows).
    fn build(lens: &[u8], kind: TKind, bits: u32) -> Option<Table> {
        let mut count = [0u16; 16];
        for &l in lens {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut left: i32 = 1;
        let mut used = 0;
        for c in &count[1..16] {
            left <<= 1;
            left -= *c as i32;
            if left < 0 {
                return None;
            }
            used += *c as u32;
        }
        // Incomplete codes: only a single 1-bit code (zlib's rule), or no
        // codes at all for distances.
        if left > 0 && !(used == 1 && count[1] == 1) && !(used == 0 && kind == TKind::Dist) {
            return None;
        }
        let mut next = [0u32; 16];
        let mut code = 0u32;
        for l in 1..16 {
            code = (code + count[l - 1] as u32) << 1;
            next[l] = code;
        }
        let size = 1usize << bits;
        let mut t = vec![ent(0, 0, K_BAD, 0); size];
        // Subtable sizes per main-table prefix.
        let mut sub_bits = vec![0u32; size];
        let mut codes: Vec<(u32, u32, u32)> = Vec::with_capacity(lens.len()); // (rev code, len, sym)
        for (sym, &l) in lens.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let l = l as u32;
            let c = next[l as usize];
            next[l as usize] += 1;
            let rev = c.reverse_bits() >> (32 - l);
            codes.push((rev, l, sym as u32));
            if l > bits {
                let p = (rev & (size as u32 - 1)) as usize;
                sub_bits[p] = sub_bits[p].max(l - bits);
            }
        }
        let leaf = |sym: u32, len: u32| -> u32 {
            match kind {
                TKind::Lit => match sym {
                    0..=255 => ent(len, 0, K_LIT, sym),
                    256 => ent(len, 0, K_EOB, 0),
                    257..=285 => ent(len, LEN_EXTRA[(sym - 257) as usize] as u32, K_LEN, LEN_BASE[(sym - 257) as usize] as u32),
                    _ => ent(len, 0, K_BAD, 0),
                },
                TKind::Dist => {
                    if sym < 30 {
                        ent(len, DIST_EXTRA[sym as usize] as u32, K_LIT, DIST_BASE[sym as usize] as u32)
                    } else {
                        ent(len, 0, K_BAD, 0)
                    }
                }
                TKind::Code => ent(len, 0, K_LIT, sym),
            }
        };
        // Allocate subtables.
        let mut sub_off = vec![0u32; size];
        for p in 0..size {
            if sub_bits[p] > 0 {
                sub_off[p] = t.len() as u32;
                t.extend(std::iter::repeat_n(ent(0, 0, K_BAD, 0), 1usize << sub_bits[p]));
                t[p] = ent(bits, sub_bits[p], K_SUB, sub_off[p]);
            }
        }
        for (rev, l, sym) in codes {
            if l <= bits {
                let e = leaf(sym, l);
                let mut i = rev as usize;
                while i < size {
                    t[i] = e;
                    i += 1 << l;
                }
            } else {
                let p = (rev & (size as u32 - 1)) as usize;
                let sb = sub_bits[p];
                let e = leaf(sym, l - bits);
                let mut i = (rev >> bits) as usize;
                while i < 1 << sb {
                    t[sub_off[p] as usize + i] = e;
                    i += 1 << (l - bits);
                }
            }
        }
        Some(Table { bits, t })
    }

    #[inline(always)]
    fn decode(&self, br: &mut Bits) -> u32 {
        let v = br.peek();
        let mut e = self.t[(v & ((1 << self.bits) - 1)) as usize];
        if (e >> 8) & 7 == K_SUB {
            br.consume(self.bits);
            let sb = (e >> 4) & 15;
            e = self.t[(e >> 16) as usize + (br.peek() & ((1 << sb) - 1)) as usize];
        }
        br.consume(e & 15);
        e
    }
}

fn fixed_tables() -> &'static (Table, Table) {
    static T: OnceLock<(Table, Table)> = OnceLock::new();
    T.get_or_init(|| {
        let mut l = [0u8; 288];
        l[..144].fill(8);
        l[144..256].fill(9);
        l[256..280].fill(7);
        l[280..].fill(8);
        let d = [5u8; 32];
        (Table::build(&l, TKind::Lit, 10).unwrap(), Table::build(&d, TKind::Dist, 8).unwrap())
    })
}

/// Read a dynamic block header (after BFINAL/BTYPE).
fn read_dynamic(br: &mut Bits) -> Option<(Table, Table)> {
    br.refill();
    let hlit = br.take(5) as usize + 257;
    let hdist = br.take(5) as usize + 1;
    let hclen = br.take(4) as usize + 4;
    if hlit > 286 || hdist > 30 {
        return None;
    }
    let mut cl = [0u8; 19];
    for &i in CL_ORDER.iter().take(hclen) {
        br.refill();
        cl[i] = br.take(3) as u8;
    }
    let ct = Table::build(&cl, TKind::Code, 7)?;
    let mut lens = [0u8; 320];
    let total = hlit + hdist;
    let mut i = 0;
    while i < total {
        br.refill();
        let e = ct.decode(br);
        if (e >> 8) & 7 == K_BAD {
            return None;
        }
        let sym = e >> 16;
        match sym {
            0..=15 => {
                lens[i] = sym as u8;
                i += 1;
            }
            16 => {
                if i == 0 {
                    return None;
                }
                let r = 3 + br.take(2) as usize;
                if i + r > total {
                    return None;
                }
                let p = lens[i - 1];
                lens[i..i + r].fill(p);
                i += r;
            }
            17 => {
                let r = 3 + br.take(3) as usize;
                if i + r > total {
                    return None;
                }
                i += r;
            }
            _ => {
                let r = 11 + br.take(7) as usize;
                if i + r > total {
                    return None;
                }
                i += r;
            }
        }
    }
    if lens[256] == 0 {
        return None;
    }
    let lt = Table::build(&lens[..hlit], TKind::Lit, 10)?;
    let dt = Table::build(&lens[hlit..total], TKind::Dist, 8)?;
    Some((lt, dt))
}

// ---------------------------------------------------------------- decoder

trait Sym: Copy + Default + Send + 'static {
    fn lit(b: u32) -> Self;
}
impl ChunkOut {
    fn marked(&self) -> &[u16] {
        &self.m[self.mskip.min(self.m.len())..]
    }
    fn plain(&self) -> &[u8] {
        &self.p[self.pskip.min(self.p.len())..]
    }
    fn plain_only(start: u64, end: End, p: Vec<u8>, pskip: usize) -> Self {
        ChunkOut { start, end, m: Vec::new(), mskip: 0, p, pskip }
    }
}

impl Sym for u8 {
    #[inline(always)]
    fn lit(b: u32) -> Self {
        b as u8
    }
}
impl Sym for u16 {
    #[inline(always)]
    fn lit(b: u32) -> Self {
        b as u16
    }
}

/// Decode one Huffman block's symbols into `out`.
fn huff_block<T: Sym>(br: &mut Bits, lt: &Table, dt: &Table, out: &mut Vec<T>) -> Result<(), ()> {
    let end_bits = br.data.len() as u64 * 8;
    // Elements per 16-byte copy unit.
    let unit = 16 / std::mem::size_of::<T>();
    // Room needed for one symbol: a 258 match plus one unit of overcopy.
    let room = 258 + unit;
    let mut n = out.len();
    let mut p = out.as_mut_ptr();
    let lmask = (1u64 << lt.bits) - 1;
    let res = loop {
        if out.capacity() - n < room {
            // SAFETY: elements [0, n) are initialized.
            unsafe { out.set_len(n) };
            out.reserve(out.capacity().max(1 << 16));
            p = out.as_mut_ptr();
        }
        br.refill();
        let near_end = br.pos + 8 > br.data.len();
        let e = lt.decode(br);
        let kind = (e >> 8) & 7;
        if near_end && br.bitpos() > end_bits {
            break Err(());
        }
        if kind == K_LIT {
            // SAFETY: capacity - n >= room.
            unsafe { p.add(n).write(T::lit(e >> 16)) };
            n += 1;
            // Up to two more literals from the same refill.
            if !near_end {
                for _ in 0..2 {
                    if br.n < 15 {
                        break;
                    }
                    let e2 = lt.t[(br.peek() & lmask) as usize];
                    if (e2 >> 8) & 7 != K_LIT {
                        break;
                    }
                    br.consume(e2 & 15);
                    unsafe { p.add(n).write(T::lit(e2 >> 16)) };
                    n += 1;
                }
            }
            continue;
        }
        if kind == K_EOB {
            break Ok(());
        }
        if kind != K_LEN {
            break Err(());
        }
        let len = (e >> 16) as usize + br.take((e >> 4) & 15) as usize;
        let d = dt.decode(br);
        if (d >> 8) & 7 != K_LIT {
            break Err(());
        }
        br.refill();
        let dist = (d >> 16) as usize + br.take((d >> 4) & 15) as usize;
        if near_end && br.bitpos() > end_bits {
            break Err(());
        }
        if dist > n {
            break Err(());
        }
        // SAFETY: source [n-dist, n-dist+len+unit) only reads elements that
        // are initialized before being read (dist >= unit: each unit read
        // lies below the write cursor); writes stay within n + len + unit
        // <= capacity.
        unsafe {
            let src = p.add(n - dist);
            let dst = p.add(n);
            if dist >= unit {
                let mut k = 0;
                while k < len {
                    std::ptr::copy_nonoverlapping(src.add(k), dst.add(k), unit);
                    k += unit;
                }
            } else if dist == 1 {
                let v = *src;
                for k in 0..len {
                    dst.add(k).write(v);
                }
            } else {
                for k in 0..len {
                    dst.add(k).write(*src.add(k));
                }
            }
        }
        n += len;
    };
    // SAFETY: [0, n) initialized.
    unsafe { out.set_len(n) };
    res
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// Stopped at a block boundary (bit offset) at or past the limit.
    Boundary(u64),
    /// The final block ended (bit offset after it).
    Final(u64),
    /// Corrupt or truncated data.
    Error,
}

/// Decode blocks from `br` into `out` until the final block, an error, or a
/// block boundary at or past `stop`. With `switch`, return early (Ok(None))
/// at a boundary when the last 32 KiB of a marker-mode output holds no markers.
fn decode_blocks<T: Sym>(br: &mut Bits, out: &mut Vec<T>, stop: u64, switch: Option<&dyn Fn(&[T]) -> bool>) -> (End, bool) {
    let mut last_check = out.len();
    loop {
        let at = br.bitpos();
        if at >= stop {
            return (End::Boundary(at), false);
        }
        if let Some(clean) = switch {
            if out.len() >= 2 * WSIZE && out.len() - last_check >= WSIZE {
                last_check = out.len();
                if clean(&out[out.len() - WSIZE..]) {
                    return (End::Boundary(at), true);
                }
            }
        }
        br.refill();
        let fin = br.take(1);
        let ty = br.take(2);
        let ok = match ty {
            0 => {
                // Stored: align, LEN, NLEN, raw bytes.
                let p = br.bitpos().div_ceil(8);
                br.seek(p * 8);
                let d = br.data;
                let p = p as usize;
                if p + 4 > d.len() {
                    return (End::Error, false);
                }
                let len = u16::from_le_bytes([d[p], d[p + 1]]) as usize;
                let nlen = u16::from_le_bytes([d[p + 2], d[p + 3]]) as usize;
                if len != !nlen & 0xFFFF || p + 4 + len > d.len() {
                    return (End::Error, false);
                }
                out.extend(d[p + 4..p + 4 + len].iter().map(|&b| T::lit(b as u32)));
                br.seek(((p + 4 + len) * 8) as u64);
                Ok(())
            }
            1 => {
                let (lt, dt) = fixed_tables();
                huff_block(br, lt, dt, out)
            }
            2 => match read_dynamic(br) {
                Some((lt, dt)) => huff_block(br, &lt, &dt, out),
                None => Err(()),
            },
            _ => Err(()),
        };
        if ok.is_err() {
            return (End::Error, false);
        }
        if fin == 1 {
            return (End::Final(br.bitpos()), false);
        }
    }
}

// Four packed 3-bit code lengths, measured in slots of a 7-bit Huffman
// table. A zero length is an absent symbol. Reject impossible alphabets
// before constructing a bit reader and building any decoding tables.
static CODE_SLOTS: [u16; 4096] = {
    let mut slots = [0; 4096];
    let mut i = 1;
    while i < slots.len() {
        let n = i & 7;
        slots[i] = slots[i >> 3] + if n == 0 { 0 } else { 128 >> n };
        i += 1;
    }
    slots
};

fn find_block(data: &[u8], from: u64, to: u64) -> Option<u64> {
    // As before, leave the short tail for the sequential decoder. Scan 48
    // starts per word, including starts straddling a byte boundary.
    let to = to.min(data.len().saturating_sub(15) as u64 * 8);
    let mut base = from & !7;
    while base < to {
        let byte = (base / 8) as usize;
        let word = u64::from_le_bytes(data[byte..byte + 8].try_into().unwrap());
        // Non-final dynamic block (100, LSB first), HLIT and HDIST <= 29.
        // Values 30 and 31 have their high four bits all set.
        let ones = word & (word >> 1);
        let four = ones & (ones >> 2);
        let mut candidates = (word >> 2) & !(word | (word >> 1) | (four >> 4) | (four >> 9));
        candidates &= ((1u64 << (to - base).min(48)) - 1) & (u64::MAX << from.saturating_sub(base));
        while candidates != 0 {
            let shift = candidates.trailing_zeros();
            candidates &= candidates - 1;
            let bit = base + shift as u64;
            // HCLEN ends at bit 17, followed by 4..19 three-bit lengths.
            // At most 57 bits, so one unaligned word always suffices.
            let p = ((bit + 17) / 8) as usize;
            let n = 4 + ((word >> (shift + 13)) & 15);
            let lengths = u64::from_le_bytes(data[p..p + 8].try_into().unwrap());
            let v = (lengths >> ((bit + 17) % 8)) & ((1u64 << (3 * n)) - 1);
            let slots = |k: u32| CODE_SLOTS[((v >> k) & 4095) as usize];
            let used = slots(0) + slots(12) + slots(24) + slots(36) + slots(48);
            // Table::build also accepts a single one-bit code.
            if (used == 128 || used == 64) && read_dynamic(&mut Bits::new(data, bit + 3)).is_some() {
                return Some(bit);
            }
        }
        base += 48;
    }
    None
}

// ---------------------------------------------------------- whole streams

/// Start bit of the deflate data (skips a zlib header when present).
pub fn deflate_start(data: &[u8]) -> u64 {
    if data.len() >= 2 && (data[0] & 0x0F) == 8 && (data[0] >> 4) <= 7 && ((data[0] as u16) << 8 | data[1] as u16) % 31 == 0 {
        if data[1] & 0x20 != 0 {
            48
        } else {
            16
        }
    } else {
        0
    }
}

/// Sequential decode of a whole stream (output may be truncated on error).
pub fn inflate_seq(data: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = vec![0; WSIZE];
    let mut br = Bits::new(data, deflate_start(data));
    decode_blocks(&mut br, &mut out, u64::MAX, None);
    out.drain(..WSIZE);
    out
}

/// Decode a small stream with no window prefill (back-references past the
/// start are errors, as in zlib). Output may be truncated on error.
pub fn inflate_small(data: &[u8], hint: usize) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(hint.max(data.len() * 4).max(64));
    let mut br = Bits::new(data, deflate_start(data));
    decode_blocks(&mut br, &mut out, u64::MAX, None);
    out
}

// --------------------------------------------------------------- parallel

/// Bytes shared with worker threads.
pub trait Shared: AsRef<[u8]> + Send + Sync + 'static {
    /// The decoder is done with `part` of the bytes.
    fn release(&self, _part: &[u8]) {}
}
impl Shared for Vec<u8> {}
impl Shared for Arc<[u8]> {}

struct ChunkOut {
    start: u64,
    end: End,
    /// Marker-mode output; the first `mskip` elements are the window prefill.
    m: Vec<u16>,
    mskip: usize,
    /// Plain output after the switch; the first `pskip` bytes are prefill.
    p: Vec<u8>,
    pskip: usize,
}

// Keep scratch space local to one stream. Delivery may run on a different
// worker from decoding, so recycle buffers across the whole pool.
#[derive(Default)]
struct Scratch {
    markers: Vec<u16>,
    bytes: Vec<u8>,
}

fn decode_chunk(data: &[u8], first: bool, from: u64, stop: u64, cancel: &AtomicBool, scratch: Scratch) -> Option<ChunkOut> {
    let span = (stop.min(data.len() as u64 * 8).saturating_sub(from) / 8) as usize;
    let guess = WSIZE + span * 8 + (1 << 16);
    let Scratch { markers: mut m, bytes: mut p } = scratch;
    p.clear();
    if first {
        p.reserve(guess);
        p.resize(WSIZE, 0);
        let mut br = Bits::new(data, from);
        let (end, _) = decode_blocks(&mut br, &mut p, stop, None);
        return Some(ChunkOut::plain_only(from, end, p, WSIZE));
    }
    let mut search = from;
    let limit = stop.min(data.len() as u64 * 8);
    while search < limit {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let c = find_block(data, search, stop)?;
        m.clear();
        m.reserve(4 * WSIZE);
        m.extend((0..WSIZE as u16).map(|i| MARK + i));
        let mut br = Bits::new(data, c);
        let clean = |w: &[u16]| w.iter().all(|&v| v < 256);
        let (mut end, switched) = decode_blocks(&mut br, &mut m, stop, Some(&clean));
        if end == End::Error {
            search = c + 1;
            continue;
        }
        p.clear();
        let mut pskip = 0;
        if switched {
            // Reserve the marked prefix in the final buffer. Its last 32 KiB
            // are already clean and serve as the decoder's history window.
            pskip = m.len() - WSIZE;
            p.reserve(guess.max(pskip));
            p.resize(pskip - WSIZE, 0);
            p.extend(m[m.len() - WSIZE..].iter().map(|&v| v as u8));
            (end, _) = decode_blocks(&mut br, &mut p, stop, None);
            if end == End::Error {
                search = c + 1;
                continue;
            }
        }
        return Some(ChunkOut { start: c, end, m, mskip: WSIZE, p, pskip });
    }
    None
}

/// Ordered reader over a stream decoded by parallel workers.
pub struct ParallelInflate {
    rx: Option<Receiver<Receiver<(Vec<u8>, usize)>>>,
    cur: Vec<u8>,
    pos: usize,
    cancel: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Where resolved chunks go.
enum Dest<'s> {
    /// In-order delivery to a reader: one future per chunk.
    Reader(std::sync::mpsc::SyncSender<Receiver<(Vec<u8>, usize)>>),
    /// Unordered callback with the chunk's offset in the output.
    Sink(&'s (dyn Fn(u64, &[u8]) + Sync)),
}

enum Task {
    Decode(usize, std::sync::mpsc::SyncSender<Option<ChunkOut>>),
    /// Resolve markers, then send to the channel or call the sink at `offset`.
    Deliver(ChunkOut, Arc<Vec<u8>>, Option<std::sync::mpsc::SyncSender<(Vec<u8>, usize)>>, u64),
}

impl ChunkOut {
    /// Resolve directly into the reserved prefix, leaving the plain suffix
    /// in place. Marker-only chunks have no suffix and can append instead.
    fn resolve(&mut self, window: &[u8]) {
        if self.mskip == 0 {
            return;
        }
        let resolved = self.m[self.mskip..].iter().map(|&v| if v < 256 { v as u8 } else { window[(v - MARK) as usize] });
        if self.pskip == 0 {
            self.p.extend(resolved);
        } else {
            debug_assert_eq!(self.pskip, resolved.len());
            for (dst, b) in self.p[..self.pskip].iter_mut().zip(resolved) {
                *dst = b;
            }
            self.pskip = 0;
        }
    }
}

/// The last 32 KiB of `window ++ output(c)`, resolving only what is needed.
fn next_window(c: &ChunkOut, window: &[u8]) -> Vec<u8> {
    let (marked, plain) = (c.marked(), c.plain());
    let total = marked.len() + plain.len();
    if plain.len() >= WSIZE {
        return plain[plain.len() - WSIZE..].to_vec();
    }
    let mut w = Vec::with_capacity(WSIZE);
    if total < WSIZE {
        w.extend_from_slice(&window[total..]);
    }
    let from = total.saturating_sub(WSIZE);
    w.extend(marked[from..].iter().map(|&v| if v < 256 { v as u8 } else { window[(v - MARK) as usize] }));
    w.extend_from_slice(plain);
    w
}

/// Decode `data` with a pool of scoped workers; returns the output size.
fn coordinate(
    data: &[u8],
    chunk_bytes: usize,
    cancel: &AtomicBool,
    dest: Dest<'_>,
    release: &(dyn Fn(&[u8]) + Sync),
    stop: &(dyn Fn() -> bool + Sync),
) -> u64 {
    let mut released = 0usize;
    let total_bits = data.len() as u64 * 8;
    let start = deflate_start(data);
    let chunk_bits = (chunk_bytes.max(1 << 12) as u64) * 8;
    let n = total_bits.div_ceil(chunk_bits).max(1) as usize;
    let nominal = |i: usize| if i == 0 { start } else { (i as u64 * chunk_bits).min(total_bits) };
    let stop_of = |i: usize| if i + 1 < n { nominal(i + 1) } else { u64::MAX };
    let workers = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(4).clamp(1, 64).min(n.max(2));
    // A sequential reader can only use so much lookahead; each chunk in
    // flight holds its whole output.
    let inflight = match &dest {
        Dest::Reader(_) => (workers + 2).min(4),
        Dest::Sink(_) => workers + 2,
    };
    let workers = workers.min(inflight);
    let (task_tx, task_rx) = sync_channel::<Task>(2);
    let task_rx = std::sync::Mutex::new(task_rx);
    let sink = match &dest {
        Dest::Sink(f) => Some(*f),
        Dest::Reader(_) => None,
    };
    let pool = parking_lot::Mutex::new(Vec::<Scratch>::new());
    let mut produced = 0u64;
    std::thread::scope(|sc| {
        for _ in 0..workers {
            let task_rx = &task_rx;
            let pool = &pool;
            sc.spawn(move || loop {
                let task = task_rx.lock().unwrap().recv();
                match task {
                    Err(_) => return,
                    Ok(Task::Decode(i, out)) => {
                        let r = if cancel.load(Ordering::Relaxed) {
                            None
                        } else {
                            let scratch = pool.lock().pop().unwrap_or_default();
                            decode_chunk(data, i == 0, nominal(i), stop_of(i), cancel, scratch)
                        };
                        let _ = out.send(r);
                    }
                    Ok(Task::Deliver(mut c, w, chan, offset)) => {
                        if cancel.load(Ordering::Relaxed) {
                            continue;
                        }
                        c.resolve(&w);
                        if let Some(ch) = chan {
                            let _ = ch.send((std::mem::take(&mut c.p), c.pskip));
                        } else if let Some(f) = sink {
                            f(offset, c.plain());
                        }
                        // Discard unusually large allocations from high-ratio
                        // blocks rather than retaining them for the whole file.
                        let limit = chunk_bytes.saturating_mul(16).max(4 * WSIZE);
                        if c.m.capacity() <= limit && c.p.capacity() <= limit {
                            pool.lock().push(Scratch { markers: c.m, bytes: c.p });
                        }
                    }
                }
            });
        }
        let mut pending: VecDeque<(usize, Receiver<Option<ChunkOut>>)> = VecDeque::new();
        let mut next_spawn = 0usize;
        let spawn = |pending: &mut VecDeque<(usize, Receiver<Option<ChunkOut>>)>, next_spawn: &mut usize| {
            if *next_spawn < n {
                let (ctx, crx) = sync_channel(1);
                if task_tx.send(Task::Decode(*next_spawn, ctx)).is_ok() {
                    pending.push_back((*next_spawn, crx));
                }
                *next_spawn += 1;
            }
        };
        for _ in 0..inflight {
            spawn(&mut pending, &mut next_spawn);
        }
        let mut window: Arc<Vec<u8>> = Arc::new(vec![0; WSIZE]);
        let mut expected = start;
        while let Some((i, crx)) = pending.pop_front() {
            let res = crx.recv().ok().flatten();
            if stop() {
                cancel.store(true, Ordering::Relaxed);
            }
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let stop = stop_of(i);
            if expected >= stop {
                spawn(&mut pending, &mut next_spawn);
                continue; // covered by the previous chunk's last block
            }
            let c = match res {
                Some(c) if c.start == expected && c.end != End::Error => c,
                _ => {
                    // Redo sequentially from the true boundary with the known window.
                    let mut o = (*window).clone();
                    let mut br = Bits::new(data, expected);
                    let (end, _) = decode_blocks(&mut br, &mut o, stop, None);
                    ChunkOut::plain_only(expected, end, o, WSIZE)
                }
            };
            let end = c.end;
            let len = (c.marked().len() + c.plain().len()) as u64;
            let nw = Arc::new(next_window(&c, &window));
            let chan = match &dest {
                Dest::Reader(tx) => {
                    let (otx, orx) = sync_channel(1);
                    if tx.send(orx).is_err() {
                        break;
                    }
                    Some(otx)
                }
                Dest::Sink(_) => None,
            };
            if task_tx.send(Task::Deliver(c, window.clone(), chan, produced)).is_err() {
                break;
            }
            produced += len;
            window = nw;
            spawn(&mut pending, &mut next_spawn);
            if let End::Boundary(b) = end {
                expected = b;
                // Input before the next start is never read again.
                let upto = ((b / 8) as usize).min(data.len());
                if upto >= released + (8 << 20) {
                    release(&data[released..upto]);
                    released = upto;
                }
            } else {
                break;
            }
        }
        // Outstanding decodes are no longer needed.
        for (_, crx) in pending.drain(..) {
            drop(crx);
        }
        drop(task_tx);
    });
    produced
}

/// Decode a whole stream in parallel, calling `sink(offset, bytes)` for each
/// piece of output, from worker threads and in no particular order. Returns
/// the total output size.
/// `stop` is polled between chunks; when it returns true, decoding ends early.
pub fn inflate_parallel_each(
    data: &[u8],
    chunk_bytes: usize,
    sink: &(dyn Fn(u64, &[u8]) + Sync),
    release: &(dyn Fn(&[u8]) + Sync),
    stop: &(dyn Fn() -> bool + Sync),
) -> u64 {
    let cancel = AtomicBool::new(false);
    coordinate(data, chunk_bytes, &cancel, Dest::Sink(sink), release, stop)
}

impl ParallelInflate {
    /// `chunk_bytes`: compressed bytes per parallel chunk.
    pub fn new<S: Shared>(src: S, chunk_bytes: usize) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel::<Receiver<(Vec<u8>, usize)>>(2);
        let cancel2 = cancel.clone();
        let handle = std::thread::spawn(move || {
            coordinate(src.as_ref(), chunk_bytes, &cancel2, Dest::Reader(tx), &|part| src.release(part), &|| false);
        });
        ParallelInflate { rx: Some(rx), cur: Vec::new(), pos: 0, cancel, handle: Some(handle) }
    }
}

impl Read for ParallelInflate {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.cur.len() {
            match self.rx.as_ref().and_then(|r| r.recv().ok()).and_then(|f| f.recv().ok()) {
                Some((v, skip)) => {
                    self.cur = v;
                    self.pos = skip;
                }
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.cur.len() - self.pos);
        buf[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Drop for ParallelInflate {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.rx = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn sample(n: usize, seed: u64) -> Vec<u8> {
        // Mixed compressibility: text-like runs, repeats and noise.
        let mut s = seed;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let mut v = Vec::with_capacity(n);
        while v.len() < n {
            match rnd() % 4 {
                0 => {
                    let k = (rnd() % 300) as usize;
                    for _ in 0..k {
                        v.push((rnd() % 256) as u8);
                    }
                }
                1 if v.len() > 100 => {
                    let d = 1 + (rnd() as usize % v.len().min(40000));
                    let l = (rnd() % 500) as usize;
                    let s0 = v.len() - d;
                    for k in 0..l {
                        let b = v[s0 + k];
                        v.push(b);
                    }
                }
                _ => {
                    let w = b"the quick brown fox 0123 ";
                    let k = (rnd() % 50) as usize;
                    for _ in 0..k {
                        v.push(w[(rnd() % w.len() as u64) as usize]);
                    }
                }
            }
        }
        v.truncate(n);
        v
    }

    fn zlib(d: &[u8], level: u32) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(level));
        e.write_all(d).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn block_finder_matches_bitwise_scan() {
        let data = zlib(&sample(400_000, 113), 6);
        let mut starts = Vec::new();
        let end = (data.len() - 15) as u64 * 8;
        for bit in 0..end {
            let mut reader = Bits::new(&data, bit);
            if reader.take(3) == 4 && read_dynamic(&mut reader).is_some() {
                starts.push(bit);
            }
        }
        assert!(starts.len() > 1);
        let mut from = 0;
        for bit in starts {
            assert_eq!(find_block(&data, from, bit), None);
            assert_eq!(find_block(&data, from, bit + 1), Some(bit));
            assert_eq!(find_block(&data, bit, bit + 1), Some(bit));
            from = bit + 1;
        }
        assert_eq!(find_block(&data, from, u64::MAX), None);
        assert_eq!(find_block(&data[..12], 0, u64::MAX), None);
    }

    #[test]
    fn sequential_matches() {
        for level in [0, 1, 6, 9] {
            let d = sample(300_000, 7 + level as u64);
            let c = zlib(&d, level);
            assert_eq!(inflate_seq(&c), d, "level {level}");
        }
    }

    #[test]
    fn parallel_matches() {
        for level in [1, 6, 9] {
            let d = sample(6_000_000, 11 + level as u64);
            let c = zlib(&d, level);
            let mut out = Vec::new();
            ParallelInflate::new(c.clone(), 1 << 16).read_to_end(&mut out).unwrap();
            assert_eq!(out.len(), d.len(), "level {level}");
            assert!(out == d, "level {level}");
        }
    }

    #[test]
    fn parallel_sink() {
        let d = sample(5_000_000, 23);
        let c = zlib(&d, 6);
        let out = std::sync::Mutex::new(vec![0u8; d.len()]);
        let n = inflate_parallel_each(
            &c,
            1 << 16,
            &|off, b| {
                out.lock().unwrap()[off as usize..off as usize + b.len()].copy_from_slice(b);
            },
            &|_| {},
            &|| false,
        );
        assert_eq!(n as usize, d.len());
        assert!(*out.lock().unwrap() == d);
    }

    #[test]
    fn parallel_truncated() {
        let d = sample(2_000_000, 5);
        let c = zlib(&d, 6);
        let cut = c[..c.len() / 2].to_vec();
        let mut out = Vec::new();
        ParallelInflate::new(cut, 1 << 16).read_to_end(&mut out).unwrap();
        assert!(out.len() > 100_000 && out.len() < d.len());
        assert!(d.starts_with(&out));
    }
}
