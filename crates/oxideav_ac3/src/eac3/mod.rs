//! Enhanced AC-3 (E-AC-3 / Dolby Digital Plus) — `#![no_std]` decoder modules.

pub mod aht;
pub mod audfrm;
pub mod bsi;
pub use bsi::Bsi as Eac3Bsi;
pub mod chanmap;
pub mod decoder;
pub mod dsp;
pub mod ecpl;
pub mod joc;
pub mod tables;
