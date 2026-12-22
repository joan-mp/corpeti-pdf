//! Black and white pictures made of shapes that repeat, as letters do
//! (appendix 2 of the specification).

use super::zp::Zp;
use std::sync::Arc;

/// Black and white pixels from the top left, the lowest bit of a word first.
#[derive(Clone, Default)]
pub struct Bits {
    pub w: usize,
    pub h: usize,
    pub stride: usize,
    pub words: Vec<u64>,
}

impl Bits {
    pub fn new(w: usize, h: usize) -> Bits {
        let stride = w.div_ceil(64);
        Bits { w, h, stride, words: vec![0; stride * h] }
    }

    pub fn row(&self, y: usize) -> &[u64] {
        &self.words[y * self.stride..][..self.stride]
    }

    /// Blacken where `s` is black, with its top left corner at (x, y).
    fn put(&mut self, s: &Bits, x: i64, y: i64) {
        if x >= self.w as i64 || x + s.w as i64 <= 0 {
            return;
        }
        let last = if self.w % 64 == 0 { !0 } else { (1u64 << (self.w % 64)) - 1 };
        let (first, shift) = (x.div_euclid(64), x.rem_euclid(64) as u32);
        for sy in (-y).max(0)..(s.h as i64).min(self.h as i64 - y) {
            let to = &mut self.words[(y + sy) as usize * self.stride..][..self.stride];
            for (i, &v) in s.row(sy as usize).iter().enumerate() {
                let at = first + i as i64;
                if let Some(o) = usize::try_from(at).ok().and_then(|a| to.get_mut(a)) {
                    *o |= v << shift;
                }
                if shift > 0 {
                    if let Some(o) = usize::try_from(at + 1).ok().and_then(|a| to.get_mut(a)) {
                        *o |= v >> (64 - shift);
                    }
                }
            }
            if let Some(o) = to.last_mut() {
                *o &= last;
            }
        }
    }

    /// Call `f` with where each run of black in a row begins and ends.
    #[inline]
    pub fn runs(&self, y: usize, mut f: impl FnMut(usize, usize)) {
        let mut from = None;
        for (i, &word) in self.row(y).iter().enumerate() {
            let (mut v, mut at) = (word, 0u32);
            if from.is_some() {
                if word == !0 {
                    continue;
                }
                let n = v.trailing_ones();
                f(from.take().unwrap_or(0), i * 64 + n as usize);
                v >>= n;
                at = n;
            }
            while v != 0 {
                let z = v.trailing_zeros();
                v >>= z;
                at += z;
                let n = v.trailing_ones();
                if at + n == 64 {
                    from = Some(i * 64 + at as usize);
                    break;
                }
                f(i * 64 + at as usize, i * 64 + (at + n) as usize);
                v >>= n;
                at += n;
            }
        }
        if let Some(a) = from {
            f(a, self.w);
        }
    }
}

/// A shape as placed on the page, by its top left corner.
#[derive(Clone, Copy)]
pub struct Blit {
    pub shape: u32,
    pub x: i32,
    pub y: i32,
}

#[derive(Default)]
pub struct Picture {
    pub bits: Bits,
    pub shapes: Vec<Arc<Bits>>,
    pub blits: Vec<Blit>,
}

/// Contexts of a kind of number: a tree that grows as numbers are met.
struct Number {
    nodes: Vec<(u8, [u32; 2])>,
}

impl Number {
    fn new() -> Number {
        Number { nodes: vec![(0, [0; 2])] }
    }
}

const MIN: i32 = -262143;
const MAX: i32 = 262142;

struct Decoder<'a> {
    z: Zp<'a>,
    kind: Number,
    size: Number,
    matching: Number,
    abs: [Number; 2],
    diff: [Number; 2],
    place: [Number; 2],
    line: [Number; 2],
    next: [Number; 2],
    comment: [Number; 2],
    shared: Number,
    refine_flag: u8,
    new_line: u8,
    direct: Vec<u8>,
    refine: Vec<u8>,
    /// Pixels it may still take, so that a small file can't take forever.
    budget: i64,
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        let n = Number::new;
        let two = || [n(), n()];
        Decoder {
            z: Zp::new(data),
            kind: n(),
            size: n(),
            matching: n(),
            abs: two(),
            diff: two(),
            place: two(),
            line: two(),
            next: two(),
            comment: two(),
            shared: n(),
            refine_flag: 0,
            new_line: 0,
            direct: vec![0; 1 << 10],
            refine: vec![0; 1 << 11],
            budget: 1 << 28,
        }
    }

    fn forget_numbers(&mut self) {
        let n = Number::new;
        (self.kind, self.size, self.matching, self.shared) = (n(), n(), n(), n());
        for t in [&mut self.abs, &mut self.diff, &mut self.place, &mut self.line, &mut self.next, &mut self.comment] {
            *t = [n(), n()];
        }
    }

    /// Pixels to be decoded: None if it is too much, or damaged.
    fn spend(&mut self, w: i32, h: i32) -> Option<(usize, usize)> {
        if w < 0 || h < 0 || w > MAX || h > MAX {
            return None;
        }
        self.budget -= w as i64 * h as i64 + 64;
        (self.budget > 0 && !self.z.exhausted()).then_some((w as usize, h as usize))
    }

    fn direct(&mut self, w: i32, h: i32) -> Option<Bits> {
        let (w, h) = self.spend(w, h)?;
        let stride = w + 5;
        // Two pixels to the left, three to the right and two rows above.
        let mut px = vec![0u8; stride * (h + 2)];
        for y in 0..h {
            let (above, cur) = px[y * stride..].split_at_mut(2 * stride);
            let (up2, up1) = above.split_at(stride);
            let cur = &mut cur[..stride];
            let mut c2 = (up2[2] << 1 | up2[3]) as usize;
            let mut c1 = (up1[2] << 2 | up1[3] << 1 | up1[4]) as usize;
            let mut c0 = 0usize;
            for x in 0..w {
                let v = self.z.bit(&mut self.direct[c2 << 7 | c1 << 2 | c0]) as u8;
                cur[x + 2] = v;
                c0 = (c0 << 1 | v as usize) & 3;
                c1 = (c1 << 1 | up1.get(x + 5).copied().unwrap_or(0) as usize) & 31;
                c2 = (c2 << 1 | up2[x + 4] as usize) & 7;
            }
            if y & 63 == 0 && self.z.exhausted() {
                return None;
            }
        }
        Some(pack(&px[2 * stride..], stride, w, h))
    }

    fn refined(&mut self, w: i32, h: i32, like: &Bits) -> Option<Bits> {
        let (w, h) = self.spend(w, h)?;
        let stride = w + 5;
        let mut px = vec![0u8; stride * (h + 2)];
        // Where the pixel for (0, 0) is, with the middles on each other: of
        // two in the middle, the left one and the lower one.
        let mid = |n: usize| (n as i64 - 1).div_euclid(2);
        let dx = mid(like.w) - mid(w);
        let dy = (like.h as i64 - 1 - mid(like.h)) - (h as i64 - 1 - mid(h));
        let mut rows = [vec![0u8; w + 3], vec![0u8; w + 3], vec![0u8; w + 3]];
        let load = |to: &mut Vec<u8>, y: i64| {
            to.fill(0);
            if y < 0 || y >= like.h as i64 {
                return;
            }
            let row = like.row(y as usize);
            // to[i] is column i - 1 + dx.
            for i in (1 - dx).max(0)..(like.w as i64 + 1 - dx).min(w as i64 + 3) {
                let c = (i - 1 + dx) as usize;
                to[i as usize] = (row[c / 64] >> (c % 64) & 1) as u8;
            }
        };
        load(&mut rows[1], dy - 1);
        load(&mut rows[2], dy);
        for y in 0..h {
            rows.rotate_left(1);
            load(&mut rows[2], y as i64 + dy + 1);
            let [a, b, c] = &rows;
            let (above, cur) = px[(y + 1) * stride..].split_at_mut(stride);
            let cur = &mut cur[..stride];
            let mut left = 0usize;
            for x in 0..w {
                let own = (above[x + 1] as usize) << 3 | (above[x + 2] as usize) << 2 | (above[x + 3] as usize) << 1 | left;
                let mid = (b[x] as usize) << 2 | (b[x + 1] as usize) << 1 | b[x + 2] as usize;
                let low = (c[x] as usize) << 2 | (c[x + 1] as usize) << 1 | c[x + 2] as usize;
                left = self.z.bit(&mut self.refine[own << 7 | (a[x + 1] as usize) << 6 | mid << 3 | low]) as usize;
                cur[x + 2] = left as u8;
            }
            if y & 63 == 0 && self.z.exhausted() {
                return None;
            }
        }
        Some(pack(&px[2 * stride..], stride, w, h))
    }
}

/// A number from `low` to `high`, both included.
fn number(z: &mut Zp, t: &mut Number, low: i32, high: i32) -> i32 {
    let mut at = 0usize;
    // Whether the value is at least `cut`, unless that is known already.
    let mut ask = |low: i32, high: i32, cut: i32| {
        let yes = low >= cut || high >= cut && z.bit(&mut t.nodes[at].0);
        let next = t.nodes[at].1[yes as usize] as usize;
        at = if next == 0 {
            t.nodes.push((0, [0; 2]));
            let n = t.nodes.len() - 1;
            t.nodes[at].1[yes as usize] = n as u32;
            n
        } else {
            next
        };
        yes
    };
    let negative = !ask(low, high, 0);
    let (low, high) = if negative { (-high - 1, -low - 1) } else { (low, high) };
    // Ranges 0, 1-2, 3-6 and so on.
    let (mut first, mut len) = (0, 1);
    while len < 1 << 18 && ask(low, high, first + len) {
        first += len;
        len *= 2;
    }
    while len > 1 {
        len /= 2;
        if ask(low, high, first + len) {
            first += len;
        }
    }
    if negative { -first - 1 } else { first }
}

/// One bit for each pixel, of rows that begin after two more.
fn pack(px: &[u8], stride: usize, w: usize, h: usize) -> Bits {
    let mut b = Bits::new(w, h);
    for y in 0..h {
        let row = &px[y * stride + 2..][..w];
        for (o, c) in b.words[y * b.stride..].iter_mut().zip(row.chunks(64)) {
            *o = c.iter().rev().fold(0, |v, &p| v << 1 | p as u64);
        }
    }
    b
}

/// The shape as the library keeps it: without empty edges.
fn tight(b: Bits) -> Bits {
    let mut any = vec![0u64; b.stride];
    let (mut top, mut bottom) = (b.h, 0);
    for y in 0..b.h {
        let mut some = 0;
        for (a, &v) in any.iter_mut().zip(b.row(y)) {
            *a |= v;
            some |= v;
        }
        if some != 0 {
            top = top.min(y);
            bottom = y + 1;
        }
    }
    let Some(i) = any.iter().position(|&v| v != 0) else { return Bits::default() };
    let left = i * 64 + any[i].trailing_zeros() as usize;
    let j = any.iter().rposition(|&v| v != 0).unwrap_or(i);
    let right = j * 64 + 64 - any[j].leading_zeros() as usize;
    if (left, top, right, bottom) == (0, 0, b.w, b.h) {
        return b;
    }
    let mut t = Bits::new(right - left, bottom - top);
    t.put(&b, -(left as i64), -(top as i64));
    t
}

/// Whether it begins by asking for the shapes of another.
pub fn builds_on_others(data: &[u8]) -> bool {
    number(&mut Zp::new(data), &mut Number::new(), 0, 11) == 9
}

/// Decode a picture, or the shapes for others (`dict`): as far as it is good.
pub fn decode(data: &[u8], shared: Option<&[Arc<Bits>]>, dict: bool) -> Option<Picture> {
    let mut d = Decoder::new(data);
    let mut lib: Vec<Arc<Bits>> = Vec::new();
    let mut p = Picture::default();
    let mut kind = number(&mut d.z, &mut d.kind, 0, 11);
    if kind == 9 {
        let n = number(&mut d.z, &mut d.shared, 0, MAX) as usize;
        lib.extend_from_slice(shared?.get(..n)?);
        kind = number(&mut d.z, &mut d.kind, 0, 11);
    }
    while kind == 10 {
        comment(&mut d)?;
        kind = number(&mut d.z, &mut d.kind, 0, 11);
    }
    if kind != 0 {
        return None;
    }
    let w = number(&mut d.z, &mut d.size, 0, MAX);
    let h = number(&mut d.z, &mut d.size, 0, MAX);
    d.z.bit(&mut d.refine_flag);
    let area = w as i64 * h as i64;
    if !dict {
        if area == 0 || area > super::MOST_BITS {
            return None;
        }
        p.bits = Bits::new(w as usize, h as usize);
        d.budget += 4 * area;
    }
    let _ = records(&mut d, &mut p, &mut lib, w, h, dict, 64 * area + (1 << 30));
    if dict {
        p.shapes = lib;
    }
    Some(p)
}

fn comment(d: &mut Decoder) -> Option<()> {
    let [len, octet] = &mut d.comment;
    for _ in 0..number(&mut d.z, len, 0, MAX) {
        number(&mut d.z, octet, 0, 255);
        if d.z.exhausted() {
            return None;
        }
    }
    Some(())
}

/// Places in the coordinates of the format: the lower left pixel is (1, 1).
struct Places {
    /// Left and bottom of the first shape of the line.
    first: (i32, i32),
    right: i32,
    /// Bottoms of the last three, and which is next.
    bottoms: [i32; 3],
    next: usize,
}

fn records(d: &mut Decoder, p: &mut Picture, lib: &mut Vec<Arc<Bits>>, w: i32, h: i32, dict: bool, mut area: i64) -> Option<()> {
    let mut at = Places { first: (0, h), right: 0, bottoms: [h; 3], next: 0 };
    loop {
        let kind = number(&mut d.z, &mut d.kind, 0, 11);
        if d.z.exhausted() {
            return None;
        }
        let shape = match kind {
            1 | 2 | 3 | 8 => {
                let sw = number(&mut d.z, &mut d.abs[0], 0, MAX);
                let sh = number(&mut d.z, &mut d.abs[1], 0, MAX);
                Arc::new(d.direct(sw, sh)?)
            }
            4..=7 => {
                let last = i32::try_from(lib.len()).ok()?.checked_sub(1).filter(|&l| l >= 0)?;
                let like = lib[number(&mut d.z, &mut d.matching, 0, last) as usize].clone();
                if kind == 7 {
                    like
                } else {
                    let sw = like.w as i32 + number(&mut d.z, &mut d.diff[0], MIN, MAX);
                    let sh = like.h as i32 + number(&mut d.z, &mut d.diff[1], MIN, MAX);
                    Arc::new(d.refined(sw, sh, &like)?)
                }
            }
            9 => {
                d.forget_numbers();
                continue;
            }
            10 => {
                comment(d)?;
                continue;
            }
            _ => return (kind == 11).then_some(()),
        };
        let (sw, sh) = (shape.w as i32, shape.h as i32);
        if !matches!(kind, 2 | 5) {
            if dict {
                return None;
            }
            let (left, bottom) = if kind == 8 {
                let left = number(&mut d.z, &mut d.place[0], 1, w);
                let top = number(&mut d.z, &mut d.place[1], 1, h);
                (left, top - sh + 1)
            } else if d.z.bit(&mut d.new_line) {
                let left = at.first.0 + number(&mut d.z, &mut d.line[0], MIN, MAX);
                let top = at.first.1 + number(&mut d.z, &mut d.line[1], MIN, MAX);
                let bottom = top - sh + 1;
                at = Places { first: (left, bottom), right: left + sw - 1, bottoms: [bottom; 3], next: 0 };
                (left, bottom)
            } else {
                let left = at.right + number(&mut d.z, &mut d.next[0], MIN, MAX);
                let [a, b, c] = at.bottoms;
                let base = a.max(b).min(a.min(b).max(c));
                let bottom = base + number(&mut d.z, &mut d.next[1], MIN, MAX);
                at.right = left + sw - 1;
                at.next = (at.next + 1) % 3;
                at.bottoms[at.next] = bottom;
                (left, bottom)
            };
            // Far outside: damaged. This also keeps the sums above in range.
            if left.abs() > 1 << 24 || bottom.abs() > 1 << 24 {
                return None;
            }
            let (x, y) = (left - 1, h - (bottom + sh - 1));
            area -= (shape.stride * 64 * shape.h) as i64 + 64;
            if area < 0 {
                return None;
            }
            p.bits.put(&shape, x as i64, y as i64);
            p.blits.push(Blit { shape: p.shapes.len() as u32, x, y });
            p.shapes.push(shape.clone());
        }
        if matches!(kind, 1 | 2 | 4 | 5) {
            lib.push(match Arc::try_unwrap(shape) {
                Ok(s) => Arc::new(tight(s)),
                Err(s) => {
                    let t = tight((*s).clone());
                    if (t.w, t.h) == (s.w, s.h) { s } else { Arc::new(t) }
                }
            });
        }
    }
}
