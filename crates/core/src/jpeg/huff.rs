//! Huffman codes of JPEG: tables that give a code together with the value
//! after it, and others that step over several at a time.

use std::sync::OnceLock;

/// Bits looked up at once.
const LOOK: u32 = 11;

// Entries: bits 0-5 how many to take, 8-15 zeros before the value, 16-31 the
// value. The rest are marked, with the code's length in bits 0-5:
/// The value didn't fit; its size in bits is where it would be.
const LONG: u32 = 1 << 6;
/// Nothing but zeros from here on.
const END: u32 = 1 << 7;

pub struct Table {
    look: [u32; 1 << LOOK],
    /// For stepping over, if that is done at all: bits 0-5 to take, 8-15
    /// places, `END`. 0: one by one.
    skip: OnceLock<Box<[u16; 1 << LOOK]>>,
    /// One past the last code of each length, at the top of 16 bits.
    past: [u32; 17],
    /// From a code of each length to where its symbol is.
    base: [i32; 17],
    symbols: [u8; 256],
}

impl Table {
    /// From a DHT segment: how many codes of each length, then the symbols.
    pub fn new(counts: &[u8; 16], list: &[u8]) -> Option<Box<Table>> {
        let mut t = Box::new(Table { look: [0; 1 << LOOK], skip: OnceLock::new(), past: [0; 17], base: [0; 17], symbols: [0; 256] });
        t.symbols.get_mut(..list.len())?.copy_from_slice(list);
        let (mut code, mut at) = (0u32, 0usize);
        for len in 1..=16u32 {
            let n = counts[len as usize - 1] as usize;
            t.base[len as usize] = at as i32 - code as i32;
            for &symbol in list.get(at..at + n)? {
                if code >> len != 0 {
                    return None;
                }
                if len <= LOOK {
                    let (run, size) = (symbol as u32 >> 4, symbol as u32 & 15);
                    let from = (code << (LOOK - len)) as usize;
                    for (low, e) in t.look[from..from + (1 << (LOOK - len))].iter_mut().enumerate() {
                        *e = if size == 0 {
                            len | if run == 15 { run << 8 | LONG } else { END }
                        } else if len + size <= LOOK {
                            let bits = (low as u32 >> (LOOK - len - size)) & ((1 << size) - 1);
                            (len + size) | run << 8 | (extend(bits, size) as u32) << 16
                        } else {
                            len | LONG | run << 8 | size << 16
                        };
                    }
                }
                code += 1;
            }
            at += n;
            t.past[len as usize] = code << (16 - len);
            code <<= 1;
        }
        Some(t)
    }

    fn skips(&self) -> &[u16; 1 << LOOK] {
        self.skip.get_or_init(|| {
            let mut skip = Box::new([0; 1 << LOOK]);
            // As many as fit, one after the other.
            for i in 0..1 << LOOK {
                let (mut bits, mut places, mut end) = (0, 0, false);
                while !end {
                    let e = self.look[(i << bits) & ((1 << LOOK) - 1)];
                    let size = if e & LONG != 0 { e >> 16 } else { 0 };
                    let take = (e & 63) + size;
                    if e == 0 || bits + take > LOOK {
                        break;
                    }
                    bits += take;
                    end = e & END != 0;
                    // The end counts as one, so that it is not believed after a full block.
                    places += if end { 1 } else { (e >> 8 & 15) + 1 };
                }
                if places > 0 && places <= 64 {
                    skip[i] = (bits | places << 8) as u16 | if end { END as u16 } else { 0 };
                }
            }
            skip
        })
    }
}

/// A value from its bits: those that begin with a zero are negative.
#[inline(always)]
fn extend(bits: u32, size: u32) -> i32 {
    bits as i32 - if bits >> (size - 1) & 1 == 0 { (1 << size) - 1 } else { 0 }
}

/// Where reading is, from the first bit on.
#[derive(Clone, Copy)]
pub struct Bits<'a> {
    data: &'a [u8],
    buf: u64,
    n: u32,
    at: usize,
}

/// Methods that go on for long work on a copy, so that it stays in registers.
impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8], bit: usize) -> Bits<'a> {
        let mut b = Bits { data, buf: 0, n: 0, at: bit / 8 };
        b.fill();
        b.take(bit as u32 % 8);
        b
    }

    /// How many were taken.
    pub fn bit(&self) -> usize {
        self.at * 8 - self.n as usize
    }

    /// There are at least 56 afterwards.
    #[inline(always)]
    fn fill(&mut self) {
        let next = match self.data.get(self.at..self.at + 8) {
            Some(b) => u64::from_be_bytes(b.try_into().unwrap()),
            None => last(self.data, self.at),
        };
        self.buf |= next >> self.n;
        self.at += ((63 - self.n) >> 3) as usize;
        self.n |= 56;
    }

    #[inline(always)]
    fn take(&mut self, n: u32) {
        self.buf <<= n;
        self.n -= n;
    }

    /// What didn't fit in the table: zeros before it and the value, or none
    /// at the end. Takes up to 31 bits.
    #[inline(always)]
    fn long(&mut self, e: u32, t: &Table) -> Option<(usize, i32, bool)> {
        let e = if e == 0 {
            let (e, len) = long_code(self.buf, t)?;
            self.take(len);
            e
        } else {
            self.take(e & 63);
            e
        };
        if e & END != 0 {
            return Some((0, 0, true));
        }
        let size = e >> 16;
        let mut value = 0;
        if size > 0 {
            value = extend((self.buf >> (64 - size)) as u32, size);
            self.take(size);
        }
        Some(((e >> 8 & 15) as usize, value, false))
    }

    /// The first value of a block: the difference to that of the last one.
    #[inline(always)]
    pub fn first(&mut self, t: &Table) -> Option<i32> {
        self.fill();
        let e = t.look[(self.buf >> (64 - LOOK)) as usize];
        if e & 63 != 0 && e & (LONG | END) == 0 {
            self.take(e & 63);
            return Some(e as i32 >> 16);
        }
        self.long(e, t).map(|v| v.1)
    }

    /// The other values of a block that aren't zero: `put` gets the place in
    /// zigzag order, up to 78 in broken files, and the value.
    #[inline(always)]
    pub fn rest(&mut self, t: &Table, put: impl FnMut(usize, i32)) -> Option<()> {
        let mut b = *self;
        let ok = b.values(t, put);
        *self = b;
        ok
    }

    #[inline(always)]
    fn values(&mut self, t: &Table, mut put: impl FnMut(usize, i32)) -> Option<()> {
        let mut k = 1;
        loop {
            self.fill();
            // There is enough for a few of those that fit.
            for _ in 0..5 {
                let e = t.look[(self.buf >> (64 - LOOK)) as usize];
                if e & (LONG | END) == 0 && e != 0 {
                    k += (e >> 8 & 15) as usize;
                    put(k, e as i32 >> 16);
                    self.take(e & 63);
                    k += 1;
                } else if e & END != 0 {
                    self.take(e & 63);
                    return Some(());
                } else {
                    self.fill();
                    let (run, value, end) = self.long(e, t)?;
                    if end {
                        return Some(());
                    }
                    k += run;
                    put(k, value);
                    k += 1;
                    if k < 64 {
                        break;
                    }
                }
                if k >= 64 {
                    return (k == 64).then_some(());
                }
            }
        }
    }

    /// Steps over those values.
    #[inline(always)]
    pub fn skip(&mut self, t: &Table) -> Option<()> {
        let mut b = *self;
        let ok = b.step_over(t);
        *self = b;
        ok
    }

    #[inline(always)]
    fn step_over(&mut self, t: &Table) -> Option<()> {
        let skips = t.skips();
        let mut k = 1;
        loop {
            self.fill();
            for _ in 0..5 {
                let e = skips[(self.buf >> (64 - LOOK)) as usize] as u32;
                let to = k + (e >> 8) as usize;
                if e != 0 && to <= 64 {
                    self.take(e & 63);
                    if e & END != 0 || to == 64 {
                        return Some(());
                    }
                    k = to;
                } else {
                    self.fill();
                    let e = t.look[(self.buf >> (64 - LOOK)) as usize];
                    if e & (LONG | END) == 0 && e != 0 {
                        self.take(e & 63);
                        k += (e >> 8 & 15) as usize + 1;
                    } else {
                        let (run, _, end) = self.long(e, t)?;
                        if end {
                            return Some(());
                        }
                        k += run + 1;
                    }
                    if k >= 64 {
                        return (k == 64).then_some(());
                    }
                    break;
                }
            }
        }
    }
}

/// A symbol as an entry that isn't 0, and the length of its code. The reader
/// itself is not handed over: it would no longer be kept in registers.
#[cold]
#[inline(never)]
fn long_code(buf: u64, t: &Table) -> Option<(u32, u32)> {
    let top = (buf >> 48) as u32;
    let len = (LOOK + 1..=16).find(|&l| top < t.past[l as usize])?;
    let i = (top >> (16 - len)) as i32 + t.base[len as usize];
    let symbol = *t.symbols.get(i as usize)? as u32;
    let e = match (symbol >> 4, symbol & 15) {
        (15, 0) => 15 << 8 | LONG,
        (_, 0) => END,
        (run, size) => LONG | run << 8 | size << 16,
    };
    Some((e, len))
}

/// The last bytes, with zeros after them.
#[cold]
fn last(data: &[u8], at: usize) -> u64 {
    let mut b = [0; 8];
    let rest = data.get(at..).unwrap_or(&[]);
    b[..rest.len()].copy_from_slice(rest);
    u64::from_be_bytes(b)
}
