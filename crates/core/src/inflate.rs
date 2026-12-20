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
/// Markers start right after plain bytes (256..256+WSIZE) so the 32.25 KiB
/// lookup table for `unmark_into` is contiguous and fits in L1d cache.
const MARK: u16 = 256;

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

// Entry: bits 0-7 all bits to take, with the extra ones; 8-11 of those the
// code. 16-30 the base value the extra bits are added to.
//
// Literals have `LIT`; 8-15 is the first and 16-23 the second, if there are
// two: 24-25 how many. Both codes are in the bits to take then.
const LIT: u32 = 1 << 31;
/// Not a value but one of the next two, or no code at all.
const ODD: u32 = 1 << 15;
/// 16-30 where the rest of the code is looked up, 8-11 with how many bits.
const SUB: u32 = 1 << 14;
const EOB: u32 = 1 << 13;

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

const LIT_BITS: u32 = 11;
const DIST_BITS: u32 = 8;
const CODE_BITS: u32 = 7;

/// The codes of a block. Sizes are powers of two above the largest there can
/// be, so that masks keep all in bounds.
struct Codes {
    lit: [u32; 4096],
    dist: [u32; 1024],
}

impl Codes {
    fn new() -> Box<Codes> {
        Box::new(Codes { lit: [ODD; 4096], dist: [ODD; 1024] })
    }
}

thread_local! {
    /// Reused Huffman decode tables per thread: avoids a 20 KiB heap allocation
    /// and memset on every small Flate stream (e.g. ObjStms, small forms).
    static CODES_SCRATCH: std::cell::RefCell<Option<Box<Codes>>> = const { std::cell::RefCell::new(None) };
}

/// How many codes there are of each length, if these are the lengths of a
/// prefix code. None that leave something unused, except a single code as
/// zlib allows, and for distances none at all.
fn counts(lens: &[u8], kind: TKind) -> Option<[u16; 16]> {
    let mut count = [0u16; 16];
    for &l in lens {
        count[l as usize & 15] += 1;
    }
    count[0] = 0;
    let mut used = 0u32;
    for c in &count[1..] {
        used = used * 2 + *c as u32;
        // More than there is room for, whatever follows.
        if used > 1 << 15 {
            return None;
        }
    }
    let single = count[1] == 1 && count[2..].iter().all(|&c| c == 0);
    (used == 1 << 15 || single || used == 0 && kind == TKind::Dist).then_some(count)
}

/// Fill in the table of a code: `bits` are looked up at once.
fn build(t: &mut [u32], lens: &[u8], kind: TKind, bits: u32) -> bool {
    let Some(count) = counts(lens, kind) else { return false };
    // By length, and then by symbol.
    let mut at = [0u16; 17];
    for l in 1..16 {
        at[l + 1] = at[l] + count[l];
    }
    let all = at[16] as usize;
    let mut sorted = [0u16; 320];
    for (sym, &l) in lens.iter().enumerate() {
        if l != 0 {
            sorted[at[l as usize] as usize] = sym as u16;
            at[l as usize] += 1;
        }
    }
    let leaf = |sym: u16, len: u32| -> u32 {
        let sym = sym as usize;
        let value = |base: u16, extra: u8| (len + extra as u32) | len << 8 | (base as u32) << 16;
        match kind {
            TKind::Lit => match sym {
                0..=255 => LIT | len | (sym as u32) << 8 | 1 << 24,
                256 => ODD | EOB | len,
                257..=285 => value(LEN_BASE[sym - 257], LEN_EXTRA[sym - 257]),
                _ => ODD | len,
            },
            TKind::Dist if sym < 30 => value(DIST_BASE[sym], DIST_EXTRA[sym]),
            TKind::Dist => ODD | len,
            TKind::Code => len | len << 8 | (sym as u32) << 16,
        }
    };
    let size = 1usize << bits;
    if all < 2 {
        t[..size].fill(ODD | 1);
        if all == 1 {
            let e = leaf(sorted[0], 1);
            t[..size].iter_mut().step_by(2).for_each(|t| *t = e);
        }
        return true;
    }
    // Codes are read from their first bit on, which is the lowest: the one
    // after a code is found by counting from its other end.
    let after = |code: usize, len: u32| {
        let last = (1usize << len) - 1;
        let bit = 1usize << (usize::BITS - 1 - (code ^ last).leading_zeros());
        code & (bit - 1) | bit
    };
    let (mut code, mut i, mut len) = (0usize, 0usize, 0u32);
    let mut end = 1usize;
    while len < bits {
        // What is there says nothing of the bits after it.
        len += 1;
        t.copy_within(..end, end);
        end *= 2;
        for _ in 0..count[len as usize] {
            t[code] = leaf(sorted[i], len);
            i += 1;
            if i == all {
                while end < size {
                    t.copy_within(..end, end);
                    end *= 2;
                }
                return true;
            }
            code = after(code, len);
        }
    }
    let mut prefix = usize::MAX;
    let (mut start, mut sub) = (size, 0);
    for len in bits + 1..16 {
        let mut left = count[len as usize] as usize;
        while left > 0 {
            if code & (size - 1) != prefix {
                prefix = code & (size - 1);
                start += sub;
                let mut k = len - bits;
                let mut room = left;
                while room < 1 << k {
                    k += 1;
                    room = room * 2 + count[(bits + k) as usize] as usize;
                }
                sub = 1 << k;
                t[prefix] = ODD | SUB | bits | k << 8 | (start as u32) << 16;
            }
            let e = leaf(sorted[i], len - bits);
            t[start..start + sub][code >> bits..].iter_mut().step_by(1 << (len - bits)).for_each(|t| *t = e);
            i += 1;
            left -= 1;
            if i == all {
                return true;
            }
            code = after(code, len);
        }
    }
    true
}

/// Have two literals looked up at once where their codes are short enough.
fn pair(t: &mut [u32; 4096]) {
    // What is looked up is further down, not paired yet.
    for i in (0..1usize << LIT_BITS).rev() {
        let e = t[i];
        let f = t[i >> (e & 15)];
        let n = (e & 15) + (f & 15);
        if e & f & LIT != 0 && n <= LIT_BITS {
            t[i] = LIT | n | e & 0xff00 | (f & 0xff00) << 8 | 2 << 24;
        }
    }
}

fn fixed_codes() -> &'static Codes {
    static T: OnceLock<Box<Codes>> = OnceLock::new();
    T.get_or_init(|| {
        let mut l = [0u8; 288];
        l[..144].fill(8);
        l[144..256].fill(9);
        l[256..280].fill(7);
        l[280..].fill(8);
        let mut c = Codes::new();
        assert!(build(&mut c.lit, &l, TKind::Lit, LIT_BITS) && build(&mut c.dist, &[5u8; 32], TKind::Dist, DIST_BITS));
        c
    })
}

/// Read a dynamic block header (after BFINAL/BTYPE): the lengths of its codes,
/// and how many of them are for literals and for all. They may be wrong.
fn read_dynamic(br: &mut Bits) -> Option<([u8; 320], usize, usize)> {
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
    let mut ct = [0u32; 1 << CODE_BITS];
    if !build(&mut ct, &cl, TKind::Code, CODE_BITS) {
        return None;
    }
    let mut lens = [0u8; 320];
    let total = hlit + hdist;
    let mut i = 0;
    while i < total {
        br.refill();
        let e = ct[br.peek() as usize & (ct.len() - 1)];
        if e & ODD != 0 {
            return None;
        }
        br.consume(e & 15);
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
    Some((lens, hlit, total))
}

// ---------------------------------------------------------------- decoder

trait Sym: Copy + Default + Send + 'static {
    fn lit(b: u32) -> Self;
    /// Write the two literals of an entry.
    ///
    /// # Safety
    /// There has to be room for two at `p`.
    unsafe fn two(p: *mut Self, e: u32);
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
    #[inline(always)]
    unsafe fn two(p: *mut Self, e: u32) {
        unsafe { p.cast::<u16>().write_unaligned((e >> 8) as u16) }
    }
}
impl Sym for u16 {
    #[inline(always)]
    fn lit(b: u32) -> Self {
        b as u16
    }
    #[inline(always)]
    unsafe fn two(p: *mut Self, e: u32) {
        unsafe { p.cast::<[u16; 2]>().write_unaligned([(e >> 8) as u16 & 255, (e >> 16) as u16 & 255]) }
    }
}

/// The lowest `k` bits, for less than 64.
#[inline(always)]
fn low(v: u64, k: u32) -> usize {
    (v & !(!0u64 << (k & 63))) as usize
}

/// Copy what is `dist` back to `n`, `len` elements of it.
///
/// # Safety
/// There are `n` elements at `p`, room for `len` and 32 bytes more after
/// them, and `dist` is in 1..=n.
#[inline(always)]
unsafe fn repeat<T: Sym>(p: *mut T, n: usize, dist: usize, len: usize) {
    unsafe {
        let unit = 16 / std::mem::size_of::<T>();
        let (src, dst) = (p.add(n - dist), p.add(n));
        if dist >= unit {
            // Each unit is there before it is read.
            let mut k = 0;
            loop {
                std::ptr::copy_nonoverlapping(src.add(k), dst.add(k), unit);
                k += unit;
                if k >= len {
                    return;
                }
            }
        }
        if dist == 1 {
            let v = *src;
            return std::slice::from_raw_parts_mut(dst.cast::<std::mem::MaybeUninit<T>>(), len).fill(std::mem::MaybeUninit::new(v));
        }
        for k in 0..len {
            dst.add(k).write(*src.add(k));
        }
    }
}

/// Decode one Huffman block's symbols into `out`.
fn huff_block<T: Sym>(br: &mut Bits, codes: &Codes, out: &mut Vec<T>) -> Result<(), ()> {
    const LM: usize = (1 << LIT_BITS) - 1;
    const DM: usize = (1 << DIST_BITS) - 1;
    /// A match, what is copied beyond it, and literals before it.
    const ROOM: usize = 258 + 32 + 8;
    let (lit, dist) = (&codes.lit, &codes.dist);
    let data = br.data;
    let mut n = out.len();
    let mut p = out.as_mut_ptr();
    // Far from the end: bits are taken from whole words.
    let safe = data.len().saturating_sub(24);
    let (mut buf, mut left, mut pos) = (br.buf, br.n, br.pos);
    let mut res = None;
    macro_rules! refill {
        () => {
            // SAFETY: `pos` is below `safe` at the start of each round, and
            // moves less than 16 bytes in one.
            buf |= unsafe { data.as_ptr().add(pos).cast::<u64>().read_unaligned() }.to_le() << (left & 63);
            pos += ((63 ^ left) >> 3 & 7) as usize;
            left |= 56;
        };
    }
    macro_rules! skip {
        ($e:expr) => {
            buf >>= $e & 63;
            // Only the lowest bits of it count.
            left = left.wrapping_sub($e);
        };
    }
    if pos < safe {
        refill!();
        let mut e = lit[buf as usize & LM];
        while pos < safe {
            if out.capacity() - n < ROOM {
                // SAFETY: elements [0, n) are initialized.
                unsafe { out.set_len(n) };
                out.reserve(out.capacity().max(1 << 16));
                p = out.as_mut_ptr();
            }
            refill!();
            // 56 bits: up to three times 11 for literals, or twice and then
            // 20 for a length.
            if e & LIT != 0 {
                skip!(e);
                // SAFETY: there is `ROOM`, for all in this round.
                unsafe { T::two(p.add(n), e) };
                n += (e >> 24 & 3) as usize;
                e = lit[buf as usize & LM];
                if e & LIT != 0 {
                    skip!(e);
                    unsafe { T::two(p.add(n), e) };
                    n += (e >> 24 & 3) as usize;
                    e = lit[buf as usize & LM];
                    if e & LIT != 0 {
                        skip!(e);
                        unsafe { T::two(p.add(n), e) };
                        n += (e >> 24 & 3) as usize;
                        e = lit[buf as usize & LM];
                        continue;
                    }
                }
            }
            if e & ODD != 0 {
                if e & SUB != 0 {
                    skip!(e);
                    e = lit[((e >> 16) as usize + low(buf, e >> 8 & 15)) & 4095];
                    if e & LIT != 0 {
                        skip!(e);
                        unsafe { T::two(p.add(n), e) };
                        n += 1;
                        e = lit[buf as usize & LM];
                        continue;
                    }
                }
                if e & ODD != 0 {
                    skip!(e);
                    res = Some(if e & EOB != 0 { Ok(()) } else { Err(()) });
                    break;
                }
            }
            let len = (e >> 16) as usize + (low(buf, e & 63) >> (e >> 8 & 15));
            skip!(e);
            refill!();
            let mut d = dist[buf as usize & DM];
            if d & ODD != 0 {
                if d & SUB != 0 {
                    skip!(d);
                    d = dist[((d >> 16) as usize + low(buf, d >> 8 & 15)) & 1023];
                }
                if d & ODD != 0 {
                    res = Some(Err(()));
                    break;
                }
            }
            let back = (d >> 16) as usize + (low(buf, d & 63) >> (d >> 8 & 15));
            skip!(d);
            if back > n {
                res = Some(Err(()));
                break;
            }
            // Looked up while copying.
            e = lit[buf as usize & LM];
            // SAFETY: 1 <= back <= n, and there is `ROOM`.
            unsafe { repeat(p, n, back, len) };
            n += len;
        }
    }
    (br.buf, br.n, br.pos) = (buf, left & 63, pos);
    // SAFETY: elements [0, n) are initialized.
    unsafe { out.set_len(n) };
    if let Some(r) = res {
        return r;
    }
    // The rest with care: the data may end anywhere.
    let end = data.len() as u64 * 8;
    loop {
        br.refill();
        let mut e = lit[br.peek() as usize & LM];
        // Literals use the other bits for themselves.
        if e & (LIT | ODD | SUB) == ODD | SUB {
            br.consume(e & 63);
            e = lit[((e >> 16) as usize + low(br.peek(), e >> 8 & 15)) & 4095];
        }
        let saved = br.peek();
        br.consume(e & 63);
        if br.bitpos() > end {
            return Err(());
        }
        if e & LIT != 0 {
            out.push(T::lit(e >> 8 & 255));
            if e >> 24 & 3 == 2 {
                out.push(T::lit(e >> 16 & 255));
            }
            continue;
        }
        if e & ODD != 0 {
            return if e & EOB != 0 { Ok(()) } else { Err(()) };
        }
        let len = (e >> 16) as usize + (low(saved, e & 63) >> (e >> 8 & 15));
        br.refill();
        let mut d = dist[br.peek() as usize & DM];
        if d & ODD != 0 && d & SUB != 0 {
            br.consume(d & 63);
            d = dist[((d >> 16) as usize + low(br.peek(), d >> 8 & 15)) & 1023];
        }
        let back = (d >> 16) as usize + (low(br.peek(), d & 63) >> (d >> 8 & 15));
        br.consume(d & 63);
        if d & ODD != 0 || br.bitpos() > end || back > out.len() {
            return Err(());
        }
        out.reserve(ROOM);
        let n = out.len();
        // SAFETY: 1 <= back <= n, and there is `ROOM`.
        unsafe {
            repeat(out.as_mut_ptr(), n, back, len);
            out.set_len(n + len);
        }
    }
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
    let mut codes: Option<Box<Codes>> = None;
    let res = loop {
        let at = br.bitpos();
        if at >= stop {
            break (End::Boundary(at), false);
        }
        if let Some(clean) = switch {
            if out.len() >= 2 * WSIZE && out.len() - last_check >= WSIZE {
                last_check = out.len();
                if clean(&out[out.len() - WSIZE..]) {
                    break (End::Boundary(at), true);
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
                    break (End::Error, false);
                }
                let len = u16::from_le_bytes([d[p], d[p + 1]]) as usize;
                let nlen = u16::from_le_bytes([d[p + 2], d[p + 3]]) as usize;
                if len != !nlen & 0xFFFF || p + 4 + len > d.len() {
                    break (End::Error, false);
                }
                out.extend(d[p + 4..p + 4 + len].iter().map(|&b| T::lit(b as u32)));
                br.seek(((p + 4 + len) * 8) as u64);
                Ok(())
            }
            1 => huff_block(br, fixed_codes(), out),
            2 => {
                let c = codes.get_or_insert_with(|| CODES_SCRATCH.with_borrow_mut(|s| s.take()).unwrap_or_else(Codes::new));
                let known = read_dynamic(br).is_some_and(|(lens, lit, all)| {
                    build(&mut c.lit, &lens[..lit], TKind::Lit, LIT_BITS) && build(&mut c.dist, &lens[lit..all], TKind::Dist, DIST_BITS)
                });
                // Not worth it for little.
                if known && br.data.len() - br.pos.min(br.data.len()) > 4096 {
                    pair(&mut c.lit);
                }
                if known { huff_block(br, c, out) } else { Err(()) }
            }
            _ => Err(()),
        };
        if ok.is_err() {
            break (End::Error, false);
        }
        if fin == 1 {
            break (End::Final(br.bitpos()), false);
        }
    };
    if let Some(c) = codes {
        let _ = CODES_SCRATCH.try_with(|s| *s.borrow_mut() = Some(c));
    }
    res
}

/// Whether a dynamic block could begin here.
fn is_block(br: &mut Bits) -> bool {
    read_dynamic(br).is_some_and(|(lens, lit, all)| counts(&lens[..lit], TKind::Lit).is_some() && counts(&lens[lit..all], TKind::Dist).is_some())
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
            // `counts` also accepts a single one-bit code.
            if (used == 128 || used == 64) && is_block(&mut Bits::new(data, bit + 3)) {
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

static PREFILL: [u16; WSIZE] = {
    let mut a = [0u16; WSIZE];
    let mut i = 0;
    while i < WSIZE {
        a[i] = MARK + i as u16;
        i += 1;
    }
    a
};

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
        m.extend_from_slice(&PREFILL);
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
        let marked = &self.m[self.mskip..];
        if self.pskip == 0 {
            unmark(marked, window, &mut self.p);
        } else {
            debug_assert_eq!(self.pskip, marked.len());
            // The trailing WSIZE bytes are already clean and in place.
            let n = self.pskip.saturating_sub(WSIZE);
            unmark_into(&marked[..n], window, &mut self.p[..n]);
            self.pskip = 0;
        }
    }
}

thread_local! {
    /// Per-thread 64 KiB lookup table where only [0..256] (identity) and
    /// [MARK..MARK+WSIZE] (window) are ever touched (32.25 KiB contiguous L1d
    /// footprint), while 65536 length eliminates all bounds checks / clamps.
    static UNMARK_LUT: std::cell::RefCell<Box<[u8; 1 << 16]>> = std::cell::RefCell::new({
        let mut t: Box<[u8; 1 << 16]> = vec![0u8; 1 << 16].into_boxed_slice().try_into().unwrap();
        for i in 0..256 {
            t[i] = i as u8;
        }
        t
    });
}

/// Write what `marked` stands for directly into `out` (`out.len() == marked.len()`).
fn unmark_into(marked: &[u16], window: &[u8], out: &mut [u8]) {
    if marked.is_empty() {
        return;
    }
    UNMARK_LUT.with_borrow_mut(|all| {
        all[MARK as usize..MARK as usize + window.len()].copy_from_slice(window);
        let (eights, rest) = marked.as_chunks::<8>();
        let (oe, or) = out.as_chunks_mut::<8>();
        for (d, e) in oe.iter_mut().zip(eights) {
            *d = e.map(|v| all[v as usize]);
        }
        for (d, &v) in or.iter_mut().zip(rest) {
            *d = all[v as usize];
        }
    });
}

/// Append what `marked` stands for without pre-zeroing.
fn unmark(marked: &[u16], window: &[u8], out: &mut Vec<u8>) {
    if marked.is_empty() {
        return;
    }
    out.reserve(marked.len());
    let from = out.len();
    UNMARK_LUT.with_borrow_mut(|all| {
        all[MARK as usize..MARK as usize + window.len()].copy_from_slice(window);
        let dst = &mut out.spare_capacity_mut()[..marked.len()];
        let (eights, rest) = marked.as_chunks::<8>();
        let (oe, or) = dst.as_chunks_mut::<8>();
        for (d, e) in oe.iter_mut().zip(eights) {
            *d = e.map(|v| std::mem::MaybeUninit::new(all[v as usize]));
        }
        for (d, &v) in or.iter_mut().zip(rest) {
            d.write(all[v as usize]);
        }
    });
    // SAFETY: all `marked.len()` elements in `spare_capacity_mut()[..marked.len()]` were initialized.
    unsafe { out.set_len(from + marked.len()) };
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
    unmark(&marked[from..], window, &mut w);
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
        Dest::Reader(_) => (workers + 2).min(8),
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
            if reader.take(3) == 4 && is_block(&mut reader) {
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
