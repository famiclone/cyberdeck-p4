#[allow(dead_code)]
pub trait FloatExt {
    fn sin(self) -> f32;
    fn cos(self) -> f32;
    fn sin_cos(self) -> (f32, f32);
    fn atan2(self, other: f32) -> f32;
    fn sqrt(self) -> f32;
    fn floor(self) -> f32;
    fn ceil(self) -> f32;
    fn round(self) -> f32;
    fn hypot(self, other: f32) -> f32;
    fn exp(self) -> f32;
    fn powf(self, n: f32) -> f32;
    fn powi(self, n: i32) -> f32;
    fn rem_euclid(self, rhs: f32) -> f32;
}

impl FloatExt for f32 {
    #[inline]
    fn sin(self) -> f32 {
        libm::sinf(self)
    }

    #[inline]
    fn cos(self) -> f32 {
        libm::cosf(self)
    }

    #[inline]
    fn sin_cos(self) -> (f32, f32) {
        libm::sincosf(self)
    }

    #[inline]
    fn atan2(self, other: f32) -> f32 {
        libm::atan2f(self, other)
    }

    #[inline]
    fn sqrt(self) -> f32 {
        #[cfg(all(target_arch = "riscv32", target_feature = "f"))]
        unsafe {
            let out: f32;
            core::arch::asm!("fsqrt.s {0}, {1}", out(freg) out, in(freg) self, options(pure, nomem, nostack));
            out
        }
        #[cfg(not(all(target_arch = "riscv32", target_feature = "f")))]
        {
            libm::sqrtf(self)
        }
    }

    #[inline]
    fn floor(self) -> f32 {
        libm::floorf(self)
    }

    #[inline]
    fn ceil(self) -> f32 {
        libm::ceilf(self)
    }

    #[inline]
    fn round(self) -> f32 {
        libm::roundf(self)
    }

    #[inline]
    fn hypot(self, other: f32) -> f32 {
        (self * self + other * other).sqrt()
    }

    #[inline]
    fn exp(self) -> f32 {
        libm::expf(self)
    }

    #[inline]
    fn powf(self, n: f32) -> f32 {
        libm::powf(self, n)
    }

    #[inline]
    fn powi(self, mut n: i32) -> f32 {
        if n == 0 {
            return 1.0;
        }
        let mut base = self;
        if n < 0 {
            base = 1.0 / base;
            n = n.saturating_neg();
        }
        let mut acc = 1.0f32;
        let mut exp = n as u32;
        while exp > 0 {
            if (exp & 1) != 0 {
                acc *= base;
            }
            base *= base;
            exp >>= 1;
        }
        acc
    }

    #[inline]
    fn rem_euclid(self, rhs: f32) -> f32 {
        let r = self % rhs;
        if r < 0.0 {
            r + rhs.abs()
        } else {
            r
        }
    }
}
