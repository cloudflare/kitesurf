// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Floating-point operations without `std`. Wasm keeps single Wasm instructions
//! and `compiler-builtins` libm; other targets call `libm` for identical bits.

#[cfg(target_arch = "wasm32")]
mod cmath {
    // `core` exposes neither these C math symbols nor safe intrinsics for most
    // transcendentals; on wasm32-unknown-unknown `compiler-builtins` defines them.
    #[allow(unsafe_code, reason = "binds compiler-builtins libm symbols on wasm32")]
    unsafe extern "C" {
        pub(super) safe fn log2(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn acos(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn acosh(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn asin(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn asinh(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn atan(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn atan2(y: f64, x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn cos(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn cosh(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn expm1(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn log(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn log1p(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn log10(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn sin(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn sinh(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn tan(x: f64) -> f64;
        #[cfg(feature = "local-math-cold")]
        pub(super) safe fn tanh(x: f64) -> f64;
    }
}

#[inline(always)]
pub(crate) fn floor(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::f64::math::floor(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::floor(x)
    }
}

#[inline(always)]
pub(crate) fn ceil(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::f64::math::ceil(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::ceil(x)
    }
}

#[inline(always)]
pub(crate) fn trunc(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::f64::math::trunc(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::trunc(x)
    }
}

#[inline(always)]
pub(crate) fn sqrt(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::f64::math::sqrt(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::sqrt(x)
    }
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) const fn abs(x: f64) -> f64 {
    x.abs()
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) const fn copysign(x: f64, sign: f64) -> f64 {
    x.copysign(sign)
}

#[inline(always)]
pub(crate) fn rint(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::f64::math::round_ties_even(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::rint(x)
    }
}

#[inline(always)]
pub(crate) fn fract(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::f64::math::fract(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        x - libm::trunc(x)
    }
}

#[inline(always)]
pub(crate) fn rem_euclid(x: f64, rhs: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::f64::math::rem_euclid(x, rhs)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let r = libm::fmod(x, rhs);
        if r < 0.0 { r + rhs.abs() } else { r }
    }
}

#[inline(always)]
pub(crate) fn powi(base: f64, exp: i32) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::f64::math::powi(base, exp)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Matches `compiler-builtins::__powidf2` so integer powers agree on all
        // targets without needing `core_float_math` outside wasm32.
        let mut base = base;
        let recip = exp < 0;
        let mut power = exp.unsigned_abs();
        let mut acc = 1.0;
        while power != 0 {
            if (power & 1) != 0 {
                acc *= base;
            }
            power >>= 1;
            if power != 0 {
                base *= base;
            }
        }
        if recip { 1.0 / acc } else { acc }
    }
}

#[inline(always)]
pub(crate) fn log2(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::log2(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::log2(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn acos(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::acos(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::acos(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn acosh(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::acosh(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::acosh(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn asin(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::asin(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::asin(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn asinh(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::asinh(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::asinh(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn atan(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::atan(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::atan(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn atan2(y: f64, x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::atan2(y, x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::atan2(y, x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn cbrt(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::f64::math::cbrt(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::cbrt(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn cos(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::cos(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::cos(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn cosh(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::cosh(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::cosh(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn exp_m1(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::expm1(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::expm1(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn ln(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::log(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::log(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn ln_1p(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::log1p(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::log1p(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn log10(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::log10(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::log10(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn sin(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::sin(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::sin(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn sinh(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::sinh(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::sinh(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn tan(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::tan(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::tan(x)
    }
}

#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn tanh(x: f64) -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        cmath::tanh(x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        libm::tanh(x)
    }
}
