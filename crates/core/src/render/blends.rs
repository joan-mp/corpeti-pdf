//! Blend modes other than normal, sixteen pixels at a time. Formulas for
//! premultiplied colors as Skia has them.

use crate::simd::{bytes, unbytes, F16};
use tiny_skia::BlendMode;

type V = F16;

#[inline(always)]
fn v(x: f32) -> V {
    V::splat(x)
}

#[inline(always)]
fn parts(p: &[u32; 16]) -> [V; 4] {
    bytes(p).map(|c| c * v(1.0 / 255.0))
}

/// Color by color, given source, backdrop and their alphas.
#[inline(always)]
fn apart(s: &[V; 4], d: &[V; 4], f: impl Fn(V, V, V, V) -> V) -> [V; 4] {
    let c = |k: usize| f(s[k], d[k], s[3], d[3]);
    [c(0), c(1), c(2), s[3] + d[3] * (v(1.0) - s[3])]
}

#[inline(always)]
fn lum(c: &[V; 3]) -> V {
    c[0] * v(0.30) + c[1] * v(0.59) + c[2] * v(0.11)
}

#[inline(always)]
fn low(c: &[V; 3]) -> V {
    c[0].min(c[1]).min(c[2])
}

#[inline(always)]
fn high(c: &[V; 3]) -> V {
    c[0].max(c[1]).max(c[2])
}

#[inline(always)]
fn times(c: &[V; 4], a: V) -> [V; 3] {
    [c[0] * a, c[1] * a, c[2] * a]
}

/// All colors together: `c` gets the saturation `sat`, if any, and the
/// luminosity `l`.
#[inline(always)]
fn together(s: &[V; 4], d: &[V; 4], mut c: [V; 3], sat: Option<V>, l: V) -> [V; 4] {
    let (sa, da, one) = (s[3], d[3], v(1.0));
    if let Some(sat) = sat {
        let (mn, mx) = (low(&c), high(&c));
        c = c.map(|c| V::pick(mx.same(mn), v(0.0), (c - mn) * sat / (mx - mn)));
    }
    let diff = l - lum(&c);
    c = c.map(|c| c + diff);
    let (mn, mx, l) = (low(&c), high(&c), lum(&c));
    let a = sa * da;
    let o = |k: usize| {
        let x = c[k];
        let x = V::pick(v(0.0).le(mn), x, l + (x - l) * l / (l - mn));
        let x = V::pick(a.lt(mx), l + (x - l) * (a - l) / (mx - l), x).max(v(0.0));
        s[k] * (one - da) + d[k] * (one - sa) + x
    };
    [o(0), o(1), o(2), sa + da - sa * da]
}

/// Blend `s` with `d`, as much of it as `k` says.
pub fn blend(mode: BlendMode, s: &[u32; 16], d: &mut [u32; 16], k: &[u8; 16]) {
    let (s, b) = (&parts(s), &parts(d));
    let rgb = |c: &[V; 4]| [c[0], c[1], c[2]];
    let sat = |c: &[V; 4], by: V| (high(&rgb(c)) - low(&rgb(c))) * by;
    let light = |c: &[V; 4], by: V| lum(&rgb(c)) * by;
    let (none, one, two, four) = (v(0.0), v(1.0), v(2.0), v(4.0));
    use BlendMode::*;
    let o = match mode {
        Multiply => apart(s, b, |s, d, sa, da| s * (one - da) + d * (one - sa) + s * d),
        Screen => apart(s, b, |s, d, _, _| s + d - s * d),
        Darken => apart(s, b, |s, d, sa, da| s + d - (s * da).max(d * sa)),
        Lighten => apart(s, b, |s, d, sa, da| s + d - (s * da).min(d * sa)),
        Difference => apart(s, b, |s, d, sa, da| s + d - two * (s * da).min(d * sa)),
        Exclusion => apart(s, b, |s, d, _, _| s + d - two * s * d),
        HardLight => apart(s, b, |s, d, sa, da| s * (one - da) + d * (one - sa) + V::pick((two * s).le(sa), two * s * d, sa * da - two * (da - d) * (sa - s))),
        Overlay => apart(s, b, |s, d, sa, da| s * (one - da) + d * (one - sa) + V::pick((two * d).le(da), two * s * d, sa * da - two * (da - d) * (sa - s))),
        ColorBurn => apart(s, b, |s, d, sa, da| {
            let mixed = sa * (da - da.min((da - d) * sa / s)) + s * (one - da) + d * (one - sa);
            V::pick(d.same(da), d + s * (one - da), V::pick(s.same(none), d * (one - sa), mixed))
        }),
        ColorDodge => apart(s, b, |s, d, sa, da| {
            let mixed = sa * da.min(d * sa / (sa - s)) + s * (one - da) + d * (one - sa);
            V::pick(d.same(none), s * (one - da), V::pick(s.same(sa), s + d * (one - sa), mixed))
        }),
        SoftLight => apart(s, b, |s, d, sa, da| {
            let m = V::pick(none.lt(da), d / da, none);
            let dark = d * (sa + (two * s - sa) * (one - m));
            let m4 = four * m;
            let g = V::pick((four * d).le(da), (m4 * m4 + m4) * (m - one) + v(7.0) * m, m.max(none).sqrt() - m);
            let light = d * sa + da * (two * s - sa) * g;
            s * (one - da) + d * (one - sa) + V::pick((two * s).le(sa), dark, light)
        }),
        Hue => together(s, b, times(s, s[3]), Some(sat(b, s[3])), light(b, s[3])),
        Saturation => together(s, b, times(b, s[3]), Some(sat(s, b[3])), light(b, s[3])),
        Color => together(s, b, times(s, b[3]), None, light(b, s[3])),
        Luminosity => together(s, b, times(b, s[3]), None, light(s, b[3])),
        _ => apart(s, b, |s, d, sa, _| s + d * (one - sa)),
    };
    let k = F16::from_bytes(k) * v(1.0 / 255.0);
    // Not a number becomes 0.
    let mix = |c: usize| (b[c] + (o[c] - b[c]) * k).max(none).min(one) * v(255.0) + v(0.5);
    *d = unbytes([mix(0), mix(1), mix(2), mix(3)]);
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
