//! Sixteen floats at once. Loops over plain arrays vectorize, but a value
//! carried from one step to the next tends to live on the stack, where each
//! step waits for the store of the one before. This one stays in a register.

use std::ops::{Add, Mul, Sub};

#[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
mod imp {
    use std::arch::x86_64::*;
    #[derive(Clone, Copy)]
    pub struct F16(__m512);
    // SAFETY, of all below: the module is only there with AVX-512.
    impl F16 {
        #[inline(always)]
        pub fn splat(v: f32) -> F16 {
            F16(unsafe { _mm512_set1_ps(v) })
        }
        #[inline(always)]
        pub fn load(a: &[f32; 16]) -> F16 {
            F16(unsafe { _mm512_loadu_ps(a.as_ptr()) })
        }
        #[inline(always)]
        pub fn store(self, a: &mut [f32; 16]) {
            unsafe { _mm512_storeu_ps(a.as_mut_ptr(), self.0) }
        }
        #[inline(always)]
        pub fn max(self, o: F16) -> F16 {
            F16(unsafe { _mm512_max_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub fn min(self, o: F16) -> F16 {
            F16(unsafe { _mm512_min_ps(self.0, o.0) })
        }
        /// self * b + c
        #[inline(always)]
        pub fn mul_add(self, b: F16, c: F16) -> F16 {
            F16(unsafe { _mm512_fmadd_ps(self.0, b.0, c.0) })
        }
        #[inline(always)]
        pub(super) fn add(self, o: F16) -> F16 {
            F16(unsafe { _mm512_add_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub(super) fn sub(self, o: F16) -> F16 {
            F16(unsafe { _mm512_sub_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub(super) fn mul(self, o: F16) -> F16 {
            F16(unsafe { _mm512_mul_ps(self.0, o.0) })
        }
        #[inline(always)]
        pub fn recip_half(self) -> F16 {
            F16(unsafe { _mm512_div_ps(_mm512_set1_ps(0.5), self.0) })
        }
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f")))]
mod imp {
    #[derive(Clone, Copy)]
    #[repr(align(64))]
    pub struct F16([f32; 16]);
    impl F16 {
        #[inline(always)]
        fn zip(self, o: F16, f: impl Fn(f32, f32) -> f32) -> F16 {
            F16(std::array::from_fn(|i| f(self.0[i], o.0[i])))
        }
        #[inline(always)]
        pub fn splat(v: f32) -> F16 {
            F16([v; 16])
        }
        #[inline(always)]
        pub fn load(a: &[f32; 16]) -> F16 {
            F16(*a)
        }
        #[inline(always)]
        pub fn store(self, a: &mut [f32; 16]) {
            *a = self.0
        }
        #[inline(always)]
        pub fn max(self, o: F16) -> F16 {
            self.zip(o, |a, b| if a > b { a } else { b })
        }
        #[inline(always)]
        pub fn min(self, o: F16) -> F16 {
            self.zip(o, |a, b| if a < b { a } else { b })
        }
        /// self * b + c
        #[inline(always)]
        pub fn mul_add(self, b: F16, c: F16) -> F16 {
            self.mul(b).add(c)
        }
        #[inline(always)]
        pub(super) fn add(self, o: F16) -> F16 {
            self.zip(o, |a, b| a + b)
        }
        #[inline(always)]
        pub(super) fn sub(self, o: F16) -> F16 {
            self.zip(o, |a, b| a - b)
        }
        #[inline(always)]
        pub(super) fn mul(self, o: F16) -> F16 {
            self.zip(o, |a, b| a * b)
        }
        #[inline(always)]
        pub fn recip_half(self) -> F16 {
            F16(self.0.map(|v| 0.5 / v))
        }
    }
}

pub use imp::F16;

impl F16 {
    #[inline(always)]
    pub fn to_array(self) -> [f32; 16] {
        let mut a = [0.0; 16];
        self.store(&mut a);
        a
    }
}

impl Add for F16 {
    type Output = F16;
    #[inline(always)]
    fn add(self, o: F16) -> F16 {
        F16::add(self, o)
    }
}
impl Sub for F16 {
    type Output = F16;
    #[inline(always)]
    fn sub(self, o: F16) -> F16 {
        F16::sub(self, o)
    }
}
impl Mul for F16 {
    type Output = F16;
    #[inline(always)]
    fn mul(self, o: F16) -> F16 {
        F16::mul(self, o)
    }
}
