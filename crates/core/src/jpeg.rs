//! JPEG in parts. Many are written with restart markers: from each one on,
//! reading can begin without what comes before. Programs for scans and print
//! set one at every row of blocks. A strip between two of them is given to
//! the decoder as a small image of its own.

use rayon::prelude::*;
use std::ops::Range;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace as ZC;
use zune_core::options::{DecoderOptions, JpegScale};

pub struct Strips<'a> {
    data: &'a [u8],
    /// As decoded.
    pub w: usize,
    pub h: usize,
    pub comps: usize,
    way: Way,
    /// Rows of pixels in the file.
    full: usize,
    /// What has to be in front of each strip, and where the height goes in it.
    head: Vec<u8>,
    height_at: usize,
    /// Where each part begins, in `data`; the markers are just before.
    parts: Vec<usize>,
    end: usize,
    /// Parts to a row of blocks, or rows of blocks to a part: one is 1.
    per_row: usize,
    rows_each: usize,
    /// Pixel rows in a row of blocks: in the file and as decoded.
    coded: usize,
    high: usize,
    /// Whether colors are spread over neighbouring rows.
    blends: bool,
}

fn options(out: ZC) -> DecoderOptions {
    DecoderOptions::default().set_max_width(1 << 17).set_max_height(1 << 17).set_strict_mode(false).jpeg_set_out_colorspace(out)
}

/// How one is to be decoded.
#[derive(Clone, Copy, Debug)]
pub struct Way {
    /// What samples are given as: CMYK as it is stored, as files that hold it
    /// inverted say so with a Decode array.
    out: ZC,
    pub comps: usize,
    scale: Option<JpegScale>,
}

impl Way {
    /// Width or height once decoded.
    fn scaled(&self, n: usize) -> usize {
        self.scale.map_or(n, |s| (n * s.numerator()).div_ceil(s.denominator()))
    }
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
    // Samples made so are left as they are, or so many that it doesn't show
    // that some groups to average have one more than others.
    let fits = |n: usize, max: u32| (max as usize..=max as usize * 3 / 2).contains(&n) || n >= max as usize * 4;
    let scale = max.and_then(|(w, h)| {
        use JpegScale::*;
        [Eighth, Quarter, ThreeEighths, Half].into_iter().find(|&s| dec.scaled_dimensions(s).is_some_and(|d| fits(d.0, w) && fits(d.1, h)))
    });
    Some(Way { out, comps, scale })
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

impl<'a> Strips<'a> {
    /// None if it can't be read in parts, or is too small to bother.
    pub fn new(data: &'a [u8], way: Way) -> Option<Strips<'a>> {
        if data.len() < 128 << 10 || !data.starts_with(&[0xff, 0xd8]) {
            return None;
        }
        let mut head = vec![0xff, 0xd8];
        let (mut at, mut frame, mut every) = (2, None, 0);
        let begin = loop {
            if *data.get(at)? != 0xff {
                return None;
            }
            let kind = *data.get(at + 1)?;
            if kind == 0xff {
                at += 1;
                continue;
            }
            let len = u16::from_be_bytes([*data.get(at + 2)?, *data.get(at + 3)?]) as usize;
            let seg = data.get(at + 4..at + 2 + len)?;
            match kind {
                // One pass, with Huffman codes.
                0xc0 | 0xc1 if frame.is_none() && seg.len() >= 6 && seg[0] == 8 => {
                    let n = seg[5] as usize;
                    let of: Vec<(usize, usize)> = (0..n).map(|i| seg.get(7 + 3 * i).map(|&b| (b as usize >> 4, b as usize & 15))).collect::<Option<_>>()?;
                    let (x, y) = (of.iter().map(|o| o.0).max()?, of.iter().map(|o| o.1).max()?);
                    let size = |i: usize| u16::from_be_bytes([seg[i], seg[i + 1]]) as usize;
                    // A single component comes block by block.
                    let (x, y) = if n == 1 { (1, 1) } else { (x, y) };
                    if x == 0 || y == 0 || of.iter().any(|o| o.0 == 0 || o.1 == 0) {
                        return None;
                    }
                    frame = Some((size(3), size(1), n, x * 8, y * 8));
                    head.extend_from_slice(&data[at..at + 2 + len]);
                }
                0xc4 | 0xdb | 0xe0 | 0xee => head.extend_from_slice(&data[at..at + 2 + len]),
                0xdd if seg.len() == 2 => {
                    every = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                    head.extend_from_slice(&data[at..at + 2 + len]);
                }
                0xda => {
                    if *seg.first()? as usize != frame?.2 {
                        return None;
                    }
                    head.extend_from_slice(&data[at..at + 2 + len]);
                    break at + 2 + len;
                }
                0xe1..=0xef | 0xfe => {}
                _ => return None,
            }
            at += 2 + len;
        };
        let (w, h, _, wide, high) = frame?;
        if w == 0 || h == 0 || every == 0 {
            return None;
        }
        let (across, down) = (w.div_ceil(wide), h.div_ceil(high));
        let (per_row, rows_each) = if across % every == 0 {
            (across / every, 1)
        } else if every % across == 0 {
            (1, every / across)
        } else {
            return None;
        };
        let count = if per_row > 1 { down * per_row } else { down.div_ceil(rows_each) };
        // Markers, on all cores: there is one byte to look for in all of it.
        const SHARE: usize = 1 << 20;
        let scan = &data[begin..];
        let found: Vec<Vec<(usize, u8)>> = (0..scan.len().div_ceil(SHARE))
            .into_par_iter()
            .map(|i| {
                let from = i * SHARE;
                let part = &scan[from..(from + SHARE).min(scan.len())];
                memchr::memchr_iter(0xff, part).filter_map(|j| scan.get(from + j + 1).filter(|&&k| k != 0 && k != 0xff).map(|&k| (begin + from + j, k))).collect()
            })
            .collect();
        let mut parts = vec![begin];
        let mut end = data.len();
        for (at, kind) in found.into_iter().flatten() {
            match kind {
                0xd0..=0xd7 if (kind & 7) as usize == (parts.len() - 1) % 8 => parts.push(at + 2),
                0xd9 => {
                    end = at;
                    break;
                }
                _ => return None,
            }
        }
        if parts.len() != count || count < 4 {
            return None;
        }
        let height_at = {
            let mut at = 2;
            while !matches!(head[at + 1], 0xc0 | 0xc1) {
                at += 2 + u16::from_be_bytes([head[at + 2], head[at + 3]]) as usize;
            }
            at + 5
        };
        Some(Strips {
            data,
            w: way.scaled(w),
            h: way.scaled(h),
            comps: way.comps,
            way,
            full: h,
            head,
            height_at,
            parts,
            end,
            per_row,
            rows_each,
            coded: high,
            high: way.scaled(high),
            blends: high > 8,
        })
    }

    /// Rows that are best read together, or a multiple of that.
    pub fn grain(&self) -> usize {
        (self.high * self.rows_each).next_multiple_of(if self.blends { 256 } else { 128 })
    }

    /// The samples of the rows `want`, made on several cores.
    pub fn many(&self, want: Range<usize>, cancel: &(dyn Fn() -> bool + Sync)) -> Option<Vec<u8>> {
        let rb = self.w * self.comps;
        let each = self.grain();
        let mut all = vec![0u8; want.len() * rb];
        all.par_chunks_mut(each * rb).enumerate().try_for_each(|(i, out)| {
            if cancel() {
                return None;
            }
            let from = want.start + i * each;
            let (first, px) = self.rows(from..from + out.len() / rb)?;
            out.copy_from_slice(px.get((from - first) * rb..)?.get(..out.len())?);
            Some(())
        })?;
        Some(all)
    }

    /// The rows `want` and maybe some before, from the first one given.
    pub fn rows(&self, want: Range<usize>) -> Option<(usize, Vec<u8>)> {
        let each = self.high * self.rows_each;
        let last = self.h.div_ceil(each);
        // Colors at the edge need to know what is next to them.
        let more = self.blends as usize;
        let (a, b) = ((want.start / each).saturating_sub(more), (want.end.div_ceil(each) + more).min(last));
        if a >= b {
            return None;
        }
        let (p, q) = (a * self.per_row, (b * self.per_row).min(self.parts.len()));
        let to = if q < self.parts.len() { self.parts[q] - 2 } else { self.end };
        let mut one = Vec::with_capacity(self.head.len() + to - self.parts[p] + 2);
        one.extend_from_slice(&self.head);
        let rows = self.coded * self.rows_each;
        let rows = (b * rows).min(self.full) - a * rows;
        one[self.height_at..self.height_at + 2].copy_from_slice(&(rows as u16).to_be_bytes());
        let base = one.len();
        one.extend_from_slice(self.data.get(self.parts[p]..to)?);
        // Markers count from zero again.
        for (i, at) in self.parts[p + 1..q].iter().enumerate() {
            one[base + at - self.parts[p] - 1] = 0xd0 | (i % 8) as u8;
        }
        one.extend_from_slice(&[0xff, 0xd9]);
        let (w, h, px) = decode(&one, self.way)?;
        (w == self.w && h == self.way.scaled(rows) && px.len() == w * h * self.comps).then_some((a * each, px))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Strips are the same as the whole, however they are cut.
    #[test]
    fn strips_are_parts_of_the_whole() {
        let files: [&[u8]; 4] = [
            include_bytes!("../tests/data/rst_cmyk.jpg"),
            include_bytes!("../tests/data/rst_420.jpg"),
            include_bytes!("../tests/data/rst_gray.jpg"),
            include_bytes!("../tests/data/rst_blocks.jpg"),
        ];
        use JpegScale::*;
        for (i, f) in files.iter().enumerate() {
            for scale in [None, Some(Half), Some(ThreeEighths), Some(Quarter), Some(Eighth)] {
                let way = Way { scale, ..way(f, None).unwrap() };
                let s = Strips::new(f, way).unwrap_or_else(|| panic!("{i} is not read in strips"));
                let (w, h, all) = decode(f, way).unwrap();
                assert_eq!((w, h, all.len()), (s.w, s.h, w * h * s.comps));
                let rb = w * s.comps;
                for want in [0..1, 0..h, h / 50..h / 9, h / 7..h / 3, h - 3..h, h / 2..h / 2 + h / 5] {
                    let (first, px) = s.rows(want.clone()).unwrap();
                    assert!(first <= want.start);
                    let got = &px[(want.start - first) * rb..(want.end - first) * rb];
                    assert!(got == &all[want.start * rb..want.end * rb], "file {i}, {scale:?}, rows {want:?}");
                    assert!(s.many(want.clone(), &|| false).unwrap() == got, "file {i}, {scale:?}, rows {want:?} together");
                }
            }
        }
    }

    /// A size made by the decoder is as good as wanted, and looks the same as
    /// averaging what was decoded in full.
    #[test]
    fn smaller_from_the_start() {
        let f = include_bytes!("../tests/data/rst_gray.jpg");
        let full = way(f, None).unwrap();
        let (w, h, all) = decode(f, full).unwrap();
        let of = |a: usize, b: usize| way(f, Some((a as u32, b as u32))).unwrap().scale;
        assert_eq!(of(w, h), None);
        assert_eq!(of(w / 2, h / 2), Some(JpegScale::Half));
        assert_eq!(of(w / 8, h / 8), Some(JpegScale::Eighth));
        // Enough samples one way, too few the other.
        assert_eq!(of(w / 8, h), None);
        // An eighth is 1.8 times this, a quarter 3.6: groups would be uneven.
        assert_eq!(of(w * 10 / 144, h * 10 / 144), Some(JpegScale::ThreeEighths));
        for (n, scale) in [(2, JpegScale::Half), (4, JpegScale::Quarter), (8, JpegScale::Eighth)] {
            let (sw, sh, small) = decode(f, Way { scale: Some(scale), ..full }).unwrap();
            assert_eq!((sw, sh), (w.div_ceil(n), h.div_ceil(n)));
            let mut off = 0;
            for y in 0..h / n {
                for x in 0..w / n {
                    let sum: usize = (0..n * n).map(|i| all[(y * n + i / n) * w + x * n + i % n] as usize).sum();
                    off += (sum / (n * n)).abs_diff(small[y * sw + x] as usize);
                }
            }
            let off = off as f64 / ((w / n) * (h / n)) as f64;
            assert!(off < 3.0, "{scale:?} is off by {off}");
        }
    }
}
