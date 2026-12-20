//! From frequencies to samples.

/// Places in zigzag order, and where values past the end go in broken files.
pub const ORDER: [u8; 80] = {
    let mut o = [63; 80];
    let (mut x, mut y, mut i) = (0i32, 0i32, 0);
    while i < 64 {
        o[i] = (y * 8 + x) as u8;
        let up = (x + y) % 2 == 0;
        if up {
            if x == 7 {
                y += 1;
            } else if y == 0 {
                x += 1;
            } else {
                x += 1;
                y -= 1;
            }
        } else if y == 7 {
            x += 1;
        } else if x == 0 {
            y += 1;
        } else {
            x -= 1;
            y += 1;
        }
        i += 1;
    }
    o
};

/// Fraction bits of sums.
const FRAC: u32 = 14;

/// What one unit at each place of a block adds to each of `N` samples, its
/// step included: the average of the picture over the area of the sample.
pub struct Adds<const N: usize>(pub Box<[[i32; N]; 80]>);

impl<const N: usize> Adds<N> {
    /// Of `w` x `h` samples a block.
    pub fn new(steps: &[u16; 64], w: usize, h: usize) -> Adds<N> {
        let mut t = Box::new([[0; N]; 80]);
        // A wave over 8 places, averaged over `8 / n` of them.
        let wave = |n: usize, i: usize, f: usize| -> f64 {
            let each = 8 / n.min(8);
            let at = |x: f64| (std::f64::consts::PI * f as f64 * (2.0 * x + 1.0) / 16.0).cos();
            let sum: f64 = if n == 8 || n == 4 || n == 2 || n == 1 {
                (0..each).map(|j| at((i * each + j) as f64)).sum::<f64>() / each as f64
            } else if f < n {
                // Sizes that don't divide 8 get the lower frequencies alone.
                (std::f64::consts::PI * f as f64 * (2 * i + 1) as f64 / (2 * n) as f64).cos()
            } else {
                0.0
            };
            sum * if f == 0 { 0.5f64.sqrt() } else { 1.0 }
        };
        let of = |n: usize| -> Vec<[f64; 8]> { (0..n).map(|i| std::array::from_fn(|f| wave(n, i, f))).collect() };
        let (across, down) = (of(w), of(h));
        for (k, row) in t[..64].iter_mut().enumerate() {
            let (x, y) = (ORDER[k] as usize % 8, ORDER[k] as usize / 8);
            let step = steps[k] as f64 * (1 << FRAC) as f64 / 4.0;
            for (i, v) in row[..w * h].iter_mut().enumerate() {
                *v = (step * across[i % w][x] * down[i / w][y]).round() as i32;
            }
        }
        Adds(t)
    }
}

#[inline(always)]
pub fn settle<const N: usize>(sum: &[i32; N]) -> [u8; N] {
    let mut out = [0; N];
    for (o, s) in out.iter_mut().zip(sum) {
        *o = (s.wrapping_add((128 << FRAC) + (1 << (FRAC - 1))) >> FRAC).clamp(0, 255) as u8;
    }
    out
}

pub use eight::Eight;

/// Eight whole numbers at once. Compilers don't find a good way by themselves
/// for something as long as the transform.
#[cfg(target_feature = "avx2")]
mod eight {
    use std::arch::x86_64::*;

    #[derive(Clone, Copy)]
    pub struct Eight(__m256i);

    // Safety of all here: the target has AVX2, and no memory is touched but
    // by the two that take and give arrays of the same size.
    impl Eight {
        #[inline(always)]
        pub fn from(v: &[i32; 8]) -> Eight {
            Eight(unsafe { _mm256_loadu_si256(v.as_ptr().cast()) })
        }

        #[inline(always)]
        pub fn all(v: i32) -> Eight {
            Eight(unsafe { _mm256_set1_epi32(v) })
        }

        #[inline(always)]
        pub fn add(self, o: Eight) -> Eight {
            Eight(unsafe { _mm256_add_epi32(self.0, o.0) })
        }

        #[inline(always)]
        pub fn sub(self, o: Eight) -> Eight {
            Eight(unsafe { _mm256_sub_epi32(self.0, o.0) })
        }

        #[inline(always)]
        pub fn mul(self, k: i32) -> Eight {
            Eight(unsafe { _mm256_mullo_epi32(self.0, _mm256_set1_epi32(k)) })
        }

        #[inline(always)]
        pub fn down<const N: i32>(self) -> Eight {
            Eight(unsafe { _mm256_srai_epi32::<N>(self.0) })
        }

        /// Rows as columns.
        #[inline(always)]
        pub fn turn(v: [Eight; 8]) -> [Eight; 8] {
            unsafe {
                let v = v.map(|v| v.0);
                let (a0, a1) = (_mm256_unpacklo_epi32(v[0], v[1]), _mm256_unpackhi_epi32(v[0], v[1]));
                let (a2, a3) = (_mm256_unpacklo_epi32(v[2], v[3]), _mm256_unpackhi_epi32(v[2], v[3]));
                let (a4, a5) = (_mm256_unpacklo_epi32(v[4], v[5]), _mm256_unpackhi_epi32(v[4], v[5]));
                let (a6, a7) = (_mm256_unpacklo_epi32(v[6], v[7]), _mm256_unpackhi_epi32(v[6], v[7]));
                let (b0, b1) = (_mm256_unpacklo_epi64(a0, a2), _mm256_unpackhi_epi64(a0, a2));
                let (b2, b3) = (_mm256_unpacklo_epi64(a1, a3), _mm256_unpackhi_epi64(a1, a3));
                let (b4, b5) = (_mm256_unpacklo_epi64(a4, a6), _mm256_unpackhi_epi64(a4, a6));
                let (b6, b7) = (_mm256_unpacklo_epi64(a5, a7), _mm256_unpackhi_epi64(a5, a7));
                let low = |a, b| Eight(_mm256_permute2x128_si256::<0x20>(a, b));
                let high = |a, b| Eight(_mm256_permute2x128_si256::<0x31>(a, b));
                [low(b0, b4), low(b1, b5), low(b2, b6), low(b3, b7), high(b0, b4), high(b1, b5), high(b2, b6), high(b3, b7)]
            }
        }

        /// Cut to 0..=255.
        #[inline(always)]
        pub fn bytes(self) -> [u8; 8] {
            unsafe {
                let half = _mm_packs_epi32(_mm256_castsi256_si128(self.0), _mm256_extracti128_si256::<1>(self.0));
                (_mm_cvtsi128_si64(_mm_packus_epi16(half, half)) as u64).to_le_bytes()
            }
        }
    }
}

#[cfg(not(target_feature = "avx2"))]
mod eight {
    #[derive(Clone, Copy)]
    pub struct Eight([i32; 8]);

    impl Eight {
        pub fn from(v: &[i32; 8]) -> Eight {
            Eight(*v)
        }

        pub fn all(v: i32) -> Eight {
            Eight([v; 8])
        }

        #[inline(always)]
        fn with(self, o: Eight, f: impl Fn(i32, i32) -> i32) -> Eight {
            let mut out = [0; 8];
            for i in 0..8 {
                out[i] = f(self.0[i], o.0[i]);
            }
            Eight(out)
        }

        #[inline(always)]
        pub fn add(self, o: Eight) -> Eight {
            self.with(o, i32::wrapping_add)
        }

        #[inline(always)]
        pub fn sub(self, o: Eight) -> Eight {
            self.with(o, i32::wrapping_sub)
        }

        #[inline(always)]
        pub fn mul(self, k: i32) -> Eight {
            self.with(self, |a, _| a.wrapping_mul(k))
        }

        #[inline(always)]
        pub fn down<const N: i32>(self) -> Eight {
            self.with(self, |a, _| a >> N)
        }

        pub fn turn(v: [Eight; 8]) -> [Eight; 8] {
            std::array::from_fn(|r| Eight(std::array::from_fn(|c| v[c].0[r])))
        }

        pub fn bytes(self) -> [u8; 8] {
            self.0.map(|v| v.clamp(0, 255) as u8)
        }
    }
}

/// One direction of the transform, for eight lines side by side. Exact
/// integer steps, the same as those of libjpeg ("islow").
#[inline(always)]
fn pass<const SHIFT: i32>(v: [Eight; 8], round: i32) -> [Eight; 8] {
    let p1 = v[2].add(v[6]).mul(4433);
    let (t2, t3) = (p1.add(v[6].mul(-15137)), p1.add(v[2].mul(6270)));
    let round = Eight::all(round);
    let t0 = v[0].add(v[4]).mul(1 << 13).add(round);
    let t1 = v[0].sub(v[4]).mul(1 << 13).add(round);
    let (e0, e1, e2, e3) = (t0.add(t3), t1.add(t2), t1.sub(t2), t0.sub(t3));
    let (p3, p4) = (v[7].add(v[3]), v[5].add(v[1]));
    let p5 = p3.add(p4).mul(9633);
    let p1 = p5.add(v[7].add(v[1]).mul(-7373));
    let p2 = p5.add(v[5].add(v[3]).mul(-20995));
    let (p3, p4) = (p3.mul(-16069), p4.mul(-3196));
    let o0 = v[1].mul(12299).add(p1).add(p4);
    let o1 = v[3].mul(25172).add(p2).add(p3);
    let o2 = v[5].mul(16819).add(p2).add(p4);
    let o3 = v[7].mul(2446).add(p1).add(p3);
    [
        e0.add(o0).down::<SHIFT>(),
        e1.add(o1).down::<SHIFT>(),
        e2.add(o2).down::<SHIFT>(),
        e3.add(o3).down::<SHIFT>(),
        e3.sub(o3).down::<SHIFT>(),
        e2.sub(o2).down::<SHIFT>(),
        e1.sub(o1).down::<SHIFT>(),
        e0.sub(o0).down::<SHIFT>(),
    ]
}

/// All 64 samples of a block, from values with their steps applied.
#[inline(always)]
pub fn whole(v: &[i32; 64], out: &mut [u8], stride: usize) {
    let mut lines = [Eight::all(0); 8];
    for (l, v) in lines.iter_mut().zip(v.as_chunks().0) {
        *l = Eight::from(v);
    }
    let v = pass::<11>(lines, 1 << 10);
    let v = Eight::turn(pass::<18>(Eight::turn(v), (1 << 17) + (128 << 18)));
    for (y, row) in v.into_iter().enumerate() {
        out[y * stride..][..8].copy_from_slice(&row.bytes());
    }
}

/// A block of one color.
#[inline(always)]
pub fn flat(first: i32, out: &mut [u8], stride: usize) {
    let v = (first.wrapping_add(4 + 1024) >> 3).clamp(0, 255) as u8;
    for y in 0..8 {
        out[y * stride..][..8].fill(v);
    }
}
