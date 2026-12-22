//! Sixteen floats or eight doubles at once. Loops over plain arrays may become
//! vectors, or not: whether they do changes with code that has nothing to do
//! with them, and what does not is ten times as slow. Also, a value carried
//! from one step to the next tends to live on the stack, where each step waits
//! for the store of the one before. These stay in registers.

#[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
mod imp {
    use std::arch::x86_64::*;

    macro_rules! vector {
        ($name:ident, $v:ty, $e:ty, $n:literal, $mask:ident, $set:ident, $load:ident, $store:ident, $max:ident, $min:ident, $fma:ident, $add:ident, $sub:ident, $mul:ident, $div:ident, $sqrt:ident, $cmp:ident, $blend:ident) => {
            #[derive(Clone, Copy)]
            pub struct $name(pub(super) $v);
            // SAFETY, of all below: the module is only there with AVX-512.
            #[allow(dead_code)]
            impl $name {
                #[inline(always)]
                pub fn splat(v: $e) -> $name {
                    $name(unsafe { $set(v) })
                }
                #[inline(always)]
                pub fn load(a: &[$e; $n]) -> $name {
                    $name(unsafe { $load(a.as_ptr()) })
                }
                #[inline(always)]
                pub fn store(self, a: &mut [$e; $n]) {
                    unsafe { $store(a.as_mut_ptr(), self.0) }
                }
                /// The other one, if one is not a number.
                #[inline(always)]
                pub fn max(self, o: $name) -> $name {
                    $name(unsafe { $max(self.0, o.0) })
                }
                #[inline(always)]
                pub fn min(self, o: $name) -> $name {
                    $name(unsafe { $min(self.0, o.0) })
                }
                /// self * b + c
                #[inline(always)]
                pub fn mul_add(self, b: $name, c: $name) -> $name {
                    $name(unsafe { $fma(self.0, b.0, c.0) })
                }
                #[inline(always)]
                pub(super) fn add_(self, o: $name) -> $name {
                    $name(unsafe { $add(self.0, o.0) })
                }
                #[inline(always)]
                pub(super) fn sub_(self, o: $name) -> $name {
                    $name(unsafe { $sub(self.0, o.0) })
                }
                #[inline(always)]
                pub(super) fn mul_(self, o: $name) -> $name {
                    $name(unsafe { $mul(self.0, o.0) })
                }
                #[inline(always)]
                pub(super) fn div_(self, o: $name) -> $name {
                    $name(unsafe { $div(self.0, o.0) })
                }
                #[inline(always)]
                pub fn sqrt(self) -> $name {
                    $name(unsafe { $sqrt(self.0) })
                }
                /// No for what is not a number, as in all of these.
                #[inline(always)]
                pub fn lt(self, o: $name) -> $mask {
                    unsafe { $cmp::<_CMP_LT_OQ>(self.0, o.0) }
                }
                #[inline(always)]
                pub fn le(self, o: $name) -> $mask {
                    unsafe { $cmp::<_CMP_LE_OQ>(self.0, o.0) }
                }
                #[inline(always)]
                pub fn same(self, o: $name) -> $mask {
                    unsafe { $cmp::<_CMP_EQ_OQ>(self.0, o.0) }
                }
                #[inline(always)]
                pub fn pick(m: $mask, yes: $name, no: $name) -> $name {
                    $name(unsafe { $blend(m, no.0, yes.0) })
                }
            }
        };
    }
    /// Yes or no for each.
    pub type M16 = __mmask16;
    pub type M8 = __mmask8;
    vector!(F16, __m512, f32, 16, M16, _mm512_set1_ps, _mm512_loadu_ps, _mm512_storeu_ps, _mm512_max_ps, _mm512_min_ps, _mm512_fmadd_ps, _mm512_add_ps, _mm512_sub_ps, _mm512_mul_ps, _mm512_div_ps, _mm512_sqrt_ps, _mm512_cmp_ps_mask, _mm512_mask_blend_ps);
    vector!(D8, __m512d, f64, 8, M8, _mm512_set1_pd, _mm512_loadu_pd, _mm512_storeu_pd, _mm512_max_pd, _mm512_min_pd, _mm512_fmadd_pd, _mm512_add_pd, _mm512_sub_pd, _mm512_mul_pd, _mm512_div_pd, _mm512_sqrt_pd, _mm512_cmp_pd_mask, _mm512_mask_blend_pd);

    /// The four bytes of each number.
    #[inline(always)]
    pub fn bytes(p: &[u32; 16]) -> [F16; 4] {
        // SAFETY: as above.
        unsafe {
            let (p, low) = (_mm512_loadu_si512(p.as_ptr().cast()), _mm512_set1_epi32(255));
            let f = |v| F16(_mm512_cvtepi32_ps(v));
            [f(_mm512_and_si512(p, low)), f(_mm512_and_si512(_mm512_srli_epi32::<8>(p), low)), f(_mm512_and_si512(_mm512_srli_epi32::<16>(p), low)), f(_mm512_srli_epi32::<24>(p))]
        }
    }

    /// Back again, without their fractions. All have to be in 0..256.
    #[inline(always)]
    pub fn unbytes(v: [F16; 4]) -> [u32; 16] {
        let mut out = [0; 16];
        // SAFETY: as above.
        unsafe {
            let i = |k: usize| _mm512_cvttps_epi32(v[k].0);
            let (a, b) = (_mm512_or_si512(i(0), _mm512_slli_epi32::<8>(i(1))), _mm512_or_si512(_mm512_slli_epi32::<16>(i(2)), _mm512_slli_epi32::<24>(i(3))));
            _mm512_storeu_si512(out.as_mut_ptr().cast(), _mm512_or_si512(a, b));
        }
        out
    }

    /// Sixteen pixels that lie `step` apart in two rows, from `at` on, in
    /// 1/65536 of a pixel. Both neighbors are kept in 0..=most, which is below
    /// 32, and mixed, if `smooth`; `down` / 256 of the lower row too.
    #[inline(always)]
    pub fn stretch(rows: [&[[u8; 4]; 32]; 2], at: i32, step: i32, most: i32, smooth: bool, down: u32) -> [[u8; 4]; 16] {
        let mut out = [[0; 4]; 16];
        // SAFETY: as above, and each row has both halves.
        unsafe {
            let n = |v: i32| _mm512_set1_epi32(v);
            let count = _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
            let x = _mm512_add_epi32(n(at), _mm512_mullo_epi32(count, n(step)));
            let left = _mm512_srai_epi32::<16>(x);
            let keep = |v| _mm512_min_epi32(_mm512_max_epi32(v, _mm512_setzero_si512()), n(most));
            let (i, k) = (keep(left), keep(_mm512_add_epi32(left, n(1))));
            let part = |row: &[[u8; 4]; 32]| (_mm512_loadu_si512(row.as_ptr().cast()), _mm512_loadu_si512(row.as_ptr().add(16).cast()));
            let (a, b) = part(rows[0]);
            let mut v = _mm512_permutex2var_epi32(a, i, b);
            if smooth {
                // Two channels at a time, in 16 bits each.
                let m = n(0x00ff00ff);
                let mix = |p, q, f| {
                    let g = _mm512_sub_epi16(_mm512_set1_epi16(256), f);
                    let two = |p, q| _mm512_add_epi16(_mm512_add_epi16(_mm512_mullo_epi16(p, g), _mm512_mullo_epi16(q, f)), _mm512_set1_epi16(128));
                    let low = _mm512_srli_epi16::<8>(two(_mm512_and_si512(p, m), _mm512_and_si512(q, m)));
                    let high = two(_mm512_srli_epi16::<8>(p), _mm512_srli_epi16::<8>(q));
                    _mm512_or_si512(low, _mm512_andnot_si512(m, high))
                };
                let f = _mm512_and_si512(_mm512_srli_epi32::<8>(x), n(255));
                let f = _mm512_or_si512(f, _mm512_slli_epi32::<16>(f));
                let (c, d) = part(rows[1]);
                let top = mix(v, _mm512_permutex2var_epi32(a, k, b), f);
                let low = mix(_mm512_permutex2var_epi32(c, i, d), _mm512_permutex2var_epi32(c, k, d), f);
                v = mix(top, low, _mm512_set1_epi16(down as i16));
            }
            _mm512_storeu_si512(out.as_mut_ptr().cast(), v);
        }
        out
    }

    /// Sixteen pixels sampled at `(bx + (sx + i * dx) / 65536, by + (sy + i * dy) / 65536)`,
    /// clamped to `0..w` x `0..h`, with optional bilinear filtering. Uses scalar
    /// 64-bit pair loads (avoiding slow microcoded `vpgatherdd`) and AVX-512
    /// 16-lane bilinear interpolation.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub fn gather_sample(px: &[[u8; 4]], w: i32, h: i32, bx: i32, sx: i32, dx: i32, by: i32, sy: i32, dy: i32, smooth: bool) -> [[u8; 4]; 16] {
        debug_assert!(w > 0 && h > 0 && (w as usize) * (h as usize) <= px.len());
        let mut out = [[0u8; 4]; 16];
        let wu = w as usize;
        let ptr = px.as_ptr();
        // SAFETY: avx512f is enabled, and all loads are bounds-checked or clamped to 0..w*h <= px.len().
        unsafe {
            if !smooth {
                let (wm1, hm1) = (w - 1, h - 1);
                let mut vx = sx;
                let mut vy = sy;
                for dst in &mut out {
                    let x = (bx + (vx >> 16)).clamp(0, wm1) as usize;
                    let y = (by + (vy >> 16)).clamp(0, hm1) as usize;
                    *dst = *ptr.add(y * wu + x);
                    vx = vx.wrapping_add(dx);
                    vy = vy.wrapping_add(dy);
                }
                return out;
            }
            let (mut p00, mut p10, mut p01, mut p11) = ([0u32; 16], [0u32; 16], [0u32; 16], [0u32; 16]);
            let (wm1, hm1) = (w - 1, h - 1);
            let (wm1_u, hm1_u) = (wm1 as u32, hm1 as u32);
            let mut vx = sx;
            let mut vy = sy;
            for i in 0..16 {
                let x = bx + (vx >> 16);
                let y = by + (vy >> 16);
                if (x as u32) < wm1_u && (y as u32) < hm1_u {
                    let off0 = y as usize * wu + x as usize;
                    let pair0 = u64::from_le_bytes(*(ptr.add(off0) as *const [u8; 8]));
                    let pair1 = u64::from_le_bytes(*(ptr.add(off0 + wu) as *const [u8; 8]));
                    p00[i] = pair0 as u32;
                    p10[i] = (pair0 >> 32) as u32;
                    p01[i] = pair1 as u32;
                    p11[i] = (pair1 >> 32) as u32;
                } else {
                    let x0 = x.clamp(0, wm1) as usize;
                    let x1 = x.saturating_add(1).clamp(0, wm1) as usize;
                    let r0 = y.clamp(0, hm1) as usize * wu;
                    let r1 = y.saturating_add(1).clamp(0, hm1) as usize * wu;
                    p00[i] = u32::from_le_bytes(*ptr.add(r0 + x0));
                    p10[i] = u32::from_le_bytes(*ptr.add(r0 + x1));
                    p01[i] = u32::from_le_bytes(*ptr.add(r1 + x0));
                    p11[i] = u32::from_le_bytes(*ptr.add(r1 + x1));
                }
                vx = vx.wrapping_add(dx);
                vy = vy.wrapping_add(dy);
            }
            let n = |v: i32| _mm512_set1_epi32(v);
            let count = _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
            let vxv = _mm512_add_epi32(n(sx), _mm512_mullo_epi32(count, n(dx)));
            let vyv = _mm512_add_epi32(n(sy), _mm512_mullo_epi32(count, n(dy)));
            let m = n(0x00ff00ff);
            let mix = |p, q, f| {
                let g = _mm512_sub_epi16(_mm512_set1_epi16(256), f);
                let two = |p, q| _mm512_add_epi16(_mm512_add_epi16(_mm512_mullo_epi16(p, g), _mm512_mullo_epi16(q, f)), _mm512_set1_epi16(128));
                let low = _mm512_srli_epi16::<8>(two(_mm512_and_si512(p, m), _mm512_and_si512(q, m)));
                let high = two(_mm512_srli_epi16::<8>(p), _mm512_srli_epi16::<8>(q));
                _mm512_or_si512(low, _mm512_andnot_si512(m, high))
            };
            let fx = _mm512_and_si512(_mm512_srli_epi32::<8>(vxv), n(255));
            let fx = _mm512_or_si512(fx, _mm512_slli_epi32::<16>(fx));
            let fy = _mm512_and_si512(_mm512_srli_epi32::<8>(vyv), n(255));
            let fy = _mm512_or_si512(fy, _mm512_slli_epi32::<16>(fy));
            let top = mix(_mm512_loadu_si512(p00.as_ptr().cast()), _mm512_loadu_si512(p10.as_ptr().cast()), fx);
            let bot = mix(_mm512_loadu_si512(p01.as_ptr().cast()), _mm512_loadu_si512(p11.as_ptr().cast()), fx);
            _mm512_storeu_si512(out.as_mut_ptr().cast(), mix(top, bot, fy));
        }
        out
    }

    impl F16 {
        #[inline(always)]
        pub fn from_bytes(b: &[u8; 16]) -> F16 {
            // SAFETY: as above.
            F16(unsafe { _mm512_cvtepi32_ps(_mm512_cvtepu8_epi32(_mm_loadu_si128(b.as_ptr().cast()))) })
        }
    }

    impl D8 {
        /// Without the fractions. All have to fit.
        #[inline(always)]
        pub fn whole(self) -> [i32; 8] {
            let mut out = [0; 8];
            // SAFETY: as above.
            unsafe { _mm256_storeu_si256(out.as_mut_ptr().cast(), _mm512_cvttpd_epi32(self.0)) }
            out
        }
    }

    #[inline(always)]
    pub fn bits(m: M8) -> u8 {
        m
    }
    #[inline(always)]
    pub fn bits16(m: M16) -> u16 {
        m
    }
    #[inline(always)]
    pub fn mask16(b: u16) -> M16 {
        b
    }
    impl F16 {
        #[inline(always)]
        pub fn least(self) -> f32 {
            // SAFETY: as above.
            unsafe { _mm512_reduce_min_ps(self.0) }
        }
        #[inline(always)]
        pub fn most(self) -> f32 {
            // SAFETY: as above.
            unsafe { _mm512_reduce_max_ps(self.0) }
        }
        /// For values from 0 up to 256, without what is after the point.
        #[inline(always)]
        pub fn to_bytes(self) -> [u8; 16] {
            // SAFETY: as above.
            unsafe { std::mem::transmute(_mm512_cvtepi32_epi8(_mm512_cvttps_epi32(self.0))) }
        }
        #[inline(always)]
        pub fn ceil(self) -> F16 {
            // SAFETY: as above.
            F16(unsafe { _mm512_roundscale_ps::<{ _MM_FROUND_TO_POS_INF | _MM_FROUND_NO_EXC }>(self.0) })
        }
        #[inline(always)]
        pub fn sum(self) -> f32 {
            // SAFETY: as above.
            unsafe { _mm512_reduce_add_ps(self.0) }
        }
    }
    #[inline(always)]
    pub fn all8(yes: bool) -> M8 {
        if yes { 0xff } else { 0 }
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f")))]
mod imp {
    use std::array::from_fn;
    use std::ops::{BitAnd, BitOr, Not};

    /// Yes or no for each.
    #[derive(Clone, Copy)]
    pub struct Mask<const N: usize>([bool; N]);
    pub type M16 = Mask<16>;
    pub type M8 = Mask<8>;
    impl<const N: usize> BitAnd for Mask<N> {
        type Output = Self;
        #[inline(always)]
        fn bitand(self, o: Self) -> Self {
            Mask(from_fn(|i| self.0[i] & o.0[i]))
        }
    }
    impl<const N: usize> BitOr for Mask<N> {
        type Output = Self;
        #[inline(always)]
        fn bitor(self, o: Self) -> Self {
            Mask(from_fn(|i| self.0[i] | o.0[i]))
        }
    }
    impl<const N: usize> Not for Mask<N> {
        type Output = Self;
        #[inline(always)]
        fn not(self) -> Self {
            Mask(self.0.map(|b| !b))
        }
    }

    macro_rules! vector {
        ($name:ident, $e:ty, $n:literal, $mask:ident) => {
            #[derive(Clone, Copy)]
            #[repr(align(64))]
            pub struct $name(pub(super) [$e; $n]);
            // Not each of the types needs all of it.
            #[allow(dead_code)]
            impl $name {
                #[inline(always)]
                fn zip(self, o: $name, f: impl Fn($e, $e) -> $e) -> $name {
                    $name(from_fn(|i| f(self.0[i], o.0[i])))
                }
                #[inline(always)]
                pub fn splat(v: $e) -> $name {
                    $name([v; $n])
                }
                #[inline(always)]
                pub fn load(a: &[$e; $n]) -> $name {
                    $name(*a)
                }
                #[inline(always)]
                pub fn store(self, a: &mut [$e; $n]) {
                    *a = self.0
                }
                /// The other one, if one is not a number.
                #[inline(always)]
                pub fn max(self, o: $name) -> $name {
                    self.zip(o, |a, b| if a > b { a } else { b })
                }
                #[inline(always)]
                pub fn min(self, o: $name) -> $name {
                    self.zip(o, |a, b| if a < b { a } else { b })
                }
                /// self * b + c
                #[inline(always)]
                pub fn mul_add(self, b: $name, c: $name) -> $name {
                    self.mul_(b).add_(c)
                }
                #[inline(always)]
                pub(super) fn add_(self, o: $name) -> $name {
                    self.zip(o, |a, b| a + b)
                }
                #[inline(always)]
                pub(super) fn sub_(self, o: $name) -> $name {
                    self.zip(o, |a, b| a - b)
                }
                #[inline(always)]
                pub(super) fn mul_(self, o: $name) -> $name {
                    self.zip(o, |a, b| a * b)
                }
                #[inline(always)]
                pub(super) fn div_(self, o: $name) -> $name {
                    self.zip(o, |a, b| a / b)
                }
                #[inline(always)]
                pub fn sqrt(self) -> $name {
                    $name(self.0.map(|v| v.sqrt()))
                }
                /// No for what is not a number, as in all of these.
                #[inline(always)]
                pub fn lt(self, o: $name) -> $mask {
                    Mask(from_fn(|i| self.0[i] < o.0[i]))
                }
                #[inline(always)]
                pub fn le(self, o: $name) -> $mask {
                    Mask(from_fn(|i| self.0[i] <= o.0[i]))
                }
                #[inline(always)]
                pub fn same(self, o: $name) -> $mask {
                    Mask(from_fn(|i| self.0[i] == o.0[i]))
                }
                #[inline(always)]
                pub fn pick(m: $mask, yes: $name, no: $name) -> $name {
                    $name(from_fn(|i| if m.0[i] { yes.0[i] } else { no.0[i] }))
                }
            }
        };
    }
    vector!(F16, f32, 16, M16);
    vector!(D8, f64, 8, M8);

    /// The four bytes of each number.
    #[inline(always)]
    pub fn bytes(p: &[u32; 16]) -> [F16; 4] {
        from_fn(|c| F16(from_fn(|i| (p[i] >> (8 * c) & 255) as f32)))
    }

    /// Back again, without their fractions. All have to be in 0..256.
    #[inline(always)]
    pub fn unbytes(v: [F16; 4]) -> [u32; 16] {
        from_fn(|i| (0..4).fold(0, |p, c| p | (v[c].0[i] as u32) << (8 * c)))
    }

    /// Sixteen pixels that lie `step` apart in two rows, from `at` on, in
    /// 1/65536 of a pixel. Both neighbors are kept in 0..=most, which is below
    /// 32, and mixed, if `smooth`; `down` / 256 of the lower row too.
    #[inline(always)]
    pub fn stretch(rows: [&[[u8; 4]; 32]; 2], at: i32, step: i32, most: i32, smooth: bool, down: u32) -> [[u8; 4]; 16] {
        from_fn(|n| {
            let x = at + step * n as i32;
            let i = |d: i32| ((x >> 16) + d).clamp(0, most) as usize & 31;
            if !smooth {
                return rows[0][i(0)];
            }
            let f = x as u32 >> 8 & 255;
            let mix = |a: u32, b: u32, f: u32| (a * (256 - f) + b * f + 128) >> 8;
            from_fn(|c| {
                let t = |r: usize, d: i32| rows[r][i(d)][c] as u32;
                mix(mix(t(0, 0), t(0, 1), f), mix(t(1, 0), t(1, 1), f), down) as u8
            })
        })
    }

    impl F16 {
        #[inline(always)]
        pub fn from_bytes(b: &[u8; 16]) -> F16 {
            F16(b.map(|b| b as f32))
        }
    }

    impl D8 {
        /// Without the fractions. All have to fit.
        #[inline(always)]
        pub fn whole(self) -> [i32; 8] {
            self.0.map(|v| v as i32)
        }
    }

    #[inline(always)]
    pub fn bits16(m: M16) -> u16 {
        (0..16).fold(0, |b, i| b | (m.0[i] as u16) << i)
    }
    #[inline(always)]
    pub fn mask16(b: u16) -> M16 {
        Mask(from_fn(|i| b >> i & 1 != 0))
    }
    impl F16 {
        #[inline(always)]
        pub fn least(self) -> f32 {
            self.0.into_iter().fold(f32::INFINITY, |a, b| if b < a { b } else { a })
        }
        #[inline(always)]
        pub fn most(self) -> f32 {
            self.0.into_iter().fold(f32::NEG_INFINITY, |a, b| if b > a { b } else { a })
        }
        /// For values from 0 up to 256, without what is after the point.
        #[inline(always)]
        pub fn to_bytes(self) -> [u8; 16] {
            self.0.map(|v| v as i32 as u8)
        }
        #[inline(always)]
        pub fn ceil(self) -> F16 {
            F16(self.0.map(f32::ceil))
        }
        #[inline(always)]
        pub fn sum(self) -> f32 {
            self.0.iter().sum()
        }
    }
    #[inline(always)]
    pub fn bits(m: M8) -> u8 {
        (0..8).fold(0, |b, i| b | (m.0[i] as u8) << i)
    }
    #[inline(always)]
    pub fn all8(yes: bool) -> M8 {
        Mask([yes; 8])
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub fn gather_sample(px: &[[u8; 4]], w: i32, h: i32, bx: i32, sx: i32, dx: i32, by: i32, sy: i32, dy: i32, smooth: bool) -> [[u8; 4]; 16] {
        let mut out = [[0u8; 4]; 16];
        let texel = |x: i32, y: i32| {
            let i = y.clamp(0, h - 1) as usize * w as usize + x.clamp(0, w - 1) as usize;
            u32::from_le_bytes(px[i])
        };
        let between = |a: u32, b: u32, f: u32| {
            const M: u32 = 0x00ff00ff;
            let two = |a: u32, b: u32| ((a & M) * (256 - f) + (b & M) * f + 0x00800080) >> 8 & M;
            two(a, b) | two(a >> 8, b >> 8) << 8
        };
        for i in 0..16 {
            let vx = sx + dx * i as i32;
            let vy = sy + dy * i as i32;
            let x = bx + (vx >> 16);
            let y = by + (vy >> 16);
            if !smooth {
                out[i] = texel(x, y).to_le_bytes();
            } else {
                let fx = vx as u32 >> 8 & 255;
                let fy = vy as u32 >> 8 & 255;
                let a = between(texel(x, y), texel(x.saturating_add(1), y), fx);
                let b = between(texel(x, y.saturating_add(1)), texel(x.saturating_add(1), y.saturating_add(1)), fx);
                out[i] = between(a, b, fy).to_le_bytes();
            }
        }
        out
    }
}

pub use imp::{M16, all8, bits, bits16, bytes, gather_sample, mask16, stretch, unbytes, D8, F16, M8};

impl F16 {
    #[inline(always)]
    pub fn to_array(self) -> [f32; 16] {
        let mut a = [0.0; 16];
        self.store(&mut a);
        a
    }
    #[inline(always)]
    pub fn recip_half(self) -> F16 {
        F16::splat(0.5) / self
    }
}

macro_rules! operators {
    ($name:ident) => {
        operators!($name, Add, add, add_);
        operators!($name, Sub, sub, sub_);
        operators!($name, Mul, mul, mul_);
        operators!($name, Div, div, div_);
    };
    ($name:ident, $op:ident, $f:ident, $by:ident) => {
        impl std::ops::$op for $name {
            type Output = $name;
            #[inline(always)]
            fn $f(self, o: $name) -> $name {
                self.$by(o)
            }
        }
    };
}
operators!(F16);
operators!(D8);
