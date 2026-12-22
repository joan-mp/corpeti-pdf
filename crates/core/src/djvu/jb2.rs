//! Black and white pictures made of shapes that repeat, as letters do
//! (appendix 2 of the specification).

use super::zp::{Coder, Zp, ZpWriter};
use std::collections::HashMap;
use std::sync::Arc;

/// Black and white pixels from the top left, the lowest bit of a word first.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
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

    /// Black where `f` says so, of a column and a row.
    pub fn draw(w: usize, h: usize, mut f: impl FnMut(usize, usize) -> bool) -> Bits {
        let mut b = Bits::new(w, h);
        for y in 0..h {
            for (i, o) in b.words[y * b.stride..][..b.stride].iter_mut().enumerate() {
                *o = (i * 64..w.min(i * 64 + 64)).rev().fold(0, |v, x| v << 1 | f(x, y) as u64);
            }
        }
        b
    }

    #[inline]
    pub fn black(&self, x: usize, y: usize) -> bool {
        self.words[y * self.stride + x / 64] >> (x % 64) & 1 == 1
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

/// What is known of the picture so far, to read more of it or to write it.
struct Context<C> {
    z: C,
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

impl<C: Coder> Context<C> {
    fn new(z: C) -> Self {
        let n = Number::new;
        let two = || [n(), n()];
        Context {
            z,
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

    /// `want`: the shape, if it is written.
    fn direct(&mut self, w: i32, h: i32, want: Option<&Bits>) -> Option<Bits> {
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
                let v = self.z.code(&mut self.direct[c2 << 7 | c1 << 2 | c0], || want.is_some_and(|b| b.black(x, y))) as u8;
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
                left = self.z.code(&mut self.refine[own << 7 | (a[x + 1] as usize) << 6 | mid << 3 | low], || false) as usize;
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
    number_as(z, t, low, high, 0)
}

/// The same, or `want` if it is written.
fn number_as<C: Coder>(z: &mut C, t: &mut Number, low: i32, high: i32, want: i32) -> i32 {
    // Below 0 they count from -1 on.
    let far = if want < 0 { -want - 1 } else { want };
    let mut at = 0usize;
    // Whether the value is at least `cut`, unless that is known already.
    let mut ask = |low: i32, high: i32, cut: i32, want: i32| {
        let yes = low >= cut || high >= cut && z.code(&mut t.nodes[at].0, || want >= cut);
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
    let negative = !ask(low, high, 0, want);
    let (low, high) = if negative { (-high - 1, -low - 1) } else { (low, high) };
    // Ranges 0, 1-2, 3-6 and so on.
    let (mut first, mut len) = (0, 1);
    while len < 1 << 18 && ask(low, high, first + len, far) {
        first += len;
        len *= 2;
    }
    while len > 1 {
        len /= 2;
        if ask(low, high, first + len, far) {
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
    let mut d = Context::new(Zp::new(data));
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

fn comment(d: &mut Context<Zp>) -> Option<()> {
    let [len, octet] = &mut d.comment;
    for _ in 0..number(&mut d.z, len, 0, MAX) {
        number(&mut d.z, octet, 0, 255);
        if d.z.exhausted() {
            return None;
        }
    }
    Some(())
}

impl<C: Coder> Context<C> {
    /// Left and bottom of the next shape. `want`: whether it begins a line,
    /// and those, if they are written.
    fn place(&mut self, at: &mut Places, sw: i32, sh: i32, want: Option<(bool, i32, i32)>) -> (i32, i32) {
        let (first, x, y) = want.unwrap_or_default();
        let z = &mut self.z;
        if z.code(&mut self.new_line, || first) {
            let left = at.first.0 + number_as(z, &mut self.line[0], MIN, MAX, x - at.first.0);
            let top = at.first.1 + number_as(z, &mut self.line[1], MIN, MAX, y + sh - 1 - at.first.1);
            let bottom = top - sh + 1;
            *at = Places { first: (left, bottom), right: left + sw - 1, bottoms: [bottom; 3], next: 0 };
            return (left, bottom);
        }
        let left = at.right + number_as(z, &mut self.next[0], MIN, MAX, x - at.right);
        let [a, b, c] = at.bottoms;
        let base = a.max(b).min(a.min(b).max(c));
        let bottom = base + number_as(z, &mut self.next[1], MIN, MAX, y - base);
        at.right = left + sw - 1;
        at.next = (at.next + 1) % 3;
        at.bottoms[at.next] = bottom;
        (left, bottom)
    }
}

/// The black pixels that touch each other, as shapes in the order in which
/// they are read, each with whether it begins a line and its left and top.
fn split(b: &Bits) -> Vec<(bool, usize, usize, Bits)> {
    // Runs, and for each another one of the same shape, at last the first.
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    let mut of: Vec<usize> = Vec::new();
    fn root(of: &mut [usize], mut i: usize) -> usize {
        while of[i] != i {
            of[i] = of[of[i]];
            i = of[i];
        }
        i
    }
    let mut above = 0..0;
    for y in 0..b.h {
        let from = runs.len();
        b.runs(y, |s, e| runs.push((y, s, e)));
        of.extend(from..runs.len());
        let mut k = above.start;
        for i in from..runs.len() {
            let (_, s, e) = runs[i];
            while k < above.end && runs[k].2 < s {
                k += 1;
            }
            let mut j = k;
            while j < above.end && runs[j].1 <= e {
                let (p, q) = (root(&mut of, i), root(&mut of, j));
                of[p.max(q)] = p.min(q);
                j += 1;
            }
        }
        above = from..runs.len();
    }
    // Left, top, right and bottom, and the runs.
    let mut all: Vec<([usize; 4], Vec<usize>)> = Vec::new();
    let mut number = HashMap::new();
    for i in 0..runs.len() {
        let (y, s, e) = runs[i];
        let n = *number.entry(root(&mut of, i)).or_insert_with(|| {
            all.push(([s, y, e, y + 1], Vec::new()));
            all.len() - 1
        });
        let (r, own) = &mut all[n];
        *r = [r[0].min(s), r[1], r[2].max(e), y + 1];
        own.push(i);
    }
    // Shapes within shapes within shapes would take forever.
    let boxes: usize = all.iter().map(|(r, _)| (r[2] - r[0]) * (r[3] - r[1]) + 64).sum();
    if boxes > 4 * b.w * b.h + 4096 {
        return vec![(true, 0, 0, b.clone())];
    }
    let mut out = Vec::with_capacity(all.len());
    let mut rest = &mut all[..];
    while let Some((first, _)) = rest.first() {
        // A line: what begins above the middle of its first shapes.
        let (mut low, mut n) = (first[3], 0);
        while n < rest.len() && rest[n].0[1] < (first[1] + low).div_ceil(2) {
            low = low.max(rest[n].0[3].min(first[3] + (first[3] - first[1])));
            n += 1;
        }
        let (line, after) = rest.split_at_mut(n.max(1));
        line.sort_by_key(|(r, _)| r[0]);
        for (i, ([x0, y0, x1, y1], own)) in line.iter().enumerate() {
            let mut s = Bits::new(x1 - x0, y1 - y0);
            for &r in own {
                let (y, a, e) = runs[r];
                for x in a - x0..e - x0 {
                    s.words[(y - y0) * s.stride + x / 64] |= 1 << (x % 64);
                }
            }
            out.push((i == 0, *x0, *y0, s));
        }
        rest = after;
    }
    out
}

/// Write a picture, without any loss. Also gives how many shapes it is made of.
pub fn encode(b: &Bits) -> (Vec<u8>, usize) {
    let mut d = Context::new(ZpWriter::default());
    d.budget = i64::MAX;
    let (w, h) = (b.w as i32, b.h as i32);
    let shapes = split(b);
    let mut times: HashMap<&Bits, (u32, Option<i32>)> = HashMap::new();
    shapes.iter().for_each(|s| times.entry(&s.3).or_default().0 += 1);
    let mut lib = 0;
    let mut at = Places { first: (0, h), right: 0, bottoms: [h; 3], next: 0 };
    number_as(&mut d.z, &mut d.kind, 0, 11, 0);
    number_as(&mut d.z, &mut d.size, 0, MAX, w);
    number_as(&mut d.z, &mut d.size, 0, MAX, h);
    d.z.code(&mut d.refine_flag, || false);
    for (first, x, y, s) in &shapes {
        let (sw, sh) = (s.w as i32, s.h as i32);
        let known = times.get_mut(s);
        if let Some(n) = known.as_ref().and_then(|k| k.1) {
            number_as(&mut d.z, &mut d.kind, 0, 11, 7);
            number_as(&mut d.z, &mut d.matching, 0, lib - 1, n);
        } else {
            // Into the library only if it comes again.
            let again = known.filter(|k| k.0 > 1);
            number_as(&mut d.z, &mut d.kind, 0, 11, if again.is_some() { 1 } else { 3 });
            number_as(&mut d.z, &mut d.abs[0], 0, MAX, sw);
            number_as(&mut d.z, &mut d.abs[1], 0, MAX, sh);
            d.direct(sw, sh, Some(s));
            if let Some(k) = again {
                k.1 = Some(lib);
                lib += 1;
            }
        }
        d.place(&mut at, sw, sh, Some((*first, *x as i32 + 1, h - *y as i32 - sh + 1)));
    }
    number_as(&mut d.z, &mut d.kind, 0, 11, 11);
    (d.z.finish(), shapes.len())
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

fn records(d: &mut Context<Zp>, p: &mut Picture, lib: &mut Vec<Arc<Bits>>, w: i32, h: i32, dict: bool, mut area: i64) -> Option<()> {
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
                Arc::new(d.direct(sw, sh, None)?)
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
            } else {
                d.place(&mut at, sw, sh, None)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_reads_the_same() {
        let mut n = 3u64;
        let mut noise = |per: u64| {
            n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (n >> 33) % 100 < per
        };
        let all = [
            Bits::new(5, 3),
            Bits::draw(1, 1, |_, _| true),
            Bits::draw(64, 2, |_, _| true),
            Bits::draw(300, 200, |x, y| (x / 7 + y / 9) % 5 == 0 && (x * y) % 7 != 3),
            Bits::draw(200, 200, |x, y| x.abs_diff(100).max(y.abs_diff(100)) % 2 == 0),
            Bits::draw(130, 90, |_, _| noise(8)),
            Bits::draw(130, 90, |_, _| noise(50)),
        ];
        for b in all {
            let back = decode(&encode(&b).0, None, false).expect("reads");
            assert!(back.bits == b, "{} x {}", b.w, b.h);
        }
    }
}
