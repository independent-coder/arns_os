//! Spec-tabulated constants used by the E-AC-3 (Annex E) decode path.
//!
//! The values in [`aht_codebooks`] are transcribed verbatim from
//! ATSC A/52:2018 Annex E §4 (= ETSI TS 102 366 v1.4.1 Annex E §4) and
//! are spec values, not implementation source. See the per-table doc
//! comments for the originating Table E4.x reference.

#[allow(unused_imports)] use alloc::{boxed::Box, format, string::{String, ToString}, vec, vec::Vec};
#[allow(unused_imports)] use crate::oxideav_core::FloatMathExt;
pub mod aht_codebooks;
