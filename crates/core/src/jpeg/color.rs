//! Colors at full size, and how they are given out.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Colors {
    /// As stored: gray, RGB or CMYK.
    Plain,
    /// Luminance and two differences, to RGB.
    Ycc,
    /// The same of inverted CMY, and K.
    Ycck,
}

/// A line of colors stored at half the width.
pub fn wider(from: &[u8], out: &mut [u8]) {
    let n = from.len();
    let at = |i: usize| from[i] as u32;
    let edge = |i: usize, j: usize, r: u32| ((3 * at(i) + at(j) + r) >> 2) as u8;
    (out[0], out[1]) = (from[0], edge(0, 1.min(n - 1), 2));
    for (o, s) in out[2..].as_chunks_mut::<2>().0.iter_mut().zip(from.windows(3)) {
        let c = 3 * s[1] as u16;
        *o = [((c + s[0] as u16 + 1) >> 2) as u8, ((c + s[2] as u16 + 2) >> 2) as u8];
    }
    (out[2 * n - 2], out[2 * n - 1]) = (edge(n - 1, n.saturating_sub(2), 1), from[n - 1]);
}

/// One of the two lines made of a line of colors, the one next to `near`.
pub fn taller(from: &[u8], near: &[u8], lower: bool, out: &mut [u8]) {
    let r = 1 + lower as u16;
    for ((o, &a), &b) in out.iter_mut().zip(from).zip(near) {
        *o = ((3 * a as u16 + b as u16 + r) >> 2) as u8;
    }
}

/// Both at once.
pub fn wider_taller(from: &[u8], near: &[u8], sums: &mut Vec<u16>, out: &mut [u8]) {
    let n = from.len();
    sums.clear();
    sums.extend(from.iter().zip(near).map(|(&a, &b)| 3 * a as u16 + b as u16));
    let edge = |i: usize, j: usize, r: u16| ((3 * sums[i] + sums[j] + r) >> 4) as u8;
    (out[0], out[1]) = (edge(0, 0, 8), edge(0, 1.min(n - 1), 7));
    for (o, s) in out[2..].as_chunks_mut::<2>().0.iter_mut().zip(sums.windows(3)) {
        let c = 3 * s[1];
        *o = [((c + s[0] + 8) >> 4) as u8, ((c + s[2] + 7) >> 4) as u8];
    }
    (out[2 * n - 2], out[2 * n - 1]) = (edge(n - 1, n.saturating_sub(2), 8), edge(n - 1, n - 1, 7));
}

#[inline(always)]
fn rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let (y, cb, cr) = (y as i32, cb as i32 - 128, cr as i32 - 128);
    let r = y + cr + ((26345 * cr + 32768) >> 16);
    let g = y - ((23401 * cr + 11277 * cb + 16383) >> 15);
    let b = y + cb + ((25297 * cb + 16384) >> 15);
    [r, g, b].map(|v| v.clamp(0, 255) as u8)
}

/// Three lines of samples as pixels.
#[inline(always)]
fn weave(of: &[[u8; 32]; 3], out: &mut [u8; 96]) {
    #[cfg(target_feature = "ssse3")]
    for half in 0..2 {
        use std::arch::x86_64::*;
        // Safety: the target has SSSE3, and 16 bytes are read and written each
        // time, at places within both.
        unsafe {
            let [r, g, b] = std::array::from_fn(|i| _mm_loadu_si128(of[i].as_ptr().add(half * 16).cast()));
            const fn places(from: usize, part: usize) -> [i8; 16] {
                let mut p = [-1; 16];
                let mut i = 0;
                while i < 16 {
                    let at = part * 16 + i;
                    if at % 3 == from {
                        p[i] = (at / 3) as i8;
                    }
                    i += 1;
                }
                p
            }
            const P: [[[i8; 16]; 3]; 3] = [
                [places(0, 0), places(1, 0), places(2, 0)],
                [places(0, 1), places(1, 1), places(2, 1)],
                [places(0, 2), places(1, 2), places(2, 2)],
            ];
            for (part, p) in P.iter().enumerate() {
                let pick = |v, i: usize| _mm_shuffle_epi8(v, _mm_loadu_si128(p[i].as_ptr().cast()));
                let all = _mm_or_si128(_mm_or_si128(pick(r, 0), pick(g, 1)), pick(b, 2));
                _mm_storeu_si128(out.as_mut_ptr().add(half * 48 + part * 16).cast(), all);
            }
        }
    }
    #[cfg(not(target_feature = "ssse3"))]
    for (i, o) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        *o = [of[0][i], of[1][i], of[2][i]];
    }
}

/// A line of samples of every component, one after the other for each pixel.
pub fn join(of: &[&[u8]], colors: Colors, out: &mut [u8]) {
    match (of, colors) {
        ([y, cb, cr], Colors::Ycc) => {
            let n = out.len() / 3;
            let mut at = 0;
            while at + 32 <= n {
                let part = |of: &[u8]| -> [u8; 32] { of[at..at + 32].try_into().unwrap() };
                let (y, cb, cr) = (part(y), part(cb), part(cr));
                let mut of = [[0; 32]; 3];
                for i in 0..32 {
                    [of[0][i], of[1][i], of[2][i]] = rgb(y[i], cb[i], cr[i]);
                }
                weave(&of, (&mut out[at * 3..][..96]).try_into().unwrap());
                at += 32;
            }
            for i in at..n {
                out[i * 3..][..3].copy_from_slice(&rgb(y[i], cb[i], cr[i]));
            }
        }
        ([y, cb, cr, k], Colors::Ycck) => {
            for ((((o, &y), &cb), &cr), &k) in out.as_chunks_mut::<4>().0.iter_mut().zip(*y).zip(*cb).zip(*cr).zip(*k) {
                let [r, g, b] = rgb(y, cb, cr);
                *o = [255 - r, 255 - g, 255 - b, k];
            }
        }
        ([a, b, c], _) => {
            for (((o, &a), &b), &c) in out.as_chunks_mut::<3>().0.iter_mut().zip(*a).zip(*b).zip(*c) {
                *o = [a, b, c];
            }
        }
        ([a, b, c, d], _) => {
            for ((((o, &a), &b), &c), &d) in out.as_chunks_mut::<4>().0.iter_mut().zip(*a).zip(*b).zip(*c).zip(*d) {
                *o = [a, b, c, d];
            }
        }
        _ => out.copy_from_slice(&of[0][..out.len()]),
    }
}
