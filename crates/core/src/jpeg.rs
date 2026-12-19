//! JPEG in parts. Many are written with restart markers: from each one on,
//! reading can begin without what comes before. Programs for scans and print
//! set one at every row of blocks. A strip between two of them is given to
//! the decoder as a small image of its own.

use rayon::prelude::*;
use std::ops::Range;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace as ZC;
use zune_core::options::DecoderOptions;

pub struct Strips<'a> {
    data: &'a [u8],
    pub w: usize,
    pub h: usize,
    pub comps: usize,
    out: ZC,
    /// What has to be in front of each strip, and where the height goes in it.
    head: Vec<u8>,
    height_at: usize,
    /// Where each part begins, in `data`; the markers are just before.
    parts: Vec<usize>,
    end: usize,
    /// Parts to a row of blocks, or rows of blocks to a part: one is 1.
    per_row: usize,
    rows_each: usize,
    /// Pixel rows in a row of blocks.
    high: usize,
    /// Whether colors are spread over neighbouring rows.
    blends: bool,
}

fn options(out: ZC) -> DecoderOptions {
    DecoderOptions::default().set_max_width(1 << 17).set_max_height(1 << 17).set_strict_mode(false).jpeg_set_out_colorspace(out)
}

/// What samples are given as: CMYK as it is stored, as files that hold it
/// inverted say so with a Decode array.
pub fn out_colors(data: &[u8]) -> Option<(ZC, usize)> {
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options(ZC::RGB));
    dec.decode_headers().ok()?;
    Some(match dec.input_colorspace()? {
        ZC::Luma => (ZC::Luma, 1),
        ZC::CMYK | ZC::YCCK => (ZC::CMYK, 4),
        _ => (ZC::RGB, 3),
    })
}

/// All of it: width, height and samples.
pub fn decode(data: &[u8], out: ZC) -> Option<(usize, usize, Vec<u8>)> {
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options(out));
    let px = dec.decode().ok()?;
    let info = dec.info()?;
    Some((info.width as usize, info.height as usize, px))
}

impl<'a> Strips<'a> {
    /// None if it can't be read in parts, or is too small to bother.
    pub fn new(data: &'a [u8], (out, comps): (ZC, usize)) -> Option<Strips<'a>> {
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
        Some(Strips { data, w, h, comps, out, head, height_at, parts, end, per_row, rows_each, high, blends: high > 8 })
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
        let high = (b * each).min(self.h) - a * each;
        one[self.height_at..self.height_at + 2].copy_from_slice(&(high as u16).to_be_bytes());
        let base = one.len();
        one.extend_from_slice(self.data.get(self.parts[p]..to)?);
        // Markers count from zero again.
        for (i, at) in self.parts[p + 1..q].iter().enumerate() {
            one[base + at - self.parts[p] - 1] = 0xd0 | (i % 8) as u8;
        }
        one.extend_from_slice(&[0xff, 0xd9]);
        let (w, h, px) = decode(&one, self.out)?;
        (w == self.w && h == high && px.len() == w * h * self.comps).then_some((a * each, px))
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
        for (i, f) in files.iter().enumerate() {
            let colors = out_colors(f).unwrap();
            let s = Strips::new(f, colors).unwrap_or_else(|| panic!("{i} is not read in strips"));
            let (w, h, all) = decode(f, colors.0).unwrap();
            assert_eq!((w, h, all.len()), (s.w, s.h, w * h * s.comps));
            let rb = w * s.comps;
            for want in [0..1, 0..h, 5..40, 100..228, h - 3..h, h / 2..h / 2 + 130] {
                let (first, px) = s.rows(want.clone()).unwrap();
                assert!(first <= want.start);
                let got = &px[(want.start - first) * rb..(want.end - first) * rb];
                assert!(got == &all[want.start * rb..want.end * rb], "file {i}, rows {want:?}");
                assert!(s.many(want.clone(), &|| false).unwrap() == got, "file {i}, rows {want:?} together");
            }
        }
    }
}
