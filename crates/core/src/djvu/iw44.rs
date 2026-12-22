//! Photographs and paper: wavelets, more precise with each chunk (appendix 1
//! of the specification).

use super::zp::{Coder, Zp, ZpWriter};
use super::Pixels;

/// Where the buckets of each band begin; each has 16 values.
const BANDS: [usize; 11] = [0, 1, 2, 3, 4, 8, 12, 16, 32, 48, 64];

const STEPS: [u32; 16] = [
    0x4000, 0x8000, 0x8000, 0x10000, 0x10000, 0x10000, 0x20000, 0x20000, 0x20000, 0x40000, 0x40000, 0x40000, 0x80000, 0x40000, 0x40000, 0x80000,
];

/// The values as they should become, if they are written.
type Goal = Vec<[i16; 1024]>;

static NO_GOAL: [i16; 1024] = [0; 1024];

struct Plane {
    /// 1024 for each block of 32 x 32, from the lower left.
    values: Vec<[i16; 1024]>,
    /// Which buckets of a block have values that are not 0.
    some: Vec<u64>,
    steps: [u32; 16],
    band: usize,
    block_ctx: u8,
    bucket_ctx: [[u8; 8]; 10],
    value_ctx: [u8; 16],
    more_ctx: u8,
}

impl Plane {
    fn new(blocks: usize) -> Plane {
        Plane {
            values: vec![[0; 1024]; blocks],
            some: vec![0; blocks],
            steps: STEPS,
            band: 0,
            block_ctx: 0,
            bucket_ctx: [[0; 8]; 10],
            value_ctx: [0; 16],
            more_ctx: 0,
        }
    }

    /// One more bit for the values of a band.
    fn slice<C: Coder>(&mut self, z: &mut C, goal: Option<&Goal>) -> Option<()> {
        let band = self.band;
        // The steps of a bucket: in the first band, they differ.
        let steps: [i32; 16] = std::array::from_fn(|i| {
            let s = match (band, i) {
                (0, 0..=3) => self.steps[i],
                (0, _) => self.steps[3 + i / 4],
                _ => self.steps[6 + band],
            };
            if s < 0x8000 { s as i32 } else { 0 }
        });
        let known = steps.iter().enumerate().fold(0u16, |m, (i, &s)| m | ((s > 0) as u16) << i);
        if known != 0 {
            for b in 0..self.values.len() {
                self.block(z, b, &steps, known, goal.map_or(&NO_GOAL, |g| &g[b]));
                if b & 63 == 0 && z.exhausted() {
                    return None;
                }
            }
        }
        for s in if band == 0 { 0..7 } else { 6 + band..7 + band } {
            self.steps[s] /= 2;
        }
        self.band = (band + 1) % 10;
        Some(())
    }

    #[inline]
    fn block<C: Coder>(&mut self, z: &mut C, b: usize, steps: &[i32; 16], known: u16, goal: &[i16; 1024]) {
        let band = self.band;
        let (first, end) = (BANDS[band], BANDS[band + 1]);
        let count = end - first;
        let values = &mut self.values[b];
        let some = self.some[b] >> first & ((1u64 << count) - 1);
        // Whether a value that is nothing yet gets to be something.
        let new = |v: &[i16; 1024], i: usize, j: usize| {
            let at = (first + i) * 16 + j;
            steps[j] > 0 && v[at] == 0 && (goal[at] as i32).abs() >= steps[j]
        };
        let any = |v: &[i16; 1024], i: usize| (0..16).any(|j| new(v, i, j));
        if count == 16 && some == 0 && !z.code(&mut self.block_ctx, || (0..count).any(|i| any(values, i))) {
            return;
        }
        // Values that are something already, and buckets that get new ones.
        let mut active = [0u16; 16];
        let mut chosen = 0u16;
        for i in 0..count {
            let bucket = first + i;
            if some >> i & 1 == 1 {
                let v: &[i16; 16] = values[bucket * 16..][..16].try_into().expect("16");
                active[i] = v.iter().enumerate().fold(0, |m, (j, &v)| m | ((v != 0) as u16) << j) & known;
            }
            if active[i] == known {
                continue;
            }
            // Values are more likely below those that are something.
            let mut ctx = 0;
            if band > 0 {
                ctx = values[bucket * 4..][..4].iter().filter(|&&v| v != 0).count().min(3);
            }
            if some != 0 {
                ctx += 4;
            }
            chosen |= (z.code(&mut self.bucket_ctx[band][ctx], || any(values, i)) as u16) << i;
        }
        for i in (0..count).filter(|i| chosen >> i & 1 == 1) {
            let mut open = known & !active[i];
            let mut left = open.count_ones() as usize;
            let own = if active[i] != 0 { 8 } else { 0 };
            while open != 0 {
                let j = open.trailing_zeros() as usize;
                open &= open - 1;
                if z.code(&mut self.value_ctx[own + left.min(7)], || new(values, i, j)) {
                    // It is somewhere from 1 to 2 steps, more likely below the
                    // middle, where the specification puts it.
                    let v = steps[j] + steps[j] / 2 - steps[j] / 8;
                    values[(first + i) * 16 + j] = if z.code_plain(|| goal[(first + i) * 16 + j] < 0) { -v } else { v } as i16;
                    self.some[b] |= 1 << (first + i);
                    left = 0;
                } else {
                    left = left.saturating_sub(1);
                }
            }
        }
        for i in 0..count {
            let mut open = active[i];
            while open != 0 {
                let j = open.trailing_zeros() as usize;
                open &= open - 1;
                let want = (goal[(first + i) * 16 + j] as i32).abs();
                let v = &mut values[(first + i) * 16 + j];
                let (step, mut size) = (steps[j], (*v as i32).abs());
                let more = if size <= 3 * step {
                    // New in the last round: from the middle, now.
                    size = 3 * step;
                    z.code(&mut self.more_ctx, || want >= 3 * step)
                } else {
                    z.code_plain(|| want >= size)
                };
                size += if more { step / 2 } else { step / 2 - step };
                *v = if *v < 0 { -size } else { size } as i16;
            }
        }
    }

    /// The picture, rows from the bottom.
    /// `half`: only each second one of each second row was meant to be seen.
    fn picture(self, w: usize, h: usize, half: bool) -> Vec<i8> {
        let across = w.div_ceil(32);
        // With 6 bits of fraction, as the values.
        let mut p = vec![0i16; w * h];
        for (b, (values, &some)) in self.values.iter().zip(&self.some).enumerate() {
            let (bx, by) = (b % across * 32, b / across * 32);
            let mut open = some;
            while open != 0 {
                let bucket = open.trailing_zeros() as usize;
                open &= open - 1;
                for i in bucket * 16..bucket * 16 + 16 {
                    let v = values[i];
                    let (x, y) = (bx + PLACES[i].0 as usize, by + PLACES[i].1 as usize);
                    if v != 0 && x < w && y < h {
                        p[y * w + x] = v;
                    }
                }
            }
        }
        drop(self.values);
        let least = if half { 2 } else { 1 };
        for s in [16, 8, 4, 2, 1].into_iter().filter(|&s| s >= least) {
            columns::<1>(&mut p, w, h, s);
            for row in p.chunks_exact_mut(w).step_by(s) {
                across_row::<1>(row, s);
            }
        }
        if half {
            for y in 0..h {
                if y % 2 == 1 {
                    p.copy_within((y - 1) * w..y * w, y * w);
                } else {
                    p[y * w..][..w].chunks_exact_mut(2).for_each(|c| c[1] = c[0]);
                }
            }
        }
        p.into_iter().map(|v| ((v as i32 + 32) >> 6).clamp(-128, 127) as i8).collect()
    }
}

/// Column and row of a value in its block: every other bit of its number,
/// the lowest first.
static PLACES: [(u8, u8); 1024] = {
    let mut t = [(0, 0); 1024];
    let mut i = 0;
    while i < 1024 {
        let mut b = 0;
        while b < 5 {
            t[i].0 |= ((i >> (2 * b) & 1) << (4 - b)) as u8;
            t[i].1 |= ((i >> (2 * b + 1) & 1) << (4 - b)) as u8;
            b += 1;
        }
        i += 1;
    }
    t
};

#[inline(always)]
fn sum(a: i16, b: i16) -> i32 {
    a as i32 + b as i32
}

#[inline(always)]
fn middle<const S: i32>(v: i16, near: i32) -> i16 {
    (v as i32 + S * ((near + 1) >> 1)) as i16
}

#[inline(always)]
fn smooth<const S: i32>(v: i16, near: i32, far: i32) -> i16 {
    (v as i32 - S * ((9 * near - far + 16) >> 5)) as i16
}

#[inline(always)]
fn guess<const S: i32>(v: i16, near: i32, far: i32) -> i16 {
    (v as i32 + S * ((9 * near - far + 8) >> 4)) as i16
}

/// Which of the two steps come first: those for even places, if it is undone.
fn steps<const S: i32>() -> [usize; 2] {
    if S > 0 { [0, 1] } else { [1, 0] }
}

/// Undo one scale for the columns, all of them row by row. With `S` -1 it is
/// done instead.
fn columns<const S: i32>(p: &mut [i16], w: usize, h: usize, s: usize) {
    let n = h.div_ceil(s);
    let none = vec![0i16; w];
    // Row k is changed with the help of those 1 and 3 away.
    let mut step = |k: usize, f: &dyn Fn(&mut [i16], [&[i16]; 4])| {
        let (before, rest) = p.split_at_mut(k * s * w);
        let (row, after) = rest.split_at_mut(w);
        let up = |d: usize| if k >= d { &before[(k - d) * s * w..][..w] } else { &none[..] };
        let down = |d: usize| if k + d < n { &after[(d * s - 1) * w..][..w] } else { &none[..] };
        f(row, [up(3), up(1), down(1), down(3)]);
    };
    for odd in steps::<S>() {
        for k in (odd..n).step_by(2) {
            step(k, &|row, [a, b, c, d]| {
                let all = row.iter_mut().zip(a).zip(b).zip(c).zip(d).step_by(s);
                if odd == 0 {
                    all.for_each(|((((v, a), b), c), d)| *v = smooth::<S>(*v, sum(*b, *c), sum(*a, *d)));
                } else if k >= 3 && k + 3 < n {
                    all.for_each(|((((v, a), b), c), d)| *v = guess::<S>(*v, sum(*b, *c), sum(*a, *d)));
                } else if k + 1 < n {
                    all.for_each(|((((v, _), b), c), _)| *v = middle::<S>(*v, sum(*b, *c)));
                } else {
                    all.for_each(|((((v, _), b), _), _)| *v = v.wrapping_add(S as i16 * *b));
                }
            });
        }
    }
}

fn across_row<const S: i32>(r: &mut [i16], s: usize) {
    let n = r.len().div_ceil(s);
    let at = |r: &[i16], k: usize, d: isize| k.checked_add_signed(d).filter(|&k| k < n).map_or(0, |k| r[k * s]);
    let inner = 3..n.saturating_sub(3);
    for odd in steps::<S>() {
        if odd == 0 {
            for k in (0..n).step_by(2) {
                let (near, far) = if inner.contains(&k) {
                    let i = k * s;
                    (sum(r[i - s], r[i + s]), sum(r[i - 3 * s], r[i + 3 * s]))
                } else {
                    (sum(at(r, k, -1), at(r, k, 1)), sum(at(r, k, -3), at(r, k, 3)))
                };
                r[k * s] = smooth::<S>(r[k * s], near, far);
            }
        } else {
            for k in (1..n).step_by(2) {
                let i = k * s;
                r[i] = if inner.contains(&k) {
                    guess::<S>(r[i], sum(r[i - s], r[i + s]), sum(r[i - 3 * s], r[i + 3 * s]))
                } else if k + 1 < n {
                    middle::<S>(r[i], sum(r[i - s], r[i + s]))
                } else {
                    r[i].wrapping_add(S as i16 * r[i - s])
                };
            }
        }
    }
}

/// A picture as far as its chunks have been read.
pub struct Wavelets {
    w: usize,
    h: usize,
    planes: Vec<Plane>,
    /// Slices until the colours begin.
    delay: u32,
    half: bool,
    serial: u8,
}

impl Wavelets {
    /// Read the first chunk.
    pub fn new(data: &[u8]) -> Option<Wavelets> {
        let &[0, _, major, minor, w1, w0, h1, h0, delay, ..] = data else { return None };
        let (w, h) = (u16::from_be_bytes([w1, w0]) as usize, u16::from_be_bytes([h1, h0]) as usize);
        if major & 0x7F != 1 || w == 0 || h == 0 || w * h > super::MOST_PIXELS {
            return None;
        }
        let blocks = w.div_ceil(32) * h.div_ceil(32);
        let planes = (0..if major & 0x80 != 0 { 1 } else { 3 }).map(|_| Plane::new(blocks)).collect();
        let (delay, half) = if minor >= 2 { (delay as u32 & 0x7F, delay & 0x80 == 0) } else { (0, false) };
        let mut t = Wavelets { w, h, planes, delay, half, serial: 0 };
        t.slices(data[1], &mut Zp::new(&data[9..]), &[]);
        Some(t)
    }

    /// How many pixels it has.
    pub fn count(&self) -> usize {
        self.w * self.h
    }

    /// Read the chunk that comes next. What is damaged is left out.
    pub fn refine(&mut self, data: &[u8]) {
        let &[serial, slices, ..] = data else { return };
        if serial == self.serial.wrapping_add(1) {
            self.serial = serial;
            self.slices(slices, &mut Zp::new(&data[2..]), &[]);
        }
    }

    fn slices<C: Coder>(&mut self, n: u8, z: &mut C, goals: &[Goal]) -> Option<()> {
        for _ in 0..n {
            let (light, colours) = self.planes.split_first_mut()?;
            light.slice(z, goals.first())?;
            if self.delay > 0 {
                self.delay -= 1;
            } else {
                for (i, p) in colours.iter_mut().enumerate() {
                    p.slice(z, goals.get(i + 1))?;
                }
            }
        }
        Some(())
    }

    pub fn pixels(self) -> Pixels {
        let (w, h) = (self.w, self.h);
        let half = self.half;
        let planes: Vec<Vec<i8>> = std::thread::scope(|s| {
            let all: Vec<_> = self.planes.into_iter().enumerate().map(|(i, p)| s.spawn(move || p.picture(w, h, i > 0 && half))).collect();
            all.into_iter().filter_map(|t| t.join().ok()).collect()
        });
        let mut px = vec![0u8; w * h * 3];
        let out = px.as_chunks_mut::<3>().0.iter_mut();
        if let [y, b, r] = &planes[..] {
            for (((o, &y), &b), &r) in out.zip(y).zip(b).zip(r) {
                let (y, b, r) = (y as i32 + 128, b as i32, r as i32);
                let r2 = r + (r >> 1);
                let g = y - (b >> 2);
                *o = [y + r2, g - (r2 >> 1), g + (b << 1)].map(|v| v.clamp(0, 255) as u8);
            }
        } else {
            out.zip(&planes[0]).for_each(|(o, &y)| *o = [(127 - y as i32) as u8; 3]);
        }
        Pixels { w, h, px }
    }
}

/// The values of a plane with 6 bits of fraction, rows from the bottom.
fn goal(mut p: Vec<i16>, w: usize, h: usize) -> Goal {
    for s in [1, 2, 4, 8, 16] {
        for row in p.chunks_exact_mut(w).step_by(s) {
            across_row::<-1>(row, s);
        }
        columns::<-1>(&mut p, w, h, s);
    }
    let across = w.div_ceil(32);
    let mut out = vec![[0i16; 1024]; across * h.div_ceil(32)];
    for (b, values) in out.iter_mut().enumerate() {
        let (bx, by) = (b % across * 32, b / across * 32);
        for (v, &(x, y)) in values.iter_mut().zip(&PLACES) {
            let (x, y) = (bx + x as usize, by + y as usize);
            if x < w && y < h {
                *v = p[y * w + x];
            }
        }
    }
    out
}

/// Slices after which the colours begin.
const DELAY: u8 = 10;

/// Write a picture as chunks, each with as many slices as `chunks` says.
/// 97 to 100 in all are good, 74 poor. `None` if it is empty or too large.
pub fn encode(p: &Pixels, chunks: &[u8]) -> Option<Vec<Vec<u8>>> {
    let (w, h) = (p.w, p.h);
    if w == 0 || h == 0 || w > 0xFFFF || h > 0xFFFF || w * h > super::MOST_PIXELS || p.px.len() != w * h * 3 {
        return None;
    }
    let px = p.px.as_chunks::<3>().0;
    let grey = px.iter().all(|c| c[0] == c[1] && c[1] == c[2]);
    let plane = |f: &(dyn Fn([f32; 3]) -> f32 + Sync)| goal(px.iter().map(|c| (f(c.map(f32::from)) * 64.0).round() as i16).collect(), w, h);
    // The colours as they are made of the planes, solved for those.
    let light = |[r, g, b]: [f32; 3]| (7.0 * r + 14.0 * g + 2.0 * b) / 23.0;
    let goals: Vec<Goal> = if grey {
        vec![plane(&|c| 127.0 - c[0])]
    } else {
        std::thread::scope(|s| {
            let blue = s.spawn(|| plane(&|c| (c[2] - light(c)) / 1.75));
            let red = s.spawn(|| plane(&|c| (c[0] - light(c)) / 1.5));
            let light = plane(&|c| light(c) - 128.0);
            Some(vec![light, blue.join().ok()?, red.join().ok()?])
        })?
    };
    let blocks = w.div_ceil(32) * h.div_ceil(32);
    let mut t = Wavelets { w, h, planes: goals.iter().map(|_| Plane::new(blocks)).collect(), delay: DELAY as u32, half: false, serial: 0 };
    let mut out = Vec::new();
    for (i, &n) in chunks.iter().enumerate() {
        let mut z = ZpWriter::default();
        t.slices(n, &mut z, &goals)?;
        let mut data = vec![i as u8, n];
        if i == 0 {
            data.extend([if grey { 0x81 } else { 1 }, 2]);
            data.extend((w as u16).to_be_bytes());
            data.extend((h as u16).to_be_bytes());
            data.push(0x80 | DELAY);
        }
        data.extend(z.finish());
        out.push(data);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_looks_the_same() {
        for (w, h) in [(1, 1), (33, 5), (150, 97)] {
            for grey in [false, true] {
                let px = (0..w * h).flat_map(|i| {
                    let (x, y) = (i % w, i / w);
                    let c = [(x * 255 / w) as u8, (y * 255 / h) as u8, if (x / 20 + y / 20) % 2 == 0 { 40 } else { 200 }];
                    if grey { [c[0]; 3] } else { c }
                });
                let p = Pixels { w, h, px: px.collect() };
                let chunks = encode(&p, &[74, 15, 10, 40]).expect("writes");
                let mut t = Wavelets::new(&chunks[0]).expect("reads");
                chunks[1..].iter().for_each(|c| t.refine(c));
                let back = t.pixels();
                let off: f64 = back.px.iter().zip(&p.px).map(|(&a, &b)| (a as f64 - b as f64).powi(2)).sum();
                let off = (off / p.px.len() as f64).sqrt();
                assert!(off < 1.5, "{w} x {h} grey {grey}: {off}");
            }
        }
    }
}
