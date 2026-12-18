//! Color spaces, reduced to what the rasterizer needs: conversion to sRGB.

use crate::document::Document;
use crate::function::Function;
use crate::object::{Dict, Object};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum ColorSpace {
    Gray,
    Rgb,
    Cmyk,
    Lab { wp: [f64; 3], range: [f64; 4] },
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
            ColorSpace::Indexed { .. } => 1,
            ColorSpace::Separation { .. } => 1,
            ColorSpace::DeviceN { n, .. } => *n,
            ColorSpace::Pattern { under } => under.as_ref().map(|u| u.n_comps()).unwrap_or(0),
        }
    }

    pub fn initial_color(&self) -> Vec<f64> {
        match self {
            ColorSpace::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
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
            ColorSpace::Lab { wp, range } => lab_to_rgb(g(0), g(1).clamp(range[0], range[1]), g(2).clamp(range[2], range[3]), wp),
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
                        let mut out = [0f64; 8];
                        let n = alt.n_comps().min(8);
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
                    let mut out = [0f64; 8];
                    let m = alt.n_comps().min(8);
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
            Object::Name(n) => match n.as_bytes() {
                b"DeviceGray" | b"G" | b"CalGray" => Some(ColorSpace::Gray),
                b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(ColorSpace::Rgb),
                b"DeviceCMYK" | b"CMYK" => Some(ColorSpace::Cmyk),
                b"Pattern" => Some(ColorSpace::Pattern { under: None }),
                b"Indexed" | b"I" => None,
                other => {
                    // Named resource.
                    let res = resources?;
                    let cs = res.get("ColorSpace").map(|o| doc.resolve(o))?;
                    let cs = cs.as_dict()?;
                    let key = std::str::from_utf8(other).ok()?;
                    let v = cs.get(key)?.clone();
                    Self::parse_depth(doc, &v, resources, depth + 1)
                }
            },
            Object::Array(a) => {
                let fam = a.first().and_then(|o| o.as_name())?;
                match fam {
                    b"DeviceGray" | b"G" | b"CalGray" => Some(ColorSpace::Gray),
                    b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(ColorSpace::Rgb),
                    b"DeviceCMYK" | b"CMYK" => Some(ColorSpace::Cmyk),
                    b"Lab" => {
                        let d = a.get(1).map(|o| doc.resolve(o));
                        let d = d.as_ref().and_then(|o| o.as_dict());
                        let wp = d.and_then(|d| d.get("WhitePoint")).and_then(|o| o.f64_array()).unwrap_or(vec![0.9505, 1.0, 1.089]);
                        let range = d.and_then(|d| d.get("Range")).and_then(|o| o.f64_array()).unwrap_or(vec![-100.0, 100.0, -100.0, 100.0]);
                        Some(ColorSpace::Lab {
                            wp: [wp[0], wp.get(1).copied().unwrap_or(1.0), wp.get(2).copied().unwrap_or(1.089)],
                            range: [range[0], range[1], range[2], range[3]],
                        })
                    }
                    b"ICCBased" => {
                        let s = a.get(1).map(|o| doc.resolve(o))?;
                        let d = s.as_dict()?;
                        if let Some(alt) = d.get("Alternate") {
                            if let Some(cs) = Self::parse_depth(doc, alt, resources, depth + 1) {
                                return Some(cs);
                            }
                        }
                        match d.get("N").and_then(|o| doc.resolve(o).as_i64()).unwrap_or(3) {
                            1 => Some(ColorSpace::Gray),
                            4 => Some(ColorSpace::Cmyk),
                            _ => Some(ColorSpace::Rgb),
                        }
                    }
                    b"Indexed" | b"I" => {
                        let base = Self::parse_depth(doc, a.get(1)?, resources, depth + 1)?;
                        let hival = doc.resolve(a.get(2)?).as_i64()?.clamp(0, 255) as usize;
                        let lk = doc.resolve(a.get(3)?);
                        let lookup: Vec<u8> = match &lk {
                            Object::String(s) => s.to_vec(),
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

/// CMYK to sRGB. A cheap but reasonable approximation of a SWOP-ish conversion.
pub fn cmyk_to_rgb(c: f64, m: f64, y: f64, k: f64) -> [f64; 3] {
    let (c, m, y, k) = (c.clamp(0.0, 1.0), m.clamp(0.0, 1.0), y.clamp(0.0, 1.0), k.clamp(0.0, 1.0));
    [(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]
}

fn lab_to_rgb(l: f64, a: f64, b: f64, wp: &[f64; 3]) -> [f64; 3] {
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let g = |t: f64| if t > 6.0 / 29.0 { t * t * t } else { 108.0 / 841.0 * (t - 4.0 / 29.0) };
    let (x, y, z) = (wp[0] * g(fx), wp[1] * g(fy), wp[2] * g(fz));
    let r = 3.2406 * x - 1.5372 * y - 0.4986 * z;
    let gg = -0.9689 * x + 1.8758 * y + 0.0415 * z;
    let bb = 0.0557 * x - 0.2040 * y + 1.0570 * z;
    let gamma = |v: f64| {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    [gamma(r), gamma(gg), gamma(bb)]
}
