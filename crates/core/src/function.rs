//! PDF functions: sampled (0), exponential (2), stitching (3), PostScript (4).

use crate::document::Document;
use crate::object::{Dict, Object};
use crate::ps::PsProgram;
use std::sync::Arc;

#[derive(Debug)]
pub enum Function {
    Sampled {
        domain: Vec<(f64, f64)>,
        range: Vec<(f64, f64)>,
        size: Vec<usize>,
        encode: Vec<(f64, f64)>,
        decode: Vec<(f64, f64)>,
        samples: Vec<f32>,
    },
    Exponential {
        domain: (f64, f64),
        c0: Vec<f64>,
        c1: Vec<f64>,
        n: f64,
        range: Option<Vec<(f64, f64)>>,
    },
    Stitching {
        domain: (f64, f64),
        funcs: Vec<Arc<Function>>,
        bounds: Vec<f64>,
        encode: Vec<(f64, f64)>,
    },
    PostScript {
        domain: Vec<(f64, f64)>,
        range: Vec<(f64, f64)>,
        prog: Arc<PsProgram>,
        /// Compiled form for bulk evaluation (None if not statically analysable).
        fast: Option<Arc<crate::psc::Compiled>>,
    },
    /// An array of 1-output functions acting as one n-output function.
    Array(Vec<Arc<Function>>),
}

fn pairs(o: Option<&Object>) -> Option<Vec<(f64, f64)>> {
    let v = o?.f64_array()?;
    Some(v.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0], c[1])).collect())
}

fn interp(x: f64, x0: f64, x1: f64, y0: f64, y1: f64) -> f64 {
    if x1 == x0 {
        y0
    } else {
        y0 + (x - x0) * (y1 - y0) / (x1 - x0)
    }
}

impl Function {
    pub fn parse(doc: &Document, obj: &Object) -> Option<Function> {
        Self::parse_depth(doc, obj, 0)
    }

    /// Parse a PDF function, caching indirect functions by object reference on `doc`.
    pub fn parse_arc(doc: &Document, obj: &Object) -> Option<Arc<Function>> {
        Self::parse_arc_depth(doc, obj, 0)
    }

    fn parse_arc_depth(doc: &Document, obj: &Object, depth: u32) -> Option<Arc<Function>> {
        if depth > 16 {
            return None;
        }
        let key = obj.as_ref().or_else(|| obj.as_stream().and_then(|s| s.id));
        if let Some(id) = key {
            if let Some(hit) = doc.functions.lock().get(&id) {
                return hit.clone();
            }
        }
        let parsed = Self::parse_depth(doc, obj, depth).map(Arc::new);
        if let Some(id) = key {
            doc.functions.lock().insert(id, parsed.clone());
        }
        parsed
    }

    fn parse_depth(doc: &Document, obj: &Object, depth: u32) -> Option<Function> {
        if depth > 16 {
            return None;
        }
        let obj = doc.resolve(obj);
        if let Object::Array(a) = &obj {
            let fs: Vec<Arc<Function>> =
                a.iter().filter_map(|f| Self::parse_arc_depth(doc, f, depth + 1)).collect();
            if fs.is_empty() {
                return None;
            }
            return Some(Function::Array(fs));
        }
        if let Object::Name(n) = &obj {
            if n.as_bytes() == b"Identity" {
                return None;
            }
        }
        let d: &Dict = obj.as_dict()?;
        let r = |k: &str| d.get(k).map(|o| doc.resolve(o));
        let ft = r("FunctionType")?.as_i64()?;
        let domain = pairs(r("Domain").as_ref()).unwrap_or_else(|| vec![(0.0, 1.0)]);
        match ft {
            0 => {
                let s = obj.as_stream()?;
                let range = pairs(r("Range").as_ref())?;
                let size: Vec<usize> = r("Size")?.f64_array()?.iter().map(|v| v.max(1.0) as usize).collect();
                let bps = r("BitsPerSample")?.as_i64()? as u32;
                let encode = pairs(r("Encode").as_ref())
                    .unwrap_or_else(|| size.iter().map(|&s| (0.0, (s - 1) as f64)).collect());
                let decode = pairs(r("Decode").as_ref()).unwrap_or_else(|| range.clone());
                let data = doc.decode_stream(s).ok()?;
                let n_out = range.len();
                let total: usize = size.iter().product::<usize>().checked_mul(n_out)?;
                if total > 1 << 26 {
                    return None;
                }
                let maxv = if bps >= 32 { u32::MAX as f64 } else { ((1u64 << bps) - 1) as f64 };
                let mut samples = Vec::with_capacity(total);
                let mut bit = 0usize;
                for _ in 0..total {
                    let mut v: u64 = 0;
                    for _ in 0..bps {
                        let byte = data.get(bit / 8).copied().unwrap_or(0);
                        v = v << 1 | ((byte >> (7 - bit % 8)) & 1) as u64;
                        bit += 1;
                    }
                    samples.push((v as f64 / maxv) as f32);
                }
                Some(Function::Sampled { domain, range, size, encode, decode, samples })
            }
            2 => {
                let c0 = r("C0").and_then(|o| o.f64_array()).unwrap_or_else(|| vec![0.0]);
                let c1 = r("C1").and_then(|o| o.f64_array()).unwrap_or_else(|| vec![1.0]);
                let n = r("N").and_then(|o| o.as_f64()).unwrap_or(1.0);
                Some(Function::Exponential { domain: domain[0], c0, c1, n, range: pairs(r("Range").as_ref()) })
            }
            3 => {
                let fo = r("Functions")?;
                let funcs: Vec<Arc<Function>> = fo
                    .as_array()?
                    .iter()
                    .map(|f| Self::parse_arc_depth(doc, f, depth + 1))
                    .collect::<Option<_>>()?;
                let bounds = r("Bounds").and_then(|o| o.f64_array()).unwrap_or_default();
                let encode =
                    pairs(r("Encode").as_ref()).unwrap_or_else(|| funcs.iter().map(|_| (0.0, 1.0)).collect());
                Some(Function::Stitching { domain: domain[0], funcs, bounds, encode })
            }
            4 => {
                let s = obj.as_stream()?;
                let range = pairs(r("Range").as_ref())?;
                let code = doc.decode_stream(s).ok()?;
                let body = crate::ps::parse(&code)?;
                if crate::ps::underflows(&body, domain.len()) {
                    return None;
                }
                let prog = PsProgram::new(&body, domain.len(), range.len())?;
                let t = std::time::Instant::now();
                let fast = crate::psc::Compiled::compile(&body, &domain, range.len()).map(Arc::new);
                crate::trace("postscript compile", t);
                Some(Function::PostScript { domain, range, prog: Arc::new(prog), fast })
            }
            _ => None,
        }
    }

    pub fn n_out(&self) -> usize {
        match self {
            Function::Sampled { range, .. } => range.len(),
            Function::Exponential { c0, c1, .. } => c0.len().max(c1.len()),
            Function::Stitching { funcs, .. } => funcs.first().map(|f| f.n_out()).unwrap_or(0),
            Function::PostScript { range, .. } => range.len(),
            Function::Array(fs) => fs.len(),
        }
    }

    pub fn n_in(&self) -> usize {
        match self {
            Function::Sampled { domain, .. } | Function::PostScript { domain, .. } => domain.len(),
            Function::Array(fs) => fs.first().map(|f| f.n_in()).unwrap_or(1),
            _ => 1,
        }
    }

    /// Evaluate `pts` points at once: `inp` is pts x n_in, `out` is pts x n_out.
    pub fn eval_many(&self, inp: &[f64], out: &mut [f64], pts: usize) {
        if let Function::PostScript { domain, range, fast: Some(c), .. } = self {
            c.eval_many_clamped(inp, domain, range, out, pts);
            return;
        }
        let (ni, no) = (self.n_in(), self.n_out());
        for p in 0..pts {
            self.eval(&inp[p * ni..p * ni + ni], &mut out[p * no..p * no + no]);
        }
    }

    /// Evaluate into `out` (as many outputs as fit).
    pub fn eval(&self, input: &[f64], out: &mut [f64]) {
        match self {
            Function::Exponential { domain, c0, c1, n, range } => {
                let x = input.first().copied().unwrap_or(0.0).clamp(domain.0, domain.1);
                let xn = if *n == 1.0 { x } else { x.powf(*n) };
                for (i, o) in out.iter_mut().enumerate() {
                    let a = c0.get(i).copied().unwrap_or(0.0);
                    let b = c1.get(i).copied().unwrap_or(1.0);
                    let mut v = a + xn * (b - a);
                    if let Some(r) = range.as_ref().and_then(|r| r.get(i)) {
                        v = v.clamp(r.0, r.1);
                    }
                    *o = v;
                }
            }
            Function::Stitching { domain, funcs, bounds, encode } => {
                let x = input.first().copied().unwrap_or(0.0).clamp(domain.0, domain.1);
                let k = bounds.iter().take_while(|&&b| x >= b).count().min(funcs.len().saturating_sub(1));
                let lo = if k == 0 { domain.0 } else { bounds[k - 1] };
                let hi = if k < bounds.len() { bounds[k] } else { domain.1 };
                let (e0, e1) = encode.get(k).copied().unwrap_or((0.0, 1.0));
                let t = interp(x, lo, hi, e0, e1);
                if let Some(f) = funcs.get(k) {
                    f.eval(&[t], out);
                }
            }
            Function::Sampled { domain, range, size, encode, decode, samples } => {
                // More than 8 inputs: the rest stay at their first sample.
                let m = domain.len().min(8);
                let n = range.len();
                // Encoded, clamped sample coordinates.
                let mut e = [0f64; 8];
                for i in 0..m {
                    let x = input.get(i).copied().unwrap_or(0.0).clamp(domain[i].0, domain[i].1);
                    let v = interp(x, domain[i].0, domain[i].1, encode[i].0, encode[i].1);
                    e[i] = v.clamp(0.0, (size[i] - 1) as f64);
                }
                for (j, o) in out.iter_mut().enumerate().take(n) {
                    // Multilinear interpolation over the 2^m corners.
                    let mut acc = 0.0;
                    let corners = 1usize << m;
                    for c in 0..corners {
                        let mut w = 1.0;
                        let mut idx = 0usize;
                        let mut stride = 1usize;
                        for i in 0..m {
                            let f = e[i].floor();
                            let frac = e[i] - f;
                            let hi = (c >> i) & 1 == 1;
                            let coord = if hi { ((f as usize) + 1).min(size[i] - 1) } else { f as usize };
                            w *= if hi { frac } else { 1.0 - frac };
                            idx += coord * stride;
                            stride *= size[i];
                        }
                        if w != 0.0 {
                            acc += w * samples.get(idx * n + j).copied().unwrap_or(0.0) as f64;
                        }
                    }
                    let (d0, d1) = decode.get(j).copied().unwrap_or((0.0, 1.0));
                    *o = (d0 + acc * (d1 - d0)).clamp(range[j].0, range[j].1);
                }
            }
            Function::PostScript { domain, range, prog, .. } => {
                let mut inp = [0f64; 16];
                let m = domain.len().min(16);
                for i in 0..m {
                    inp[i] = input.get(i).copied().unwrap_or(0.0).clamp(domain[i].0, domain[i].1);
                }
                let mut res = [0f64; 16];
                let n = range.len().min(16);
                prog.run(&inp[..m], &mut res[..n]);
                for (j, o) in out.iter_mut().enumerate().take(n) {
                    *o = res[j].clamp(range[j].0, range[j].1);
                }
            }
            Function::Array(fs) => {
                for (o, f) in out.iter_mut().zip(fs) {
                    let mut v = [0.0];
                    f.eval(input, &mut v);
                    *o = v[0];
                }
            }
        }
    }
}
