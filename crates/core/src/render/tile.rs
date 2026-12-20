//! Repeats a tile over an area, several samples per pixel.

use super::fill::{mix_colors, scale, Cov, Ink};
use crate::geom::Matrix;
use rayon::prelude::*;
use std::sync::Arc;
use tiny_skia::Pixmap;

/// A repeated pattern tile painted on demand per band without allocating a
/// full-area scratch buffer.
#[derive(Clone)]
pub struct TilePaint {
    pub tile: Arc<Pixmap>,
    pub size: (u32, u32),
    pub to_cell: Matrix,
    pub k: u8,
    pub alpha: u8,
}

/// On-demand row sampler for a [`TilePaint`], implementing [`Ink`].
#[derive(Clone, Copy)]
pub struct Tiled<'a> {
    texels: &'a [[u8; 4]],
    size: (u32, u32),
    k: usize,
    at: [(u32, u32); 4],
    step: (u32, u32),
    off: usize,
    alpha: u8,
}

impl<'a> Tiled<'a> {
    #[inline]
    pub fn new(tp: &'a TilePaint, x: usize, y: usize) -> Self {
        let texels = tp.tile.data().as_chunks::<4>().0;
        let k = tp.k as usize;
        assert!(texels.len() == tp.size.0 as usize * tp.size.1 as usize && matches!(k, 1 | 2 | 4));
        let gap = 1.0 / k as f64;
        let step = (fix(tp.to_cell.a * gap), fix(tp.to_cell.b * gap));
        let xf = x as f64 + 0.5 * gap;
        let yf = y as f64;
        let at = std::array::from_fn(|j| {
            let (u, v) = tp.to_cell.apply(xf, yf + (j as f64 + 0.5) * gap);
            (fix(u), fix(v))
        });
        Tiled { texels, size: tp.size, k, at, step, off: 0, alpha: tp.alpha }
    }

    #[inline(always)]
    fn row_at(&self, at: usize) -> Row<'a> {
        let go = ((self.off + at) * self.k) as u32;
        let du = self.step.0.wrapping_mul(go);
        let dv = self.step.1.wrapping_mul(go);
        let shifted = self.at.map(|(u, v)| (u.wrapping_add(du), v.wrapping_add(dv)));
        Row { texels: self.texels, size: self.size, k: self.k, at: shifted, step: self.step }
    }
}

impl Ink for Tiled<'_> {
    #[inline(always)]
    fn at(&self, i: usize) -> u32 {
        let (k, (tw, th)) = (self.k, self.size);
        let n = (k * k) as u32;
        let mut s = [n / 2; 4];
        let go = ((self.off + i) * k) as u32;
        for &(u, v) in &self.at[..k] {
            for j in go..go + k as u32 {
                let (u, v) = (u.wrapping_add(self.step.0.wrapping_mul(j)), v.wrapping_add(self.step.1.wrapping_mul(j)));
                let t = (v as u64 * th as u64 >> 32) * tw as u64 + (u as u64 * tw as u64 >> 32);
                let t = self.texels[t as usize];
                for c in 0..4 {
                    s[c] += t[c] as u32;
                }
            }
        }
        let c = u32::from_le_bytes(s.map(|v| (v / n) as u8));
        if self.alpha == 255 { c } else { scale(c, self.alpha as u32) }
    }

    #[inline(always)]
    fn opaque(&self) -> bool {
        false
    }

    #[inline(always)]
    fn from(&self, i: usize) -> Self {
        Tiled { off: self.off + i, ..*self }
    }

    #[inline]
    fn colors(&self, i: usize) -> [u32; 16] {
        let mut px = [[0u8; 4]; 16];
        self.row_at(i).fill(&mut px);
        if self.alpha == 255 {
            px.map(u32::from_le_bytes)
        } else {
            px.map(|p| scale(u32::from_le_bytes(p), self.alpha as u32))
        }
    }

    #[inline]
    fn blend(&self, dst: &mut [u8], cov: Cov, mask: Option<&[u8]>) {
        mix_colors(dst, cov, mask, self.alpha, |at, out| {
            self.row_at(at).fill(out);
        });
    }
}

/// Places in a cell are fractions of it times 2^32, which wrap by themselves.
fn fix(v: f64) -> u32 {
    ((v - v.floor()) * 4294967296.0) as u64 as u32
}

/// A row of pixels: samples `k` apart in both directions begin at `at` and
/// go along by `step`.
struct Row<'a> {
    texels: &'a [[u8; 4]],
    size: (u32, u32),
    k: usize,
    at: [(u32, u32); 4],
    step: (u32, u32),
}

/// Fill rows of `w` pixels with a tile of `size`. `to_cell` goes from places
/// in `out` to cells; `k` x `k` samples make a pixel, with `k` 1, 2 or 4.
pub fn repeat(texels: &[[u8; 4]], size: (u32, u32), to_cell: &Matrix, k: usize, w: usize, out: &mut [u8]) {
    assert!(texels.len() == size.0 as usize * size.1 as usize && matches!(k, 1 | 2 | 4));
    let gap = 1.0 / k as f64;
    let step = (fix(to_cell.a * gap), fix(to_cell.b * gap));
    // Handing out less than this takes longer than doing it.
    let rows = (60_000 / (w * k * k).max(1)).max(1);
    let fill = |(i, part): (usize, &mut [u8])| {
        for (y, out) in part.chunks_exact_mut(w * 4).enumerate() {
            let y = (i * rows + y) as f64;
            let at = std::array::from_fn(|j| {
                let (u, v) = to_cell.apply(0.5 * gap, y + (j as f64 + 0.5) * gap);
                (fix(u), fix(v))
            });
            Row { texels, size, k, at, step }.fill(out.as_chunks_mut().0);
        }
    };
    if out.len() <= rows * w * 4 {
        return fill((0, out));
    }
    out.par_chunks_mut(rows * w * 4).enumerate().for_each(fill);
}

impl Row<'_> {
    fn fill(&self, out: &mut [[u8; 4]]) {
        let done = self.fast(out);
        self.slow(done, &mut out[done..]);
    }

    /// Pixels `from..`.
    fn slow(&self, from: usize, out: &mut [[u8; 4]]) {
        let (k, (tw, th)) = (self.k, self.size);
        let n = (k * k) as u32;
        for (x, d) in out.iter_mut().enumerate() {
            let mut s = [n / 2; 4];
            let go = ((from + x) * k) as u32;
            for &(u, v) in &self.at[..k] {
                for i in go..go + k as u32 {
                    let (u, v) = (u.wrapping_add(self.step.0.wrapping_mul(i)), v.wrapping_add(self.step.1.wrapping_mul(i)));
                    let t = (v as u64 * th as u64 >> 32) * tw as u64 + (u as u64 * tw as u64 >> 32);
                    let t = self.texels[t as usize];
                    (0..4).for_each(|c| s[c] += t[c] as u32);
                }
            }
            *d = s.map(|s| (s / n) as u8);
        }
    }

    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx512bw", target_feature = "avx512vnni")))]
    fn fast(&self, _: &mut [[u8; 4]]) -> usize {
        0
    }

    /// As many pixels as fit in whole vectors; says how many.
    #[cfg(all(target_arch = "x86_64", target_feature = "avx512bw", target_feature = "avx512vnni"))]
    fn fast(&self, out: &mut [[u8; 4]]) -> usize {
        use std::arch::x86_64::*;
        let k = self.k;
        let px = 16 / k;
        let n = out.len() / px;
        let (tw, th) = self.size;
        // SAFETY: the features are there at compile time. Every index is below
        // tw * th, the length of `texels`: a fraction below 1 of each side.
        // Stores write `px` pixels within a chunk of `px`.
        unsafe {
            let count = _mm512_set_epi32(15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0);
            let set = |v: u32| _mm512_set1_epi32(v as i32);
            // The upper halves of products.
            let part = |a: __m512i, n: __m512i| {
                let even = _mm512_srli_epi64::<32>(_mm512_mul_epu32(a, n));
                _mm512_mask_mul_epu32_hi(even, a, n)
            };
            let (w, h) = (set(tw), set(th));
            let (su, sv) = self.step;
            let (du, dv) = (_mm512_mullo_epi32(count, set(su)), _mm512_mullo_epi32(count, set(sv)));
            // Bytes of the same channel next to each other.
            let order = _mm512_broadcast_i32x4(_mm_setr_epi8(0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15));
            let pairs = _mm512_broadcast_i32x4(_mm_setr_epi8(0, 4, 1, 5, 2, 6, 3, 7, 8, 12, 9, 13, 10, 14, 11, 15));
            let ones = _mm512_set1_epi8(1);
            let level = sv == 0;
            let lines: [__m512i; 4] = self.at.map(|(_, v)| set((v as u64 * th as u64 >> 32) as u32 * tw));
            for (b, out) in out.chunks_exact_mut(px).enumerate() {
                let go = (b * 16) as u32;
                let texels = |j: usize| {
                    let (u, v) = self.at[j];
                    let x = part(_mm512_add_epi32(set(u.wrapping_add(su.wrapping_mul(go))), du), w);
                    let line = if level { lines[j] } else { _mm512_mullo_epi32(part(_mm512_add_epi32(set(v.wrapping_add(sv.wrapping_mul(go))), dv), h), w) };
                    _mm512_i32gather_epi32::<4>(_mm512_add_epi32(line, x), self.texels.as_ptr().cast())
                };
                let to = out.as_mut_ptr();
                match k {
                    1 => _mm512_storeu_si512(to.cast(), texels(0)),
                    2 => {
                        let sum = |j| _mm512_maddubs_epi16(_mm512_shuffle_epi8(texels(j), pairs), ones);
                        let s = _mm512_add_epi16(_mm512_add_epi16(sum(0), sum(1)), _mm512_set1_epi16(2));
                        _mm256_storeu_si256(to.cast(), _mm512_cvtepi16_epi8(_mm512_srli_epi16::<2>(s)));
                    }
                    _ => {
                        let mut s = set(8);
                        for j in 0..4 {
                            s = _mm512_dpbusd_epi32(s, _mm512_shuffle_epi8(texels(j), order), ones);
                        }
                        _mm_storeu_si128(to.cast(), _mm512_cvtepi32_epi8(_mm512_srli_epi32::<4>(s)));
                    }
                }
            }
        }
        n * px
    }
}

/// The upper halves of the products of odd places, over `even`.
#[cfg(all(target_arch = "x86_64", target_feature = "avx512bw", target_feature = "avx512vnni"))]
#[inline(always)]
#[allow(non_snake_case)]
unsafe fn _mm512_mask_mul_epu32_hi(even: std::arch::x86_64::__m512i, a: std::arch::x86_64::__m512i, n: std::arch::x86_64::__m512i) -> std::arch::x86_64::__m512i {
    use std::arch::x86_64::*;
    _mm512_mask_blend_epi32(0xaaaa, even, _mm512_mul_epu32(_mm512_srli_epi64::<32>(a), n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_do_what_single_samples_do() {
        let (tw, th) = (37u32, 23u32);
        let mut seed = 5u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        let texels: Vec<[u8; 4]> = (0..tw * th).map(|_| rnd().to_le_bytes()).collect();
        for k in [1, 2, 4] {
            for (b, c) in [(0.0, 0.0), (0.013, -0.02)] {
                let m = Matrix::new(0.031, b, c, -0.047, -3.3, 7.9);
                let (w, h) = (101usize, 90usize);
                let mut got = vec![0u8; w * h * 4];
                repeat(&texels, (tw, th), &m, k, w, &mut got);
                let gap = 1.0 / k as f64;
                let mut want = vec![[0u8; 4]; w];
                for y in 0..h {
                    let at = std::array::from_fn(|j| {
                        let (u, v) = m.apply(0.5 * gap, y as f64 + (j as f64 + 0.5) * gap);
                        (fix(u), fix(v))
                    });
                    Row { texels: &texels, size: (tw, th), k, at, step: (fix(m.a * gap), fix(m.b * gap)) }.slow(0, &mut want);
                    assert_eq!(got[y * w * 4..(y + 1) * w * 4], *want.as_flattened(), "row {y}, {k} samples");
                }
            }
        }
    }
}
