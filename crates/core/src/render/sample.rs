//! Reads an image through a matrix, for as many pixels as are drawn.

use super::canvas::IRect;
use super::later::{Due, Soon};
use super::fill::{mix_colors, Cov, Ink};
use crate::geom::Matrix;
use crate::simd::{gather_sample, stretch};
use std::sync::Arc;

/// Premultiplied RGBA, wherever it is kept.
pub trait Texels: Send + Sync {
    fn rgba(&self) -> &[u8];
    /// Memory that it takes.
    fn bytes(&self) -> usize {
        self.rgba().len()
    }
    /// What it has to wait for.
    fn due(&self) -> Option<Arc<dyn Due>> {
        None
    }
}

/// A picture that is being drawn.
pub struct Coming {
    /// And whether all of it was: not if the page was given up.
    pub soon: Arc<Soon<(Drawn, bool)>>,
    pub part: IRect,
    pub size: (u32, u32),
    /// What may give it up.
    pub cancel: super::Cancel,
}

impl Coming {
    /// All that it was drawn on.
    pub fn memory(&self) -> usize {
        self.size.0 as usize * self.size.1 as usize * 4
    }
}

impl Texels for Coming {
    fn rgba(&self) -> &[u8] {
        self.soon.get().unwrap().0.rgba()
    }
    fn bytes(&self) -> usize {
        self.part.w as usize * self.part.h as usize * 4
    }
    fn due(&self) -> Option<Arc<dyn Due>> {
        Some(self.soon.clone())
    }
}

/// A picture that was drawn, empty outside of `part`.
pub struct Drawn {
    pub pix: tiny_skia::Pixmap,
    pub part: IRect,
}

impl Drop for Drawn {
    fn drop(&mut self) {
        if let Some(one) = tiny_skia::Pixmap::new(1, 1) {
            super::pool::give(std::mem::replace(&mut self.pix, one), self.part);
        }
    }
}

impl Texels for Drawn {
    fn rgba(&self) -> &[u8] {
        self.pix.data()
    }
}

impl Texels for Vec<u8> {
    fn rgba(&self) -> &[u8] {
        self
    }
}

/// Premultiplied RGBA buffer produced asynchronously on a background worker.
pub struct AsyncRgba {
    pub soon: Arc<Soon<Vec<u8>>>,
    pub bytes: usize,
}

impl Texels for AsyncRgba {
    fn rgba(&self) -> &[u8] {
        self.soon.get().unwrap()
    }
    fn bytes(&self) -> usize {
        self.bytes
    }
    fn due(&self) -> Option<Arc<dyn Due>> {
        Some(self.soon.clone())
    }
}

impl Texels for crate::image::DecodedImage {
    fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}

/// An image to paint with.
#[derive(Clone)]
pub struct Image {
    pub px: Arc<dyn Texels>,
    pub size: (u32, u32),
    /// From pixels of the layer to those of the image.
    pub to_image: Matrix,
    /// Between its pixels, mix them.
    pub smooth: bool,
    pub alpha: u8,
    /// For those that only have an alpha, their color.
    pub tint: Option<[u8; 3]>,
}

/// Where an image goes that may not be decoded yet.
#[derive(Clone)]
pub struct Place {
    /// From pixels of the layer to the unit square.
    pub to_unit: Matrix,
    /// Pixels of the layer along the sides of the unit square.
    pub sides: (f64, f64),
    pub alpha: u8,
    pub tint: Option<[u8; 3]>,
}

impl Place {
    pub fn image(&self, i: &Arc<crate::image::DecodedImage>) -> Image {
        // Image space: unit square, first row at the top.
        let [u0, v0, u1, v1] = i.part;
        let (pw, ph) = ((u1 - u0) / i.width as f64, (v1 - v0) / i.height as f64);
        let to_image = self.to_unit.then(&Matrix::new(1.0 / pw, 0.0, 0.0, -1.0 / ph, -u0 / pw, (1.0 - v0) / ph));
        // Much enlarged samples show as the squares they are.
        let blocky = !i.interpolate && self.sides.0 * pw >= 4.0 && self.sides.1 * ph >= 4.0;
        Image { px: i.clone(), size: (i.width, i.height), to_image, smooth: !blocky, alpha: self.alpha, tint: self.tint.filter(|_| i.stencil) }
    }
}

/// An image from some pixel of the layer on.
#[derive(Clone, Copy)]
pub struct Samples<'a> {
    image: &'a Image,
    px: &'a [[u8; 4]],
    x: usize,
    y: usize,
}

const N: usize = 16;
/// Bits of fractions.
const F: u32 = 16;

impl<'a> Samples<'a> {
    pub fn new(image: &'a Image, x: usize, y: usize) -> Samples<'a> {
        let px = image.px.rgba().as_chunks().0;
        assert!(px.len() >= image.size.0 as usize * image.size.1 as usize && !px.is_empty());
        Samples { image, px, x, y }
    }

    /// Sixteen pixels, `at` further on.
    #[inline]
    fn read(&self, at: usize, out: &mut [[u8; 4]; N]) {
        self.texels(at, out);
        if let Some(c) = self.image.tint {
            let mul255 = |k: u8, a: u32| {
                let v = k as u32 * a + 1;
                ((v + (v >> 8)) >> 8) as u8
            };
            for p in out {
                let a = p[3] as u32;
                *p = [mul255(c[0], a), mul255(c[1], a), mul255(c[2], a), p[3]];
            }
        }
    }

    /// Single pixel at `at` further on (avoids computing 16 pixels and discarding 15).
    #[inline]
    fn read_one(&self, at: usize) -> [u8; 4] {
        let m = &self.image.to_image;
        let (w, h) = (self.image.size.0 as i32, self.image.size.1 as i32);
        let half = if self.image.smooth { 0.5 } else { 0.0 };
        let (u, v) = m.apply((self.x + at) as f64 + 0.5, self.y as f64 + 0.5);
        let (u, v) = ((u - half).clamp(-1e9, 1e9), (v - half).clamp(-1e9, 1e9));
        let (x, y) = (u.floor() as i32, v.floor() as i32);
        let texel = |x: i32, y: i32| unsafe {
            let i = y.clamp(0, h - 1) as usize * w as usize + x.clamp(0, w - 1) as usize;
            u32::from_le_bytes(*self.px.get_unchecked(i))
        };
        let mut p = if !self.image.smooth {
            texel(x, y).to_le_bytes()
        } else {
            let fx = ((u - u.floor()) * 256.0) as u32;
            let fy = ((v - v.floor()) * 256.0) as u32;
            let a = between(texel(x, y), texel(x.saturating_add(1), y), fx);
            let b = between(texel(x, y.saturating_add(1)), texel(x.saturating_add(1), y.saturating_add(1)), fx);
            between(a, b, fy).to_le_bytes()
        };
        if let Some(c) = self.image.tint {
            let mul255 = |k: u8, a: u32| {
                let v = k as u32 * a + 1;
                ((v + (v >> 8)) >> 8) as u8
            };
            let a = p[3] as u32;
            p = [mul255(c[0], a), mul255(c[1], a), mul255(c[2], a), p[3]];
        }
        p
    }

    #[inline]
    fn texels(&self, at: usize, out: &mut [[u8; 4]; N]) {
        let m = &self.image.to_image;
        let (w, h) = (self.image.size.0 as i32, self.image.size.1 as i32);
        let (x, y) = ((self.x + at) as f64 + 0.5, self.y as f64 + 0.5);
        let half = if self.image.smooth { 0.5 } else { 0.0 };
        let (u, v) = m.apply(x, y);
        // Neighbors come from next to each other, unless it is turned or made
        // much smaller.
        let near = |v: f64| v > -1e6 && v < 1e6;
        if m.b == 0.0 && w >= 32 && m.a.abs() < 2.0 && near(u) && near(v) {
            let (x, y) = (fixed(u - half), fixed(v - half));
            let step = (m.a * (1 << F) as f64).round() as i64;
            // The first one that is needed, but none beyond the end.
            let first = (x.min(x + step * (N - 1) as i64) >> F).clamp(0, w as i64 - 32);
            let row = |d: i64| -> &[[u8; 4]; 32] {
                let y = ((y >> F) + d).clamp(0, h as i64 - 1);
                self.px[(y * w as i64 + first) as usize..].first_chunk().unwrap()
            };
            let at = (x - (first << F)).clamp(-(1 << 24), 1 << 24) as i32;
            *out = stretch([row(0), row(1)], at, step as i32, 31, self.image.smooth, (y >> (F - 8) & 255) as u32);
            return;
        }
        if m.a.abs() <= 1000.0 && m.b.abs() <= 1000.0 && (w as i64) * (h as i64) <= i32::MAX as i64 {
            let uf = (u - half).clamp(-1e9, 1e9);
            let vf = (v - half).clamp(-1e9, 1e9);
            let (bx, by) = (uf.floor(), vf.floor());
            let (sx, dx) = (((uf - bx) * (1 << F) as f64) as i32, (m.a * (1 << F) as f64).round() as i32);
            let (sy, dy) = (((vf - by) * (1 << F) as f64) as i32, (m.b * (1 << F) as f64).round() as i32);
            *out = gather_sample(self.px, w, h, bx as i32, sx, dx, by as i32, sy, dy, self.image.smooth);
            return;
        }
        let (xs, fx) = along(u - half, m.a);
        let (ys, fy) = along(v - half, m.b);
        // SAFETY: `x` and `y` are kept within the image, of which `px` has
        // all pixels.
        let texel = |x: i32, y: i32| unsafe {
            let i = y.clamp(0, h - 1) as usize * w as usize + x.clamp(0, w - 1) as usize;
            u32::from_le_bytes(*self.px.get_unchecked(i))
        };
        if !self.image.smooth {
            for i in 0..N {
                out[i] = texel(xs[i], ys[i]).to_le_bytes();
            }
            return;
        }
        let mut t = [[0u32; N]; 4];
        for (k, t) in t.iter_mut().enumerate() {
            let (dx, dy) = (k as i32 & 1, k as i32 >> 1);
            for i in 0..N {
                t[i] = texel(xs[i].saturating_add(dx), ys[i].saturating_add(dy));
            }
        }
        for i in 0..N {
            let a = between(t[0][i], t[1][i], fx[i]);
            let b = between(t[2][i], t[3][i], fx[i]);
            out[i] = between(a, b, fy[i]).to_le_bytes();
        }
    }
}

/// In 1/65536.
#[inline(always)]
fn fixed(v: f64) -> i64 {
    (v * (1 << F) as f64).floor() as i64
}

/// Whole and 1/256 parts of sixteen steps from `from` on.
#[inline(always)]
fn along(from: f64, step: f64) -> ([i32; N], [u32; N]) {
    let (mut whole, mut part) = ([0; N], [0; N]);
    if step.abs() > 1000.0 {
        for i in 0..N {
            let v = (from + step * i as f64).clamp(-1e9, 1e9);
            whole[i] = v.floor() as i32;
            part[i] = ((v - v.floor()) * 256.0) as u32;
        }
        return (whole, part);
    }
    let from = from.clamp(-1e9, 1e9);
    let base = from.floor();
    let (start, step) = (((from - base) * (1 << F) as f64) as i32, (step * (1 << F) as f64).round() as i32);
    let base = base as i32;
    for i in 0..N {
        let v = start + step * i as i32;
        whole[i] = base + (v >> F);
        part[i] = v as u32 >> (F - 8) & 255;
    }
    (whole, part)
}

/// `f` / 256 of the way from a to b.
#[inline(always)]
fn between(a: u32, b: u32, f: u32) -> u32 {
    const M: u32 = 0x00ff00ff;
    let two = |a: u32, b: u32| ((a & M) * (256 - f) + (b & M) * f + 0x00800080) >> 8 & M;
    two(a, b) | two(a >> 8, b >> 8) << 8
}

impl Ink for Samples<'_> {
    fn colors(&self, i: usize) -> [u32; 16] {
        let mut t = [[0; 4]; N];
        self.read(i, &mut t);
        t.map(|p| super::fill::scale(u32::from_le_bytes(p), self.image.alpha as u32))
    }
    fn at(&self, i: usize) -> u32 {
        super::fill::scale(u32::from_le_bytes(self.read_one(i)), self.image.alpha as u32)
    }
    fn opaque(&self) -> bool {
        false
    }
    fn from(&self, i: usize) -> Self {
        Samples { x: self.x + i, ..*self }
    }
    fn blend(&self, dst: &mut [u8], cov: Cov, mask: Option<&[u8]>) {
        mix_colors(dst, cov, mask, self.image.alpha, |at, out| self.read(at, out));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_is_there() {
        // Narrower and wider than what is read at once.
        for (w, h) in [(9u32, 7u32), (32, 7), (47, 7)] {
            reads(w, h);
        }
    }

    fn reads(w: u32, h: u32) {
        let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 5) as u8, (i / w * 30) as u8, (i % w * 2 + i / w) as u8, 255]).collect();
        let want = |x: f64, y: f64, smooth: bool| -> [f64; 4] {
            let t = |x: f64, y: f64, c: usize| px[(y.clamp(0.0, h as f64 - 1.0) as usize * w as usize + x.clamp(0.0, w as f64 - 1.0) as usize) * 4 + c] as f64;
            std::array::from_fn(|c| {
                if !smooth {
                    return t(x.floor(), y.floor(), c);
                }
                let (x, y) = (x - 0.5, y - 0.5);
                let (a, b) = (x.floor(), y.floor());
                let (f, g) = (x - a, y - b);
                (t(a, b, c) * (1.0 - f) + t(a + 1.0, b, c) * f) * (1.0 - g) + (t(a, b + 1.0, c) * (1.0 - f) + t(a + 1.0, b + 1.0, c) * f) * g
            })
        };
        for to_image in [Matrix::IDENTITY, Matrix::new(0.31, 0.1, -0.2, 0.17, -1.3, 2.2), Matrix::new(-1.7, 0.0, 0.0, 0.4, 12.0, -1.0), Matrix::new(-0.9, 0.0, 0.0, 0.4, 40.0, -1.0), Matrix::new(1.04, 0.0, 0.0, 0.9, -3.23, -1.0), Matrix::new(5000.0, 0.0, 0.0, 0.4, -20000.0, -1.0)] {
            for smooth in [false, true] {
                let im = Image { px: Arc::new(px.clone()), size: (w, h), to_image, smooth, alpha: 255, tint: None };
                for y in 0..20 {
                    let mut out = vec![0u8; 45 * 4];
                    Samples::new(&im, 3, y).blend(&mut out, Cov::Run(45, 255), None);
                    for x in 0..45 {
                        let (u, v) = to_image.apply(x as f64 + 3.5, y as f64 + 0.5);
                        let w = want(u, v, smooth);
                        for c in 0..4 {
                            assert!((out[x * 4 + c] as f64 - w[c]).abs() <= 1.2, "{x} {y} {smooth}: {:?} {w:?}", &out[x * 4..x * 4 + 4]);
                        }
                    }
                }
            }
        }
    }
}
