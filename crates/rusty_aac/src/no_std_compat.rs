//! Minimal `no_std` + `alloc` compatibility layer for `rusty_aac`.

use spin::Once;

/// Drop-in replacement for `std::sync::OnceLock` backed by `spin::Once`.
pub struct OnceLock<T>(Once<T>);

impl<T> OnceLock<T> {
    pub const fn new() -> Self {
        Self(Once::new())
    }

    #[inline]
    pub fn get_or_init<F: FnOnce() -> T>(&self, f: F) -> &T {
        self.0.call_once(f)
    }
}

/// Float math extension methods normally provided by `std`, backed by `libm`.
pub trait FloatExt: Sized {
    fn abs(self) -> Self;
    fn sqrt(self) -> Self;
    fn sin(self) -> Self;
    fn cos(self) -> Self;
    fn sin_cos(self) -> (Self, Self);
    fn tan(self) -> Self;
    fn atan(self) -> Self;
    fn atan2(self, other: Self) -> Self;
    fn powf(self, n: Self) -> Self;
    fn powi(self, n: i32) -> Self;
    fn exp(self) -> Self;
    fn exp2(self) -> Self;
    fn ln(self) -> Self;
    fn log2(self) -> Self;
    fn log10(self) -> Self;
    fn floor(self) -> Self;
    fn ceil(self) -> Self;
    fn round(self) -> Self;
    fn round_ties_even(self) -> Self;
    fn trunc(self) -> Self;
    fn copysign(self, sign: Self) -> Self;
    fn mul_add(self, a: Self, b: Self) -> Self;
    fn hypot(self, other: Self) -> Self;
}

impl FloatExt for f32 {
    #[inline] fn abs(self) -> Self { libm::fabsf(self) }
    #[inline] fn sqrt(self) -> Self { libm::sqrtf(self) }
    #[inline] fn sin(self) -> Self { libm::sinf(self) }
    #[inline] fn cos(self) -> Self { libm::cosf(self) }
    #[inline] fn sin_cos(self) -> (Self, Self) { libm::sincosf(self) }
    #[inline] fn tan(self) -> Self { libm::tanf(self) }
    #[inline] fn atan(self) -> Self { libm::atanf(self) }
    #[inline] fn atan2(self, other: Self) -> Self { libm::atan2f(self, other) }
    #[inline] fn powf(self, n: Self) -> Self { libm::powf(self, n) }
    #[inline] fn powi(self, n: i32) -> Self { libm::powf(self, n as f32) }
    #[inline] fn exp(self) -> Self { libm::expf(self) }
    #[inline] fn exp2(self) -> Self { libm::exp2f(self) }
    #[inline] fn ln(self) -> Self { libm::logf(self) }
    #[inline] fn log2(self) -> Self { libm::log2f(self) }
    #[inline] fn log10(self) -> Self { libm::log10f(self) }
    #[inline] fn floor(self) -> Self { libm::floorf(self) }
    #[inline] fn ceil(self) -> Self { libm::ceilf(self) }
    #[inline] fn round(self) -> Self { libm::roundf(self) }
    #[inline] fn round_ties_even(self) -> Self { libm::rintf(self) }
    #[inline] fn trunc(self) -> Self { libm::truncf(self) }
    #[inline] fn copysign(self, sign: Self) -> Self { libm::copysignf(self, sign) }
    #[inline] fn mul_add(self, a: Self, b: Self) -> Self { self * a + b }
    #[inline] fn hypot(self, other: Self) -> Self { libm::hypotf(self, other) }
}

impl FloatExt for f64 {
    #[inline] fn abs(self) -> Self { libm::fabs(self) }
    #[inline] fn sqrt(self) -> Self { libm::sqrt(self) }
    #[inline] fn sin(self) -> Self { libm::sin(self) }
    #[inline] fn cos(self) -> Self { libm::cos(self) }
    #[inline] fn sin_cos(self) -> (Self, Self) { libm::sincos(self) }
    #[inline] fn tan(self) -> Self { libm::tan(self) }
    #[inline] fn atan(self) -> Self { libm::atan(self) }
    #[inline] fn atan2(self, other: Self) -> Self { libm::atan2(self, other) }
    #[inline] fn powf(self, n: Self) -> Self { libm::pow(self, n) }
    #[inline] fn powi(self, n: i32) -> Self { libm::pow(self, n as f64) }
    #[inline] fn exp(self) -> Self { libm::exp(self) }
    #[inline] fn exp2(self) -> Self { libm::exp2(self) }
    #[inline] fn ln(self) -> Self { libm::log(self) }
    #[inline] fn log2(self) -> Self { libm::log2(self) }
    #[inline] fn log10(self) -> Self { libm::log10(self) }
    #[inline] fn floor(self) -> Self { libm::floor(self) }
    #[inline] fn ceil(self) -> Self { libm::ceil(self) }
    #[inline] fn round(self) -> Self { libm::round(self) }
    #[inline] fn round_ties_even(self) -> Self { libm::rint(self) }
    #[inline] fn trunc(self) -> Self { libm::trunc(self) }
    #[inline] fn copysign(self, sign: Self) -> Self { libm::copysign(self, sign) }
    #[inline] fn mul_add(self, a: Self, b: Self) -> Self { self * a + b }
    #[inline] fn hypot(self, other: Self) -> Self { libm::hypot(self, other) }
}
