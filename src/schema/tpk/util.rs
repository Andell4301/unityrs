//! Bounded TPK primitive reads, allocation helpers, and version keys.

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::Reader;

pub(super) fn read_var_string(r: &mut Reader<'_>, limits: &Limits) -> Result<String> {
    let mut shift = 0u32;
    let mut len = 0u64;
    loop {
        let b = r.read_u8()?;
        let part = u64::from(b & 0x7f)
            .checked_shl(shift)
            .ok_or_else(|| Error::parse("TPK varint string length overflow"))?;
        len = len
            .checked_add(part)
            .ok_or_else(|| Error::parse("TPK varint string length overflow"))?;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            return Err(Error::parse("TPK varint string length too large"));
        }
    }

    let len = usize::try_from(len).map_err(|_| Error::Overflow("TPK string length"))?;
    if len > limits.max_string_size {
        return Err(Error::limit(
            "TPK string length",
            len,
            limits.max_string_size,
        ));
    }
    let bytes = r.read_bytes(len)?;
    String::from_utf8(bytes).map_err(Error::Utf8)
}

pub(super) fn read_count(r: &mut Reader<'_>, field: &'static str, max: usize) -> Result<usize> {
    let value = r.read_i32()?;
    if value < 0 {
        return Err(Error::parse(format!("{field} was negative: {value}")));
    }
    let value = usize::try_from(value).map_err(|_| Error::Overflow(field))?;
    if value > max {
        return Err(Error::limit(field, value, max));
    }
    Ok(value)
}

pub(super) fn checked_mul(a: usize, b: usize, field: &str) -> Result<usize> {
    a.checked_mul(b)
        .ok_or_else(|| Error::parse(format!("{field} overflow")))
}

pub(super) fn ensure_minimum_bytes(
    reader: &Reader<'_>,
    count: usize,
    bytes_per_item: usize,
    field: &str,
) -> Result<()> {
    let needed = checked_mul(count, bytes_per_item, field)?;
    if needed > reader.remaining() {
        return Err(Error::NotEnoughData {
            offset: reader.pos(),
            need: needed,
            have: reader.remaining(),
        });
    }
    Ok(())
}

pub(super) fn try_reserve<T>(values: &mut Vec<T>, count: usize, kind: &'static str) -> Result<()> {
    values
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation {
            kind,
            requested: count,
        })
}

pub(super) fn try_copy_bytes(data: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    try_reserve(&mut bytes, data.len(), kind)?;
    bytes.extend_from_slice(data);
    Ok(bytes)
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

pub(super) fn unity_version_key(version: &str) -> Option<u64> {
    let version = version.trim();
    if version.is_empty() || version == "0.0.0" {
        return None;
    }

    let mut parts = version.splitn(3, '.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let rest = parts.next()?;

    let build_digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if build_digits_len == 0 {
        return None;
    }
    let build = rest[..build_digits_len].parse::<u64>().ok()?;
    let suffix = &rest[build_digits_len..];

    let (version_type, type_number) = if suffix.is_empty() {
        (3u64, 0u64) // x.y.z with no release-type suffix is treated as final (f)
    } else {
        let mut chars = suffix.chars();
        let type_char = chars.next()?;
        let version_type = match type_char.to_ascii_lowercase() {
            'a' => 0,
            'b' => 1,
            'c' => 2,
            'f' => 3,
            'p' => 4,
            'x' => 5,
            _ => 255,
        };
        let digits_len = chars
            .as_str()
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let digits = chars.as_str().get(..digits_len)?;
        let type_number = if digits.is_empty() {
            0
        } else {
            digits.parse::<u64>().ok()?
        };
        (version_type, type_number)
    };

    Some((major << 48) | (minor << 32) | (build << 16) | (version_type << 8) | type_number)
}
