//! Allocation-aware string handling and input boundary checks.

use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::reader::Reader;

pub(super) fn decode_lossless_string(
    bytes: &[u8],
    kind: &'static str,
) -> Result<(String, Vec<u8>)> {
    let original = copy_bytes(bytes, kind)?;
    let lossy = String::from_utf8_lossy(bytes);
    Ok((try_clone_string(&lossy, kind)?, original))
}

pub(super) fn decode_lossless_string_owned(
    bytes: Vec<u8>,
    kind: &'static str,
) -> Result<(String, Vec<u8>)> {
    let text = String::from_utf8_lossy(&bytes);
    Ok((try_clone_string(&text, kind)?, bytes))
}

pub(super) fn try_clone_string(value: &str, kind: &'static str) -> Result<String> {
    let mut output = String::new();
    output
        .try_reserve_exact(value.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: value.len(),
        })?;
    output.push_str(value);
    Ok(output)
}

pub(super) fn check_input_size(data: &[u8], limits: &Limits) -> Result<()> {
    if data.len() > limits.max_input_size {
        return Err(Error::limit("input", data.len(), limits.max_input_size));
    }
    Ok(())
}

pub(super) fn require_consumed(reader: &Reader<'_>, kind: &str) -> Result<()> {
    if reader.remaining() != 0 {
        return Err(Error::parse(format!(
            "{kind} left {} trailing bytes",
            reader.remaining()
        )));
    }
    Ok(())
}
