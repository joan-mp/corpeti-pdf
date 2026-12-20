//! Shadings (types 1-7), rasterized straight into a premultiplied RGBA
//! buffer covering a device rectangle. Meshes live in `mesh.rs`.

use crate::color::ColorSpace;
use crate::document::Document;
use crate::function::Function;
use crate::geom::{Matrix, Rect};
use crate::object::{Dict, Object, Stream};
use crate::simd::{all8, bits, D8, M8};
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

/// Colors that change along one number, as `f` gives it for a point of the
/// shading, and whether there is any color there.
fn along(rect: IRect, inv: &Matrix, bbox: Option<Rect>, lut: &[[u8; 4]], out: &mut [u8], cancel: &(dyn Fn() -> bool + Sync), f: impl Fn(D8, D8) -> (D8, M8) + Sync) {
    const N: usize = 8;
    let lut: &[[u8; 4]; 1024] = lut.try_into().unwrap();
    let b = bbox.unwrap_or(Rect { x0: f64::NEG_INFINITY, y0: f64::NEG_INFINITY, x1: f64::INFINITY, y1: f64::INFINITY });
    let (w, v) = (rect.w as usize, D8::splat);
    // Short rows are not worth a task each.
    let rows = (4096 / w.max(1)).max(1);
    out.par_chunks_mut(w * 4 * rows).enumerate().for_each(|(task, part)| {
        if cancel() {
            return;
        }
        for (row, line) in part.as_chunks_mut::<4>().0.chunks_mut(w).enumerate() {
            let py = rect.y as f64 + (task * rows + row) as f64 + 0.5;
            for (i, px) in line.chunks_mut(N).enumerate() {
                let px_at = rect.x as f64 + (i * N) as f64 + 0.5;
                let x = D8::splat(px_at) + D8::load(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
                // As `Matrix::apply`.
                let (x, y) = (v(inv.a) * x + v(inv.c * py) + v(inv.e), v(inv.b) * x + v(inv.d * py) + v(inv.f));
                let (s, ok) = f(x, y);
                let any = ok & v(b.x0).le(x) & x.le(v(b.x1)) & v(b.y0).le(y) & y.le(v(b.y1));
                let any = bits(any);
                if any == 0 {
                    continue;
                }
                let at = (s.max(v(0.0)).min(v(1.0)) * v(1023.0) + v(0.5)).whole();
                for (k, px) in px.iter_mut().enumerate() {
                    if any >> k & 1 != 0 {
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
        let func = match d.get("Function") {
            // A shading whose function cannot be used is not painted.
            Some(f) => Some(Function::parse_arc(doc, f).filter(|f| f.n_in() == if ty == 1 { 2 } else { 1 })?),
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
                // Balance parallel work-stealing across rows with uneven cost
                // (e.g. fractals) while keeping strips wide enough to saturate SIMD.
                let rows = (1536 / w.max(1)).max(1);
                out.par_chunks_mut(w * 4 * rows).enumerate().for_each_init(
                    || (Vec::<usize>::new(), Vec::<f64>::new(), Vec::<f64>::new()),
                    |(cols, inp, o), (task, line)| {
                        if cancel() {
                            return;
                        }
                        cols.clear();
                        inp.clear();
                        // Gather the points inside the domain, evaluate them in bulk.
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
                        let (no, stride) = match &self.func {
                            Some(f) => {
                                let no = f.n_out().max(1);
                                o.resize(n * no, 0.0);
                                f.eval_many(inp, o, n);
                                (no, no)
                            }
                            None => {
                                o.clear();
                                o.resize(n * ncs, 0.0);
                                (ncs, ncs)
                            }
                        };
                        let mut tmp = [0.0f64; 16];
                        for (p, &col) in cols.iter().enumerate() {
                            let c = if no == ncs {
                                self.cs.to_rgb(&o[p * stride..p * stride + ncs])
                            } else {
                                let m = no.min(ncs);
                                tmp[..m].copy_from_slice(&o[p * stride..p * stride + m]);
                                tmp[m..ncs].fill(0.0);
                                self.cs.to_rgb(&tmp[..ncs])
                            };
                            let off = col * 4;
                            line[off] = (c[0] * 255.0 + 0.5) as u8;
                            line[off + 1] = (c[1] * 255.0 + 0.5) as u8;
                            line[off + 2] = (c[2] * 255.0 + 0.5) as u8;
                            line[off + 3] = 255;
                        }
                    },
                );
                true
            }
            Kind::Axial { coords, domain, extend } => {
                let [x0, y0, x1, y1] = *coords;
                let (dx, dy) = (x1 - x0, y1 - y0);
                let den = dx * dx + dy * dy;
                let lut = self.lut(domain[0], domain[1], 1024);
                let v = D8::splat;
                let [before, after] = extend.map(|e| all8(!e));
                along(rect, &inv, bbox, &lut, out, cancel, |x, y| {
                    let s = if den == 0.0 { v(0.0) } else { ((x - v(x0)) * v(dx) + (y - v(y0)) * v(dy)) / v(den) };
                    (s, !(s.lt(v(0.0)) & before | v(1.0).lt(s) & after))
                });
                true
            }
            Kind::Radial { coords, domain, extend } => {
                let [x0, y0, r0, x1, y1, r1] = *coords;
                let lut = self.lut(domain[0], domain[1], 1024);
                let (cdx, cdy, dr) = (x1 - x0, y1 - y0, r1 - r0);
                let a = cdx * cdx + cdy * cdy - dr * dr;
                let v = D8::splat;
                let [before, after] = extend.map(all8);
                // Solve |p - c(s)| = r(s) for the largest s with r(s) >= 0.
                let terms = move |x: D8, y: D8| {
                    let (px, py) = (x - v(x0), y - v(y0));
                    (px * v(cdx) + py * v(cdy) + v(r0 * dr), px * px + py * py - v(r0 * r0))
                };
                let good = move |s: D8| v(0.0).le(v(r0) + s * v(dr)) & (v(0.0).le(s) | before) & (s.le(v(1.0)) | after);
                if a.abs() < 1e-12 {
                    along(rect, &inv, bbox, &lut, out, cancel, |x, y| {
                        let (b, c) = terms(x, y);
                        let s = c / (v(2.0) * b);
                        (s, (v(1e-12).lt(b) | b.lt(v(-1e-12))) & good(s))
                    });
                } else {
                    along(rect, &inv, bbox, &lut, out, cancel, |x, y| {
                        let (b, c) = terms(x, y);
                        // Not a number if there is no solution; then neither is good.
                        let sq = (b * b - v(a) * c).sqrt();
                        let (p, q) = ((b + sq) / v(a), (b - sq) / v(a));
                        let (gp, gq) = (good(p), good(q));
                        (D8::pick(gp & (!gq | q.le(p)), p, q), gp | gq)
                    });
                }
                true
            }
            Kind::Mesh { .. } => crate::mesh::render(self, doc, m, rect, out, cancel),
        }
    }
}
