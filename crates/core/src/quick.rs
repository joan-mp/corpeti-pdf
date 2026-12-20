//! Reads what most of any content is made of: plain numbers and an operator
//! of a few letters after them. Where things are is found for 64 bytes at
//! once, and a number takes the same few steps whatever it looks like.
//! Anything else is left to the [`ContentLexer`](crate::content::ContentLexer),
//! which this has to agree with to the last bit.

use crate::parse::{is_regular, POW10};

/// Bytes looked at together.
pub const WIDE: usize = 64;
/// There have to be that many before the first one: numbers are loaded from
/// their end backwards.
pub const BEFORE: usize = 16;
/// Operands that fit.
pub const MOST: usize = 8;
/// Digits that are exact in a float and fit in what is loaded, with a dot.
const DIGITS: u32 = 15;

/// Where there are certain bytes, a bit for each.
struct Masks {
    space: u64,
    digit: u64,
    dot: u64,
}

impl Masks {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512bw"))]
    #[inline(always)]
    fn of(b: &[u8; WIDE]) -> Masks {
        use std::arch::x86_64::*;
        // SAFETY: the function is only there with AVX-512.
        unsafe {
            let v = _mm512_loadu_si512(b.as_ptr().cast());
            let is = |c: u8| _mm512_cmpeq_epi8_mask(v, _mm512_set1_epi8(c as i8));
            // 9 to 13 but for 11, 0 and 32.
            let space = _mm512_cmplt_epu8_mask(_mm512_sub_epi8(v, _mm512_set1_epi8(9)), _mm512_set1_epi8(5));
            Masks {
                space: space & !is(11) | is(0) | is(b' '),
                digit: _mm512_cmplt_epu8_mask(_mm512_sub_epi8(v, _mm512_set1_epi8(b'0' as i8)), _mm512_set1_epi8(10)),
                dot: is(b'.'),
            }
        }
    }

    #[cfg(all(target_arch = "x86_64", not(target_feature = "avx512bw")))]
    #[inline(always)]
    fn of(b: &[u8; WIDE]) -> Masks {
        use std::arch::x86_64::*;
        let mut m = Masks { space: 0, digit: 0, dot: 0 };
        for (i, part) in b.as_chunks::<16>().0.iter().enumerate() {
            // SAFETY: every x86-64 has SSE2.
            let (space, digit, dot) = unsafe {
                let v = _mm_loadu_si128(part.as_ptr().cast());
                let is = |c: u8| _mm_cmpeq_epi8(v, _mm_set1_epi8(c as i8));
                let within = |from: u8, n: u8| {
                    let d = _mm_sub_epi8(v, _mm_set1_epi8(from as i8));
                    _mm_cmpeq_epi8(_mm_min_epu8(d, _mm_set1_epi8(n as i8 - 1)), d)
                };
                let space = _mm_or_si128(_mm_andnot_si128(is(11), within(9, 5)), _mm_or_si128(is(0), is(b' ')));
                let bits = |v| _mm_movemask_epi8(v) as u32 as u64;
                (bits(space), bits(within(b'0', 10)), bits(is(b'.')))
            };
            m.space |= space << (16 * i);
            m.digit |= digit << (16 * i);
            m.dot |= dot << (16 * i);
        }
        m
    }

    #[cfg(not(target_arch = "x86_64"))]
    #[inline(always)]
    fn of(b: &[u8; WIDE]) -> Masks {
        // A bit of each of 8 bytes, gathered in the top one.
        let gather = |f: &dyn Fn(u8) -> bool| {
            b.as_chunks::<8>().0.iter().enumerate().fold(0u64, |m, (i, p)| {
                let v = u64::from_le_bytes(p.map(|c| f(c) as u8));
                m | (v.wrapping_mul(0x0102_0408_1020_4080) >> 56) << (8 * i)
            })
        };
        Masks { space: gather(&crate::parse::is_ws), digit: gather(&|c| c.is_ascii_digit()), dot: gather(&|c| c == b'.') }
    }
}

/// The last n of 16 bytes. The tables are longer than needed, so that a mask
/// keeps within them.
static LAST: [u128; 32] = {
    let mut t = [0; 32];
    let mut n = 1;
    while n <= 16 {
        t[n] = !0 << (128 - 8 * n);
        n += 1;
    }
    t
};

/// What to divide by for that many digits after a dot; 16 is for no dot.
static PARTS: [f64; 32] = {
    let mut t = [1.0; 32];
    let mut n = 0;
    while n < 16 {
        t[n] = POW10[n];
        n += 1;
    }
    t
};

/// The number that `digits` digits make, that end where `b` does. There is a
/// dot before the last `after` of them; 16 if there is none.
#[inline(always)]
fn value(b: &[u8; 16], digits: u32, after: u32) -> u64 {
    let (keep, digits) = (&LAST[after as usize % 32], &LAST[digits as usize % 32]);
    #[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
    // SAFETY: the block is only there with SSE4.1, and all that is loaded has
    // 16 bytes.
    unsafe {
        use std::arch::x86_64::*;
        let load = |m: &u128| _mm_loadu_si128((m as *const u128).cast());
        let v = _mm_xor_si128(_mm_loadu_si128(b.as_ptr().cast()), _mm_set1_epi8(0x30));
        // Those before the dot move over it.
        let keep = load(keep);
        let v = _mm_or_si128(_mm_and_si128(v, keep), _mm_andnot_si128(keep, _mm_slli_si128::<1>(v)));
        let v = _mm_and_si128(v, load(digits));
        // Pairs of digits, pairs of pairs, and eight at a time.
        let v = _mm_maddubs_epi16(v, _mm_set1_epi16(0x010a));
        let v = _mm_madd_epi16(v, _mm_set1_epi32(0x0001_0064));
        let v = _mm_madd_epi16(_mm_packus_epi32(v, v), _mm_set1_epi32(0x0001_2710));
        let v = _mm_cvtsi128_si64(v) as u64;
        (v & 0xffff_ffff) * 100_000_000 + (v >> 32)
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse4.1")))]
    {
        let v = u128::from_le_bytes(*b) ^ 0x3030_3030_3030_3030_3030_3030_3030_3030;
        let v = (v & keep | (v << 8) & !keep) & digits;
        let eight = |v: u64| {
            let v = v.wrapping_mul(10).wrapping_add(v >> 8) & 0x00ff_00ff_00ff_00ff;
            let v = v.wrapping_mul(100).wrapping_add(v >> 16) & 0x0000_ffff_0000_ffff;
            v.wrapping_mul(10_000).wrapping_add(v >> 32) & 0xffff_ffff
        };
        eight(v as u64) * 100_000_000 + eight((v >> 64) as u64)
    }
}

/// Operands, as many as were read.
pub struct Numbers<'a> {
    v: &'a [f64; MOST],
    /// Those without a dot, a bit for each.
    whole: u32,
    /// Those that are `/Name` slices in `buf`.
    names: u32,
    /// Those that are `(string)` slices in `buf`.
    strs: u32,
    slices: &'a [(usize, usize); MOST],
    buf: &'a [u8],
    n: usize,
}

impl<'a> Numbers<'a> {
    /// True if every operand is a number (no names or strings).
    #[inline(always)]
    pub fn all_numbers(&self) -> bool {
        (self.names | self.strs) == 0
    }

    /// Zero if there is none.
    #[inline(always)]
    pub fn get(&self, i: usize) -> f64 {
        if i < self.n { self.v[i] } else { 0.0 }
    }

    #[inline(always)]
    pub fn push_objects(&self, out: &mut Vec<crate::object::Object>) {
        use crate::object::{Name, Object};
        for i in 0..self.n {
            let bit = 1u32 << i;
            let o = if self.names & bit != 0 {
                let (a, b) = self.slices[i];
                Object::Name(Name::new(&self.buf[a..b]))
            } else if self.strs & bit != 0 {
                let (a, b) = self.slices[i];
                Object::String(Name::new(&self.buf[a..b]))
            } else if self.whole & bit != 0 {
                Object::Int(self.v[i] as i64)
            } else {
                Object::Real(self.v[i])
            };
            out.push(o);
        }
    }
}

/// Read operations from `from` on, for as long as `each` wants more. It gets
/// the operator and its operands (plain numbers, simple unescaped `/Name`s,
/// and simple unescaped `(string)`s). Returns where the first one starts that
/// was not read: there is something else there, or not enough behind it.
#[inline(always)]
pub fn read(buf: &[u8], from: usize, mut each: impl FnMut(&[u8], Numbers) -> bool) -> usize {
    let mut done = from;
    if from < BEFORE {
        return done;
    }
    let mut v = [0.0; MOST];
    let mut slices = [(0usize, 0usize); MOST];
    let (mut n, mut whole, mut names, mut strs) = (0usize, 0u32, 0u32, 0u32);
    let mut p = from;
    'wide: while let Some(b) = buf.get(p..p + WIDE) {
        let b: &[u8; WIDE] = b.try_into().unwrap();
        let m = Masks::of(b);
        let number = m.digit | m.dot;
        let mut left = !m.space;
        while left != 0 {
            let s = left.trailing_zeros();
            let first = b[s as usize % WIDE];
            if first == b'(' {
                // Fast path for unescaped literal strings without nested parens or CR.
                if n >= MOST {
                    return done;
                }
                let mut j = s as usize + 1;
                let mut ok = false;
                while j < WIDE {
                    let c = b[j];
                    if c == b')' {
                        ok = true;
                        break;
                    }
                    if c == b'\\' || c == b'(' || c == b'\r' {
                        return done;
                    }
                    j += 1;
                }
                if !ok {
                    if s == 0 {
                        return done;
                    }
                    p += s as usize;
                    continue 'wide;
                }
                slices[n] = (p + s as usize + 1, p + j);
                strs |= 1u32 << n;
                n += 1;
                let next = j + 1;
                if next >= WIDE {
                    break;
                }
                left = (!m.space) & (!0u64 << next);
                continue;
            }
            let ends = m.space & (!0 << s);
            if ends == 0 {
                // It goes on behind these bytes.
                if s == 0 {
                    return done;
                }
                p += s as usize;
                continue 'wide;
            }
            let e = ends.trailing_zeros();
            let behind = !0 << e;
            left &= behind;
            if first == b'/' {
                // Fast path for simple unescaped `/Name` followed by whitespace.
                if n >= MOST {
                    return done;
                }
                let name = &b[s as usize + 1..e as usize];
                if !name.iter().all(|&c| is_regular(c) && c != b'#') {
                    return done;
                }
                slices[n] = (p + s as usize + 1, p + e as usize);
                names |= 1u32 << n;
                n += 1;
                continue;
            }
            let neg = first == b'-';
            let token = (!0 << s << neg as u32) & !behind;
            if token & !number == 0 {
                let dots = m.dot & token;
                let has = dots != 0;
                let digits = (token ^ dots).count_ones();
                let one = dots & dots.wrapping_sub(1) == 0;
                if !one || digits.wrapping_sub(1) >= DIGITS || n >= MOST {
                    return done;
                }
                let after = if has { e - 1 - dots.trailing_zeros() } else { 16 };
                // SAFETY: the end is within these 64 bytes, and after `from`.
                let last = unsafe { &*buf.as_ptr().add(p + e as usize - 16).cast::<[u8; 16]>() };
                let x = value(last, digits, after);
                // Without a dot there is no negative zero.
                let minus = (neg & (has | (x != 0))) as u64;
                let f = if has { x as i64 as f64 / PARTS[after as usize % 32] } else { x as i64 as f64 };
                v[n] = f64::from_bits(f.to_bits() ^ minus << 63);
                whole |= (!has as u32) << n;
                n += 1;
            } else {
                let op = &b[s as usize..e as usize];
                // Numbers of another kind start with these; BI needs inline image parsing.
                if op.len() > 3 || op == b"BI" || matches!(first, b'0'..=b'9' | b'+' | b'-' | b'.') || !op.iter().all(|&c| is_regular(c)) {
                    return done;
                }
                done = p + e as usize;
                if !each(op, Numbers { v: &v, whole, names, strs, slices: &slices, buf, n }) {
                    return done;
                }
                (n, whole, names, strs) = (0, 0, 0, 0);
            }
        }
        p += WIDE;
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_are_right_for_every_byte() {
        for c in 0..=255u8 {
            for at in [0, 7, 8, 15, 16, 37, 63] {
                let mut b = [b'x'; WIDE];
                b[at] = c;
                let m = Masks::of(&b);
                let want = |is: bool| (is as u64) << at;
                assert_eq!((m.space, m.digit, m.dot), (want(crate::parse::is_ws(c)), want(c.is_ascii_digit()), want(c == b'.')), "{c} at {at}");
            }
        }
    }
}
