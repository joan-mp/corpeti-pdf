//! Mesh shadings (types 4-7), anti-aliased with 16 samples per pixel.
//!
//! Triangles are drawn front to back (last painted first) and each pixel
//! remembers which of its samples are taken. Edges are tested in integers, so
//! neighbours share every sample exactly once whatever their size, and
//! anything hidden is dropped before its colors are even decoded. Chunks of
//! the vertex stream are drawn in parallel into sparse tiles, in rounds: each
//! round sees what the previous ones have filled.

use crate::color::ColorSpace;
use crate::document::Document;
use crate::geom::{Matrix, Rect};
use crate::shading::{IRect, Kind, Shading};
use rayon::prelude::*;
use std::io::Read;

const TILE: usize = 32;
const TILE_PX: usize = TILE * TILE;
/// Vertices per parallel chunk.
const CHUNK: usize = 16 << 10;
/// Decoded vertex data held at once. Larger meshes go in several batches.
const BATCH_BYTES: usize = 64 << 20;

/// Subpixel units per pixel.
const SUB: i32 = 256;
/// Coordinates are kept within this range (2M pixels) so that edge functions
/// fit 64 bits.
const FAR: f64 = (1u32 << 29) as f64;

/// Sample positions within a pixel: 16 distinct rows and columns.
const SX: [i32; 16] = [8, 24, 40, 56, 72, 88, 104, 120, 136, 152, 168, 184, 200, 216, 232, 248];
const SY: [i32; 16] = [8, 136, 72, 200, 40, 168, 104, 232, 24, 152, 88, 216, 56, 184, 120, 248];

/// Interleaved (SX[i], SY[i]) as i16 pairs for single-instruction `vpmaddwd`.
#[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512bw", target_feature = "avx512dq"))]
const SXY: [i16; 32] = [
    8, 8, 24, 136, 40, 72, 56, 200, 72, 40, 88, 168, 104, 104, 120, 232,
    136, 24, 152, 152, 168, 88, 184, 216, 200, 56, 216, 184, 232, 120, 248, 248,
];

/// Sixteen 32-bit lanes.
#[cfg(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512dq"))]
mod lanes {
    use std::arch::x86_64::*;
    #[derive(Clone, Copy)]
    pub struct Lanes(__m512i);
    impl Lanes {
        #[inline(always)]
        pub fn edge(a: i32, b: i32, _x: &[i32; 16], _y: &[i32; 16]) -> Lanes {
            unsafe {
                #[cfg(target_feature = "avx512bw")]
                {
                    // `tri_in` bounds |a|, |b| <= 30 * 256 = 7680 <= i16::MAX and
                    // SX, SY <= 248, so `vpmaddwd` computes a*SX + b*SY exactly in 1 op.
                    let ab = (a as i16 as u16 as u32) | ((b as i16 as u16 as u32) << 16);
                    Lanes(_mm512_madd_epi16(_mm512_set1_epi32(ab as i32), _mm512_loadu_si512(super::SXY.as_ptr().cast())))
                }
                #[cfg(not(target_feature = "avx512bw"))]
                {
                    let x = _mm512_mullo_epi32(_mm512_set1_epi32(a), _mm512_loadu_si512(_x.as_ptr() as *const _));
                    let y = _mm512_mullo_epi32(_mm512_set1_epi32(b), _mm512_loadu_si512(_y.as_ptr() as *const _));
                    Lanes(_mm512_add_epi32(x, y))
                }
            }
        }
        /// Lanes where a + ka, b + kb and c + kc are all >= 0.
        #[inline(always)]
        pub fn inside(e: &[Lanes; 3], k: [i32; 3]) -> u16 {
            unsafe {
                let a = _mm512_add_epi32(e[0].0, _mm512_set1_epi32(k[0]));
                let b = _mm512_add_epi32(e[1].0, _mm512_set1_epi32(k[1]));
                let c = _mm512_add_epi32(e[2].0, _mm512_set1_epi32(k[2]));
                !_mm512_movepi32_mask(_mm512_ternarylogic_epi32::<0xFE>(a, b, c))
            }
        }
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f", target_feature = "avx512dq")))]
mod lanes {
    #[derive(Clone, Copy)]
    pub struct Lanes([i32; 16]);
    impl Lanes {
        #[inline(always)]
        pub fn edge(a: i32, b: i32, x: &[i32; 16], y: &[i32; 16]) -> Lanes {
            Lanes(std::array::from_fn(|i| a * x[i] + b * y[i]))
        }
        #[inline(always)]
        pub fn inside(e: &[Lanes; 3], k: [i32; 3]) -> u16 {
            let or: [i32; 16] = std::array::from_fn(|i| (e[0].0[i] + k[0]) | (e[1].0[i] + k[1]) | (e[2].0[i] + k[2]));
            let mut m = 0;
            for (i, v) in or.iter().enumerate() {
                m |= (((*v as u32) >> 31) as u16) << i;
            }
            !m
        }
    }
}
use lanes::Lanes;

/// Position in subpixel units, relative to the target rectangle.
type P = [i32; 2];
/// RGB on 0..255 (Direct), a LUT position (Lut), or raw components (Space).
type C = [f32; 4];

#[inline(always)]
fn snap(x: f64, y: f64) -> P {
    let q = |v: f64| (v * SUB as f64).max(-FAR).min(FAR).round_ties_even() as i32;
    [q(x), q(y)]
}

enum Colors<'a> {
    /// Already RGB: interpolate and use.
    Direct,
    /// One parametric value indexing a table.
    Lut(Vec<[f32; 3]>),
    /// Interpolate components, convert per pixel.
    Space(&'a ColorSpace, usize),
}

impl Colors<'_> {
    /// Fixed point, 4 fractional bits: sixteen samples still fit 16 bits.
    #[inline(always)]
    fn rgb(&self, c: C) -> [u16; 3] {
        let v = match self {
            Colors::Direct => [c[0], c[1], c[2]],
            Colors::Lut(t) => t[(c[0].max(0.0) as usize).min(t.len() - 1)],
            Colors::Space(cs, n) => {
                let v = [c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64];
                to_px(cs.to_rgb(&v[..*n]))
            }
        };
        v.map(|v| (v * 16.0 + 0.5) as u16)
    }
}

fn to_px(c: [f64; 3]) -> [f32; 3] {
    c.map(|v| (v * 255.0) as f32)
}

/// A pixel: color sums over the taken samples, and which ones those are.
type Px = [u16; 4];

#[inline(always)]
fn put(p: &mut Px, mask: u16, rgb: [u16; 3]) {
    let n = mask.count_ones() as u16;
    p[0] += rgb[0] * n;
    p[1] += rgb[1] * n;
    p[2] += rgb[2] * n;
    p[3] |= mask;
}

/// Add `s` behind `d`: it shows through the samples `d` leaves open.
#[inline(always)]
fn behind(d: &mut Px, s: &Px) {
    let new = s[3] & !d[3];
    if new == 0 {
        return;
    }
    if new == s[3] {
        for i in 0..3 {
            d[i] += s[i];
        }
    } else {
        let (n, of) = (new.count_ones(), s[3].count_ones());
        for i in 0..3 {
            d[i] += (s[i] as u32 * n / of) as u16;
        }
    }
    d[3] |= new;
}

const NONE: u32 = u32::MAX;

/// Sparse picture: tiles appear when first touched.
struct Tiles {
    tw: usize,
    index: Vec<u32>,
    px: Vec<Px>,
}

impl Tiles {
    fn new(w: usize, h: usize) -> Tiles {
        let tw = w.div_ceil(TILE);
        Tiles { tw, index: vec![NONE; tw * h.div_ceil(TILE)], px: Vec::new() }
    }

    /// True if pixel `(x, y)` already has all 16 samples covered in this buffer.
    #[inline(always)]
    fn is_full(&self, x: usize, y: usize) -> bool {
        let id = self.index[(y / TILE) * self.tw + x / TILE];
        id != NONE && self.px[id as usize * TILE_PX + (y % TILE) * TILE + x % TILE][3] == 0xFFFF
    }

    /// Position of pixel (x, y) in `px`, allocating its tile.
    #[inline(always)]
    fn at(&mut self, x: usize, y: usize) -> usize {
        let t = (y / TILE) * self.tw + x / TILE;
        let mut base = self.index[t];
        if base == NONE {
            base = self.grow(t);
        }
        base as usize * TILE_PX + (y % TILE) * TILE + x % TILE
    }

    #[cold]
    fn grow(&mut self, t: usize) -> u32 {
        let id = (self.px.len() / TILE_PX) as u32;
        self.px.resize(self.px.len() + TILE_PX, [0; 4]);
        self.index[t] = id;
        id
    }
}

/// One triangle ready to sample: edge functions a*x + b*y + c >= 0 (in
/// subpixel units relative to an origin pixel) and a color plane.
struct Plane {
    base: C,
    gx: C,
    gy: C,
    lo: C,
    hi: C,
}

impl Plane {
    /// `p` in pixels relative to the origin pixel. Evaluated at pixel
    /// centers and kept within the range of the vertices.
    #[inline(always)]
    fn new(p: [[f32; 2]; 3], det: f32, c: &[C; 3]) -> Plane {
        let inv = 1.0 / det;
        let (x1, y1) = ((p[1][0] - p[0][0]) * inv, (p[1][1] - p[0][1]) * inv);
        let (x2, y2) = ((p[2][0] - p[0][0]) * inv, (p[2][1] - p[0][1]) * inv);
        let mut o = Plane { base: [0.0; 4], gx: [0.0; 4], gy: [0.0; 4], lo: [0.0; 4], hi: [0.0; 4] };
        for k in 0..4 {
            let (d1, d2) = (c[1][k] - c[0][k], c[2][k] - c[0][k]);
            o.gx[k] = d1 * y2 - d2 * y1;
            o.gy[k] = d2 * x1 - d1 * x2;
            o.base[k] = c[0][k] + (0.5 - p[0][0]) * o.gx[k] + (0.5 - p[0][1]) * o.gy[k];
            o.lo[k] = c[0][k].min(c[1][k]).min(c[2][k]);
            o.hi[k] = c[0][k].max(c[1][k]).max(c[2][k]);
        }
        o
    }
    #[inline(always)]
    fn at(&self, x: f32, y: f32) -> C {
        let mut o = [0f32; 4];
        for k in 0..4 {
            o[k] = (self.base[k] + self.gx[k] * x + self.gy[k] * y).max(self.lo[k]).min(self.hi[k]);
        }
        o
    }
}

struct Raster<'a> {
    w: usize,
    h: usize,
    t: &'a mut Tiles,
    colors: &'a Colors<'a>,
    /// Pixels already full: one bit each, `words` words per row.
    full: &'a [u64],
    words: usize,
}

impl Raster<'_> {
    /// Pixel bounds of some points, clipped (x0, y0, x1, y1 inclusive).
    /// None if nothing of them can show.
    #[inline(always)]
    fn visible(&self, p: &[P]) -> Option<[usize; 4]> {
        let (mut x0, mut y0, mut x1, mut y1) = (p[0][0], p[0][1], p[0][0], p[0][1]);
        for q in &p[1..] {
            x0 = x0.min(q[0]);
            x1 = x1.max(q[0]);
            y0 = y0.min(q[1]);
            y1 = y1.max(q[1]);
        }
        // Pixels whose first and last sample rows/columns are in range.
        let (x0, y0) = (((x0 + SUB - 1 - SX[15]) >> 8).max(0), ((y0 + SUB - 1 - SX[15]) >> 8).max(0));
        let (x1, y1) = (((x1 - SX[0]) >> 8).min(self.w as i32 - 1), ((y1 - SX[0]) >> 8).min(self.h as i32 - 1));
        if x0 > x1 || y0 > y1 {
            return None;
        }
        let bb = [x0 as usize, y0 as usize, x1 as usize, y1 as usize];
        let n = bb[2] - bb[0];
        if n == 0 && bb[1] == bb[3] {
            if (self.full[bb[1] * self.words + bb[0] / 64] >> (bb[0] % 64)) & 1 != 0 {
                return None;
            }
            return Some(bb);
        }
        if n < 32 && bb[3] - bb[1] < 32 {
            // Look the pixels up among the full ones.
            let (wi, sh) = (bb[0] / 64, bb[0] % 64);
            let m = (2u64 << n) - 1;
            let mut row = bb[1] * self.words + wi;
            if sh + n < 64 {
                for _ in bb[1]..=bb[3] {
                    if !(self.full[row] >> sh) & m != 0 {
                        return Some(bb);
                    }
                    row += self.words;
                }
            } else {
                for _ in bb[1]..=bb[3] {
                    let two = self.full[row] as u128 | (self.full[row + 1] as u128) << 64;
                    if !((two >> sh) as u64) & m != 0 {
                        return Some(bb);
                    }
                    row += self.words;
                }
            }
            return None;
        }
        Some(bb)
    }

    #[inline(always)]
    fn tri(&mut self, p: [P; 3], colors: impl FnOnce() -> [C; 3]) {
        if let Some(bb) = self.visible(&p) {
            self.tri_in(p, bb, colors);
        }
    }

    fn tri_in(&mut self, p: [P; 3], bb: [usize; 4], colors: impl FnOnce() -> [C; 3]) {
        if bb[0] == bb[2] && bb[1] == bb[3] {
            let (x, y) = (bb[0], bb[1]);
            if self.t.is_full(x, y) {
                return;
            }
            let d = |i: usize, j: usize, k: usize| p[i][k] as i64 - p[j][k] as i64;
            let det = d(1, 0, 0) * d(2, 0, 1) - d(2, 0, 0) * d(1, 0, 1);
            if det == 0 {
                return;
            }
            let spans = |k: usize| p[0][k].max(p[1][k]).max(p[2][k]) as i64 - p[0][k].min(p[1][k]).min(p[2][k]) as i64;
            if spans(0).max(spans(1)) > 30 * SUB as i64 {
                return self.tri_large(p, bb, det, colors());
            }
            let (ox, oy) = (x as i32 * SUB, y as i32 * SUB);
            let q = p.map(|v| [v[0] - ox, v[1] - oy]);
            let sign = if det > 0 { 1 } else { -1 };
            let mut k = [0i32; 3];
            let e: [Lanes; 3] = std::array::from_fn(|i| {
                let (u, v) = (q[i], q[(i + 1) % 3]);
                let (dx, dy) = ((v[0] - u[0]) * sign, (v[1] - u[1]) * sign);
                let (a, b) = (-dy, dx);
                let own = dy < 0 || (dy == 0 && dx > 0);
                k[i] = -(a * u[0] + b * u[1]) - !own as i32;
                Lanes::edge(a, b, &SX, &SY)
            });
            let mut m = Lanes::inside(&e, k);
            if m == 0 {
                return;
            }
            let i = self.t.at(x, y);
            m &= !self.t.px[i][3];
            if m == 0 {
                return;
            }
            let cs = colors();
            let inv = 1.0 / det as f32;
            let (rx, ry) = (128.0 - q[0][0] as f32, 128.0 - q[0][1] as f32);
            let w1 = (rx * (q[2][1] - q[0][1]) as f32 - ry * (q[2][0] - q[0][0]) as f32) * inv;
            let w2 = (ry * (q[1][0] - q[0][0]) as f32 - rx * (q[1][1] - q[0][1]) as f32) * inv;
            let nch = match self.colors {
                Colors::Direct => 3,
                Colors::Lut(_) => 1,
                Colors::Space(_, n) => *n,
            };
            let mut c = [0f32; 4];
            for ch in 0..nch {
                let (c0, c1, c2) = (cs[0][ch], cs[1][ch], cs[2][ch]);
                let lo = c0.min(c1).min(c2);
                let hi = c0.max(c1).max(c2);
                c[ch] = (c0 + (c1 - c0) * w1 + (c2 - c0) * w2).max(lo).min(hi);
            }
            put(&mut self.t.px[i], m, self.colors.rgb(c));
            return;
        }
        let d = |i: usize, j: usize, k: usize| p[i][k] as i64 - p[j][k] as i64;
        let det = d(1, 0, 0) * d(2, 0, 1) - d(2, 0, 0) * d(1, 0, 1);
        if det == 0 {
            return;
        }
        let spans = |k: usize| p[0][k].max(p[1][k]).max(p[2][k]) as i64 - p[0][k].min(p[1][k]).min(p[2][k]) as i64;
        if spans(0).max(spans(1)) > 30 * SUB as i64 {
            return self.tri_large(p, bb, det, colors());
        }
        let (ox, oy) = (bb[0] as i32 * SUB, bb[1] as i32 * SUB);
        let q = p.map(|v| [v[0] - ox, v[1] - oy]);
        let sign = if det > 0 { 1 } else { -1 };
        let mut step = [[0i32; 2]; 3];
        let mut k = [0i32; 3];
        let e: [Lanes; 3] = std::array::from_fn(|i| {
            let (u, v) = (q[i], q[(i + 1) % 3]);
            let (dx, dy) = ((v[0] - u[0]) * sign, (v[1] - u[1]) * sign);
            let (a, b) = (-dy, dx);
            // A sample on a shared edge belongs to exactly one side.
            let own = dy < 0 || (dy == 0 && dx > 0);
            k[i] = -(a * u[0] + b * u[1]) - !own as i32;
            step[i] = [a * SUB, b * SUB];
            Lanes::edge(a, b, &SX, &SY)
        });
        let mut plane: Option<Plane> = None;
        let mut colors = Some(colors);
        for y in bb[1]..=bb[3] {
            let mut kx = k;
            let frow = y * self.words;
            let trow = (y / TILE) * self.t.tw;
            let ty_off = (y % TILE) * TILE;
            for x in bb[0]..=bb[2] {
                if self.full[frow + x / 64] >> (x % 64) & 1 != 0 {
                    for i in 0..3 {
                        kx[i] += step[i][0];
                    }
                    continue;
                }
                let tid = self.t.index[trow + x / TILE];
                if tid != NONE && self.t.px[tid as usize * TILE_PX + ty_off + x % TILE][3] == 0xFFFF {
                    for i in 0..3 {
                        kx[i] += step[i][0];
                    }
                    continue;
                }
                let mut m = Lanes::inside(&e, kx);
                for i in 0..3 {
                    kx[i] += step[i][0];
                }
                if m == 0 {
                    continue;
                }
                let i = if tid != NONE {
                    tid as usize * TILE_PX + ty_off + x % TILE
                } else {
                    self.t.at(x, y)
                };
                m &= !self.t.px[i][3];
                if m == 0 {
                    continue;
                }
                let pl = plane.get_or_insert_with(|| {
                    let s = 1.0 / SUB as f32;
                    Plane::new(q.map(|v| [v[0] as f32 * s, v[1] as f32 * s]), det as f32 * s * s, &colors.take().unwrap()())
                });
                let c = pl.at((x - bb[0]) as f32, (y - bb[1]) as f32);
                put(&mut self.t.px[i], m, self.colors.rgb(c));
            }
            for i in 0..3 {
                k[i] += step[i][1];
            }
        }
    }

    /// Any size: whole tiles and whole pixels are settled by their corners.
    #[cold]
    fn tri_large(&mut self, p: [P; 3], bb: [usize; 4], det: i64, colors: [C; 3]) {
        let sign = if det > 0 { 1 } else { -1 };
        // a, b, c with a*x + b*y + c >= 0 inside.
        let e: [[i64; 3]; 3] = std::array::from_fn(|i| {
            let (u, v) = (p[i], p[(i + 1) % 3]);
            let (dx, dy) = ((v[0] as i64 - u[0] as i64) * sign, (v[1] as i64 - u[1] as i64) * sign);
            let own = dy < 0 || (dy == 0 && dx > 0);
            [-dy, dx, dy * u[0] as i64 - dx * u[1] as i64 - !own as i64]
        });
        // Lowest and highest value over the samples of a square of pixels.
        let range = |e: &[i64; 3], x: usize, y: usize, n: usize| -> (i64, i64) {
            let (x, y) = (x as i64 * SUB as i64, y as i64 * SUB as i64);
            let (f, l) = (SX[0] as i64, n as i64 * SUB as i64 - SX[0] as i64);
            let (lx, hx) = if e[0] > 0 { (f, l) } else { (l, f) };
            let (ly, hy) = if e[1] > 0 { (f, l) } else { (l, f) };
            let v = e[0] * x + e[1] * y + e[2];
            (v + e[0] * lx + e[1] * ly, v + e[0] * hx + e[1] * hy)
        };
        // 1: inside, -1: outside, 0: both.
        let side = |x: usize, y: usize, n: usize| -> i32 {
            let mut all = 1;
            for e in &e {
                let (lo, hi) = range(e, x, y, n);
                if hi < 0 {
                    return -1;
                }
                if lo < 0 {
                    all = 0;
                }
            }
            all
        };
        let s = 1.0 / SUB as f64;
        let o = [bb[0] as f64, bb[1] as f64];
        let q = p.map(|v| [(v[0] as f64 * s - o[0]) as f32, (v[1] as f64 * s - o[1]) as f32]);
        let pl = Plane::new(q, (det as f64 * s * s) as f32, &colors);
        for ty in (bb[1] / TILE * TILE..=bb[3]).step_by(TILE) {
            for tx in (bb[0] / TILE * TILE..=bb[2]).step_by(TILE) {
                let whole = side(tx, ty, TILE);
                if whole < 0 {
                    continue;
                }
                for y in ty.max(bb[1])..=(ty + TILE - 1).min(bb[3]) {
                    for x in tx.max(bb[0])..=(tx + TILE - 1).min(bb[2]) {
                        if self.full[y * self.words + x / 64] >> (x % 64) & 1 != 0 {
                            continue;
                        }
                        let mut m = match if whole > 0 { 1 } else { side(x, y, 1) } {
                            1 => 0xFFFF,
                            0 => {
                                let (px, py) = (x as i64 * SUB as i64, y as i64 * SUB as i64);
                                (0..16).fold(0u16, |m, i| {
                                    let (sx, sy) = (px + SX[i] as i64, py + SY[i] as i64);
                                    m | (e.iter().all(|e| e[0] * sx + e[1] * sy + e[2] >= 0) as u16) << i
                                })
                            }
                            _ => continue,
                        };
                        let i = self.t.at(x, y);
                        m &= !self.t.px[i][3];
                        if m != 0 {
                            let c = pl.at((x - bb[0]) as f32, (y - bb[1]) as f32);
                            put(&mut self.t.px[i], m, self.colors.rgb(c));
                        }
                    }
                }
            }
        }
    }

    /// Tensor patch, evaluated on a grid fine enough for its size.
    fn patch(&mut self, p: &Patch) {
        let mut bb = Rect::EMPTY;
        for q in p.p.iter() {
            bb.add_point(q.0, q.1);
        }
        if bb.x1 < 0.0 || bb.y1 < 0.0 || bb.x0 > self.w as f64 || bb.y0 > self.h as f64 {
            return;
        }
        let size = bb.width().max(bb.height());
        let n = ((size / 4.0).ceil().clamp(1.0, 256.0) as usize).next_power_of_two();
        let bern = |i: usize| -> [f64; 4] {
            let t = i as f64 / n as f64;
            let u = 1.0 - t;
            [u * u * u, 3.0 * t * u * u, 3.0 * t * t * u, t * t * t]
        };
        // p.p[i*4 + j]: i along u, j along v.
        let line = |i: usize, out: &mut Vec<(P, C)>| {
            out.clear();
            let bu = bern(i);
            let u = i as f32 / n as f32;
            let q: [(f64, f64); 4] = std::array::from_fn(|j| {
                (0..4).fold((0.0, 0.0), |s, k| (s.0 + bu[k] * p.p[k * 4 + j].0, s.1 + bu[k] * p.p[k * 4 + j].1))
            });
            for j in 0..=n {
                let bv = bern(j);
                let v = j as f32 / n as f32;
                let (mut x, mut y, mut o) = (0.0, 0.0, [0f32; 4]);
                for k in 0..4 {
                    x += bv[k] * q[k].0;
                    y += bv[k] * q[k].1;
                    // Corner colors: (0,0), (0,1), (1,1), (1,0).
                    let a = p.c[0][k] * (1.0 - v) + p.c[1][k] * v;
                    let b = p.c[3][k] * (1.0 - v) + p.c[2][k] * v;
                    o[k] = a * (1.0 - u) + b * u;
                }
                out.push((snap(x, y), o));
            }
        };
        let (mut cur, mut next) = (Vec::with_capacity(n + 1), Vec::with_capacity(n + 1));
        line(n, &mut next);
        for i in (0..n).rev() {
            line(i, &mut cur);
            for j in (0..n).rev() {
                for t in [[next[j], next[j + 1], cur[j + 1]], [cur[j], next[j], cur[j + 1]]] {
                    self.tri(t.map(|v| v.0), || t.map(|v| v.1));
                }
            }
            std::mem::swap(&mut cur, &mut next);
        }
    }
}

struct Patch {
    p: [(f64, f64); 16],
    c: [[f32; 4]; 4],
}

/// Reads packed vertices from a byte buffer.
struct Decoder<'a> {
    bc: u32,
    bk: u32,
    bf: u32,
    ncomp: usize,
    /// Raw coordinates -> pixels relative to the target.
    m: Matrix,
    /// Same, pre-scaled by `SUB` for integer subpixel snapping.
    m_sub: Matrix,
    /// Component offset and scale.
    k: [(f64, f64); 16],
    colors: &'a Colors<'a>,
    /// Space used to convert at the vertices (Direct).
    cs: &'a ColorSpace,
    plain_rgb: bool,
}

#[inline(always)]
fn bits(data: &[u8], pos: usize, n: u32) -> u64 {
    if n == 0 {
        return 0;
    }
    let b = pos / 8;
    let word = match data.get(b..b + 8) {
        Some(s) => u64::from_be_bytes(s.try_into().unwrap()),
        None => {
            let mut t = [0u8; 8];
            let s = &data[b.min(data.len())..];
            t[..s.len()].copy_from_slice(s);
            u64::from_be_bytes(t)
        }
    };
    (word << (pos % 8)) >> (64 - n)
}

impl Decoder<'_> {
    fn body_bits(&self) -> usize {
        (2 * self.bc + self.bk * self.ncomp as u32) as usize
    }

    #[inline(always)]
    fn point(&self, data: &[u8], pos: usize) -> (f64, f64) {
        let x = bits(data, pos, self.bc) as f64;
        let y = bits(data, pos + self.bc as usize, self.bc) as f64;
        (self.m.a * x + self.m.c * y + self.m.e, self.m.b * x + self.m.d * y + self.m.f)
    }

    #[inline(always)]
    fn color(&self, data: &[u8], mut pos: usize) -> [f32; 4] {
        if self.plain_rgb {
            if self.bk == 8 && pos % 8 == 0 {
                let b = pos / 8;
                if let Some(&[r, g, bl]) = data.get(b..b + 3) {
                    return [
                        ((self.k[0].0 + self.k[0].1 * r as f64) as f32).clamp(0.0, 255.0),
                        ((self.k[1].0 + self.k[1].1 * g as f64) as f32).clamp(0.0, 255.0),
                        ((self.k[2].0 + self.k[2].1 * bl as f64) as f32).clamp(0.0, 255.0),
                        0.0,
                    ];
                }
            } else if self.bk == 16 && pos % 8 == 0 {
                let b = pos / 8;
                if let Some(&[r0, r1, g0, g1, b0, b1]) = data.get(b..b + 6) {
                    return [
                        ((self.k[0].0 + self.k[0].1 * u16::from_be_bytes([r0, r1]) as f64) as f32).clamp(0.0, 255.0),
                        ((self.k[1].0 + self.k[1].1 * u16::from_be_bytes([g0, g1]) as f64) as f32).clamp(0.0, 255.0),
                        ((self.k[2].0 + self.k[2].1 * u16::from_be_bytes([b0, b1]) as f64) as f32).clamp(0.0, 255.0),
                        0.0,
                    ];
                }
            }
            let mut c = [0f32; 4];
            for k in 0..3 {
                c[k] = ((self.k[k].0 + self.k[k].1 * bits(data, pos, self.bk) as f64) as f32).clamp(0.0, 255.0);
                pos += self.bk as usize;
            }
            return c;
        }
        let mut v = [0f64; 16];
        for k in 0..self.ncomp {
            v[k] = self.k[k].0 + self.k[k].1 * bits(data, pos, self.bk) as f64;
            pos += self.bk as usize;
        }
        match self.colors {
            Colors::Direct => {
                let c = to_px(self.cs.to_rgb(&v[..self.ncomp]));
                [c[0], c[1], c[2], 0.0]
            }
            _ => [v[0] as f32, v[1] as f32, v[2] as f32, v[3] as f32],
        }
    }

    #[inline(always)]
    fn vertex(&self, data: &[u8], pos: usize) -> P {
        let (x, y) = if self.bc <= 28 {
            let b = pos / 8;
            if let Some(s) = data.get(b..b + 8) {
                let w = u64::from_be_bytes(s.try_into().unwrap()) << (pos % 8);
                ((w >> (64 - self.bc)) as f64, ((w << self.bc) >> (64 - self.bc)) as f64)
            } else {
                (bits(data, pos, self.bc) as f64, bits(data, pos + self.bc as usize, self.bc) as f64)
            }
        } else if self.bc == 32 && pos % 8 == 0 {
            let b = pos / 8;
            if let Some(s) = data.get(b..b + 8) {
                let w = u64::from_be_bytes(s.try_into().unwrap());
                ((w >> 32) as f64, (w as u32) as f64)
            } else {
                (bits(data, pos, 32) as f64, bits(data, pos + 32, 32) as f64)
            }
        } else {
            (bits(data, pos, self.bc) as f64, bits(data, pos + self.bc as usize, self.bc) as f64)
        };
        let sx = (self.m_sub.a * x + self.m_sub.c * y + self.m_sub.e).max(-FAR).min(FAR).round_ties_even() as i32;
        let sy = (self.m_sub.b * x + self.m_sub.d * y + self.m_sub.f).max(-FAR).min(FAR).round_ties_even() as i32;
        [sx, sy]
    }

    #[inline(always)]
    fn vertex_color(&self, data: &[u8], pos: usize) -> C {
        self.color(data, pos + 2 * self.bc as usize)
    }
}

/// The picture being built, tile by tile, and which pixels are full.
struct Global {
    w: usize,
    h: usize,
    tiles: Vec<Option<Box<[Px; TILE_PX]>>>,
    full: Vec<u64>,
    words: usize,
}

impl Global {
    fn new(w: usize, h: usize) -> Global {
        let mut tiles = Vec::new();
        tiles.resize_with(w.div_ceil(TILE) * h.div_ceil(TILE), || None);
        // One spare word per row lets lookups read two at once.
        let words = w.div_ceil(64) + 1;
        Global { w, h, tiles, full: vec![0; words * h], words }
    }

    /// Add parts (front first) behind what is there.
    fn add(&mut self, parts: &[Tiles]) {
        let tw = self.w.div_ceil(TILE);
        let words = self.words;
        self.tiles.par_chunks_mut(tw).zip(self.full.par_chunks_mut(words * TILE)).enumerate().for_each(|(ty, (tiles, full))| {
            for (tx, g) in tiles.iter_mut().enumerate() {
                let mut touched = false;
                for part in parts {
                    let id = part.index[ty * tw + tx];
                    if id == NONE {
                        continue;
                    }
                    let src = &part.px[id as usize * TILE_PX..][..TILE_PX];
                    touched = true;
                    match g {
                        Some(g) => g.iter_mut().zip(src).for_each(|(d, s)| behind(d, s)),
                        None => *g = Some(Box::new(src.try_into().unwrap())),
                    }
                }
                let Some(g) = g.as_deref().filter(|_| touched) else { continue };
                for (row, px) in full.chunks_mut(words).zip(g.chunks_exact(TILE)) {
                    let bits = px.iter().enumerate().fold(0u64, |b, (i, p)| b | ((p[3] == 0xFFFF) as u64) << i);
                    row[tx / 2] |= bits << (tx % 2 * TILE);
                }
            }
        });
    }

    /// Put an earlier picture behind this one.
    fn add_below(&mut self, other: Global) {
        self.tiles.par_iter_mut().zip(other.tiles).for_each(|(g, o)| match (g.as_deref_mut(), o) {
            (Some(g), Some(o)) => g.iter_mut().zip(o.iter()).for_each(|(d, s)| behind(d, s)),
            (None, o) => *g = o,
            _ => {}
        });
    }
}

/// Where batches of geometry go; later ones lie in front.
struct Target<'a> {
    colors: &'a Colors<'a>,
    cancel: &'a (dyn Fn() -> bool + Sync),
    picture: Global,
    empty: bool,
}

impl Target<'_> {
    /// Draw `n` chunks given in paint order, front to back.
    fn batch(&mut self, n: usize, draw: impl Fn(&mut Raster, usize) + Sync) {
        let (w, h) = (self.picture.w, self.picture.h);
        let t0 = std::time::Instant::now();
        let mut g = if self.empty {
            std::mem::replace(&mut self.picture, Global::new(0, 0))
        } else {
            Global::new(w, h)
        };
        let per_round = rayon::current_num_threads();
        let mut end = n;
        while end > 0 {
            if (self.cancel)() {
                break;
            }
            let start = end.saturating_sub(per_round);
            let full = &g.full;
            let words = g.words;
            let colors = self.colors;
            let parts: Vec<Tiles> = (start..end)
                .into_par_iter()
                .with_max_len(1)
                .rev()
                .map(|i| {
                    let mut t = Tiles::new(w, h);
                    let mut r = Raster { w, h, t: &mut t, colors, full, words };
                    draw(&mut r, i);
                    t
                })
                .collect();
            g.add(&parts);
            end = start;
        }
        crate::trace("mesh draw", t0);
        if !self.empty {
            g.add_below(std::mem::replace(&mut self.picture, Global::new(0, 0)));
        }
        self.picture = g;
        self.empty = false;
    }
}

/// The vertex data: decoded at once when it fits a batch, else streamed.
struct Input<'a> {
    whole: Option<Vec<u8>>,
    rd: Box<dyn Read + Send + 'a>,
}

impl Input<'_> {
    /// Read until `buf` holds `want` bytes. False once there is no more.
    fn fill(&mut self, buf: &mut Vec<u8>, want: usize) -> bool {
        if let Some(v) = self.whole.take() {
            *buf = v;
            return false;
        }
        let mut n = buf.len();
        if n >= want {
            return true;
        }
        buf.resize(want, 0);
        while n < want {
            match self.rd.read(&mut buf[n..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
        }
        buf.truncate(n);
        n == want
    }
}

pub(crate) fn render(sh: &Shading, doc: &Document, m: &Matrix, rect: IRect, out: &mut [u8], cancel: &(dyn Fn() -> bool + Sync)) -> bool {
    let Kind::Mesh { ty, stream, bpcoord, bpcomp, bpflag, decode, per_row } = &sh.kind else { return false };
    let (bc, bk) = (*bpcoord, *bpcomp);
    if !(1..=32).contains(&bc) || !(1..=16).contains(&bk) || *bpflag > 8 {
        return false;
    }
    let ncomp = if sh.func.is_some() { 1 } else { sh.cs.n_comps().min(16) };
    let range = |i: usize, bits: u32| -> (f64, f64) {
        let (d0, d1) = decode.get(i).copied().unwrap_or((0.0, 1.0));
        (d0, (d1 - d0) / ((1u64 << bits) - 1) as f64)
    };
    let mut k = [(0.0, 0.0); 16];
    for (i, v) in k.iter_mut().enumerate().take(ncomp) {
        *v = range(2 + i, bk);
    }
    let colors = if sh.func.is_some() {
        // Vertices carry the position in the table.
        let (t0, t1) = decode.get(2).copied().unwrap_or((0.0, 1.0));
        k[0] = (0.5, 1023.0 / ((1u64 << bk) - 1) as f64);
        Colors::Lut(sh.lut(t0, t1, 1024).iter().map(|c| [c[0] as f32, c[1] as f32, c[2] as f32]).collect())
    } else if matches!(sh.cs, ColorSpace::Gray | ColorSpace::Rgb) || ncomp > 4 {
        Colors::Direct
    } else {
        Colors::Space(&sh.cs, ncomp)
    };
    let plain_rgb = sh.func.is_none() && matches!(sh.cs, ColorSpace::Rgb);
    if plain_rgb {
        for v in k.iter_mut().take(3) {
            *v = (v.0 * 255.0, v.1 * 255.0);
        }
    }
    let ((x0, xs), (y0, ys)) = (range(0, bc), range(1, bc));
    let m = Matrix::new(xs, 0.0, 0.0, ys, x0, y0).then(m).then(&Matrix::translate(-rect.x as f64, -rect.y as f64));
    let m_sub = Matrix::new(m.a * SUB as f64, m.b * SUB as f64, m.c * SUB as f64, m.d * SUB as f64, m.e * SUB as f64, m.f * SUB as f64);
    let dec = Decoder {
        bc,
        bk,
        bf: *bpflag,
        ncomp,
        m,
        m_sub,
        k,
        colors: &colors,
        cs: &sh.cs,
        plain_rgb,
    };
    let (w, h) = (rect.w as usize, rect.h as usize);
    let mut target = Target { colors: &colors, cancel, picture: Global::new(w, h), empty: true };
    let t0 = std::time::Instant::now();
    let mut input = match doc.decode_large(stream, BATCH_BYTES, cancel) {
        Some(v) => Input { whole: Some(v), rd: Box::new(std::io::empty()) },
        None if cancel() => return false,
        None => Input { whole: None, rd: doc.stream_reader_eager(stream) },
    };
    crate::trace("mesh read", t0);
    match ty {
        4 => free_form(&dec, &mut input, &mut target),
        5 => lattice(&dec, *per_row, &mut input, &mut target),
        _ => patches(&dec, *ty == 7, &mut input, &mut target),
    }
    // Composite over the background.
    let tiles = &target.picture.tiles;
    let tw = w.div_ceil(TILE);
    out.par_chunks_mut(w * 4).enumerate().with_min_len(16).for_each(|(y, line)| {
        for (tx, seg) in line.chunks_mut(TILE * 4).enumerate() {
            let Some(t) = &tiles[(y / TILE) * tw + tx] else { continue };
            for (d, s) in seg.chunks_exact_mut(4).zip(&t[(y % TILE) * TILE..]) {
                let open = 16 - s[3].count_ones();
                for k in 0..3 {
                    d[k] = ((s[k] as u32 + d[k] as u32 * open * 16 + 128) / 256) as u8;
                }
                d[3] = (((16 - open) * 255 + d[3] as u32 * open + 8) / 16) as u8;
            }
        }
    });
    true
}

/// Type 5: rows of `n` vertices.
fn lattice(dec: &Decoder, n: usize, input: &mut Input, target: &mut Target) {
    // Rows need not start on byte boundaries; eight of them always do.
    let row_bits = dec.body_bits() * n;
    let unit = if row_bits % 8 == 0 { 1 } else { 8 };
    let unit_bytes = row_bits * unit / 8;
    let per_chunk = (CHUNK / n).max(1);
    let batch = (BATCH_BYTES / unit_bytes).max(2) * unit_bytes;
    let mut buf: Vec<u8> = Vec::new();
    // Rows of the buffer drawn with the previous batch.
    let mut done = 0;
    loop {
        let more = input.fill(&mut buf, batch);
        let rows = buf.len() * 8 / row_bits;
        if rows < done + 2 || (target.cancel)() {
            return;
        }
        let chunks = (rows - 1 - done).div_ceil(per_chunk);
        let data = &buf[..];
        target.batch(chunks, |r, c| {
            let from = done + c * per_chunk;
            let to = (from + per_chunk).min(rows - 1);
            let body = dec.body_bits();
            let at = |j: usize, i: usize| j * row_bits + i * body;
            let fast16 = dec.bc == 16 && body % 8 == 0 && row_bits % 8 == 0;
            let stride = body / 8;
            let row_bytes = row_bits / 8;
            let load = |j: usize, v: &mut Vec<P>| {
                v.clear();
                if fast16 {
                    let base = j * row_bytes;
                    if let Some(row) = data.get(base..base + n * stride) {
                        let m = &dec.m_sub;
                        for ch in row.chunks_exact(stride) {
                            let x = u16::from_be_bytes([ch[0], ch[1]]) as f64;
                            let y = u16::from_be_bytes([ch[2], ch[3]]) as f64;
                            let sx = (m.a * x + m.c * y + m.e).max(-FAR).min(FAR).round_ties_even() as i32;
                            let sy = (m.b * x + m.d * y + m.f).max(-FAR).min(FAR).round_ties_even() as i32;
                            v.push([sx, sy]);
                        }
                        return;
                    }
                }
                v.extend((0..n).map(|i| dec.vertex(data, at(j, i))));
            };
            let (mut lower, mut upper) = (Vec::with_capacity(n), Vec::with_capacity(n));
            load(to, &mut lower);
            for j in (from..to).rev() {
                load(j, &mut upper);
                for i in (0..n - 1).rev() {
                    let (a, b, c, d) = (upper[i], upper[i + 1], lower[i], lower[i + 1]);
                    let Some(qbb) = r.visible(&[a, b, c, d]) else {
                        continue;
                    };
                    let col = |j, i| dec.vertex_color(data, at(j, i));
                    if qbb[0] == qbb[2] && qbb[1] == qbb[3] {
                        if r.t.is_full(qbb[0], qbb[1]) {
                            continue;
                        }
                        r.tri_in([b, d, c], qbb, || [col(j, i + 1), col(j + 1, i + 1), col(j + 1, i)]);
                        r.tri_in([a, b, c], qbb, || [col(j, i), col(j, i + 1), col(j + 1, i)]);
                    } else {
                        r.tri([b, d, c], || [col(j, i + 1), col(j + 1, i + 1), col(j + 1, i)]);
                        r.tri([a, b, c], || [col(j, i), col(j, i + 1), col(j + 1, i)]);
                    }
                }
                std::mem::swap(&mut lower, &mut upper);
            }
        });
        if !more {
            return;
        }
        // The last row starts the next batch.
        let keep = buf.len() - unit_bytes;
        buf.drain(..keep);
        done = unit - 1;
    }
}

/// Follows edge flags: which vertices make the next triangle.
#[derive(Clone, Copy)]
struct Strip {
    i: usize,
    prev: Option<[u32; 3]>,
}

impl Strip {
    #[inline(always)]
    fn next(&mut self, flag: impl Fn(usize) -> u64, n: usize) -> Option<[u32; 3]> {
        if self.i >= n {
            return None;
        }
        let v = self.i as u32;
        let t = match (flag(self.i), self.prev) {
            (1, Some([_, b, c])) => [b, c, v],
            (2, Some([a, _, c])) => [a, c, v],
            _ => {
                if self.i + 2 >= n {
                    return None;
                }
                self.i += 2;
                [v, v + 1, v + 2]
            }
        };
        self.i += 1;
        self.prev = Some(t);
        Some(t)
    }
}

/// Type 4: byte-aligned vertices linked by edge flags.
fn free_form(dec: &Decoder, input: &mut Input, target: &mut Target) {
    let stride = (dec.bf as usize + dec.body_bits()).div_ceil(8);
    let batch = BATCH_BYTES / stride * stride;
    let mut buf: Vec<u8> = Vec::new();
    let mut strip = Strip { i: 0, prev: None };
    loop {
        let more = input.fill(&mut buf, batch);
        if (target.cancel)() {
            return;
        }
        let data = &buf[..];
        let nv = data.len() / stride;
        let flag = |i: usize| bits(data, i * stride * 8, dec.bf) & 3;
        // Walk the flags once to know where each chunk starts.
        let mut starts = Vec::new();
        'scan: loop {
            let s = strip;
            for k in 0..CHUNK {
                if strip.next(flag, nv).is_none() {
                    if k > 0 {
                        starts.push(s);
                    }
                    break 'scan;
                }
            }
            starts.push(s);
        }
        target.batch(starts.len(), |r, c| {
            let mut s = starts[c];
            let mut tris = Vec::with_capacity(CHUNK);
            while tris.len() < CHUNK {
                let Some(t) = s.next(flag, nv) else { break };
                tris.push(t);
            }
            let at = |i: u32| i as usize * stride * 8 + dec.bf as usize;
            for t in tris.iter().rev() {
                r.tri(t.map(|i| dec.vertex(data, at(i))), || t.map(|i| dec.vertex_color(data, at(i))));
            }
        });
        if !more {
            return;
        }
        // Carry the previous triangle and any unfinished one over.
        let mut next = Vec::new();
        if let Some(p) = &mut strip.prev {
            for (k, v) in p.iter_mut().enumerate() {
                next.extend_from_slice(&data[*v as usize * stride..(*v as usize + 1) * stride]);
                *v = k as u32;
            }
        }
        let start = next.len() / stride;
        next.extend_from_slice(&data[strip.i * stride..]);
        strip.i = start;
        buf.clear();
        buf.extend_from_slice(&next);
    }
}

/// Types 6 and 7: Coons and tensor-product patches.
fn patches(dec: &Decoder, tensor: bool, input: &mut Input, target: &mut Target) {
    let npts = if tensor { 16 } else { 12 };
    let size = |flag: u64| -> (usize, usize, usize) {
        let (np, nc) = if flag == 0 { (npts, 4) } else { (npts - 4, 2) };
        (np, nc, (dec.bf as usize + np * 2 * dec.bc as usize + nc * dec.ncomp * dec.bk as usize).div_ceil(8))
    };
    let largest = size(0).2;
    let mut buf: Vec<u8> = Vec::new();
    let mut pos = 0;
    let mut more = true;
    let mut prev: Option<Patch> = None;
    let mut list: Vec<Patch> = Vec::new();
    loop {
        if (target.cancel)() {
            return;
        }
        list.clear();
        while list.len() < 32 << 10 {
            if buf.len() - pos < largest && more {
                buf.drain(..pos);
                pos = 0;
                more = input.fill(&mut buf, (256 << 10).max(largest));
            }
            if pos >= buf.len() {
                break;
            }
            let flag = bits(&buf, pos * 8, dec.bf) & 3;
            let (np, nc, bytes) = size(flag);
            if pos + bytes > buf.len() {
                pos = buf.len();
                break;
            }
            let mut p = pos * 8 + dec.bf as usize;
            let mut pts = [(0.0, 0.0); 16];
            for q in pts.iter_mut().take(np) {
                *q = dec.point(&buf, p);
                p += 2 * dec.bc as usize;
            }
            let mut cols = [[0f32; 4]; 4];
            for c in cols.iter_mut().take(nc) {
                *c = dec.color(&buf, p);
                p += dec.ncomp * dec.bk as usize;
            }
            pos += bytes;
            if let Some(patch) = build_patch(flag, &pts[..np], &cols[..nc], prev.as_ref(), tensor) {
                prev = Some(Patch { ..patch });
                list.push(patch);
            }
        }
        if list.is_empty() {
            return;
        }
        let per = 64;
        target.batch(list.len().div_ceil(per), |r, c| {
            for p in list[c * per..((c + 1) * per).min(list.len())].iter().rev() {
                r.patch(p);
            }
        });
    }
}

/// Boundary points in stream order -> tensor grid positions (row, column).
const POS: [(usize, usize); 12] = [(0, 0), (0, 1), (0, 2), (0, 3), (1, 3), (2, 3), (3, 3), (3, 2), (3, 1), (3, 0), (2, 0), (1, 0)];

/// Assemble a patch's 16 control points (tensor layout p[i*4+j]) and 4 colors.
fn build_patch(flag: u64, pts: &[(f64, f64)], cols: &[[f32; 4]], prev: Option<&Patch>, tensor: bool) -> Option<Patch> {
    // The boundary (and interior) points in stream order.
    let mut all = [(0.0, 0.0); 16];
    let mut c = [[0f32; 4]; 4];
    if flag == 0 {
        all[..pts.len()].copy_from_slice(pts);
        c.copy_from_slice(cols);
    } else {
        // Share the edge of the previous patch that starts at corner `flag`.
        let pp = prev?;
        let f = flag as usize;
        for (k, a) in all.iter_mut().enumerate().take(4) {
            let (i, j) = POS[(3 * f + k) % 12];
            *a = pp.p[i * 4 + j];
        }
        all[4..4 + pts.len()].copy_from_slice(pts);
        c = [pp.c[f], pp.c[(f + 1) % 4], cols[0], cols[1]];
    }
    let mut p = [(0.0, 0.0); 16];
    for (k, &(i, j)) in POS.iter().enumerate() {
        p[i * 4 + j] = all[k];
    }
    if tensor {
        // Interior points: (1,1) (1,2) (2,2) (2,1)
        p[5] = all[12];
        p[6] = all[13];
        p[10] = all[14];
        p[9] = all[15];
    } else {
        // Coons: derived interior points.
        let q = p;
        let interior = |i: usize, j: usize| -> (f64, f64) {
            let (ii, jj) = (if i == 1 { 0 } else { 3 }, if j == 1 { 0 } else { 3 });
            let (ni, nj) = (3 - ii, 3 - jj);
            let t = [(ii, jj, -4.0), (ii, j, 6.0), (i, jj, 6.0), (ii, nj, -2.0), (ni, jj, -2.0), (ni, j, 3.0), (i, nj, 3.0), (ni, nj, -1.0)];
            let s = t.iter().fold((0.0, 0.0), |s, &(a, b, k)| (s.0 + q[a * 4 + b].0 * k, s.1 + q[a * 4 + b].1 * k));
            (s.0 / 9.0, s.1 / 9.0)
        };
        for (i, j) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
            p[i * 4 + j] = interior(i, j);
        }
    }
    Some(Patch { p, c })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fan of triangles of every size takes each sample exactly once,
    /// center and edges outside the target included.
    #[test]
    fn fans_fill_every_sample_once() {
        let colors = Colors::Direct;
        let (w, h) = (90, 70);
        let full = vec![0u64; 3 * h];
        for (cx, cy, rad, n) in [(17.3, 21.7, 300.0, 37), (-40.0, 10.0, 500.0, 11), (95.0, -30.0, 9000.0, 400), (45.0, 35.0, 70.0, 5000)] {
            let ring: Vec<P> = (0..n)
                .map(|i| (i as f64 / n as f64 * std::f64::consts::TAU).sin_cos())
                .map(|(s, c)| snap(cx + rad * c, cy + rad * s))
                .collect();
            let mut hits = vec![0u32; w * h];
            let mut sum_tiles = Tiles::new(w, h);
            let mut sum = Raster { w, h, t: &mut sum_tiles, colors: &colors, full: &full, words: 3 };
            for i in 0..n {
                let mut rt = Tiles::new(w, h);
                let mut r = Raster { w, h, t: &mut rt, colors: &colors, full: &full, words: 3 };
                let t = [snap(cx, cy), ring[i], ring[(i + 1) % n]];
                r.tri(t, || [[200.0; 4]; 3]);
                sum.tri(t, || [[200.0; 4]; 3]);
                for (k, &id) in r.t.index.iter().enumerate() {
                    if id != NONE {
                        for (j, p) in r.t.px[id as usize * TILE_PX..][..TILE_PX].iter().enumerate() {
                            let (x, y) = (k % r.t.tw * TILE + j % TILE, k / r.t.tw * TILE + j / TILE);
                            if x < w && y < h {
                                hits[y * w + x] += p[3].count_ones();
                            }
                        }
                    }
                }
            }
            assert!(hits.iter().all(|&n| n == 16), "{cx} {cy}");
            for y in 0..h {
                for x in 0..w {
                    let i = sum.t.at(x, y);
                    assert_eq!(sum.t.px[i], [51200, 51200, 51200, 0xFFFF]);
                }
            }
        }
    }

    #[test]
    fn front_shows_through_open_samples() {
        let mut d = [10, 20, 30, 0x00FF];
        behind(&mut d, &[1600, 1600, 1600, 0xFFFF]);
        assert_eq!(d, [810, 820, 830, 0xFFFF]);
    }
}
