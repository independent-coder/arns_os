//! Minimal JOC stub for stereo downmix `#![no_std]` builds.

#[derive(Debug, Clone, Default)]
pub struct JocMetadata;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JocParseError;

pub fn parse_ec3_extension_type_a(_data: &[u8]) -> Result<Option<()>, JocParseError> {
    Ok(None)
}

pub fn parse_joc_emdf(_data: &[u8], _signal: ()) -> Result<JocMetadata, JocParseError> {
    Err(JocParseError)
}
