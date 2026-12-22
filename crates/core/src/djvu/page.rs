//! A decoded page, and drawing it at any size.

use super::iw44::Wavelets;
use super::jb2::{self, Bits, Blit, Picture};
use super::notes::Show;
use super::{u16_at, u24_at, Blob, Info, Pixels, Shapes, Tag};
use std::sync::Arc;

/// What the black parts of the mask are painted with.
enum Ink {
    Plain([u8; 3]),
    /// A colour for each shape on the page.
    Each { colours: Vec<[u8; 3]>, of: Vec<u16>, shapes: Vec<Arc<Bits>>, blits: Vec<Blit> },
    Picture(Pixels),
}

pub struct Page {
    pub info: Info,
    mask: Option<Bits>,
    ink: Ink,
    paper: Option<Pixels>,
    /// How light each value is to be, if not as it is.
    light: Option<Box<[f32; 256]>>,
}

impl Page {
    pub(super) fn read(info: Info, all: &[(usize, Tag, Blob)], shapes: Option<Shapes>) -> Option<Page> {
        let first = |tags: &[&Tag]| all.iter().find(|c| tags.contains(&&c.1)).map(|c| c.2.bytes());
        let wavelets = |tags: &[&Tag]| {
            let mut parts = all.iter().filter(|c| tags.contains(&&c.1)).map(|c| c.2.bytes());
            let mut w = Wavelets::new(parts.next()?)?;
            parts.for_each(|p| w.refine(p));
            Some(w.pixels())
        };
        let mask = || {
            if let Some(d) = first(&[b"Sjbz"]) {
                return jb2::decode(d, shapes.as_ref().map(|s| &s[..]), false);
            }
            Some(Picture { bits: fax(first(&[b"Smmr"])?)?, ..Default::default() })
        };
        let paper = || wavelets(&[b"BG44", b"PM44", b"BM44"]).or_else(|| photo(first(&[b"BGjp"])?));
        let (mask, paper) = std::thread::scope(|s| {
            let mask = s.spawn(mask);
            let paper = paper();
            (mask.join().ok().flatten(), paper)
        });
        let mut ink = Ink::Plain([0; 3]);
        let mut bits = None;
        if let Some(m) = mask {
            if let Some((colours, of)) = first(&[b"FGbz"]).and_then(palette) {
                ink = match colours[..] {
                    [c] => Ink::Plain(c),
                    _ => Ink::Each { colours, of, shapes: m.shapes, blits: m.blits },
                };
            } else if let Some(p) = wavelets(&[b"FG44"]).or_else(|| photo(first(&[b"FGjp"])?)) {
                ink = Ink::Picture(p);
            }
            bits = Some(m.bits);
        }
        Some(Page { info, mask: bits, ink, paper, light: info.light() })
    }

    /// About how many bytes it takes.
    pub(super) fn size(&self) -> usize {
        let bits = |b: &Bits| b.words.len() * 8;
        let ink = match &self.ink {
            Ink::Plain(_) => 0,
            Ink::Each { shapes, blits, .. } => shapes.iter().map(|s| bits(s) + 64).sum::<usize>() + blits.len() * 14,
            Ink::Picture(p) => p.px.len(),
        };
        ink + self.mask.as_ref().map_or(0, bits) + self.paper.as_ref().map_or(0, |p| p.px.len())
    }

    /// The part `[x, y, w, h]` of the page drawn `full` pixels large and
    /// turned `turns` quarters to the left, as 0x00RRGGBB.
    pub fn draw(&self, full: (u32, u32), part: [u32; 4], turns: u32) -> Vec<u32> {
        self.draw_some(full, part, turns, Show::ALL)
    }

    /// The same with only some of what makes the page.
    pub fn draw_some(&self, full: (u32, u32), part: [u32; 4], turns: u32, show: Show) -> Vec<u32> {
        let turns = (self.info.turns + turns) % 4;
        let [x, y, w, h] = part.map(|v| v as usize);
        let (fw, fh) = (full.0 as usize, full.1 as usize);
        let count = w * h;
        // Where the pixel (0, 0) of the part is on the page before it is
        // turned, and how far it is to the next one and to the next row.
        let (size, from, right, down): (_, _, (isize, isize), (isize, isize)) = match turns {
            0 => ((fw, fh), [x, y, w, h], (1, 0), (0, 1)),
            1 => ((fh, fw), [fh.saturating_sub(y + h), x, h, w], (0, 1), (-1, 0)),
            2 => ((fw, fh), [fw.saturating_sub(x + w), fh.saturating_sub(y + h), w, h], (-1, 0), (0, -1)),
            _ => ((fh, fw), [y, fw.saturating_sub(x + w), h, w], (0, -1), (1, 0)),
        };
        let px = self.upright(size, from, show);
        if turns == 0 {
            return px;
        }
        let stride = from[2] as isize;
        let (dx, dy) = (right.0 + right.1 * stride, down.0 + down.1 * stride);
        let start = if dx < 0 { -dx * (w as isize - 1) } else { 0 } + if dy < 0 { -dy * (h as isize - 1) } else { 0 };
        let mut out = Vec::with_capacity(count);
        for r in 0..h as isize {
            out.extend((0..w as isize).map(|c| px[(start + r * dy + c * dx) as usize]));
        }
        out
    }

    fn upright(&self, full: (usize, usize), [x, y, w, h]: [usize; 4], show: Show) -> Vec<u32> {
        // A photograph in black and white is still that photograph.
        let paper = show.paper || self.mask.is_none() && show == Show::BLACK;
        let light = |c: [f32; 3]| match &self.light {
            Some(l) => c.map(|v| l[(v + 0.5) as usize & 255]),
            None => c,
        };
        let (pw, ph) = (self.info.w as f64, self.info.h as f64);
        let mut paper = self.paper.as_ref().filter(|_| paper).map(|p| Sampler::new(p, (pw, ph), full, (x, w), false));
        let mut ink = match &self.ink {
            Ink::Picture(p) if show.colours => Some(Sampler::new(p, (pw, ph), full, (x, w), true)),
            _ => None,
        };
        let plain = match &self.ink {
            Ink::Plain(c) if show.colours => light(c.map(f32::from)),
            _ => [0.0; 3],
        };
        let mask = self.mask.as_ref().filter(|_| show.ink).map(|m| (m, Across::new(m.w, full.0, x, w), m.h as f64 / full.1 as f64));
        // Colours of shapes and how much of each pixel they cover.
        let mut each = match (&self.ink, &mask) {
            (Ink::Each { .. }, Some(_)) if show.colours => self.shapes(full, [x, y, w, h]),
            _ => Vec::new(),
        };
        let mut out = Vec::with_capacity(w * h);
        let mut cover = vec![0f32; w];
        for row in y..y + h {
            let paper = paper.as_mut().map(|p| p.row(row));
            cover.fill(0.0);
            if let Some((m, across, tall)) = &mask {
                let (a, b) = (row as f64 * tall, (row + 1) as f64 * tall);
                for r in a as usize..(b.ceil() as usize).min(m.h) {
                    let part = (b.min(r as f64 + 1.0) - a.max(r as f64)) / tall;
                    m.runs(r, |s, e| across.add(s as f64, e as f64, part as f32, &mut cover));
                }
            }
            // The colours of the ink only matter where there is some.
            let inked = cover.iter().any(|&c| c > 0.0);
            let ink = ink.as_mut().filter(|_| inked).map(|p| p.row(row));
            for i in 0..w {
                let under = paper.map_or([255.0; 3], |p| light(p[i]));
                let a = cover[i].min(1.0);
                let c = if a <= 0.0 {
                    under
                } else {
                    let over = match (ink, each.get_mut((row - y) * w + i)) {
                        (Some(p), _) => light(p[i]),
                        (_, Some(&mut [r, g, b, n])) if n > 0.0 => light([r / n, g / n, b / n]),
                        _ => plain,
                    };
                    std::array::from_fn(|k| under[k] + (over[k] - under[k]) * a)
                };
                out.push(c.iter().fold(0, |v, &c| v << 8 | (c + 0.5) as u32));
            }
        }
        out
    }

    /// For each pixel of a part, the colours of the shapes over it, summed up
    /// by how much they cover, and that sum.
    fn shapes(&self, full: (usize, usize), [x, y, w, h]: [usize; 4]) -> Vec<[f32; 4]> {
        let (Ink::Each { colours, of, shapes, blits }, Some(m)) = (&self.ink, &self.mask) else { return Vec::new() };
        let mut out = vec![[0f32; 4]; w * h];
        let mut cover = vec![0f32; w];
        let across = Across::new(m.w, full.0, x, w);
        let tall = m.h as f64 / full.1 as f64;
        let (left, right) = (x as f64 * across.wide, (x + w) as f64 * across.wide);
        let (top, bottom) = (y as f64 * tall, (y + h) as f64 * tall);
        for (i, b) in blits.iter().enumerate() {
            let s = &shapes[b.shape as usize];
            let (bx, by) = (b.x as f64, b.y as f64);
            if bx >= right || bx + s.w as f64 <= left || by >= bottom || by + s.h as f64 <= top {
                continue;
            }
            let [r, g, bl] = of.get(i).and_then(|&c| colours.get(c as usize)).copied().unwrap_or([0; 3]).map(f32::from);
            let first = (((bx - left).max(0.0) / across.wide) as usize).min(w);
            let last = (((bx + s.w as f64 - left) / across.wide).ceil() as usize + 1).min(w);
            let rows = ((by.max(top) / tall) as usize).max(y)..(((by + s.h as f64) / tall).ceil() as usize).min(y + h);
            for row in rows {
                cover[first..last].fill(0.0);
                let (a, e) = ((row as f64 * tall - by).max(0.0), (row + 1) as f64 * tall - by);
                for r in a as usize..(e.ceil().max(0.0) as usize).min(s.h) {
                    let part = (e.min(r as f64 + 1.0) - a.max(r as f64)) / tall;
                    s.runs(r, |p, q| across.add(p as f64 + bx, q as f64 + bx, part as f32, &mut cover));
                }
                for (o, &c) in out[(row - y) * w..][first..last].iter_mut().zip(&cover[first..last]).filter(|p| *p.1 > 0.0) {
                    // The last one is on top.
                    let under = 1.0 - c.min(1.0);
                    *o = [o[0] * under + r * c, o[1] * under + g * c, o[2] * under + bl * c, o[3] * under + c];
                }
            }
        }
        out
    }
}

/// How runs of black in a row of the mask cover the pixels drawn.
struct Across {
    /// Pixels of the page for each one drawn.
    wide: f64,
    per: f64,
    x: f64,
    w: usize,
}

impl Across {
    fn new(page: usize, full: usize, x: usize, w: usize) -> Across {
        Across { wide: page as f64 / full as f64, per: full as f64 / page as f64, x: x as f64, w }
    }

    #[inline]
    fn add(&self, from: f64, to: f64, part: f32, cover: &mut [f32]) {
        let a = (from * self.per - self.x).max(0.0);
        let b = (to * self.per - self.x).min(self.w as f64);
        if a >= b {
            return;
        }
        let (i, j) = (a as usize, b as usize);
        if i == j {
            cover[i] += (b - a) as f32 * part;
            return;
        }
        cover[i] += (i as f64 + 1.0 - a) as f32 * part;
        cover[i + 1..j].iter_mut().for_each(|c| *c += part);
        if let Some(c) = cover.get_mut(j) {
            *c += (b - j as f64) as f32 * part;
        }
    }
}

/// Which pixels of a picture make one that is drawn, and how much each counts.
struct Mix {
    first: usize,
    parts: Vec<f32>,
}

/// `at`: where the pixel drawn begins in the picture, and how long it is.
fn mix(at: f64, len: f64, n: usize, sharp: bool) -> Mix {
    let last = n as f64 - 1.0;
    if len > 1.0 {
        let (a, b) = (at.clamp(0.0, last), (at + len).clamp(0.0, n as f64));
        let first = a as usize;
        let mut parts: Vec<f32> = (first..(b.ceil() as usize).max(first + 1)).map(|i| (b.min(i as f64 + 1.0) - a.max(i as f64)).max(0.0) as f32).collect();
        let sum: f32 = parts.iter().sum();
        if sum > 0.0 {
            parts.iter_mut().for_each(|p| *p /= sum);
        } else {
            parts = vec![1.0];
        }
        return Mix { first, parts };
    }
    let mid = at + len / 2.0;
    if sharp {
        return Mix { first: mid.clamp(0.0, last) as usize, parts: vec![1.0] };
    }
    let mid = (mid - 0.5).clamp(0.0, last);
    let (first, f) = (mid as usize, mid.fract() as f32);
    Mix { first, parts: if f > 0.0 { vec![1.0 - f, f] } else { vec![1.0] } }
}

/// Draws rows of a picture at another size.
struct Sampler<'a> {
    p: &'a Pixels,
    columns: Vec<Mix>,
    /// Pixels of the picture for each one drawn, and height of all.
    tall: f64,
    high: f64,
    sharp: bool,
    /// Rows of the picture with the columns done, the last used first.
    ready: Vec<(usize, Vec<[f32; 3]>)>,
    row: Vec<[f32; 3]>,
}

impl<'a> Sampler<'a> {
    fn new(p: &'a Pixels, page: (f64, f64), full: (usize, usize), (x, w): (usize, usize), sharp: bool) -> Self {
        // One pixel stands for a square of up to 12, the last ones for what is
        // left at the right and at the top.
        let fits = |r: &usize| (page.0 as usize).div_ceil(*r) == p.w && (page.1 as usize).div_ceil(*r) == p.h;
        let (rx, ry) = match (1..=12).find(fits) {
            Some(r) => (r as f64, r as f64),
            None => (page.0 / p.w as f64, page.1 / p.h as f64),
        };
        let wide = page.0 / rx / full.0 as f64;
        let columns = (x..x + w).map(|i| mix(i as f64 * wide, wide, p.w, sharp)).collect();
        let high = page.1 / ry;
        Sampler { p, columns, tall: high / full.1 as f64, high, sharp, ready: Vec::new(), row: vec![[0.0; 3]; w] }
    }

    fn row(&mut self, y: usize) -> &[[f32; 3]] {
        // Rows count from the bottom.
        let m = mix(self.high - (y + 1) as f64 * self.tall, self.tall, self.p.h, self.sharp);
        self.row.fill([0.0; 3]);
        for (i, &part) in m.parts.iter().enumerate() {
            let r = m.first + i;
            let at = self.ready.iter().position(|e| e.0 == r).unwrap_or_else(|| {
                let mut line = if self.ready.len() < 2 { Vec::new() } else { self.ready.pop().map(|e| e.1).unwrap_or_default() };
                line.clear();
                let px = self.p.px[r * self.p.w * 3..][..self.p.w * 3].as_chunks::<3>().0;
                line.extend(self.columns.iter().map(|c| {
                    let mut s = [0f32; 3];
                    for (p, &part) in px[c.first..].iter().zip(&c.parts) {
                        (0..3).for_each(|k| s[k] += p[k] as f32 * part);
                    }
                    s
                }));
                self.ready.insert(0, (r, line));
                0
            });
            for (o, v) in self.row.iter_mut().zip(&self.ready[at].1) {
                (0..3).for_each(|k| o[k] += v[k] * part);
            }
        }
        &self.row
    }
}

/// Colours, and which one each shape on the page has (8.3.10).
fn palette(d: &[u8]) -> Option<(Vec<[u8; 3]>, Vec<u16>)> {
    let version = *d.first()?;
    let n = u16_at(d, 1)?;
    let colours: Vec<[u8; 3]> = d.get(3..3 + 3 * n)?.as_chunks::<3>().0.iter().map(|&[b, g, r]| [r, g, b]).collect();
    let mut of = Vec::new();
    if version & 0x80 != 0 {
        let count = u24_at(d, 3 + 3 * n)?;
        let u = super::zp::unpack(&d[6 + 3 * n..], 2 * count + (4 << 20));
        of = u.as_chunks::<2>().0.iter().take(count).map(|c| u16::from_be_bytes(*c)).collect();
    }
    (!colours.is_empty()).then_some((colours, of))
}

fn photo(d: &[u8]) -> Option<Pixels> {
    let way = crate::jpeg::way(d, None).filter(|w| w.comps != 4)?;
    let (w, h, px) = crate::jpeg::decode(d, way)?;
    if w == 0 || h == 0 || px.len() < w * h * way.comps {
        return None;
    }
    let mut out = Vec::with_capacity(w * h * 3);
    for row in px[..w * h * way.comps].chunks_exact(w * way.comps).rev() {
        if way.comps == 1 {
            row.iter().for_each(|&v| out.extend([v; 3]));
        } else {
            out.extend_from_slice(row);
        }
    }
    Some(Pixels { w, h, px: out })
}

/// A mask as fax machines send it (8.3.15).
fn fax(d: &[u8]) -> Option<Bits> {
    if !d.starts_with(b"MMR") {
        return None;
    }
    let flags = *d.get(3)?;
    let (w, h) = (u16_at(d, 4)?, u16_at(d, 6)?);
    if w == 0 || h == 0 || (w * h) as i64 > super::MOST_BITS {
        return None;
    }
    struct Rows {
        bits: Bits,
        y: usize,
    }
    impl hayro_ccitt::Decoder for Rows {
        fn push_row(&mut self, changes: &[u32]) {
            if self.y >= self.bits.h {
                return;
            }
            let (w, stride) = (self.bits.w, self.bits.stride);
            let row = &mut self.bits.words[self.y * stride..][..stride];
            for c in changes.chunks(2) {
                let end = c.get(1).map_or(w, |&e| (e as usize).min(w));
                (c[0] as usize..end).for_each(|x| row[x / 64] |= 1 << (x % 64));
            }
            self.y += 1;
        }
    }
    let mut out = Rows { bits: Bits::new(w, h), y: 0 };
    let mut run = |data: &[u8], rows: usize| {
        let settings = hayro_ccitt::DecodeSettings {
            columns: w as u32,
            rows: rows as u32,
            end_of_block: true,
            end_of_line: false,
            rows_are_byte_aligned: false,
            encoding: hayro_ccitt::EncodingMode::Group4,
            strict: false,
            cancel: None,
        };
        let _ = hayro_ccitt::decode(data, &mut out, &settings);
    };
    if flags & 2 != 0 {
        let rows = u16_at(d, 8)?;
        let mut at = 10;
        for y in (0..h).step_by(rows.max(1)) {
            let Some(n) = d.get(at..at + 4) else { break };
            let n = u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize;
            run(&d[at + 4..(at + 4).saturating_add(n).min(d.len())], rows.min(h - y));
            at = (at + 4).saturating_add(n);
        }
    } else {
        run(&d[8..], h);
    }
    if flags & 1 != 0 {
        let last = if w % 64 == 0 { !0 } else { (1u64 << (w % 64)) - 1 };
        let stride = out.bits.stride;
        for (i, v) in out.bits.words.iter_mut().enumerate() {
            *v = !*v & if i % stride == stride - 1 { last } else { !0 };
        }
    }
    Some(out.bits)
}
