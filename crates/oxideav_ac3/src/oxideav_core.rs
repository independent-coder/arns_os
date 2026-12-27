//! Minimal `#![no_std]` shim replacing `oxideav_core::{bits::BitReader, Error, Result}`
//! plus `libm`-backed `f32`/`f64` math helpers for bare-metal compilation.

use alloc::string::{String, ToString};
use core::fmt;

#[derive(Debug, Clone)]
pub enum Error {
    Invalid(String),
    Unsupported(String),
    Eof(String),
}

impl Error {
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::Invalid(msg.into())
    }

    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self::Unsupported(msg.into())
    }

    pub fn eof(msg: impl Into<String>) -> Self {
        Self::Eof(msg.into())
    }

    pub fn invalid_data(msg: impl Into<String>) -> Self {
        Self::Invalid(msg.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(s) | Self::Unsupported(s) | Self::Eof(s) => f.write_str(s),
        }
    }
}

impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Self::Invalid(s.to_string())
    }
}

pub type Result<T> = core::result::Result<T, Error>;

pub mod bits {
    use super::{Error, Result};

    #[derive(Clone)]
    pub struct BitReader<'a> {
        data: &'a [u8],
        bit_pos: usize,
    }

    impl<'a> BitReader<'a> {
        #[inline]
        pub fn new(data: &'a [u8]) -> Self {
            Self { data, bit_pos: 0 }
        }

        #[inline]
        pub fn position(&self) -> u64 {
            self.bit_pos as u64
        }

        #[inline]
        pub fn bit_position(&self) -> u64 {
            self.bit_pos as u64
        }

        #[inline]
        pub fn remaining(&self) -> u64 {
            (self.data.len() * 8).saturating_sub(self.bit_pos) as u64
        }

        #[inline]
        pub fn bits_remaining(&self) -> u64 {
            self.remaining()
        }

        #[inline]
        pub fn read_bit(&mut self) -> Result<bool> {
            if self.bit_pos >= self.data.len() * 8 {
                return Err(Error::eof("bitreader eof"));
            }
            let byte = self.data[self.bit_pos >> 3];
            let shift = 7 - (self.bit_pos & 7);
            self.bit_pos += 1;
            Ok(((byte >> shift) & 1) != 0)
        }

        #[inline]
        pub fn read_bits(&mut self, n: u32) -> Result<u32> {
            if n == 0 {
                return Ok(0);
            }
            if n > 32 || self.bit_pos + (n as usize) > self.data.len() * 8 {
                return Err(Error::eof("bitreader eof"));
            }
            let mut val = 0u32;
            let mut rem = n as usize;
            while rem > 0 {
                let byte_idx = self.bit_pos >> 3;
                let bit_off = self.bit_pos & 7;
                let take = (8 - bit_off).min(rem);
                let mask = ((1u16 << take) - 1) as u8;
                let bits = (self.data[byte_idx] >> (8 - bit_off - take)) & mask;
                val = (val << take) | (bits as u32);
                self.bit_pos += take;
                rem -= take;
            }
            Ok(val)
        }

        #[inline]
        pub fn read_u32(&mut self, n: u32) -> Result<u32> {
            self.read_bits(n)
        }

        #[inline]
        pub fn skip(&mut self, n: u32) -> Result<()> {
            self.skip_bits(n as usize)
        }

        #[inline]
        pub fn read_u16(&mut self, n: u8) -> Result<u16> {
            self.read_bits(n as u32).map(|v| v as u16)
        }

        #[inline]
        pub fn read_u8(&mut self, n: u8) -> Result<u8> {
            self.read_bits(n as u32).map(|v| v as u8)
        }

        #[inline]
        pub fn read_i32(&mut self, n: u8) -> Result<i32> {
            self.read_signed(n as u32)
        }

        #[inline]
        pub fn read_bits_u64(&mut self, n: u32) -> Result<u64> {
            if n == 0 {
                return Ok(0);
            }
            if n <= 32 {
                return self.read_bits(n).map(u64::from);
            }
            let hi = self.read_bits(n - 32)? as u64;
            let lo = self.read_bits(32)? as u64;
            Ok((hi << 32) | lo)
        }

        #[inline]
        pub fn read_signed(&mut self, n: u32) -> Result<i32> {
            let u = self.read_bits(n)?;
            let shift = 32 - n;
            Ok(((u << shift) as i32) >> shift)
        }

        #[inline]
        pub fn skip_bits(&mut self, n: usize) -> Result<()> {
            if self.bit_pos + n > self.data.len() * 8 {
                return Err(Error::eof("bitreader skip eof"));
            }
            self.bit_pos += n;
            Ok(())
        }

        #[inline]
        pub fn align_to_byte(&mut self) {
            let rem = self.bit_pos & 7;
            if rem != 0 {
                self.bit_pos = (self.bit_pos + (8 - rem)).min(self.data.len() * 8);
            }
        }

        #[inline]
        pub fn byte_aligned(&self) -> bool {
            (self.bit_pos & 7) == 0
        }

        #[inline]
        pub fn seek_bits(&mut self, pos: usize) -> Result<()> {
            if pos > self.data.len() * 8 {
                return Err(Error::eof("bitreader seek eof"));
            }
            self.bit_pos = pos;
            Ok(())
        }
    }
}

/// Extension trait providing `no_std` `f32`/`f64` math methods via `libm`.
pub trait FloatMathExt: Sized {
    fn sin(self) -> Self;
    fn cos(self) -> Self;
    fn sin_cos(self) -> (Self, Self);
    fn sqrt(self) -> Self;
    fn powf(self, n: Self) -> Self;
    fn powi(self, n: i32) -> Self;
    fn exp2(self) -> Self;
    fn log2(self) -> Self;
    fn log10(self) -> Self;
    fn round(self) -> Self;
    fn floor(self) -> Self;
    fn ceil(self) -> Self;
    fn abs(self) -> Self;
}

impl FloatMathExt for f32 {
    #[inline] fn sin(self) -> Self { libm::sinf(self) }
    #[inline] fn cos(self) -> Self { libm::cosf(self) }
    #[inline] fn sin_cos(self) -> (Self, Self) { libm::sincosf(self) }
    #[inline] fn sqrt(self) -> Self { libm::sqrtf(self) }
    #[inline] fn powf(self, n: Self) -> Self { libm::powf(self, n) }
    #[inline] fn powi(self, n: i32) -> Self { libm::powf(self, n as f32) }
    #[inline] fn exp2(self) -> Self { libm::exp2f(self) }
    #[inline] fn log2(self) -> Self { libm::log2f(self) }
    #[inline] fn log10(self) -> Self { libm::log10f(self) }
    #[inline] fn round(self) -> Self { libm::roundf(self) }
    #[inline] fn floor(self) -> Self { libm::floorf(self) }
    #[inline] fn ceil(self) -> Self { libm::ceilf(self) }
    #[inline] fn abs(self) -> Self { libm::fabsf(self) }
}

impl FloatMathExt for f64 {
    #[inline] fn sin(self) -> Self { libm::sin(self) }
    #[inline] fn cos(self) -> Self { libm::cos(self) }
    #[inline] fn sin_cos(self) -> (Self, Self) { libm::sincos(self) }
    #[inline] fn sqrt(self) -> Self { libm::sqrt(self) }
    #[inline] fn powf(self, n: Self) -> Self { libm::pow(self, n) }
    #[inline] fn powi(self, n: i32) -> Self { libm::pow(self, n as f64) }
    #[inline] fn exp2(self) -> Self { libm::exp2(self) }
    #[inline] fn log2(self) -> Self { libm::log2(self) }
    #[inline] fn log10(self) -> Self { libm::log10(self) }
    #[inline] fn round(self) -> Self { libm::round(self) }
    #[inline] fn floor(self) -> Self { libm::floor(self) }
    #[inline] fn ceil(self) -> Self { libm::ceil(self) }
    #[inline] fn abs(self) -> Self { libm::fabs(self) }
}
