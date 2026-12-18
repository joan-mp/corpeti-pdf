//! Shadings (types 1-7), rasterized straight into a premultiplied RGBA
//! buffer covering a device rectangle. Meshes are streamed vertex by vertex.

use crate::color::ColorSpace;
use crate::document::Document;
use crate::function::Function;
use crate::geom::{Matrix, Rect};
use crate::object::{Dict, Object, Stream};
use rayon::prelude::*;
use std::io::Read;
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

impl Shading {
    pub fn parse(doc: &Document, obj: &Object, resources: Option<&Dict>) -> Option<Shading> {
        let obj = doc.resolve(obj);
        let d = obj.as_dict()?;
        let r = |k: &str| d.get(k).map(|o| doc.resolve(o));
        let ty = r("ShadingType")?.as_i64()? as u32;
        let cs = ColorSpace::parse(doc, &r("ColorSpace")?, resources)?;
        let func = r("Function").and_then(|f| Function::parse(doc, &f)).map(Arc::new);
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
                let mut out = [0f64; 16];
                let n = self.cs.n_comps().clamp(1, 16);
                f.eval(comps, &mut out[..n]);
                self.cs.to_rgb(&out[..n])
            }
            None => self.cs.to_rgb(comps),
        }
    }

    /// 1-D color lookup table over [t0, t1].
    fn lut(&self, t0: f64, t1: f64, n: usize) -> Vec<[u8; 4]> {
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
                out.par_chunks_mut(w * 4).enumerate().for_each(|(row, line)| {
                    if cancel() {
                        return;
                    }
                    let py = rect.y as f64 + row as f64 + 0.5;
                    // Gather the row's points inside the domain, evaluate them in bulk.
                    let mut cols: Vec<usize> = Vec::with_capacity(w);
                    let mut inp: Vec<f64> = Vec::with_capacity(w * 2);
                    for col in 0..w {
                        let px = rect.x as f64 + col as f64 + 0.5;
                        let (sx, sy) = inv.apply(px, py);
                        let (u, v) = full.apply(px, py);
                        if u < domain[0] || u > domain[1] || v < domain[2] || v > domain[3] || !inside_bbox(sx, sy) {
                            continue;
                        }
                        cols.push(col);
                        inp.push(u);
                        inp.push(v);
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
                out.par_chunks_mut(w * 4).enumerate().for_each(|(row, line)| {
                    let py = rect.y as f64 + row as f64 + 0.5;
                    for col in 0..w {
                        let px = rect.x as f64 + col as f64 + 0.5;
                        let (sx, sy) = inv.apply(px, py);
                        if !inside_bbox(sx, sy) {
                            continue;
                        }
                        let mut s = if den == 0.0 { 0.0 } else { ((sx - x0) * dx + (sy - y0) * dy) / den };
                        if s < 0.0 {
                            if !extend[0] {
                                continue;
                            }
                            s = 0.0;
                        } else if s > 1.0 {
                            if !extend[1] {
                                continue;
                            }
                            s = 1.0;
                        }
                        let c = lut[(s * 1023.0 + 0.5) as usize];
                        line[col * 4..col * 4 + 4].copy_from_slice(&c);
                    }
                });
                true
            }
            Kind::Radial { coords, domain, extend } => {
                let [x0, y0, r0, x1, y1, r1] = *coords;
                let lut = self.lut(domain[0], domain[1], 1024);
                let (cdx, cdy, dr) = (x1 - x0, y1 - y0, r1 - r0);
                let a = cdx * cdx + cdy * cdy - dr * dr;
                out.par_chunks_mut(w * 4).enumerate().for_each(|(row, line)| {
                    let py = rect.y as f64 + row as f64 + 0.5;
                    for col in 0..w {
                        let px = rect.x as f64 + col as f64 + 0.5;
                        let (sx, sy) = inv.apply(px, py);
                        if !inside_bbox(sx, sy) {
                            continue;
                        }
                        // Solve |p - c(s)| = r(s) for the largest s with r(s) >= 0.
                        let (pdx, pdy) = (sx - x0, sy - y0);
                        let b = pdx * cdx + pdy * cdy + r0 * dr;
                        let c = pdx * pdx + pdy * pdy - r0 * r0;
                        let mut cands = [f64::NAN; 2];
                        if a.abs() < 1e-12 {
                            if b.abs() > 1e-12 {
                                cands[0] = c / (2.0 * b);
                            }
                        } else {
                            let disc = b * b - a * c;
                            if disc >= 0.0 {
                                let sq = disc.sqrt();
                                cands[0] = (b + sq) / a;
                                cands[1] = (b - sq) / a;
                            }
                        }
                        let mut chosen: Option<f64> = None;
                        for &s in cands.iter() {
                            if s.is_nan() || r0 + s * dr < 0.0 {
                                continue;
                            }
                            let ok = if s < 0.0 {
                                extend[0]
                            } else if s > 1.0 {
                                extend[1]
                            } else {
                                true
                            };
                            if ok {
                                chosen = Some(chosen.map_or(s, |c: f64| c.max(s)));
                            }
                        }
                        let Some(s) = chosen else { continue };
                        let s = s.clamp(0.0, 1.0);
                        let c = lut[(s * 1023.0 + 0.5) as usize];
                        line[col * 4..col * 4 + 4].copy_from_slice(&c);
                    }
                });
                true
            }
            Kind::Mesh { .. } => self.render_mesh(doc, m, rect, out, cancel),
        }
    }

    fn render_mesh(&self, doc: &Document, m: &Matrix, rect: IRect, out: &mut [u8], cancel: &(dyn Fn() -> bool + Sync)) -> bool {
        let Kind::Mesh { ty, stream, bpcoord, bpcomp, bpflag, decode, per_row } = &self.kind else { return false };
        let ncomp = if self.func.is_some() { 1 } else { self.cs.n_comps() };
        let (mut rd, _) = doc.stream_reader(stream);
        let mut br = BitReader::new(&mut *rd);
        let dec = |i: usize, raw: u64, bits: u32| -> f64 {
            let (d0, d1) = decode.get(i).copied().unwrap_or((0.0, 1.0));
            let maxv = if bits >= 64 { u64::MAX as f64 } else { ((1u64 << bits) - 1) as f64 };
            d0 + raw as f64 * (d1 - d0) / maxv.max(1.0)
        };
        let read_vertex = |br: &mut BitReader| -> Option<Vertex> {
            let x = br.read(*bpcoord)?;
            let y = br.read(*bpcoord)?;
            let (dx, dy) = m.apply(dec(0, x, *bpcoord), dec(1, y, *bpcoord));
            let mut c = [0f32; 8];
            for k in 0..ncomp.min(8) {
                c[k] = dec(2 + k, br.read(*bpcomp)?, *bpcomp) as f32;
            }
            Some(Vertex { x: dx, y: dy, c })
        };
        let mut tri = TriRaster { rect, out, ncomp, shading: self, lut: None };
        if self.func.is_some() && ncomp == 1 {
            // Color by parametric value: precompute a LUT over the t range.
            let (t0, t1) = decode.get(2).copied().unwrap_or((0.0, 1.0));
            tri.lut = Some((t0, t1, self.lut(t0, t1, 1024)));
        }
        let mut count = 0u64;
        match ty {
            4 => {
                // Every vertex (flag + coordinates + color) starts on a byte boundary.
                let mut next = |br: &mut BitReader| -> Option<(u64, Vertex)> {
                    let f = br.read(*bpflag)?;
                    let v = read_vertex(br)?;
                    br.align();
                    Some((f, v))
                };
                // Previous triangle (a, b, c): flag 1 continues with (b, c, new),
                // flag 2 with (a, c, new).
                let mut prev: Option<(Vertex, Vertex, Vertex)> = None;
                while let Some((flag, v)) = next(&mut br) {
                    match (flag, prev) {
                        (1, Some((_, b, c))) => {
                            tri.draw(&b, &c, &v);
                            prev = Some((b, c, v));
                        }
                        (2, Some((a, _, c))) => {
                            tri.draw(&a, &c, &v);
                            prev = Some((a, c, v));
                        }
                        _ => {
                            // Flag 0 (or a continuation with nothing to continue).
                            let Some((_, b)) = next(&mut br) else { break };
                            let Some((_, c)) = next(&mut br) else { break };
                            tri.draw(&v, &b, &c);
                            prev = Some((v, b, c));
                        }
                    }
                    count += 1;
                    if count % 65536 == 0 && cancel() {
                        return true;
                    }
                }
            }
            5 => {
                let n = *per_row;
                let mut prev_row: Vec<Vertex> = Vec::with_capacity(n);
                let mut row: Vec<Vertex> = Vec::with_capacity(n);
                'outer: loop {
                    row.clear();
                    for _ in 0..n {
                        match read_vertex(&mut br) {
                            Some(v) => row.push(v),
                            None => break 'outer,
                        }
                    }
                    if !prev_row.is_empty() {
                        for i in 0..n - 1 {
                            tri.draw(&prev_row[i], &prev_row[i + 1], &row[i]);
                            tri.draw(&prev_row[i + 1], &row[i + 1], &row[i]);
                        }
                        if cancel() {
                            return true;
                        }
                    }
                    std::mem::swap(&mut prev_row, &mut row);
                }
            }
            6 | 7 => {
                let npts = if *ty == 6 { 12 } else { 16 };
                let mut prev: Option<([(f64, f64); 16], [[f32; 8]; 4])> = None;
                loop {
                    let Some(flag) = br.read(*bpflag) else { break };
                    let (new_pts, new_cols) = if flag == 0 { (npts, 4) } else { (npts - 4, 2) };
                    let mut pts = Vec::with_capacity(new_pts);
                    let mut ok = true;
                    for _ in 0..new_pts {
                        match (br.read(*bpcoord), br.read(*bpcoord)) {
                            (Some(x), Some(y)) => pts.push(m.apply(dec(0, x, *bpcoord), dec(1, y, *bpcoord))),
                            _ => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    let mut cols = Vec::with_capacity(new_cols);
                    for _ in 0..new_cols {
                        let mut c = [0f32; 8];
                        for k in 0..ncomp.min(8) {
                            match br.read(*bpcomp) {
                                Some(v) => c[k] = dec(2 + k, v, *bpcomp) as f32,
                                None => ok = false,
                            }
                        }
                        cols.push(c);
                    }
                    br.align();
                    if !ok {
                        break;
                    }
                    let Some(patch) = build_patch(flag, &pts, &cols, prev.as_ref(), *ty == 7) else { continue };
                    tri.draw_patch(&patch.0, &patch.1);
                    prev = Some(patch);
                    count += 1;
                    if count % 1024 == 0 && cancel() {
                        return true;
                    }
                }
            }
            _ => {}
        }
        true
    }
}

#[derive(Clone, Copy)]
struct Vertex {
    x: f64,
    y: f64,
    c: [f32; 8],
}

struct BitReader<'a> {
    r: &'a mut dyn Read,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    acc: u64,
    nacc: u32,
}

impl<'a> BitReader<'a> {
    fn new(r: &'a mut dyn Read) -> Self {
        BitReader { r, buf: vec![0; 1 << 16], pos: 0, len: 0, acc: 0, nacc: 0 }
    }
    #[inline]
    fn byte(&mut self) -> Option<u8> {
        if self.pos >= self.len {
            self.len = self.r.read(&mut self.buf).ok()?;
            self.pos = 0;
            if self.len == 0 {
                return None;
            }
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Some(b)
    }
    #[inline]
    fn read(&mut self, bits: u32) -> Option<u64> {
        if bits == 0 {
            return Some(0);
        }
        if bits > 32 {
            let hi = self.read(bits - 32)?;
            let lo = self.read(32)?;
            return Some(hi << 32 | lo);
        }
        while self.nacc < bits {
            self.acc = (self.acc << 8) | self.byte()? as u64;
            self.nacc += 8;
        }
        let v = (self.acc >> (self.nacc - bits)) & ((1u64 << bits) - 1);
        self.nacc -= bits;
        Some(v)
    }
    fn align(&mut self) {
        self.nacc -= self.nacc % 8;
    }
}

struct TriRaster<'a> {
    rect: IRect,
    out: &'a mut [u8],
    ncomp: usize,
    shading: &'a Shading,
    lut: Option<(f64, f64, Vec<[u8; 4]>)>,
}

impl TriRaster<'_> {
    fn color(&self, c: &[f32; 8]) -> [u8; 4] {
        if let Some((t0, t1, lut)) = &self.lut {
            let s = if t1 != t0 { ((c[0] as f64 - t0) / (t1 - t0)).clamp(0.0, 1.0) } else { 0.0 };
            return lut[(s * 1023.0 + 0.5) as usize];
        }
        let comps: Vec<f64> = c[..self.ncomp].iter().map(|&v| v as f64).collect();
        let rgb = self.shading.color(&comps);
        [(rgb[0] * 255.0 + 0.5) as u8, (rgb[1] * 255.0 + 0.5) as u8, (rgb[2] * 255.0 + 0.5) as u8, 255]
    }

    /// Gouraud triangle, sampled at pixel centers.
    fn draw(&mut self, a: &Vertex, b: &Vertex, c: &Vertex) {
        let r = self.rect;
        let minx = a.x.min(b.x).min(c.x);
        let maxx = a.x.max(b.x).max(c.x);
        let miny = a.y.min(b.y).min(c.y);
        let maxy = a.y.max(b.y).max(c.y);
        let x0 = ((minx - 0.5).ceil() as i64).max(r.x as i64);
        let x1 = ((maxx - 0.5).floor() as i64).min((r.x + r.w - 1) as i64);
        let y0 = ((miny - 0.5).ceil() as i64).max(r.y as i64);
        let y1 = ((maxy - 0.5).floor() as i64).min((r.y + r.h - 1) as i64);
        if x0 > x1 || y0 > y1 {
            return;
        }
        let det = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
        if det.abs() < 1e-12 {
            return;
        }
        let inv = 1.0 / det;
        let n = if self.lut.is_some() { 1 } else { self.ncomp };
        for py in y0..=y1 {
            let fy = py as f64 + 0.5;
            for px in x0..=x1 {
                let fx = px as f64 + 0.5;
                let w1 = ((fx - a.x) * (c.y - a.y) - (c.x - a.x) * (fy - a.y)) * inv;
                let w2 = ((b.x - a.x) * (fy - a.y) - (fx - a.x) * (b.y - a.y)) * inv;
                let w0 = 1.0 - w1 - w2;
                if w0 < -1e-9 || w1 < -1e-9 || w2 < -1e-9 {
                    continue;
                }
                let mut col = [0f32; 8];
                for k in 0..n {
                    col[k] = (w0 * a.c[k] as f64 + w1 * b.c[k] as f64 + w2 * c.c[k] as f64) as f32;
                }
                let rgba = self.color(&col);
                let o = (((py - r.y as i64) * r.w as i64 + (px - r.x as i64)) * 4) as usize;
                self.out[o..o + 4].copy_from_slice(&rgba);
            }
        }
    }

    /// Tensor-product patch: evaluate on a grid and draw as triangles.
    fn draw_patch(&mut self, p: &[(f64, f64); 16], cols: &[[f32; 8]; 4]) {
        // Grid resolution from device size.
        let mut bb = Rect::EMPTY;
        for q in p.iter() {
            bb.add_point(q.0, q.1);
        }
        let size = bb.width().max(bb.height());
        let r = self.rect;
        if bb.x1 < r.x as f64 || bb.y1 < r.y as f64 || bb.x0 > (r.x + r.w) as f64 || bb.y0 > (r.y + r.h) as f64 {
            return;
        }
        let n = ((size / 4.0).ceil() as usize).clamp(1, 64);
        let bern = |t: f64| -> [f64; 4] {
            let u = 1.0 - t;
            [u * u * u, 3.0 * t * u * u, 3.0 * t * t * u, t * t * t]
        };
        // p is stored as p[i*4 + j]: i along u, j along v.
        let eval = |u: f64, v: f64| -> Vertex {
            let bu = bern(u);
            let bv = bern(v);
            let (mut x, mut y) = (0.0, 0.0);
            for i in 0..4 {
                for j in 0..4 {
                    let w = bu[i] * bv[j];
                    x += w * p[i * 4 + j].0;
                    y += w * p[i * 4 + j].1;
                }
            }
            // Corner colors: c0 = (0,0), c1 = (0,1), c2 = (1,1), c3 = (1,0).
            let mut c = [0f32; 8];
            for k in 0..8 {
                let a = cols[0][k] as f64 * (1.0 - v) + cols[1][k] as f64 * v;
                let b = cols[3][k] as f64 * (1.0 - v) + cols[2][k] as f64 * v;
                c[k] = (a * (1.0 - u) + b * u) as f32;
            }
            Vertex { x, y, c }
        };
        let grid: Vec<Vec<Vertex>> =
            (0..=n).map(|i| (0..=n).map(|j| eval(i as f64 / n as f64, j as f64 / n as f64)).collect()).collect();
        for i in 0..n {
            for j in 0..n {
                let (a, b, c, d) = (grid[i][j], grid[i + 1][j], grid[i][j + 1], grid[i + 1][j + 1]);
                self.draw(&a, &b, &c);
                self.draw(&b, &d, &c);
            }
        }
    }
}

/// Assemble a patch's 16 control points (tensor layout p[i*4+j]) and 4 colors.
fn build_patch(
    flag: u64,
    pts: &[(f64, f64)],
    cols: &[[f32; 8]],
    prev: Option<&([(f64, f64); 16], [[f32; 8]; 4])>,
    tensor: bool,
) -> Option<([(f64, f64); 16], [[f32; 8]; 4])> {
    // Collect the 12 boundary points (+4 interior) in stream order.
    let mut all: Vec<(f64, f64)> = Vec::with_capacity(16);
    let mut c: Vec<[f32; 8]> = Vec::with_capacity(4);
    if flag == 0 {
        all.extend_from_slice(pts);
        c.extend_from_slice(cols);
    } else {
        let (pp, pc) = prev?;
        // Boundary of the previous patch in stream order.
        let b = boundary(pp);
        let (shared, sc): ([(f64, f64); 4], [[f32; 8]; 2]) = match flag {
            1 => ([b[3], b[4], b[5], b[6]], [pc[1], pc[2]]),
            2 => ([b[6], b[7], b[8], b[9]], [pc[2], pc[3]]),
            _ => ([b[9], b[10], b[11], b[0]], [pc[3], pc[0]]),
        };
        all.extend_from_slice(&shared);
        all.extend_from_slice(pts);
        c.extend_from_slice(&sc);
        c.extend_from_slice(cols);
    }
    if all.len() < 12 || c.len() < 4 {
        return None;
    }
    // Stream order of a Coons patch boundary -> tensor grid positions.
    // Points 0..11 go around: (0,0) (0,1) (0,2) (0,3) (1,3) (2,3) (3,3) (3,2) (3,1) (3,0) (2,0) (1,0)
    const POS: [(usize, usize); 12] = [(0, 0), (0, 1), (0, 2), (0, 3), (1, 3), (2, 3), (3, 3), (3, 2), (3, 1), (3, 0), (2, 0), (1, 0)];
    let mut p = [(0.0, 0.0); 16];
    for (k, &(i, j)) in POS.iter().enumerate() {
        p[i * 4 + j] = all[k];
    }
    let at = |p: &[(f64, f64); 16], i: usize, j: usize| p[i * 4 + j];
    if tensor && all.len() >= 16 {
        // Interior points: (1,1) (1,2) (2,2) (2,1)
        p[4 + 1] = all[12];
        p[4 + 2] = all[13];
        p[2 * 4 + 2] = all[14];
        p[2 * 4 + 1] = all[15];
    } else {
        // Coons: derive interior points.
        let f = |a: (f64, f64), k: f64| (a.0 * k, a.1 * k);
        let add = |a: (f64, f64), b: (f64, f64)| (a.0 + b.0, a.1 + b.1);
        let interior = |i: usize, j: usize, p: &[(f64, f64); 16]| -> (f64, f64) {
            let (ii, jj) = (if i == 1 { 0 } else { 3 }, if j == 1 { 0 } else { 3 });
            let (ni, nj) = (if i == 1 { 3 } else { 0 }, if j == 1 { 3 } else { 0 });
            let mut r = f(at(p, ii, jj), -4.0);
            r = add(r, f(at(p, ii, j), 6.0));
            r = add(r, f(at(p, i, jj), 6.0));
            r = add(r, f(at(p, ii, nj), -2.0));
            r = add(r, f(at(p, ni, jj), -2.0));
            r = add(r, f(at(p, ni, j), 3.0));
            r = add(r, f(at(p, i, nj), 3.0));
            r = add(r, f(at(p, ni, nj), -1.0));
            f(r, 1.0 / 9.0)
        };
        let q = p;
        p[4 + 1] = interior(1, 1, &q);
        p[4 + 2] = interior(1, 2, &q);
        p[2 * 4 + 1] = interior(2, 1, &q);
        p[2 * 4 + 2] = interior(2, 2, &q);
    }
    Some((p, [c[0], c[1], c[2], c[3]]))
}

fn boundary(p: &[(f64, f64); 16]) -> [(f64, f64); 12] {
    const POS: [(usize, usize); 12] = [(0, 0), (0, 1), (0, 2), (0, 3), (1, 3), (2, 3), (3, 3), (3, 2), (3, 1), (3, 0), (2, 0), (1, 0)];
    let mut b = [(0.0, 0.0); 12];
    for (k, &(i, j)) in POS.iter().enumerate() {
        b[k] = p[i * 4 + j];
    }
    b
}
