//! The arithmetic coder under nearly everything in DjVu (appendix 3 of the
//! specification), and the general compressor built on it (appendix 4).

/// For each state: how much a likely bit takes, from where on the state gets
/// better, and the next state after a likely and an unlikely bit.
#[rustfmt::skip]
static STATES: [(u16, u16, u8, u8); 251] = [
    (0x8000, 0x0000, 84, 145), (0x8000, 0x0000, 3, 4), (0x8000, 0x0000, 4, 3), (0x6BBD, 0x10A5, 5, 1), (0x6BBD, 0x10A5, 6, 2), (0x5D45, 0x1F28, 7, 3),
    (0x5D45, 0x1F28, 8, 4), (0x51B9, 0x2BD3, 9, 5), (0x51B9, 0x2BD3, 10, 6), (0x4813, 0x36E3, 11, 7), (0x4813, 0x36E3, 12, 8), (0x3FD5, 0x408C, 13, 9),
    (0x3FD5, 0x408C, 14, 10), (0x38B1, 0x48FD, 15, 11), (0x38B1, 0x48FD, 16, 12), (0x3275, 0x505D, 17, 13), (0x3275, 0x505D, 18, 14), (0x2CFD, 0x56D0, 19, 15),
    (0x2CFD, 0x56D0, 20, 16), (0x2825, 0x5C71, 21, 17), (0x2825, 0x5C71, 22, 18), (0x23AB, 0x615B, 23, 19), (0x23AB, 0x615B, 24, 20), (0x1F87, 0x65A5, 25, 21),
    (0x1F87, 0x65A5, 26, 22), (0x1BBB, 0x6962, 27, 23), (0x1BBB, 0x6962, 28, 24), (0x1845, 0x6CA2, 29, 25), (0x1845, 0x6CA2, 30, 26), (0x1523, 0x6F74, 31, 27),
    (0x1523, 0x6F74, 32, 28), (0x1253, 0x71E6, 33, 29), (0x1253, 0x71E6, 34, 30), (0x0FCF, 0x7404, 35, 31), (0x0FCF, 0x7404, 36, 32), (0x0D95, 0x75D6, 37, 33),
    (0x0D95, 0x75D6, 38, 34), (0x0B9D, 0x7768, 39, 35), (0x0B9D, 0x7768, 40, 36), (0x09E3, 0x78C2, 41, 37), (0x09E3, 0x78C2, 42, 38), (0x0861, 0x79EA, 43, 39),
    (0x0861, 0x79EA, 44, 40), (0x0711, 0x7AE7, 45, 41), (0x0711, 0x7AE7, 46, 42), (0x05F1, 0x7BBE, 47, 43), (0x05F1, 0x7BBE, 48, 44), (0x04F9, 0x7C75, 49, 45),
    (0x04F9, 0x7C75, 50, 46), (0x0425, 0x7D0F, 51, 47), (0x0425, 0x7D0F, 52, 48), (0x0371, 0x7D91, 53, 49), (0x0371, 0x7D91, 54, 50), (0x02D9, 0x7DFE, 55, 51),
    (0x02D9, 0x7DFE, 56, 52), (0x0259, 0x7E5A, 57, 53), (0x0259, 0x7E5A, 58, 54), (0x01ED, 0x7EA6, 59, 55), (0x01ED, 0x7EA6, 60, 56), (0x0193, 0x7EE6, 61, 57),
    (0x0193, 0x7EE6, 62, 58), (0x0149, 0x7F1A, 63, 59), (0x0149, 0x7F1A, 64, 60), (0x010B, 0x7F45, 65, 61), (0x010B, 0x7F45, 66, 62), (0x00D5, 0x7F6B, 67, 63),
    (0x00D5, 0x7F6B, 68, 64), (0x00A5, 0x7F8D, 69, 65), (0x00A5, 0x7F8D, 70, 66), (0x007B, 0x7FAA, 71, 67), (0x007B, 0x7FAA, 72, 68), (0x0057, 0x7FC3, 73, 69),
    (0x0057, 0x7FC3, 74, 70), (0x003B, 0x7FD7, 75, 71), (0x003B, 0x7FD7, 76, 72), (0x0023, 0x7FE7, 77, 73), (0x0023, 0x7FE7, 78, 74), (0x0013, 0x7FF2, 79, 75),
    (0x0013, 0x7FF2, 80, 76), (0x0007, 0x7FFA, 81, 77), (0x0007, 0x7FFA, 82, 78), (0x0001, 0x7FFF, 81, 79), (0x0001, 0x7FFF, 82, 80), (0x5695, 0x0000, 9, 85),
    (0x24EE, 0x0000, 86, 226), (0x8000, 0x0000, 5, 6), (0x0D30, 0x0000, 88, 176), (0x481A, 0x0000, 89, 143), (0x0481, 0x0000, 90, 138), (0x3579, 0x0000, 91, 141),
    (0x017A, 0x0000, 92, 112), (0x24EF, 0x0000, 93, 135), (0x007B, 0x0000, 94, 104), (0x1978, 0x0000, 95, 133), (0x0028, 0x0000, 96, 100), (0x10CA, 0x0000, 97, 129),
    (0x000D, 0x0000, 82, 98), (0x0B5D, 0x0000, 99, 127), (0x0034, 0x0000, 76, 72), (0x078A, 0x0000, 101, 125), (0x00A0, 0x0000, 70, 102), (0x050F, 0x0000, 103, 123),
    (0x0117, 0x0000, 66, 60), (0x0358, 0x0000, 105, 121), (0x01EA, 0x0000, 106, 110), (0x0234, 0x0000, 107, 119), (0x0144, 0x0000, 66, 108), (0x0173, 0x0000, 109, 117),
    (0x0234, 0x0000, 60, 54), (0x00F5, 0x0000, 111, 115), (0x0353, 0x0000, 56, 48), (0x00A1, 0x0000, 69, 113), (0x05C5, 0x0000, 114, 134), (0x011A, 0x0000, 65, 59),
    (0x03CF, 0x0000, 116, 132), (0x01AA, 0x0000, 61, 55), (0x0285, 0x0000, 118, 130), (0x0286, 0x0000, 57, 51), (0x01AB, 0x0000, 120, 128), (0x03D3, 0x0000, 53, 47),
    (0x011A, 0x0000, 122, 126), (0x05C5, 0x0000, 49, 41), (0x00BA, 0x0000, 124, 62), (0x08AD, 0x0000, 43, 37), (0x007A, 0x0000, 72, 66), (0x0CCC, 0x0000, 39, 31),
    (0x01EB, 0x0000, 60, 54), (0x1302, 0x0000, 33, 25), (0x02E6, 0x0000, 56, 50), (0x1B81, 0x0000, 29, 131), (0x045E, 0x0000, 52, 46), (0x24EF, 0x0000, 23, 17),
    (0x0690, 0x0000, 48, 40), (0x2865, 0x0000, 23, 15), (0x09DE, 0x0000, 42, 136), (0x3987, 0x0000, 137, 7), (0x0DC8, 0x0000, 38, 32), (0x2C99, 0x0000, 21, 139),
    (0x10CA, 0x0000, 140, 172), (0x3B5F, 0x0000, 15, 9), (0x0B5D, 0x0000, 142, 170), (0x5695, 0x0000, 9, 85), (0x078A, 0x0000, 144, 168), (0x8000, 0x0000, 141, 248),
    (0x050F, 0x0000, 146, 166), (0x24EE, 0x0000, 147, 247), (0x0358, 0x0000, 148, 164), (0x0D30, 0x0000, 149, 197), (0x0234, 0x0000, 150, 162), (0x0481, 0x0000, 151, 95),
    (0x0173, 0x0000, 152, 160), (0x017A, 0x0000, 153, 173), (0x00F5, 0x0000, 154, 158), (0x007B, 0x0000, 155, 165), (0x00A1, 0x0000, 70, 156), (0x0028, 0x0000, 157, 161),
    (0x011A, 0x0000, 66, 60), (0x000D, 0x0000, 81, 159), (0x01AA, 0x0000, 62, 56), (0x0034, 0x0000, 75, 71), (0x0286, 0x0000, 58, 52), (0x00A0, 0x0000, 69, 163),
    (0x03D3, 0x0000, 54, 48), (0x0117, 0x0000, 65, 59), (0x05C5, 0x0000, 50, 42), (0x01EA, 0x0000, 167, 171), (0x08AD, 0x0000, 44, 38), (0x0144, 0x0000, 65, 169),
    (0x0CCC, 0x0000, 40, 32), (0x0234, 0x0000, 59, 53), (0x1302, 0x0000, 34, 26), (0x0353, 0x0000, 55, 47), (0x1B81, 0x0000, 30, 174), (0x05C5, 0x0000, 175, 193),
    (0x24EF, 0x0000, 24, 18), (0x03CF, 0x0000, 177, 191), (0x2B74, 0x0000, 178, 222), (0x0285, 0x0000, 179, 189), (0x201D, 0x0000, 180, 218), (0x01AB, 0x0000, 181, 187),
    (0x1715, 0x0000, 182, 216), (0x011A, 0x0000, 183, 185), (0x0FB7, 0x0000, 184, 214), (0x00BA, 0x0000, 69, 61), (0x0A67, 0x0000, 186, 212), (0x01EB, 0x0000, 59, 53),
    (0x06E7, 0x0000, 188, 210), (0x02E6, 0x0000, 55, 49), (0x0496, 0x0000, 190, 208), (0x045E, 0x0000, 51, 45), (0x030D, 0x0000, 192, 206), (0x0690, 0x0000, 47, 39),
    (0x0206, 0x0000, 194, 204), (0x09DE, 0x0000, 41, 195), (0x0155, 0x0000, 196, 202), (0x0DC8, 0x0000, 37, 31), (0x00E1, 0x0000, 198, 200), (0x2B74, 0x0000, 199, 243),
    (0x0094, 0x0000, 72, 64), (0x201D, 0x0000, 201, 239), (0x0188, 0x0000, 62, 56), (0x1715, 0x0000, 203, 237), (0x0252, 0x0000, 58, 52), (0x0FB7, 0x0000, 205, 235),
    (0x0383, 0x0000, 54, 48), (0x0A67, 0x0000, 207, 233), (0x0547, 0x0000, 50, 44), (0x06E7, 0x0000, 209, 231), (0x07E2, 0x0000, 46, 38), (0x0496, 0x0000, 211, 229),
    (0x0BC0, 0x0000, 40, 34), (0x030D, 0x0000, 213, 227), (0x1178, 0x0000, 36, 28), (0x0206, 0x0000, 215, 225), (0x19DA, 0x0000, 30, 22), (0x0155, 0x0000, 217, 223),
    (0x24EF, 0x0000, 26, 16), (0x00E1, 0x0000, 219, 221), (0x320E, 0x0000, 20, 220), (0x0094, 0x0000, 71, 63), (0x432A, 0x0000, 14, 8), (0x0188, 0x0000, 61, 55),
    (0x447D, 0x0000, 14, 224), (0x0252, 0x0000, 57, 51), (0x5ECE, 0x0000, 8, 2), (0x0383, 0x0000, 53, 47), (0x8000, 0x0000, 228, 87), (0x0547, 0x0000, 49, 43),
    (0x481A, 0x0000, 230, 246), (0x07E2, 0x0000, 45, 37), (0x3579, 0x0000, 232, 244), (0x0BC0, 0x0000, 39, 33), (0x24EF, 0x0000, 234, 238), (0x1178, 0x0000, 35, 27),
    (0x1978, 0x0000, 138, 236), (0x19DA, 0x0000, 29, 21), (0x2865, 0x0000, 24, 16), (0x24EF, 0x0000, 25, 15), (0x3987, 0x0000, 240, 8), (0x320E, 0x0000, 19, 241),
    (0x2C99, 0x0000, 22, 242), (0x432A, 0x0000, 13, 7), (0x3B5F, 0x0000, 16, 10), (0x447D, 0x0000, 13, 245), (0x5695, 0x0000, 10, 2), (0x5ECE, 0x0000, 7, 1),
    (0x8000, 0x0000, 244, 83), (0x8000, 0x0000, 249, 250), (0x5695, 0x0000, 10, 2), (0x481A, 0x0000, 89, 143), (0x481A, 0x0000, 230, 246),
];

/// How many bytes may be missing at the end: they count as ones, and what
/// ends with ones may have been cut short. More than this, and it is damaged.
const MISSING: usize = 4096;

pub struct Zp<'a> {
    a: u32,
    c: u32,
    data: &'a [u8],
    at: usize,
    /// Bits to come, from the top.
    bits: u64,
    have: u32,
}

impl<'a> Zp<'a> {
    pub fn new(data: &'a [u8]) -> Zp<'a> {
        let mut z = Zp { a: 0, c: 0, data, at: 0, bits: 0, have: 0 };
        z.fill();
        z.c = (z.bits >> 48) as u32;
        z.bits <<= 16;
        z.have -= 16;
        z
    }

    #[inline(never)]
    fn fill(&mut self) {
        while self.have <= 56 {
            let b = self.data.get(self.at).copied().unwrap_or(0xFF);
            self.at += 1;
            self.bits |= (b as u64) << (56 - self.have);
            self.have += 8;
        }
    }

    /// Whether it went on long after the data had ended.
    pub fn exhausted(&self) -> bool {
        self.at > self.data.len() + MISSING
    }

    #[inline]
    fn renormalize(&mut self) {
        let n = (self.a as u16).leading_ones();
        if self.have < n {
            self.fill();
        }
        self.a = self.a << n & 0xFFFF;
        self.c = (self.c << n | (self.bits >> 32 >> (32 - n)) as u32) & 0xFFFF;
        self.bits <<= n;
        self.have -= n;
    }

    /// One bit, by what is known of those with the same context.
    #[inline(always)]
    pub fn bit(&mut self, k: &mut u8) -> bool {
        let z = self.a + STATES[*k as usize].0 as u32;
        if z <= self.c.min(0x7FFF) {
            self.a = z;
            return *k & 1 == 1;
        }
        self.bit_slow(k, z)
    }

    #[inline]
    fn bit_slow(&mut self, k: &mut u8, z: u32) -> bool {
        let (_, enough, up, down) = STATES[*k as usize];
        let likely = *k & 1 == 1;
        let z = z.min(0x6000 + ((z + self.a) >> 2));
        let bit = if z > self.c {
            self.a += 0x10000 - z;
            self.c += 0x10000 - z;
            *k = down;
            !likely
        } else {
            if self.a >= enough as u32 {
                *k = up;
            }
            self.a = z;
            likely
        };
        self.renormalize();
        bit
    }

    #[inline]
    fn even(&mut self, z: u32) -> bool {
        let one = z > self.c;
        if one {
            self.a += 0x10000 - z;
            self.c += 0x10000 - z;
        } else {
            self.a = z;
        }
        self.renormalize();
        one
    }

    /// A bit about which nothing is known, as in pictures.
    #[inline]
    pub fn plain(&mut self) -> bool {
        self.even(0x8000 + (3 * self.a >> 3))
    }

    /// The same as the general compressor has it.
    #[inline]
    fn raw(&mut self) -> bool {
        self.even(0x8000 + (self.a >> 1))
    }
}

/// What reads or writes bits. Reading and writing a picture take the same
/// steps: who writes is told each bit (`want`), who reads finds it out.
pub trait Coder {
    fn code(&mut self, k: &mut u8, want: impl FnOnce() -> bool) -> bool;
    fn code_plain(&mut self, want: impl FnOnce() -> bool) -> bool;
    fn exhausted(&self) -> bool;
}

impl Coder for Zp<'_> {
    #[inline(always)]
    fn code(&mut self, k: &mut u8, _: impl FnOnce() -> bool) -> bool {
        self.bit(k)
    }

    #[inline(always)]
    fn code_plain(&mut self, _: impl FnOnce() -> bool) -> bool {
        self.plain()
    }

    fn exhausted(&self) -> bool {
        Zp::exhausted(self)
    }
}

/// The reader turned around. Its `c` is what follows of the data, and lies
/// between `a` and 0x10000: here `low` is the data for which it would be `a`.
#[derive(Default)]
pub struct ZpWriter {
    a: u32,
    low: u64,
    /// Bits of `low` that are done, above the 16 of the reader.
    done: u32,
    out: Vec<u8>,
}

impl ZpWriter {
    fn add(&mut self, n: u32) {
        self.low += n as u64;
        if self.low >> (16 + self.done) != 0 {
            self.low &= (1 << (16 + self.done)) - 1;
            for b in self.out.iter_mut().rev() {
                *b = b.wrapping_add(1);
                if *b != 0 {
                    break;
                }
            }
        }
    }

    fn renormalize(&mut self) {
        let n = (self.a as u16).leading_ones();
        self.a = self.a << n & 0xFFFF;
        self.low <<= n;
        self.done += n;
        while self.done >= 8 {
            self.done -= 8;
            self.out.push((self.low >> (16 + self.done)) as u8);
            self.low &= (1 << (16 + self.done)) - 1;
        }
    }

    /// `up`: the part of the range from `z` on, or the one below it.
    fn split(&mut self, z: u32, up: bool) {
        if up {
            self.add(z - self.a);
            self.a = z;
        } else {
            self.a += 0x10000 - z;
        }
        self.renormalize();
    }

    fn even(&mut self, z: u32, bit: bool) {
        self.split(z, !bit);
    }

    fn raw(&mut self, bit: bool) {
        self.even(0x8000 + (self.a >> 1), bit);
    }

    /// The shortest data that reads as what was written. Ones follow it.
    pub fn finish(mut self) -> Vec<u8> {
        let end = self.low + 0x10000 - self.a as u64;
        let last = (0..=16 + self.done).rev().map(|s| (end >> s << s).wrapping_sub(1)).find(|&v| v != u64::MAX && v >= self.low);
        self.add((last.unwrap_or(self.low) - self.low) as u32);
        let have = 16 + self.done;
        let bits = self.low << (64 - have) | u64::MAX >> have;
        self.out.extend(&bits.to_be_bytes()[..have.div_ceil(8) as usize]);
        while self.out.last() == Some(&0xFF) {
            self.out.pop();
        }
        self.out
    }
}

impl Coder for ZpWriter {
    fn code(&mut self, k: &mut u8, want: impl FnOnce() -> bool) -> bool {
        let bit = want();
        let (step, enough, up, down) = STATES[*k as usize];
        let z = self.a + step as u32;
        let likely = bit == (*k & 1 == 1);
        if likely && z < 0x8000 {
            self.add(step as u32);
            self.a = z;
            return bit;
        }
        let z = z.min(0x6000 + ((z + self.a) >> 2));
        if !likely {
            *k = down;
        } else if self.a >= enough as u32 {
            *k = up;
        }
        self.split(z, likely);
        bit
    }

    fn code_plain(&mut self, want: impl FnOnce() -> bool) -> bool {
        let bit = want();
        self.even(0x8000 + (3 * self.a >> 3), bit);
        bit
    }

    fn exhausted(&self) -> bool {
        false
    }
}

/// The bytes in the order in which they are expected.
struct Front {
    order: [u8; 256],
    freq: [u32; 4],
    add: u32,
    shift: u32,
}

impl Front {
    fn new(shift: u32) -> Front {
        Front { order: std::array::from_fn(|i| i as u8), freq: [0; 4], add: 4, shift }
    }

    /// The byte at a place. Those seen often lately stay in front.
    #[inline]
    fn take(&mut self, place: usize) -> u8 {
        let Front { order, freq, add, shift } = self;
        let byte = order[place];
        *add += *add >> *shift;
        if *add > 0x1000_0000 {
            *add >>= 24;
            freq.iter_mut().for_each(|f| *f >>= 24);
        }
        let f = if place < 4 { *add + freq[place] } else { *add };
        let mut k = place;
        if k > 3 {
            order.copy_within(3..k, 4);
            k = 3;
        }
        while k > 0 && f >= freq[k - 1] {
            order[k] = order[k - 1];
            freq[k] = freq[k - 1];
            k -= 1;
        }
        order[k] = byte;
        freq[k] = f;
        byte
    }
}

/// How much is sorted at once.
const BLOCK: usize = 1 << 20;

/// Pack as the general compressor (BZZ) does.
pub fn pack(data: &[u8]) -> Vec<u8> {
    let mut z = ZpWriter::default();
    let mut ctx = [0u8; 262];
    for block in data.chunks(BLOCK) {
        pack_block(&mut z, &mut ctx, block);
    }
    (0..24).for_each(|_| z.raw(false));
    z.finish()
}

fn pack_block(z: &mut ZpWriter, ctx: &mut [u8; 262], data: &[u8]) {
    let size = data.len() + 1;
    (0..24).rev().for_each(|i| z.raw(size >> i & 1 == 1));
    let shift = if size < 100_000 { 0 } else { 1 };
    z.raw(shift > 0);
    if shift > 0 {
        z.raw(shift > 1);
    }
    let mut front = Front::new(shift);
    let mut last = 3usize;
    for from in sorted(data) {
        let place = match (from as usize).checked_sub(1) {
            Some(i) => front.order.iter().position(|&b| b == data[i]).unwrap_or(0),
            None => 256,
        };
        let near = last.min(2);
        last = place;
        if !z.code(&mut ctx[near], || place == 0) && !z.code(&mut ctx[near + 3], || place == 1) {
            let mut at = 6;
            for b in 1..8 {
                let group = 1usize << b;
                if z.code(&mut ctx[at], || place < 2 * group) {
                    let mut n = 1;
                    for i in (0..b).rev() {
                        n = n << 1 | z.code(&mut ctx[at + n], || place >> i & 1 == 1) as usize;
                    }
                    break;
                }
                at += group;
            }
        }
        if place < 256 {
            front.take(place);
        }
    }
}

/// Where the ends of the data begin, in alphabetical order, the empty one
/// first.
fn sorted(data: &[u8]) -> Vec<u32> {
    let n = data.len() + 1;
    let mut rank: Vec<u32> = data.iter().map(|&b| b as u32 + 1).chain([0]).collect();
    let mut all: Vec<(u64, u32)> = Vec::new();
    // By their first bytes, twice as many each time.
    let mut len = 0;
    loop {
        let next = |i: usize| rank.get(i + len).copied().unwrap_or(0) as u64;
        all.clear();
        all.extend((0..n).map(|i| ((rank[i] as u64) << 32 | if len > 0 { next(i) } else { 0 }, i as u32)));
        all.sort_unstable();
        let mut r = 0;
        for k in 0..n {
            r += (k > 0 && all[k].0 != all[k - 1].0) as u32;
            rank[all[k].1 as usize] = r;
        }
        if r as usize == n - 1 {
            return all.into_iter().map(|a| a.1).collect();
        }
        len = (2 * len).max(1);
    }
}

/// Unpack what the general compressor (BZZ) packed; as much as is good.
pub fn unpack(data: &[u8], max: usize) -> Vec<u8> {
    let mut z = Zp::new(data);
    let mut ctx = [0u8; 262];
    let mut out = Vec::new();
    while unpack_block(&mut z, &mut ctx, &mut out, max).is_some() {}
    out
}

fn unpack_block(z: &mut Zp, ctx: &mut [u8; 262], out: &mut Vec<u8>, max: usize) -> Option<()> {
    let size = (0..24).fold(0usize, |n, _| n << 1 | z.raw() as usize);
    if size < 2 || size > 4 << 20 || out.len() + size > max || z.exhausted() {
        return None;
    }
    let shift = if z.raw() { 1 + z.raw() as u32 } else { 0 };

    let mut front = Front::new(shift);
    let mut last = 3usize;
    let mut marker = None;
    let mut data = Vec::with_capacity(size);
    for i in 0..size {
        let near = last.min(2);
        // The place of the byte in the order: groups of 1, 1, 2, 4 ... 128.
        let place = if z.bit(&mut ctx[near]) {
            0
        } else if z.bit(&mut ctx[near + 3]) {
            1
        } else {
            let mut at = 6;
            let mut found = 256;
            for b in 1..8 {
                let group = 1usize << b;
                if z.bit(&mut ctx[at]) {
                    let mut n = 1;
                    while n < group {
                        n = n << 1 | z.bit(&mut ctx[at + n]) as usize;
                    }
                    found = n;
                    break;
                }
                at += group;
            }
            found
        };
        last = place;
        if place == 256 {
            if marker.replace(i).is_some() {
                return None;
            }
            data.push(0);
            continue;
        }
        if i & 0xFFF == 0 && z.exhausted() {
            return None;
        }
        data.push(front.take(place));
    }

    // Undo the sorting: each entry has its byte and how many like it are before.
    let marker = marker?;
    let mut count = [0u32; 256];
    let mut links = Vec::with_capacity(size);
    for (i, &b) in data.iter().enumerate() {
        if i == marker {
            links.push(0);
        } else {
            links.push((b as u32) << 24 | count[b as usize]);
            count[b as usize] += 1;
        }
    }
    let mut start = 1;
    for c in &mut count {
        start += std::mem::replace(c, start);
    }
    let from = out.len();
    out.resize(from + size - 1, 0);
    let mut k = 0usize;
    for o in out[from..].iter_mut().rev() {
        let l = *links.get(k)?;
        *o = (l >> 24) as u8;
        k = (count[(l >> 24) as usize] + (l & 0xFF_FFFF)) as usize;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_packed_unpacks() {
        let mut n = 7u64;
        let mut noise = |len: usize, of: u64| -> Vec<u8> {
            let mut next = || {
                n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (n >> 33) % of
            };
            (0..len).map(|_| next() as u8).collect()
        };
        let mut all = vec![Vec::new(), vec![0], vec![255; 5000], b"abracadabra".repeat(700)];
        all.extend([1, 2, 3, 100, 4097, 120_000].map(|len| noise(len, 256)));
        all.extend([1, 50, 9000].map(|len| noise(len, 3)));
        for data in all {
            assert_eq!(unpack(&pack(&data), 1 << 24), data);
        }
    }

    #[test]
    fn bits_come_out_as_they_went_in() {
        let bits: Vec<bool> = (0..60_000u32).map(|i| i.wrapping_mul(2654435761) >> 24 < if i / 9000 % 2 == 0 { 3 } else { 140 }).collect();
        for len in (0..200).chain([bits.len()]) {
            let (mut w, mut k) = (ZpWriter::default(), [0u8; 3]);
            for (i, &b) in bits[..len].iter().enumerate() {
                if i % 7 == 0 { w.code_plain(|| b) } else { w.code(&mut k[i % 3], || b) };
            }
            let data = w.finish();
            let (mut z, mut k) = (Zp::new(&data), [0u8; 3]);
            for (i, &b) in bits[..len].iter().enumerate() {
                assert_eq!(if i % 7 == 0 { z.plain() } else { z.bit(&mut k[i % 3]) }, b, "bit {i} of {len}");
            }
        }
    }
}
