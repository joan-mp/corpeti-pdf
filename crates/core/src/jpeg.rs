//! JPEG. The usual kind, in one pass with Huffman codes, is decoded here, row
//! of blocks by row of blocks down to the samples wanted, so that all stays in
//! the cache. Several cores can do it at once, from where a row begins: files
//! with restart markers tell, in others it is found by stepping over the
//! values, much faster than decoding them. All else is left to a library.

mod block;
mod color;
mod huff;

use block::ORDER;
use color::Colors;
use huff::{Bits, Table};
use parking_lot::Mutex;
use rayon::prelude::*;
use std::borrow::Cow;
use std::ops::Range;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace as ZC;
use zune_core::options::{DecoderOptions, JpegScale};

fn options(out: ZC) -> DecoderOptions {
    DecoderOptions::default().set_max_width(1 << 17).set_max_height(1 << 17).set_strict_mode(false).jpeg_set_out_colorspace(out)
}

/// How the library is to decode one.
#[derive(Clone, Copy, Debug)]
pub struct Way {
    /// What samples are given as: CMYK as it is stored, as files that hold it
    /// inverted say so with a Decode array.
    out: ZC,
    pub comps: usize,
    scale: Option<JpegScale>,
}

/// How to decode it to be seen with about `max` samples. A smaller picture
/// can be had straight from the frequencies: most of them needn't be worked
/// out just to be averaged away.
pub fn way(data: &[u8], max: Option<(u32, u32)>) -> Option<Way> {
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options(ZC::RGB));
    dec.decode_headers().ok()?;
    let (out, comps) = match dec.input_colorspace()? {
        ZC::Luma => (ZC::Luma, 1),
        ZC::CMYK | ZC::YCCK => (ZC::CMYK, 4),
        _ => (ZC::RGB, 3),
    };
    let (w, h) = dec.dimensions()?;
    let scale = match eighths(w, h, max) {
        1 => Some(JpegScale::Eighth),
        2 => Some(JpegScale::Quarter),
        3 => Some(JpegScale::ThreeEighths),
        4 => Some(JpegScale::Half),
        _ => None,
    };
    Some(Way { out, comps, scale })
}

/// The least size it can be made at, in eighths.
fn eighths(w: usize, h: usize, max: Option<(u32, u32)>) -> usize {
    let Some((mw, mh)) = max else { return 8 };
    // Samples made so are left as they are, or so many that it doesn't show
    // that some groups to average have one more than others.
    let fits = |n: usize, max: usize| (max..=max * 3 / 2).contains(&n) || n >= max * 4;
    (1..=4).find(|n| fits((w * n).div_ceil(8), mw as usize) && fits((h * n).div_ceil(8), mh as usize)).unwrap_or(8)
}

/// All of it: width, height and samples.
pub fn decode(data: &[u8], way: Way) -> Option<(usize, usize, Vec<u8>)> {
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options(way.out));
    let Some(scale) = way.scale else {
        let px = dec.decode().ok()?;
        let info = dec.info()?;
        return Some((info.width as usize, info.height as usize, px));
    };
    dec.decode_headers().ok()?;
    let (w, h) = dec.scaled_dimensions(scale)?;
    let mut px = vec![0; dec.scaled_output_buffer_size(scale)?];
    dec.decode_scaled_into(scale, &mut px).ok()?;
    Some((w, h, px))
}

/// One component of a picture.
struct Part {
    /// Blocks in a unit.
    h: usize,
    v: usize,
    /// Samples made of a block.
    wide: usize,
    high: usize,
    first: usize,
    rest: usize,
    /// What a value adds to each sample, or the steps if all 64 are made.
    table: Vec<i32>,
    make: Make,
}

/// Reads a block and makes its samples: the first value is given.
type Make = for<'a, 'b> fn(&'b mut Bits<'a>, &Table, &[i32], i32, &mut [u8], usize) -> Option<()>;

fn whole(bits: &mut Bits, t: &Table, steps: &[i32], first: i32, out: &mut [u8], stride: usize) -> Option<()> {
    let steps: &[i32; 80] = steps.try_into().ok()?;
    let mut v = [0; 64];
    let mut any = false;
    bits.rest(t, |k, value| {
        any = true;
        v[ORDER[k] as usize & 63] = value.wrapping_mul(steps[k]);
    })?;
    let first = first.wrapping_mul(steps[0]);
    if !any {
        block::flat(first, out, stride);
        return Some(());
    }
    v[0] = first;
    block::whole(&v, out, stride);
    Some(())
}

fn fewer<const W: usize, const H: usize, const N: usize>(bits: &mut Bits, t: &Table, table: &[i32], first: i32, out: &mut [u8], stride: usize) -> Option<()> {
    let table: &[[i32; N]; 80] = table.as_chunks().0.try_into().ok()?;
    let mut sum = table[0].map(|a| first.wrapping_mul(a));
    if N == 1 {
        bits.skip(t)?;
    } else {
        bits.rest(t, |k, value| {
            for (s, a) in sum.iter_mut().zip(&table[k]) {
                *s = s.wrapping_add(value.wrapping_mul(*a));
            }
        })?;
    }
    let px = block::settle(&sum);
    for y in 0..H {
        out[y * stride..][..W].copy_from_slice(&px[y * W..][..W]);
    }
    Some(())
}

fn maker(wide: usize, high: usize, steps: &[u16; 64]) -> Option<(Vec<i32>, Make)> {
    macro_rules! sizes {
        ($(($w:literal, $h:literal)),*) => {
            match (wide, high) {
                (8, 8) => {
                    let mut t: Vec<i32> = steps.iter().map(|&s| s as i32).collect();
                    t.resize(80, 0);
                    Some((t, whole as Make))
                }
                $(($w, $h) => Some((block::Adds::<{ $w * $h }>::new(steps, $w, $h).0.as_flattened().to_vec(), fewer::<$w, $h, { $w * $h }> as Make)),)*
                _ => None,
            }
        };
    }
    sizes!((1, 1), (2, 1), (1, 2), (2, 2), (4, 2), (2, 4), (4, 4), (8, 4), (4, 8), (3, 3), (6, 3), (3, 6), (6, 6))
}

/// Where a row of units begins.
#[derive(Clone, Copy, Default)]
struct Start {
    /// Stretch between markers and bit in it.
    run: usize,
    bit: usize,
    /// Units left until the next marker.
    left: usize,
    last: [i32; 4],
}

/// Codes without the bytes put among them, stretches one after the other.
#[derive(Clone, Default)]
struct Clean {
    bytes: Vec<u8>,
    ends: Vec<usize>,
}

impl Clean {
    fn run(&self, i: usize) -> Option<&[u8]> {
        self.bytes.get(if i == 0 { 0 } else { *self.ends.get(i - 1)? }..*self.ends.get(i)?)
    }

    /// Adds a stretch, up to a marker or the end; gives where that is.
    fn add(&mut self, data: &[u8]) -> usize {
        let mut from = 0;
        for at in memchr::memchr_iter(0xff, data) {
            if at < from {
                continue;
            }
            match data.get(at + 1) {
                Some(0) => {
                    self.bytes.extend_from_slice(&data[from..=at]);
                    from = at + 2;
                }
                _ => {
                    self.bytes.extend_from_slice(&data[from..at]);
                    self.ends.push(self.bytes.len());
                    return at;
                }
            }
        }
        self.bytes.extend_from_slice(data.get(from..).unwrap_or(&[]));
        self.ends.push(self.bytes.len());
        data.len()
    }
}

enum Rows {
    /// Markers stand where rows begin: at each of these, so many to a row or
    /// rows to one of them. The last is the end.
    Marked { at: Vec<usize>, per_row: usize, each: usize },
    /// Found one after the other, as far as was needed.
    Found(Clean, Mutex<Vec<Start>>),
}

/// A JPEG that can be decoded here.
pub struct Jpeg<'a> {
    data: &'a [u8],
    /// Size and components as decoded.
    pub w: usize,
    pub h: usize,
    pub comps: usize,
    colors: Colors,
    parts: Vec<Part>,
    tables: Vec<Box<Table>>,
    /// Units, each way.
    across: usize,
    down: usize,
    /// Samples in a unit.
    wide: usize,
    high: usize,
    /// Units between markers, or 0.
    every: usize,
    rows: Rows,
    /// Colors stored at half the size: across, down.
    half: (bool, bool),
}

impl<'a> Jpeg<'a> {
    /// None if it isn't of the usual kind. To be seen with about `max` samples.
    pub fn new(data: &'a [u8], max: Option<(u32, u32)>) -> Option<Jpeg<'a>> {
        if !data.starts_with(&[0xff, 0xd8]) {
            return None;
        }
        let word = |b: &[u8], i: usize| Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]) as usize);
        let mut steps: [Option<[u16; 64]>; 4] = [None; 4];
        let mut codes: [Option<Box<Table>>; 8] = [const { None }; 8];
        let (mut at, mut frame, mut every, mut jfif, mut adobe) = (2, None, 0, false, None);
        let (begin, scan) = loop {
            if *data.get(at)? != 0xff {
                return None;
            }
            let kind = *data.get(at + 1)?;
            if kind == 0xff {
                at += 1;
                continue;
            }
            let len = word(data, at + 2)?;
            let seg = data.get(at + 4..at + 2 + len)?;
            at += 2 + len;
            match kind {
                0xc0 | 0xc1 if frame.is_none() && seg.first() == Some(&8) => frame = Some(seg),
                0xc4 => {
                    let mut seg = seg;
                    while let Some((&which, rest)) = seg.split_first() {
                        let counts: &[u8; 16] = rest.get(..16)?.try_into().ok()?;
                        let n = counts.iter().map(|&c| c as usize).sum::<usize>();
                        let list = rest.get(16..16 + n)?;
                        if which & !0x13 != 0 || which < 16 && list.iter().any(|&s| s > 15) {
                            return None;
                        }
                        codes[(which >> 4) as usize * 4 + (which & 3) as usize] = Some(Table::new(counts, list)?);
                        seg = &rest[16 + n..];
                    }
                }
                0xdb => {
                    let mut seg = seg;
                    while let Some((&which, rest)) = seg.split_first() {
                        let size = 1 + (which >> 4) as usize;
                        let all = rest.get(..64 * size)?;
                        if which & !0x13 != 0 {
                            return None;
                        }
                        steps[which as usize & 3] = Some(std::array::from_fn(|i| if size == 1 { all[i] as u16 } else { u16::from_be_bytes([all[2 * i], all[2 * i + 1]]) }));
                        seg = &rest[64 * size..];
                    }
                }
                0xdd => every = word(seg, 0)?,
                0xda => break (at, seg),
                0xe0 => jfif |= seg.len() >= 14 && seg.starts_with(b"JFIF\0"),
                0xee if seg.len() >= 12 && seg.starts_with(b"Adobe") => adobe = Some(seg[11]),
                0xe1..=0xef | 0xfe => {}
                _ => return None,
            }
        };
        let frame = frame?;
        let (full_h, full_w, n) = (word(frame, 1)?, word(frame, 3)?, *frame.get(5)? as usize);
        let of: Vec<&[u8]> = frame.get(6..6 + 3 * n)?.chunks(3).collect();
        // All components together, in the order of the frame, all values.
        if full_w == 0 || full_h == 0 || !matches!(n, 1 | 3 | 4) || *scan.first()? as usize != n || scan.get(1 + 2 * n..)? != [0, 63, 0] {
            return None;
        }
        let colors = match (n, adobe) {
            (1, _) | (3, Some(0)) | (4, None | Some(0)) if !(n == 3 && jfif) => Colors::Plain,
            (3, None) if !jfif && of.iter().map(|c| c[0]).eq(*b"RGB") => Colors::Plain,
            (4, _) => Colors::Ycck,
            _ => Colors::Ycc,
        };
        // A single component comes block by block.
        let sampled: Vec<(usize, usize)> = of.iter().map(|c| if n == 1 { (1, 1) } else { (c[1] as usize >> 4, c[1] as usize & 15) }).collect();
        let most = sampled[0];
        let even = sampled.iter().all(|&s| s == (1, 1));
        if !even && !(n == 3 && matches!(most, (1..=2, 1..=2)) && sampled[1..] == [(1, 1); 2]) {
            return None;
        }
        let eighths = eighths(full_w, full_h, max);
        // Differences of color are had at the same size directly, up to 8 samples.
        let made = |have: usize, most: usize| (eighths * most / have).min(8);
        let mut tables = Vec::new();
        let mut place = [usize::MAX; 8];
        let mut parts = Vec::new();
        for (i, c) in of.iter().enumerate() {
            let (id, which) = (scan[1 + 2 * i], scan[2 + 2 * i] as usize);
            if id != c[0] || which & !0x33 != 0 {
                return None;
            }
            let mut table = |i: usize| -> Option<usize> {
                if place[i] == usize::MAX {
                    place[i] = tables.len();
                    tables.push(codes[i].take()?);
                }
                Some(place[i])
            };
            let (first, rest) = (table(which >> 4)?, table(4 + (which & 3))?);
            let (h, v) = sampled[i];
            let (wide, high) = (made(h, most.0), made(v, most.1));
            let (table, make) = maker(wide, high, steps.get(c[2] as usize)?.as_ref()?)?;
            parts.push(Part { h, v, wide, high, first, rest, table, make });
        }
        let (across, down) = (full_w.div_ceil(8 * most.0), full_h.div_ceil(8 * most.1));
        let rows = if every > 0 { marked(data, begin, every, across, down)? } else { found(&data[begin..])? };
        let scaled = |n: usize| (n * eighths).div_ceil(8);
        Some(Jpeg {
            data,
            w: scaled(full_w),
            h: scaled(full_h),
            comps: n,
            colors,
            parts,
            tables,
            across,
            down,
            wide: eighths * most.0,
            high: eighths * most.1,
            every,
            rows,
            half: (eighths == 8 && most.0 == 2, eighths == 8 && most.1 == 2),
        })
    }

    /// Rows that are best made together, or a multiple of that. All of them
    /// if it is not worth to share them out.
    pub fn grain(&self) -> usize {
        if self.data.len() < 128 << 10 {
            return self.h;
        }
        self.high * if self.half.1 { 16 } else { 8 }
    }

    /// Where row of units `r` begins, and what is read there.
    fn start(&self, r: usize, to: usize) -> Option<(Cow<'_, Clean>, Start)> {
        match &self.rows {
            Rows::Marked { at, per_row, each } => {
                let parts = r / each * per_row..(to.div_ceil(*each) * per_row).min(at.len() - 1);
                let mut clean = Clean::default();
                clean.bytes.reserve(at[parts.end] - at[parts.start]);
                for i in parts.clone() {
                    // Up to the marker at its end.
                    let end = at[i + 1] - if i + 2 < at.len() { 2 } else { 0 };
                    let part = &self.data[at[i]..end];
                    if clean.add(part) != part.len() {
                        return None;
                    }
                }
                let mut s = Start { left: self.every, ..Start::default() };
                for _ in 0..r % each {
                    self.row(&clean, &mut s, None, &[])?;
                }
                Some((Cow::Owned(clean), s))
            }
            Rows::Found(clean, known) => {
                let mut known = known.lock();
                while known.len() <= r {
                    let mut s = *known.last()?;
                    self.row(clean, &mut s, None, &[])?;
                    known.push(s);
                }
                Some((Cow::Borrowed(clean), known[r]))
            }
        }
    }

    /// Reads a row of units, into planes of samples from the line given for
    /// each on; without planes it only finds where the row ends.
    fn row(&self, clean: &Clean, s: &mut Start, mut planes: Option<&mut [Plane]>, wanted: &[bool]) -> Option<()> {
        let mut run = clean.run(s.run)?;
        let mut bits = Bits::new(run, s.bit);
        for unit in 0..self.across {
            if self.every > 0 {
                if s.left == 0 {
                    if bits.bit() > run.len() * 8 {
                        return None;
                    }
                    s.run += 1;
                    run = clean.run(s.run)?;
                    bits = Bits::new(run, 0);
                    (s.left, s.last) = (self.every, [0; 4]);
                }
                s.left -= 1;
            }
            for (i, p) in self.parts.iter().enumerate() {
                let (first, rest) = (&self.tables[p.first], &self.tables[p.rest]);
                for block in 0..p.h * p.v {
                    s.last[i] = s.last[i].wrapping_add(bits.first(first)?);
                    match &mut planes {
                        Some(planes) if wanted[i] => {
                            let plane = &mut planes[i];
                            let (x, y) = (unit * p.h + block % p.h, block / p.h);
                            let at = (plane.skip + y * p.high) * plane.stride + x * p.wide;
                            (p.make)(&mut bits, rest, &p.table, s.last[i], plane.px.get_mut(at..)?, plane.stride)?;
                        }
                        _ => bits.skip(rest)?,
                    }
                }
            }
        }
        s.bit = bits.bit();
        (s.bit <= run.len() * 8).then_some(())
    }

    /// Gives every row of `want`, in order, to `out`. None if something is
    /// wrong in there, maybe after some.
    pub fn each(&self, want: Range<usize>, out: &mut dyn FnMut(usize, &[u8])) -> Option<()> {
        let up = self.half.1;
        let (a, b) = (want.start / self.high, want.end.div_ceil(self.high).min(self.down));
        if want.start >= want.end || want.end > self.h {
            return None;
        }
        // Colors at the edge depend on what is next to them.
        let (from, to) = (a - (up && a > 0) as usize, b + (up && b < self.down) as usize);
        let (clean, mut s) = self.start(from, to)?;
        // With a line before and one after.
        let mut planes: Vec<Plane> = self.parts.iter().map(|p| Plane::new(self.across * p.h * p.wide, p.v * p.high, up as usize)).collect();
        let mut line = vec![0; if self.comps > 1 { self.w * self.comps } else { 0 }];
        let mut wide = [const { Vec::new() }, const { Vec::new() }];
        let mut tall = [const { Vec::new() }, const { Vec::new() }];
        let mut sums = Vec::new();
        for r in from..to {
            if up {
                planes.iter_mut().for_each(|p| p.keep_last(r == from));
            }
            let bright = (a..b).contains(&r);
            self.row(&clean, &mut s, Some(&mut planes), &[bright, true, true, bright][..self.comps])?;
            if up {
                for p in &mut planes[1..] {
                    if r == 0 {
                        p.copy(1, 0);
                    }
                    if r + 1 == self.down {
                        let have = self.h.div_ceil(2) - r * 8;
                        p.copy(have, have + 1);
                    }
                }
            }
            // Those that can be told by now.
            let first = (r * self.high).saturating_sub(up as usize);
            let end = if r + 1 == self.down { self.h } else { (r + 1) * self.high - up as usize };
            for y in first.max(want.start)..end.min(want.end) {
                let y0 = y + up as usize - r * self.high;
                if self.comps == 1 {
                    out(y, &planes[0].line(y0)[..self.w]);
                    continue;
                }
                let (bright, others) = planes.split_first().unwrap();
                if self.half == (false, false) {
                    let of: Vec<&[u8]> = planes.iter().map(|p| &p.line(y0)[..self.w]).collect();
                    color::join(&of, self.colors, &mut line);
                    out(y, &line);
                    continue;
                }
                let n = if self.half.0 { self.w.div_ceil(2) } else { self.w };
                for (i, p) in others.iter().enumerate() {
                    wide[i].resize(2 * n, 0);
                    tall[i].resize(n, 0);
                    let (lower, c) = (y % 2 == 1, (y / 2 + 1).wrapping_sub(r * 8));
                    let near = if lower { c + 1 } else { c.wrapping_sub(1) };
                    match self.half {
                        (true, true) => color::wider_taller(&p.line(c)[..n], &p.line(near)[..n], &mut sums, &mut wide[i]),
                        (true, _) => color::wider(&p.line(y0)[..n], &mut wide[i]),
                        _ => color::taller(&p.line(c)[..n], &p.line(near)[..n], lower, &mut tall[i]),
                    }
                }
                let of = if self.half.0 { &wide } else { &tall };
                color::join(&[&bright.line(y0)[..self.w], &of[0][..self.w], &of[1][..self.w]], self.colors, &mut line);
                out(y, &line);
            }
        }
        Some(())
    }

    /// The samples of the rows `want`, made on several cores.
    pub fn many(&self, want: Range<usize>, cancel: &(dyn Fn() -> bool + Sync)) -> Option<Vec<u8>> {
        let rb = self.w * self.comps;
        let each = self.grain();
        let mut all = vec![0u8; want.len() * rb];
        in_order(all.chunks_mut(each * rb), |i, out| {
            let from = want.start + i * each;
            let rows = from..from + out.len() / rb;
            (!cancel()).then(|| self.each(rows, &mut |y, row| out[(y - from) * rb..][..rb].copy_from_slice(row)))?
        })?;
        Some(all)
    }
}

/// Does `f` for all parts, on several cores that each take the next one: to
/// find where a part begins, all before it have to be stepped over.
pub fn in_order<T: Send>(parts: impl ExactSizeIterator<Item = T> + Send, f: impl Fn(usize, T) -> Option<()> + Sync) -> Option<()> {
    let cores = parts.len().min(rayon::current_num_threads());
    let next = Mutex::new(parts.enumerate());
    let work = |_| loop {
        let part = next.lock().next();
        let Some((i, part)) = part else { return Some(()) };
        f(i, part)?;
    };
    if cores < 2 {
        return work(0);
    }
    (0..cores).into_par_iter().with_max_len(1).map(work).collect()
}

/// Samples of a component.
struct Plane {
    px: Vec<u8>,
    stride: usize,
    /// Lines of the row before that are kept, and as many after.
    skip: usize,
}

impl Plane {
    fn new(stride: usize, lines: usize, skip: usize) -> Plane {
        Plane { px: vec![0; stride * (lines + 2 * skip)], stride, skip }
    }

    fn line(&self, i: usize) -> &[u8] {
        &self.px[i * self.stride..(i + 1) * self.stride]
    }

    fn copy(&mut self, from: usize, to: usize) {
        self.px.copy_within(from * self.stride..(from + 1) * self.stride, to * self.stride);
    }

    fn keep_last(&mut self, none: bool) {
        if !none {
            self.copy(self.px.len() / self.stride - 2, 0);
        }
    }
}

/// Rows of units by their markers, if they stand at rows.
fn marked(data: &[u8], begin: usize, every: usize, across: usize, down: usize) -> Option<Rows> {
    // Markers, on all cores: there is one byte to look for in all of it.
    const SHARE: usize = 1 << 20;
    let scan = &data[begin..];
    let look = |i: usize| -> Vec<(usize, u8)> {
        let from = i * SHARE;
        let part = &scan[from..(from + SHARE).min(scan.len())];
        memchr::memchr_iter(0xff, part).filter_map(|j| scan.get(from + j + 1).filter(|&&k| k != 0).map(|&k| (begin + from + j, k))).collect()
    };
    let shares = scan.len().div_ceil(SHARE);
    let found: Vec<Vec<(usize, u8)>> = if shares < 2 { vec![look(0)] } else { (0..shares).into_par_iter().map(look).collect() };
    let mut at = vec![begin];
    let mut end = data.len();
    for (i, kind) in found.into_iter().flatten() {
        match kind {
            0xd0..=0xd7 if (kind & 7) as usize == (at.len() - 1) % 8 => at.push(i + 2),
            0xd9 => {
                end = i;
                break;
            }
            _ => return None,
        }
    }
    if at.len() != (across * down).div_ceil(every) {
        return None;
    }
    at.push(end);
    let (per_row, each) = if across % every == 0 {
        (across / every, 1)
    } else if every % across == 0 {
        (1, every / across)
    } else {
        let mut clean = Clean::default();
        for (i, p) in at.windows(2).enumerate() {
            let part = &data[p[0]..p[1] - if i + 2 < at.len() { 2 } else { 0 }];
            if clean.add(part) != part.len() {
                return None;
            }
        }
        return Some(Rows::Found(clean, Mutex::new(vec![Start { left: every, ..Start::default() }])));
    };
    Some(Rows::Marked { at, per_row, each })
}

/// The same without markers: there must be none, but for the end.
fn found(scan: &[u8]) -> Option<Rows> {
    let mut clean = Clean::default();
    clean.bytes.reserve(scan.len());
    let end = clean.add(scan);
    matches!(scan.get(end + 1), None | Some(0xd9)).then(|| Rows::Found(clean, Mutex::new(vec![Start::default()])))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: [&[u8]; 4] = [
        include_bytes!("../tests/data/rst_cmyk.jpg"),
        include_bytes!("../tests/data/rst_420.jpg"),
        include_bytes!("../tests/data/rst_gray.jpg"),
        include_bytes!("../tests/data/rst_blocks.jpg"),
    ];

    /// At full size it is the same as what the library makes, and at others
    /// the same but for rounding; also in parts.
    #[test]
    fn as_the_library() {
        for (i, f) in FILES.iter().enumerate() {
            let (w, h, _) = decode(f, way(f, None).unwrap()).unwrap();
            for n in [8, 4, 3, 2, 1] {
                let max = Some(((w * n).div_ceil(8) as u32, (h * n).div_ceil(8) as u32)).filter(|_| n < 8);
                let way = way(f, max).unwrap();
                let (w, h, all) = decode(f, way).unwrap();
                let j = Jpeg::new(f, max).unwrap_or_else(|| panic!("{i} is left to the library"));
                assert_eq!((w, h, way.comps), (j.w, j.h, j.comps));
                let rb = w * j.comps;
                for want in [0..h, 0..1, h / 50..h / 9, h / 7..h / 3, h - 3..h, h / 2..h / 2 + h / 5] {
                    let mut next = want.start;
                    j.each(want.clone(), &mut |y, row| {
                        assert_eq!(y, next);
                        next += 1;
                        let off = row.iter().zip(&all[y * rb..(y + 1) * rb]).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                        assert!(off <= if n == 8 { 0 } else { 3 }, "file {i}, {n}/8, rows {want:?}, row {y} is off by {off}");
                    })
                    .unwrap();
                    assert_eq!(next, want.end);
                }
                let many = j.many(h / 9..h, &|| false).unwrap();
                j.each(h / 9..h, &mut |y, row| assert!(many[(y - h / 9) * rb..][..rb] == *row)).unwrap();
            }
        }
    }

    /// Broken files are decoded to something or given up, nothing else.
    #[test]
    fn broken_files() {
        let mut v = 1u32;
        let mut next = |n: usize| {
            v = v.wrapping_mul(1664525).wrapping_add(1013904223);
            (v >> 8) as usize % n
        };
        let mut made = 0;
        for round in 0..600 {
            let mut f = FILES[round % 4].to_vec();
            // In the headers, anywhere, or cut off.
            for _ in 0..1 + next(4) {
                let at = if round % 3 == 0 { next(700) } else { next(f.len()) };
                f[at] = next(256) as u8;
            }
            if round % 5 == 0 {
                f.truncate(next(f.len()));
            }
            let Some(j) = Jpeg::new(&f, [None, Some((300, 200)), Some((90, 60))][round % 7 % 3]) else { continue };
            // Not what would take long.
            if j.w * j.h < 4 << 20 {
                made += j.each(next(j.h)..j.h, &mut |_, _| ()).is_some() as usize;
            }
        }
        assert!(made > 50, "{made}");
    }

    /// Only sizes that are good enough to be seen.
    #[test]
    fn smaller_from_the_start() {
        let (w, h) = (2400, 1600);
        let of = |a: usize, b: usize| eighths(w, h, Some((a as u32, b as u32)));
        assert_eq!((of(w, h), of(w / 2, h / 2), of(w / 8, h / 8)), (8, 4, 1));
        // Enough samples one way, too few the other.
        assert_eq!(of(w / 8, h), 8);
        // An eighth is 1.8 times this, a quarter 3.6: groups would be uneven.
        assert_eq!(of(w * 10 / 144, h * 10 / 144), 3);
    }
}
