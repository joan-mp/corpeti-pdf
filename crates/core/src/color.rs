//! Color spaces, reduced to what the rasterizer needs: conversion to sRGB.

use crate::simd::F16;
use crate::document::Document;
use crate::function::Function;
use crate::icc::{self, Icc};
use crate::object::{Dict, Object};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum ColorSpace {
    Gray,
    Rgb,
    Cmyk,
    Lab { range: [f64; 4] },
    /// Defined by a profile or by CIE coordinates.
    Cie(Arc<Icc>),
    Indexed { base: Arc<ColorSpace>, hival: usize, lookup: Arc<[u8]> },
    Separation { alt: Arc<ColorSpace>, func: Option<Arc<Function>>, none: bool, all: bool },
    DeviceN { n: usize, alt: Arc<ColorSpace>, func: Option<Arc<Function>> },
    Pattern { under: Option<Arc<ColorSpace>> },
}

impl ColorSpace {
    pub fn n_comps(&self) -> usize {
        match self {
            ColorSpace::Gray => 1,
            ColorSpace::Rgb => 3,
            ColorSpace::Cmyk => 4,
            ColorSpace::Lab { .. } => 3,
            ColorSpace::Cie(c) => c.n,
            ColorSpace::Indexed { .. } => 1,
            ColorSpace::Separation { .. } => 1,
            ColorSpace::DeviceN { n, .. } => *n,
            ColorSpace::Pattern { under } => under.as_ref().map(|u| u.n_comps()).unwrap_or(0),
        }
    }

    pub fn initial_color(&self) -> Vec<f64> {
        match self {
            ColorSpace::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
            ColorSpace::Cie(c) if c.n == 4 => vec![0.0, 0.0, 0.0, 1.0],
            ColorSpace::Lab { range, .. } => vec![0.0, 0.0f64.clamp(range[0], range[1]), 0.0f64.clamp(range[2], range[3])],
            ColorSpace::Separation { .. } | ColorSpace::DeviceN { .. } => vec![1.0; self.n_comps()],
            _ => vec![0.0; self.n_comps()],
        }
    }

    /// Default /Decode ranges for image samples with `bpc` bits.
    pub fn default_decode(&self, bpc: u32) -> Vec<(f64, f64)> {
        match self {
            ColorSpace::Indexed { .. } => vec![(0.0, ((1u64 << bpc) - 1) as f64)],
            ColorSpace::Lab { range, .. } => vec![(0.0, 100.0), (range[0], range[1]), (range[2], range[3])],
            _ => vec![(0.0, 1.0); self.n_comps()],
        }
    }

    pub fn is_separation_none(&self) -> bool {
        matches!(self, ColorSpace::Separation { none: true, .. })
    }

    /// Convert to sRGB in 0..1.
    pub fn to_rgb(&self, c: &[f64]) -> [f64; 3] {
        let g = |i: usize| c.get(i).copied().unwrap_or(0.0);
        match self {
            ColorSpace::Gray => {
                let v = g(0).clamp(0.0, 1.0);
                [v, v, v]
            }
            ColorSpace::Rgb => [g(0).clamp(0.0, 1.0), g(1).clamp(0.0, 1.0), g(2).clamp(0.0, 1.0)],
            ColorSpace::Cmyk => cmyk_to_rgb(g(0), g(1), g(2), g(3)),
            ColorSpace::Lab { range } => icc::lab_to_rgb(g(0), g(1).clamp(range[0], range[1]), g(2).clamp(range[2], range[3])),
            ColorSpace::Cie(p) => p.to_rgb(c),
            ColorSpace::Indexed { base, hival, lookup } => {
                let i = (g(0).round().max(0.0) as usize).min(*hival);
                let n = base.n_comps();
                let mut comps = [0f64; 8];
                for k in 0..n.min(8) {
                    let b = lookup.get(i * n + k).copied().unwrap_or(0) as f64 / 255.0;
                    comps[k] = match &**base {
                        ColorSpace::Lab { range, .. } => match k {
                            0 => b * 100.0,
                            1 => range[0] + b * (range[1] - range[0]),
                            _ => range[2] + b * (range[3] - range[2]),
                        },
                        _ => b,
                    };
                }
                base.to_rgb(&comps[..n])
            }
            ColorSpace::Separation { alt, func, all, .. } => {
                if *all {
                    let v = 1.0 - g(0).clamp(0.0, 1.0);
                    return [v, v, v];
                }
                match func {
                    Some(f) => {
                        let mut out = [0f64; 32];
                        let n = alt.n_comps().min(32);
                        f.eval(&[g(0)], &mut out[..n]);
                        alt.to_rgb(&out[..n])
                    }
                    None => {
                        let v = 1.0 - g(0).clamp(0.0, 1.0);
                        [v, v, v]
                    }
                }
            }
            ColorSpace::DeviceN { n, alt, func } => match func {
                Some(f) => {
                    let mut out = [0f64; 32];
                    let m = alt.n_comps().min(32);
                    f.eval(&c[..(*n).min(c.len())], &mut out[..m]);
                    alt.to_rgb(&out[..m])
                }
                None => [0.0; 3],
            },
            ColorSpace::Pattern { .. } => [0.0; 3],
        }
    }

    /// Parse a color space object (name, array, or reference) using `resources`
    /// for named lookups.
    pub fn parse(doc: &Document, obj: &Object, resources: Option<&Dict>) -> Option<ColorSpace> {
        Self::parse_depth(doc, obj, resources, 0)
    }

    fn parse_depth(doc: &Document, obj: &Object, resources: Option<&Dict>, depth: u32) -> Option<ColorSpace> {
        if depth > 8 {
            return None;
        }
        let obj = doc.resolve(obj);
        match &obj {
            Object::Name(n) => {
                let device = match n.as_bytes() {
                    b"DeviceGray" => return Some(ColorSpace::Gray),
                    b"DeviceRGB" => return Some(ColorSpace::Rgb),
                    b"DeviceCMYK" => return Some(ColorSpace::Cmyk),
                    b"Pattern" => return Some(ColorSpace::Pattern { under: None }),
                    b"G" | b"CalGray" => Some(ColorSpace::Gray),
                    b"RGB" | b"CalRGB" => Some(ColorSpace::Rgb),
                    b"CMYK" | b"CalCMYK" => Some(ColorSpace::Cmyk),
                    _ => None,
                };
                // Any other name is the page's to define.
                let named = || {
                    let cs = doc.resolve(resources?.get("ColorSpace")?);
                    let v = cs.as_dict()?.get(std::str::from_utf8(n.as_bytes()).ok()?)?.clone();
                    Self::parse_depth(doc, &v, resources, depth + 1)
                };
                named().or(device)
            }
            Object::Array(a) => {
                let fam = a.first().and_then(|o| o.as_name())?;
                match fam {
                    b"DeviceGray" | b"G" => Some(ColorSpace::Gray),
                    b"DeviceRGB" | b"RGB" => Some(ColorSpace::Rgb),
                    b"DeviceCMYK" | b"CMYK" => Some(ColorSpace::Cmyk),
                    b"CalGray" | b"CalRGB" => {
                        let d = doc.resolve(a.get(1).unwrap_or(&Object::Null));
                        let nums = |k: &str| d.as_dict().and_then(|d| d.get(k)).and_then(|o| doc.resolve(o).f64_array());
                        let arr = |k: &str| nums(k).and_then(|v| <[f64; 3]>::try_from(v).ok());
                        let white = arr("WhitePoint").filter(|w| w[0] > 0.0 && w[1] > 0.0 && w[2] > 0.0).unwrap_or([0.9505, 1.0, 1.089]);
                        let gray = fam == b"CalGray";
                        let icc = if gray {
                            let g = d.as_dict().and_then(|d| d.get("Gamma")).and_then(|o| doc.resolve(o).as_f64()).unwrap_or(1.0);
                            Icc::cal_gray(g.max(0.01))
                        } else {
                            let m = nums("Matrix").and_then(|v| v.try_into().ok()).unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
                            Icc::cal_rgb(white, arr("Gamma").unwrap_or([1.0; 3]).map(|g| g.max(0.01)), m)
                        };
                        Some(if icc.is_srgb() { [ColorSpace::Rgb, ColorSpace::Gray][gray as usize].clone() } else { ColorSpace::Cie(Arc::new(icc)) })
                    }
                    b"Lab" => {
                        let d = a.get(1).map(|o| doc.resolve(o));
                        let range = d.as_ref().and_then(|o| o.as_dict()?.get("Range")).and_then(|o| doc.resolve(o).f64_array()).and_then(|v| v.try_into().ok());
                        Some(ColorSpace::Lab { range: range.unwrap_or([-100.0, 100.0, -100.0, 100.0]) })
                    }
                    b"ICCBased" => {
                        let s = a.get(1).map(|o| doc.resolve(o))?;
                        let d = s.as_dict()?;
                        let alt = || Self::parse_depth(doc, d.get("Alternate")?, resources, depth + 1).filter(|c| !matches!(c, ColorSpace::Pattern { .. }));
                        let n = d.get("N").and_then(|o| doc.resolve(o).as_i64());
                        let n = n.filter(|n| matches!(n, 1 | 3 | 4)).map(|n| n as usize).or_else(|| Some(alt()?.n_comps())).unwrap_or(3);
                        let load = || Icc::parse(&doc.decode_stream(s.as_stream()?).ok()?, n).map(Arc::new);
                        let icc = match a[1].as_ref() {
                            Some(r) => {
                                let hit = doc.profiles.lock().get(&r).cloned();
                                hit.unwrap_or_else(|| {
                                    let p = load();
                                    doc.profiles.lock().insert(r, p.clone());
                                    p
                                })
                            }
                            None => load(),
                        };
                        let plain = || match n {
                            1 => ColorSpace::Gray,
                            4 => ColorSpace::Cmyk,
                            _ => ColorSpace::Rgb,
                        };
                        Some(match icc {
                            Some(p) if p.n == n && !p.is_srgb() => ColorSpace::Cie(p),
                            Some(_) => plain(),
                            None => alt().filter(|c| c.n_comps() == n).unwrap_or_else(plain),
                        })
                    }
                    b"Indexed" | b"I" => {
                        let base = Self::parse_depth(doc, a.get(1)?, resources, depth + 1)?;
                        let hival = doc.resolve(a.get(2)?).as_i64()?.clamp(0, 255) as usize;
                        let lk = doc.resolve(a.get(3)?);
                        let lookup: Vec<u8> = match &lk {
                            Object::String(s) => s.as_bytes().to_vec(),
                            Object::Stream(s) => doc.decode_stream(s).ok()?,
                            _ => return None,
                        };
                        Some(ColorSpace::Indexed { base: Arc::new(base), hival, lookup: Arc::from(lookup) })
                    }
                    b"Separation" => {
                        let name = a.get(1).and_then(|o| o.as_name()).unwrap_or(b"");
                        let alt = Self::parse_depth(doc, a.get(2)?, resources, depth + 1).unwrap_or(ColorSpace::Gray);
                        let func = a.get(3).and_then(|f| Function::parse(doc, f)).map(Arc::new);
                        Some(ColorSpace::Separation { alt: Arc::new(alt), func, none: name == b"None", all: name == b"All" })
                    }
                    b"DeviceN" => {
                        let names = doc.resolve(a.get(1)?);
                        let n = names.as_array().map(|x| x.len()).unwrap_or(1).max(1);
                        let alt = Self::parse_depth(doc, a.get(2)?, resources, depth + 1).unwrap_or(ColorSpace::Gray);
                        let func = a.get(3).and_then(|f| Function::parse(doc, f)).map(Arc::new);
                        Some(ColorSpace::DeviceN { n, alt: Arc::new(alt), func })
                    }
                    b"Pattern" => {
                        let under = a.get(1).and_then(|u| Self::parse_depth(doc, u, resources, depth + 1)).map(Arc::new);
                        Some(ColorSpace::Pattern { under })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// sRGB of every mix of full inks on coated paper (bit 3: C, 2: M, 1: Y, 0: K).
const INKS: [[f32; 3]; 16] = [
    [1.0, 1.0, 1.0],
    [0.1373, 0.1216, 0.1255],
    [1.0, 0.9490, 0.0],
    [0.1098, 0.1020, 0.0],
    [0.9255, 0.0, 0.5490],
    [0.1412, 0.0, 0.0],
    [0.9294, 0.1098, 0.1412],
    [0.1333, 0.0, 0.0],
    [0.0, 0.6784, 0.9373],
    [0.0, 0.0588, 0.1412],
    [0.0, 0.6510, 0.3137],
    [0.0, 0.0745, 0.0],
    [0.1804, 0.1922, 0.5725],
    [0.0, 0.0, 0.0078],
    [0.2118, 0.2119, 0.2235],
    [0.0, 0.0, 0.0],
];

/// CMYK to sRGB: partial inks cover paper at random, so each mix shows in
/// proportion to the chance of it (Neugebauer).
#[inline(always)]
pub fn mix_inks(c: f32, m: f32, y: f32, k: f32) -> [f32; 3] {
    let mut o = [0f32; 3];
    let pair = |v: f32| [1.0 - v, v];
    let (c, m, y, k) = (pair(c), pair(m), pair(y), pair(k));
    for i in 0..16 {
        let w = c[i >> 3] * m[i >> 2 & 1] * y[i >> 1 & 1] * k[i & 1];
        o[0] += w * INKS[i][0];
        o[1] += w * INKS[i][1];
        o[2] += w * INKS[i][2];
    }
    o
}

/// The same for sixteen colors: one ink after the other.
#[inline(always)]
pub fn mix_inks_16(c: F16, m: F16, y: F16, k: F16) -> [F16; 3] {
    std::array::from_fn(|ch| {
        let ink = |i: usize| F16::splat(INKS[i][ch]);
        let part = |t: F16, a: F16, b: F16| t.mul_add(b - a, a);
        let by: [F16; 8] = std::array::from_fn(|i| k.mul_add(F16::splat(INKS[i * 2 + 1][ch] - INKS[i * 2][ch]), ink(i * 2)));
        let by: [F16; 4] = std::array::from_fn(|i| part(y, by[i * 2], by[i * 2 + 1]));
        part(c, part(m, by[0], by[1]), part(m, by[2], by[3]))
    })
}

/// A row of 8-bit CMYK pixels, with all bits first xored with `flip`.
pub fn cmyk_row(src: &[[u8; 4]], flip: u8, out: &mut [[u8; 4]]) {
    let flip = u32::from_ne_bytes([flip; 4]);
    for (s, o) in src.chunks(16).zip(out.chunks_mut(16)) {
        let mut v = [0u32; 16];
        v.iter_mut().zip(s).for_each(|(v, s)| *v = u32::from_le_bytes(*s) ^ flip);
        let ink = |shift: u32| {
            let mut t = [0f32; 16];
            for i in 0..16 {
                t[i] = (v[i] >> shift & 255) as i32 as f32;
            }
            F16::load(&t) * F16::splat(1.0 / 255.0)
        };
        let rgb = mix_inks_16(ink(0), ink(8), ink(16), ink(24)).map(|v| v.mul_add(F16::splat(255.0), F16::splat(0.5)).to_array());
        let mut t = [0u32; 16];
        for i in 0..16 {
            // SAFETY: mixes of 0..=1 times 255 and a half are far from the
            // ends of an i32.
            let to = |v: f32| unsafe { v.to_int_unchecked::<i32>() as u32 };
            t[i] = to(rgb[0][i]) | to(rgb[1][i]) << 8 | to(rgb[2][i]) << 16 | 0xff000000;
        }
        o.iter_mut().zip(t).for_each(|(o, t)| *o = t.to_le_bytes());
    }
}

pub fn cmyk_to_rgb(c: f64, m: f64, y: f64, k: f64) -> [f64; 3] {
    let f = |v: f64| v.clamp(0.0, 1.0) as f32;
    mix_inks(f(c), f(m), f(y), f(k)).map(|v| v.min(1.0) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_of_cmyk_are_like_single_colors() {
        let src: Vec<[u8; 4]> = (0..5000u32).map(|i| (i.wrapping_mul(2654435761) ^ i << 7).to_le_bytes()).collect();
        for flip in [0, 255] {
            let mut out = vec![[0; 4]; src.len()];
            cmyk_row(&src, flip, &mut out);
            for (s, o) in src.iter().zip(&out) {
                let v = s.map(|v| (v ^ flip) as f64 / 255.0);
                let w = cmyk_to_rgb(v[0], v[1], v[2], v[3]);
                assert!((0..3).all(|c| (w[c] * 255.0 - o[c] as f64).abs() < 0.51) && o[3] == 255, "{s:?} {o:?} {w:?}");
            }
        }
    }
}
