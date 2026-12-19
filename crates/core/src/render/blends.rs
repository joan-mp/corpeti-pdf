//! Blend modes other than normal, sixteen pixels at a time. Plain loops over
//! arrays, without branches: the compiler makes vectors of them. Formulas
//! for premultiplied colors as Skia has them.

use tiny_skia::BlendMode;

type V = [f32; 16];

#[inline(always)]
fn each(f: impl Fn(usize) -> f32) -> V {
    let mut v = [0.0; 16];
    for i in 0..16 {
        v[i] = f(i);
    }
    v
}

#[inline(always)]
fn pick(c: bool, a: f32, b: f32) -> f32 {
    if c {
        a
    } else {
        b
    }
}

#[inline(always)]
fn parts(p: &[u32; 16]) -> [V; 4] {
    std::array::from_fn(|c| each(|i| (p[i] >> (8 * c) & 255) as f32 * (1.0 / 255.0)))
}

/// Color by color, given source, backdrop and their alphas.
#[inline(always)]
fn apart(s: &[V; 4], d: &[V; 4], f: impl Fn(f32, f32, f32, f32) -> f32) -> [V; 4] {
    let mut o: [V; 4] = std::array::from_fn(|c| each(|i| f(s[c][i], d[c][i], s[3][i], d[3][i])));
    o[3] = each(|i| s[3][i] + d[3][i] * (1.0 - s[3][i]));
    o
}

#[inline(always)]
fn lum(c: &[V; 3], i: usize) -> f32 {
    c[0][i] * 0.30 + c[1][i] * 0.59 + c[2][i] * 0.11
}

#[inline(always)]
fn low(c: &[V; 3], i: usize) -> f32 {
    c[0][i].min(c[1][i]).min(c[2][i])
}

#[inline(always)]
fn high(c: &[V; 3], i: usize) -> f32 {
    c[0][i].max(c[1][i]).max(c[2][i])
}

#[inline(always)]
fn times(c: &[V; 4], a: &V) -> [V; 3] {
    std::array::from_fn(|k| each(|i| c[k][i] * a[i]))
}

/// All colors together: `c` gets the saturation `sat`, if any, and the
/// luminosity `l`.
#[inline(always)]
fn together(s: &[V; 4], d: &[V; 4], mut c: [V; 3], sat: Option<V>, l: V) -> [V; 4] {
    let (sa, da) = (&s[3], &d[3]);
    if let Some(sat) = sat {
        let (mn, mx) = (each(|i| low(&c, i)), each(|i| high(&c, i)));
        c = std::array::from_fn(|k| each(|i| pick(mx[i] == mn[i], 0.0, (c[k][i] - mn[i]) * sat[i] / (mx[i] - mn[i]))));
    }
    let diff = each(|i| l[i] - lum(&c, i));
    c = std::array::from_fn(|k| each(|i| c[k][i] + diff[i]));
    let (mn, mx, l) = (each(|i| low(&c, i)), each(|i| high(&c, i)), each(|i| lum(&c, i)));
    let mut o = [[0.0; 16]; 4];
    for k in 0..3 {
        o[k] = each(|i| {
            let (v, a) = (c[k][i], sa[i] * da[i]);
            let v = pick(mn[i] >= 0.0, v, l[i] + (v - l[i]) * l[i] / (l[i] - mn[i]));
            let v = pick(mx[i] > a, l[i] + (v - l[i]) * (a - l[i]) / (mx[i] - l[i]), v).max(0.0);
            s[k][i] * (1.0 - da[i]) + d[k][i] * (1.0 - sa[i]) + v
        });
    }
    o[3] = each(|i| sa[i] + da[i] - sa[i] * da[i]);
    o
}

/// Blend `s` with `d`, as much of it as `k` says.
pub fn blend(mode: BlendMode, s: &[u32; 16], d: &mut [u32; 16], k: &[u8; 16]) {
    let (s, b) = (&parts(s), &parts(d));
    let rgb = |c: &[V; 4]| [c[0], c[1], c[2]];
    let sat = |c: &[V; 4], by: &V| {
        let c = rgb(c);
        each(|i| (high(&c, i) - low(&c, i)) * by[i])
    };
    let light = |c: &[V; 4], by: &V| {
        let c = rgb(c);
        each(|i| lum(&c, i) * by[i])
    };
    use BlendMode::*;
    let o = match mode {
        Multiply => apart(s, b, |s, d, sa, da| s * (1.0 - da) + d * (1.0 - sa) + s * d),
        Screen => apart(s, b, |s, d, _, _| s + d - s * d),
        Darken => apart(s, b, |s, d, sa, da| s + d - (s * da).max(d * sa)),
        Lighten => apart(s, b, |s, d, sa, da| s + d - (s * da).min(d * sa)),
        Difference => apart(s, b, |s, d, sa, da| s + d - 2.0 * (s * da).min(d * sa)),
        Exclusion => apart(s, b, |s, d, _, _| s + d - 2.0 * s * d),
        HardLight => apart(s, b, |s, d, sa, da| s * (1.0 - da) + d * (1.0 - sa) + pick(2.0 * s <= sa, 2.0 * s * d, sa * da - 2.0 * (da - d) * (sa - s))),
        Overlay => apart(s, b, |s, d, sa, da| s * (1.0 - da) + d * (1.0 - sa) + pick(2.0 * d <= da, 2.0 * s * d, sa * da - 2.0 * (da - d) * (sa - s))),
        ColorBurn => apart(s, b, |s, d, sa, da| {
            let mixed = sa * (da - da.min((da - d) * sa / s)) + s * (1.0 - da) + d * (1.0 - sa);
            pick(d == da, d + s * (1.0 - da), pick(s == 0.0, d * (1.0 - sa), mixed))
        }),
        ColorDodge => apart(s, b, |s, d, sa, da| {
            let mixed = sa * da.min(d * sa / (sa - s)) + s * (1.0 - da) + d * (1.0 - sa);
            pick(d == 0.0, s * (1.0 - da), pick(s == sa, s + d * (1.0 - sa), mixed))
        }),
        SoftLight => apart(s, b, |s, d, sa, da| {
            let m = pick(da > 0.0, d / da, 0.0);
            let dark = d * (sa + (2.0 * s - sa) * (1.0 - m));
            let m4 = 4.0 * m;
            let g = pick(4.0 * d <= da, (m4 * m4 + m4) * (m - 1.0) + 7.0 * m, m.max(0.0).sqrt() - m);
            let light = d * sa + da * (2.0 * s - sa) * g;
            s * (1.0 - da) + d * (1.0 - sa) + pick(2.0 * s <= sa, dark, light)
        }),
        Hue => together(s, b, times(s, &s[3]), Some(sat(b, &s[3])), light(b, &s[3])),
        Saturation => together(s, b, times(b, &s[3]), Some(sat(s, &b[3])), light(b, &s[3])),
        Color => together(s, b, times(s, &b[3]), None, light(b, &s[3])),
        Luminosity => together(s, b, times(b, &s[3]), None, light(s, &b[3])),
        _ => apart(s, b, |s, d, sa, _| s + d * (1.0 - sa)),
    };
    let mut out = [0u32; 16];
    for c in 0..4 {
        for i in 0..16 {
            let k = k[i] as f32 * (1.0 / 255.0);
            let v = b[c][i] + (o[c][i] - b[c][i]) * k;
            // Not a number becomes 0 here. A plain conversion makes a vector.
            let v = pick(v > 0.0, v, 0.0);
            let v = pick(v < 1.0, v, 1.0) * 255.0 + 0.5;
            // SAFETY: between 0.5 and 255.5.
            out[i] |= (unsafe { v.to_int_unchecked::<i32>() } as u32) << (8 * c);
        }
    }
    *d = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{Pixmap, PixmapPaint, Transform};

    /// As tiny-skia does it, but for rounding.
    #[test]
    fn as_before() {
        use BlendMode::*;
        let mut seed = 5u64;
        let mut pixel = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let v = (seed >> 24) as u32;
            let a = [0, 255, 255, v >> 24][(seed >> 60) as usize % 4];
            u32::from_le_bytes([0, 1, 2].map(|c| ((v >> (8 * c) & 255) * a / 255) as u8).into_iter().chain([a as u8]).collect::<Vec<_>>().try_into().unwrap())
        };
        for mode in [Multiply, Screen, Overlay, Darken, Lighten, ColorDodge, ColorBurn, HardLight, SoftLight, Difference, Exclusion, Hue, Saturation, Color, Luminosity] {
            let mut off = 0;
            for _ in 0..200 {
                let (s, mut d): ([u32; 16], [u32; 16]) = (std::array::from_fn(|_| pixel()), std::array::from_fn(|_| pixel()));
                let map = |p: &[u32; 16]| Pixmap::from_vec(p.iter().flat_map(|p| p.to_le_bytes()).collect(), tiny_skia::IntSize::from_wh(16, 1).unwrap()).unwrap();
                let mut want = map(&d);
                want.draw_pixmap(0, 0, map(&s).as_ref(), &PixmapPaint { opacity: 1.0, blend_mode: mode, quality: tiny_skia::FilterQuality::Nearest }, Transform::identity(), None);
                blend(mode, &s, &mut d, &[255; 16]);
                let got: Vec<u8> = d.iter().flat_map(|p| p.to_le_bytes()).collect();
                off += got.iter().zip(want.data()).filter(|(a, b)| a.abs_diff(**b) > 2).count();
            }
            // Where a division is by next to nothing, tiny-skia's is rough.
            assert!(off < 60, "{mode:?}: {off}");
        }
    }
}
