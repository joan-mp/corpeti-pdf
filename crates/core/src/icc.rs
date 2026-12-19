//! ICC profiles and CIE-based color, converted to sRGB (relative
//! colorimetric, with black point compensation as printing readers do).

const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// A color space defined by measurement.
#[derive(Debug)]
pub struct Icc {
    pub n: usize,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Gray(Curve),
    /// One curve per component, then linear sRGB.
    Matrix([Curve; 3], [[f64; 3]; 3]),
    Table { pipe: Pipe, lab: Option<LabCode>, black: f64 },
}

#[derive(Debug, Clone, Copy)]
enum LabCode {
    /// 16-bit tables of version 2 profiles.
    Old16,
    Full,
}

#[derive(Debug, Clone)]
enum Curve {
    Gamma(f64),
    /// (g, a, b, c, d, e, f): x >= d ? (ax + b)^g + e : cx + f
    Para([f64; 7]),
    Table(Vec<f32>),
}

impl Curve {
    fn eval(&self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Curve::Gamma(g) if *g == 1.0 => x,
            Curve::Gamma(g) => x.powf(*g),
            Curve::Para([g, a, b, c, d, e, f]) => {
                if x >= *d {
                    (a * x + b).max(0.0).powf(*g) + e
                } else {
                    c * x + f
                }
            }
            Curve::Table(t) => {
                let p = x * (t.len() - 1) as f64;
                let i = (p as usize).min(t.len().saturating_sub(2));
                let (a, b) = (t[i] as f64, t[(i + 1).min(t.len() - 1)] as f64);
                a + (b - a) * (p - i as f64)
            }
        }
    }

    /// The curve at `p`, and how many bytes it takes.
    fn parse(d: &[u8], p: usize) -> Option<(Curve, usize)> {
        match d.get(p..p + 4)? {
            b"curv" => {
                let n = u32_at(d, p + 8)? as usize;
                let t = d.get(p + 12..(p + 12).checked_add(n.checked_mul(2)?)?)?;
                let v = |i: usize| u16::from_be_bytes([t[i * 2], t[i * 2 + 1]]);
                let c = match n {
                    0 => Curve::Gamma(1.0),
                    1 => Curve::Gamma(v(0) as f64 / 256.0),
                    _ => Curve::Table((0..n).map(|i| v(i) as f32 / 65535.0).collect()),
                };
                Some((c, 12 + n * 2))
            }
            b"para" => {
                let ty = u16_at(d, p + 8)?;
                let n = *[1usize, 3, 4, 5, 7].get(ty as usize)?;
                let mut v = [0f64; 7];
                for (i, v) in v.iter_mut().enumerate().take(n) {
                    *v = fixed(d, p + 12 + i * 4)?;
                }
                let [g, a, b, c, dd, e, f] = v;
                let c = match ty {
                    0 => Curve::Gamma(g),
                    1 if a != 0.0 => Curve::Para([g, a, b, 0.0, -b / a, 0.0, 0.0]),
                    2 if a != 0.0 => Curve::Para([g, a, b, 0.0, -b / a, c, c]),
                    3 => Curve::Para([g, a, b, c, dd, 0.0, 0.0]),
                    4 => Curve::Para([g, a, b, c, dd, e, f]),
                    _ => return None,
                };
                Some((c, 12 + n * 4))
            }
            _ => None,
        }
    }
}

/// Curves, a color table, curves, a matrix, curves; each optional.
#[derive(Debug, Default)]
struct Pipe {
    input: Vec<Curve>,
    grid: Vec<usize>,
    table: Vec<f32>,
    middle: Vec<Curve>,
    matrix: Option<[f64; 12]>,
    output: Vec<Curve>,
}

impl Pipe {
    fn eval(&self, c: &[f64]) -> [f64; 3] {
        let mut x = [0f64; 8];
        for (i, v) in c.iter().enumerate().take(8) {
            x[i] = self.input.get(i).map_or(v.clamp(0.0, 1.0), |f| f.eval(*v));
        }
        let mut o = [x[0], x[1], x[2]];
        if !self.table.is_empty() {
            o = simplex(&self.grid, &self.table, &x);
        }
        for (o, f) in o.iter_mut().zip(&self.middle) {
            *o = f.eval(*o);
        }
        if let Some(m) = &self.matrix {
            let v = o;
            for k in 0..3 {
                o[k] = m[k * 3] * v[0] + m[k * 3 + 1] * v[1] + m[k * 3 + 2] * v[2] + m[9 + k];
            }
        }
        for (o, f) in o.iter_mut().zip(&self.output) {
            *o = f.eval(*o);
        }
        o
    }

    fn parse(d: &[u8], n: usize) -> Option<(Pipe, bool)> {
        let ty = d.get(..4)?;
        let mut p = Pipe::default();
        if *d.get(8)? as usize != n || *d.get(9)? != 3 {
            return None;
        }
        match ty {
            b"mft1" | b"mft2" => {
                let g = *d.get(10)? as usize;
                let wide = ty == b"mft2";
                let (ni, no, mut at): (usize, usize, usize) = if wide { (u16_at(d, 48)? as usize, u16_at(d, 50)? as usize, 52) } else { (256, 256, 48) };
                if g < 2 || ni < 2 || no < 2 {
                    return None;
                }
                let mut take = |count: usize| -> Option<Vec<f32>> {
                    let size = count.checked_mul(1 + wide as usize)?;
                    let s = d.get(at..at.checked_add(size)?)?;
                    at += size;
                    Some(if wide { s.chunks(2).map(|b| u16::from_be_bytes([b[0], b[1]]) as f32 / 65535.0).collect() } else { s.iter().map(|&b| b as f32 / 255.0).collect() })
                };
                for _ in 0..n {
                    p.input.push(Curve::Table(take(ni)?));
                }
                p.grid = vec![g; n];
                p.table = take(g.checked_pow(n as u32)?.checked_mul(3)?)?;
                for _ in 0..3 {
                    p.output.push(Curve::Table(take(no)?));
                }
                Some((p, wide))
            }
            b"mAB " => {
                let off = |i: usize| u32_at(d, 12 + i * 4).map(|v| v as usize);
                let curves = |mut at: usize, count: usize| -> Option<Vec<Curve>> {
                    let mut v = Vec::new();
                    if at != 0 {
                        for _ in 0..count {
                            let (c, size) = Curve::parse(d, at)?;
                            v.push(c);
                            at += size.next_multiple_of(4);
                        }
                    }
                    Some(v)
                };
                p.output = curves(off(0)?, 3)?;
                let m = off(1)?;
                if m != 0 {
                    let mut v = [0f64; 12];
                    for (i, v) in v.iter_mut().enumerate() {
                        *v = fixed(d, m + i * 4)?;
                    }
                    p.matrix = Some(v);
                }
                p.middle = curves(off(2)?, 3)?;
                let t = off(3)?;
                if t != 0 {
                    p.grid = d.get(t..t + n)?.iter().map(|&g| g as usize).collect();
                    if p.grid.iter().any(|&g| g < 2) {
                        return None;
                    }
                    let count = p.grid.iter().try_fold(3usize, |a, &g| a.checked_mul(g))?;
                    let wide = *d.get(t + 16)? == 2;
                    let s = d.get(t + 20..(t + 20).checked_add(count.checked_mul(1 + wide as usize)?)?)?;
                    p.table = if wide { s.chunks(2).map(|b| u16::from_be_bytes([b[0], b[1]]) as f32 / 65535.0).collect() } else { s.iter().map(|&b| b as f32 / 255.0).collect() };
                } else if n != 3 {
                    return None;
                }
                p.input = curves(off(4)?, n)?;
                Some((p, false))
            }
            _ => None,
        }
    }
}

/// Interpolate a table of triples (last coordinate fastest) at `x` in 0..1,
/// within the simplex around it: n + 1 lookups instead of 2^n.
#[inline]
pub fn simplex(grid: &[usize], table: &[f32], x: &[f64]) -> [f64; 3] {
    let n = grid.len().min(8);
    let (mut base, mut stride) = (0, 3);
    let mut ax = [(0f32, 0usize); 8];
    for i in (0..n).rev() {
        let p = x[i].clamp(0.0, 1.0) as f32 * (grid[i] - 1) as f32;
        let c = (p as usize).min(grid[i] - 2);
        base += c * stride;
        ax[i] = (p - c as f32, stride);
        stride *= grid[i];
    }
    // Largest fraction first.
    for i in 1..n {
        let mut j = i;
        while j > 0 && ax[j].0 > ax[j - 1].0 {
            ax.swap(j, j - 1);
            j -= 1;
        }
    }
    let mut o = [0f32; 3];
    let mut left = 1.0;
    for &(f, s) in &ax[..n] {
        let w = left - f;
        for k in 0..3 {
            o[k] += w * table[base + k];
        }
        left = f;
        base += s;
    }
    for k in 0..3 {
        o[k] += left * table[base + k];
    }
    o.map(|v| v as f64)
}

fn u16_at(d: &[u8], p: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(p..p.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(d: &[u8], p: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(p..p.checked_add(4)?)?.try_into().ok()?))
}

fn fixed(d: &[u8], p: usize) -> Option<f64> {
    Some(u32_at(d, p)? as i32 as f64 / 65536.0)
}

fn encode(v: f64) -> f64 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// XYZ relative to D50 to linear sRGB.
const FROM_D50: [[f64; 3]; 3] = [[3.1338561, -1.6168667, -0.4906146], [-0.9787684, 1.9161415, 0.0334540], [0.0719453, -0.2289914, 1.4052427]];

fn mul(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

fn apply(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

/// Adapt XYZ seen under `white` to D50 (Bradford).
fn adapt(white: [f64; 3]) -> [[f64; 3]; 3] {
    const B: [[f64; 3]; 3] = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    const I: [[f64; 3]; 3] = [[0.9869929, -0.1470543, 0.1599627], [0.4323053, 0.5183603, 0.0492912], [-0.0085287, 0.0400428, 0.9684867]];
    let (s, d) = (apply(&B, white), apply(&B, D50));
    let scaled: [[f64; 3]; 3] = std::array::from_fn(|i| B[i].map(|v| if s[i].abs() > 1e-6 { v * d[i] / s[i] } else { v }));
    mul(&I, &scaled)
}

pub fn lab_to_xyz(l: f64, a: f64, b: f64) -> [f64; 3] {
    let fy = (l + 16.0) / 116.0;
    let g = |t: f64| if t > 6.0 / 29.0 { t * t * t } else { 108.0 / 841.0 * (t - 4.0 / 29.0) };
    [D50[0] * g(fy + a / 500.0), g(fy), D50[2] * g(fy - b / 200.0)]
}

pub fn lab_to_rgb(l: f64, a: f64, b: f64) -> [f64; 3] {
    apply(&FROM_D50, lab_to_xyz(l, a, b)).map(encode)
}

impl Icc {
    pub fn parse(d: &[u8], n: usize) -> Option<Icc> {
        let space = d.get(16..20)?;
        if d.get(36..40)? != b"acsp" || space != [&b"GRAY"[..], b"", b"RGB ", b"CMYK"][n.checked_sub(1).filter(|&i| i < 4)?] {
            return None;
        }
        let tag = |name: &[u8; 4]| {
            let count = (u32_at(d, 128)? as usize).min(200);
            (0..count).map(|i| 132 + i * 12).find(|&p| d.get(p..p + 4) == Some(name)).and_then(|p| {
                let (o, s) = (u32_at(d, p + 4)? as usize, u32_at(d, p + 8)? as usize);
                d.get(o..o.checked_add(s)?.min(d.len()))
            })
        };
        let curve = |t: &[u8; 4]| Curve::parse(tag(t)?, 0).map(|c| c.0);
        let table = || {
            let (pipe, old) = Pipe::parse(tag(b"A2B1").or_else(|| tag(b"A2B0"))?, n)?;
            let lab = (d.get(20..24)? == b"Lab ").then_some(if old { LabCode::Old16 } else { LabCode::Full });
            let mut icc = Icc { n, kind: Kind::Table { pipe, lab, black: 0.0 } };
            // The darkest mix, as a neutral.
            let dark = (0..1 << n).map(|k| icc.xyz(&std::array::from_fn::<f64, 8, _>(|i| (k >> i & 1) as f64)[..n])[1]).fold(1.0, f64::min);
            if let Kind::Table { black, .. } = &mut icc.kind {
                *black = dark.clamp(0.0, 0.1842);
            }
            Some(icc)
        };
        match n {
            1 => curve(b"kTRC").map(|c| Icc { n, kind: Kind::Gray(c) }).or_else(table),
            3 => table().or_else(|| {
                let col = |t| {
                    let t = tag(t)?;
                    Some([fixed(t, 8)?, fixed(t, 12)?, fixed(t, 16)?])
                };
                let c = [col(b"rXYZ")?, col(b"gXYZ")?, col(b"bXYZ")?];
                let m = std::array::from_fn(|i| std::array::from_fn(|j| c[j][i]));
                Some(Icc { n, kind: Kind::Matrix([curve(b"rTRC")?, curve(b"gTRC")?, curve(b"bTRC")?], mul(&FROM_D50, &m)) })
            }),
            _ => table(),
        }
    }

    pub fn cal_gray(gamma: f64) -> Icc {
        Icc { n: 1, kind: Kind::Gray(Curve::Gamma(gamma)) }
    }

    /// `m` holds the XYZ of each component in turn.
    pub fn cal_rgb(white: [f64; 3], gamma: [f64; 3], m: [f64; 9]) -> Icc {
        let m = std::array::from_fn(|i| std::array::from_fn(|j| m[j * 3 + i]));
        Icc { n: 3, kind: Kind::Matrix(gamma.map(Curve::Gamma), mul(&FROM_D50, &mul(&adapt(white), &m))) }
    }

    fn xyz(&self, c: &[f64]) -> [f64; 3] {
        let Kind::Table { pipe, lab, .. } = &self.kind else { return D50 };
        let v = pipe.eval(c);
        match lab {
            Some(LabCode::Full) => lab_to_xyz(v[0] * 100.0, v[1] * 255.0 - 128.0, v[2] * 255.0 - 128.0),
            Some(LabCode::Old16) => lab_to_xyz(v[0] * 100.0 * 65535.0 / 65280.0, v[1] * 65535.0 / 256.0 - 128.0, v[2] * 65535.0 / 256.0 - 128.0),
            None => v.map(|v| v * (1.0 + 32767.0 / 32768.0)),
        }
    }

    /// Convert to sRGB in 0..1.
    pub fn to_rgb(&self, c: &[f64]) -> [f64; 3] {
        let g = |i: usize| c.get(i).copied().unwrap_or(0.0);
        match &self.kind {
            Kind::Gray(f) => [encode(f.eval(g(0))); 3],
            Kind::Matrix(f, m) => apply(m, [f[0].eval(g(0)), f[1].eval(g(1)), f[2].eval(g(2))]).map(encode),
            Kind::Table { black, .. } => {
                let v = self.xyz(c);
                let v = std::array::from_fn(|i| (v[i] - black * D50[i]) / (1.0 - black));
                apply(&FROM_D50, v).map(encode)
            }
        }
    }

    /// Whether components are sRGB values already, to within what can be seen.
    pub fn is_srgb(&self) -> bool {
        let steps = if self.n == 1 { 32 } else { 4 };
        self.n != 4
            && (0..(steps + 1usize).pow(self.n as u32)).all(|k| {
                let c: [f64; 3] = std::array::from_fn(|i| (k / (steps + 1).pow(i as u32) % (steps + 1)) as f64 / steps as f64);
                let o = self.to_rgb(&c[..self.n]);
                (0..3).all(|i| (o[i] - c[i.min(self.n - 1)]).abs() <= 2.0 / 255.0)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibrated_srgb_is_close_to_srgb_and_simplex_is_linear() {
        let m = [0.4124, 0.2126, 0.0193, 0.3576, 0.7152, 0.1192, 0.1805, 0.0722, 0.9505];
        let c = Icc::cal_rgb([0.9505, 1.0, 1.089], [1.0; 3], m);
        let o = c.to_rgb(&[1.0, 0.2140411, 0.0]);
        assert!((o[0] - 1.0).abs() < 0.005 && (o[1] - 0.5).abs() < 0.005 && o[2] < 0.02, "{o:?}");
        let t: Vec<f32> = (0..8).flat_map(|i| [(i >> 2 & 1) as f32, (i >> 1 & 1) as f32, (i & 1) as f32]).collect();
        let o = simplex(&[2, 2, 2], &t, &[0.25, 0.75, 0.5]);
        assert!((o[0] - 0.25).abs() < 1e-6 && (o[1] - 0.75).abs() < 1e-6 && (o[2] - 0.5).abs() < 1e-6, "{o:?}");
        assert!(Icc::parse(&[0; 200], 3).is_none());
    }
}
