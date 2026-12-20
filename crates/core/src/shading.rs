//! Shadings (types 1-7), rasterized straight into a premultiplied RGBA
//! buffer covering a device rectangle. Meshes live in `mesh.rs`.

use crate::color::ColorSpace;
use crate::document::Document;
use crate::function::Function;
use crate::geom::{Matrix, Rect};
use crate::object::{Dict, Object, Stream};
use rayon::prelude::*;
use std::sync::Arc;

pub struct Shading {
    pub kind: Kind,
    pub cs: ColorSpace,
    pub func: Option<Arc<Function>>,
    pub background: Option<[f64; 3]>,
    pub bbox: Option<Rect>,
}

pub enum Kind {
    Function { domain: [f64; 4], matrix: Matrix },
    Axial { coords: [f64; 4], domain: [f64; 2], extend: [bool; 2] },
    Radial { coords: [f64; 6], domain: [f64; 2], extend: [bool; 2] },
    /// Types 4-7: decoded lazily from the stream when rendering.
    Mesh { ty: u32, stream: Arc<Stream>, bpcoord: u32, bpcomp: u32, bpflag: u32, decode: Vec<(f64, f64)>, per_row: usize },
}

/// Device-space integer rectangle.
#[derive(Clone, Copy, Debug)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[inline(always)]
fn pick(c: bool, a: f64, b: f64) -> f64 {
    if c {
        a
    } else {
        b
    }
}

/// Colors that change along one number, as `f` gives it for a point of the
/// shading, and whether there is any color there. Eight pixels at a time and
/// without branches: the compiler makes vectors of it.
fn along(rect: IRect, inv: &Matrix, bbox: Option<Rect>, lut: &[[u8; 4]], out: &mut [u8], cancel: &(dyn Fn() -> bool + Sync), f: impl Fn(f64, f64) -> (f64, bool) + Sync) {
    const N: usize = 8;
    let lut: &[[u8; 4]; 1024] = lut.try_into().unwrap();
    let b = bbox.unwrap_or(Rect { x0: f64::NEG_INFINITY, y0: f64::NEG_INFINITY, x1: f64::INFINITY, y1: f64::INFINITY });
    let w = rect.w as usize;
    // Short rows are not worth a task each.
    let rows = (4096 / w.max(1)).max(1);
    out.par_chunks_mut(w * 4 * rows).enumerate().for_each(|(task, part)| {
        if cancel() {
            return;
        }
        for (row, line) in part.as_chunks_mut::<4>().0.chunks_mut(w).enumerate() {
            let py = rect.y as f64 + (task * rows + row) as f64 + 0.5;
            for (i, px) in line.chunks_mut(N).enumerate() {
                let (mut at, mut any) = ([0i32; N], [false; N]);
                for k in 0..N {
                    let (x, y) = inv.apply((rect.x + (i * N + k) as i32) as f64 + 0.5, py);
                    let (s, ok) = f(x, y);
                    let s = pick(s > 0.0, s, 0.0);
                    let s = pick(s < 1.0, s, 1.0);
                    // SAFETY: between 0.5 and 1023.5.
                    at[k] = unsafe { (s * 1023.0 + 0.5).to_int_unchecked() };
                    any[k] = ok & (x >= b.x0) & (x <= b.x1) & (y >= b.y0) & (y <= b.y1);
                }
                for (k, px) in px.iter_mut().enumerate() {
                    if any[k] {
                        *px = lut[at[k] as usize & 1023];
                    }
                }
            }
        }
    });
}

impl Shading {
    pub fn parse(doc: &Document, obj: &Object, resources: Option<&Dict>) -> Option<Shading> {
        let obj = doc.resolve(obj);
        let d = obj.as_dict()?;
        let r = |k: &str| d.get(k).map(|o| doc.resolve(o));
        let ty = r("ShadingType")?.as_i64()? as u32;
        let cs = ColorSpace::parse(doc, &r("ColorSpace")?, resources)?;
        let func = match r("Function") {
            // A shading whose function cannot be used is not painted.
            Some(f) => Some(Arc::new(Function::parse(doc, &f).filter(|f| f.n_in() == if ty == 1 { 2 } else { 1 })?)),
            None => None,
        };
        let background = r("Background").and_then(|o| o.f64_array()).map(|v| cs.to_rgb(&v));
        let bbox = r("BBox").and_then(|o| o.f64_array()).and_then(|v| Rect::from_slice(&v));
        let arr = |k: &str| r(k).and_then(|o| o.f64_array());
        let extend = r("Extend")
            .and_then(|o| o.as_array().map(|a| a.iter().map(|x| x.as_bool().unwrap_or(false)).collect::<Vec<_>>()))
            .unwrap_or_else(|| vec![false, false]);
        let ext = [extend.first().copied().unwrap_or(false), extend.get(1).copied().unwrap_or(false)];
        let kind = match ty {
            1 => {
                let dm = arr("Domain").unwrap_or_else(|| vec![0.0, 1.0, 0.0, 1.0]);
                let m = arr("Matrix").and_then(|v| Matrix::from_slice(&v)).unwrap_or_default();
                Kind::Function { domain: [dm[0], dm[1], dm[2], dm[3]], matrix: m }
            }
            2 | 3 => {
                let c = arr("Coords")?;
                let dm = arr("Domain").unwrap_or_else(|| vec![0.0, 1.0]);
                let domain = [dm[0], dm.get(1).copied().unwrap_or(1.0)];
                if ty == 2 {
                    if c.len() < 4 {
                        return None;
                    }
                    Kind::Axial { coords: [c[0], c[1], c[2], c[3]], domain, extend: ext }
                } else {
                    if c.len() < 6 {
                        return None;
                    }
                    Kind::Radial { coords: [c[0], c[1], c[2], c[3], c[4], c[5]], domain, extend: ext }
                }
            }
            4..=7 => {
                let s = obj.as_stream()?.clone();
                let g = |k: &str| r(k).and_then(|o| o.as_i64()).unwrap_or(0) as u32;
                let decode = arr("Decode")?.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0], c[1])).collect();
                Kind::Mesh {
                    ty,
                    stream: s,
                    bpcoord: g("BitsPerCoordinate"),
                    bpcomp: g("BitsPerComponent"),
                    bpflag: g("BitsPerFlag"),
                    decode,
                    per_row: g("VerticesPerRow").max(2) as usize,
                }
            }
            _ => return None,
        };
        Some(Shading { kind, cs, func, background, bbox })
    }

    fn color(&self, comps: &[f64]) -> [f64; 3] {
        match &self.func {
            Some(f) => {
                let mut out = [0f64; 32];
                let n = self.cs.n_comps().clamp(1, 32);
                f.eval(comps, &mut out[..n]);
                self.cs.to_rgb(&out[..n])
            }
            None => self.cs.to_rgb(comps),
        }
    }

    /// 1-D color lookup table over [t0, t1].
    pub(crate) fn lut(&self, t0: f64, t1: f64, n: usize) -> Vec<[u8; 4]> {
        (0..n)
            .map(|i| {
                let t = t0 + (t1 - t0) * (i as f64 / (n - 1) as f64);
                let c = self.color(&[t]);
                [(c[0] * 255.0 + 0.5) as u8, (c[1] * 255.0 + 0.5) as u8, (c[2] * 255.0 + 0.5) as u8, 255]
            })
            .collect()
    }

    /// Render into `out` (premultiplied RGBA, rect.w * rect.h * 4). `m` maps
    /// shading space to device space. Returns false if nothing was drawn.
    pub fn render(&self, doc: &Document, m: &Matrix, rect: IRect, out: &mut [u8], cancel: &(dyn Fn() -> bool + Sync)) -> bool {
        let Some(inv) = m.invert() else { return false };
        let w = rect.w as usize;
        let bbox = self.bbox;
        let inside_bbox = |x: f64, y: f64| bbox.map(|b| x >= b.x0 && x <= b.x1 && y >= b.y0 && y <= b.y1).unwrap_or(true);
        match &self.kind {
            Kind::Function { domain, matrix } => {
                // Device -> shading -> function domain.
                let Some(finv) = matrix.invert() else { return false };
                let full = inv.then(&finv);
                let ncs = self.cs.n_comps().clamp(1, 16);
                // Enough points at a time to keep whole vectors busy.
                let rows = (4096 / w.max(1)).max(1);
                out.par_chunks_mut(w * 4 * rows).enumerate().for_each(|(task, line)| {
                    if cancel() {
                        return;
                    }
                    // Gather the points inside the domain, evaluate them in bulk.
                    let mut cols: Vec<usize> = Vec::with_capacity(w * rows);
                    let mut inp: Vec<f64> = Vec::with_capacity(w * rows * 2);
                    for row in 0..line.len() / (w * 4) {
                        let py = rect.y as f64 + (task * rows + row) as f64 + 0.5;
                        for col in 0..w {
                            let px = rect.x as f64 + col as f64 + 0.5;
                            let (sx, sy) = inv.apply(px, py);
                            let (u, v) = full.apply(px, py);
                            if u < domain[0] || u > domain[1] || v < domain[2] || v > domain[3] || !inside_bbox(sx, sy) {
                                continue;
                            }
                            cols.push(row * w + col);
                            inp.push(u);
                            inp.push(v);
                        }
                    }
                    if cols.is_empty() {
                        return;
                    }
                    let n = cols.len();
                    let comps: Vec<f64> = match &self.func {
                        Some(f) => {
                            let no = f.n_out().max(1);
                            let mut o = vec![0.0; n * no];
                            f.eval_many(&inp, &mut o, n);
                            if no == ncs {
                                o
                            } else {
                                (0..n * ncs).map(|i| if i % ncs < no { o[(i / ncs) * no + i % ncs] } else { 0.0 }).collect()
                            }
                        }
                        None => (0..n).flat_map(|_| std::iter::repeat(0.0).take(ncs)).collect(),
                    };
                    for (p, &col) in cols.iter().enumerate() {
                        let c = self.cs.to_rgb(&comps[p * ncs..p * ncs + ncs]);
                        let o = col * 4;
                        line[o] = (c[0] * 255.0 + 0.5) as u8;
                        line[o + 1] = (c[1] * 255.0 + 0.5) as u8;
                        line[o + 2] = (c[2] * 255.0 + 0.5) as u8;
                        line[o + 3] = 255;
                    }
                });
                true
            }
            Kind::Axial { coords, domain, extend } => {
                let [x0, y0, x1, y1] = *coords;
                let (dx, dy) = (x1 - x0, y1 - y0);
                let den = dx * dx + dy * dy;
                let lut = self.lut(domain[0], domain[1], 1024);
                let [before, after] = *extend;
                along(rect, &inv, bbox, &lut, out, cancel, |x, y| {
                    let s = if den == 0.0 { 0.0 } else { ((x - x0) * dx + (y - y0) * dy) / den };
                    (s, !(s < 0.0) & !(s > 1.0) | (s < 0.0) & before | (s > 1.0) & after)
                });
                true
            }
            Kind::Radial { coords, domain, extend } => {
                let [x0, y0, r0, x1, y1, r1] = *coords;
                let lut = self.lut(domain[0], domain[1], 1024);
                let (cdx, cdy, dr) = (x1 - x0, y1 - y0, r1 - r0);
                let a = cdx * cdx + cdy * cdy - dr * dr;
                let [before, after] = *extend;
                // Solve |p - c(s)| = r(s) for the largest s with r(s) >= 0.
                let terms = move |x: f64, y: f64| {
                    let (pdx, pdy) = (x - x0, y - y0);
                    (pdx * cdx + pdy * cdy + r0 * dr, pdx * pdx + pdy * pdy - r0 * r0)
                };
                let good = move |s: f64| (r0 + s * dr >= 0.0) & ((s >= 0.0) | before) & ((s <= 1.0) | after);
                if a.abs() < 1e-12 {
                    along(rect, &inv, bbox, &lut, out, cancel, |x, y| {
                        let (b, c) = terms(x, y);
                        let s = c / (2.0 * b);
                        (s, (b.abs() > 1e-12) & good(s))
                    });
                } else {
                    along(rect, &inv, bbox, &lut, out, cancel, |x, y| {
                        let (b, c) = terms(x, y);
                        // Not a number if there is no solution; then neither is good.
                        let sq = (b * b - a * c).sqrt();
                        let (p, q) = ((b + sq) / a, (b - sq) / a);
                        let (gp, gq) = (good(p), good(q));
                        (pick(gp & (!gq | (p >= q)), p, q), gp | gq)
                    });
                }
                true
            }
            Kind::Mesh { .. } => crate::mesh::render(self, doc, m, rect, out, cancel),
        }
    }
}
