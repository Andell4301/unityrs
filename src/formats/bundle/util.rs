//! Shared validation, text preservation, and checked conversions.

use super::{
    ARCHIVE_ENCRYPTION_CHINA, ARCHIVE_ENCRYPTION_LEGACY_CHINA,
    ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING, ByteOrder, Error, Limits, Reader, Result,
    UnityBundle, UnityVersion, Writer, compress_unity_lzma,
};

pub fn strip_archive_prefix(raw_path: &str) -> &str {
    let path = raw_path.strip_prefix("archive:/").unwrap_or(raw_path);
    path_basename(path)
}

pub(super) fn preserved_text_bytes<'a>(
    current: &'a str,
    original: &'a Option<Vec<u8>>,
) -> &'a [u8] {
    if let Some(original) = original
        && lossy_utf8_eq(original, current)
    {
        original
    } else {
        current.as_bytes()
    }
}

fn lossy_utf8_eq(bytes: &[u8], text: &str) -> bool {
    let mut remaining = text.as_bytes();
    for chunk in bytes.utf8_chunks() {
        let valid = chunk.valid().as_bytes();
        let Some(after_valid) = remaining.strip_prefix(valid) else {
            return false;
        };
        remaining = after_valid;
        if !chunk.invalid().is_empty() {
            let Some(after_replacement) = remaining.strip_prefix("\u{fffd}".as_bytes()) else {
                return false;
            };
            remaining = after_replacement;
        }
    }
    remaining.is_empty()
}

pub(super) fn decode_preserved_text(bytes: Vec<u8>) -> (String, Option<Vec<u8>>) {
    match String::from_utf8(bytes) {
        Ok(text) => (text, None),
        Err(error) => {
            let bytes = error.into_bytes();
            let text = String::from_utf8_lossy(&bytes).into_owned();
            (text, Some(bytes))
        }
    }
}
pub(super) fn validate_common_header(bundle: &UnityBundle, limits: Limits) -> Result<()> {
    for (kind, value) in [
        ("bundle signature length", bundle.signature_bytes()),
        (
            "bundle player-version length",
            bundle.version_player_bytes(),
        ),
        (
            "bundle engine-version length",
            bundle.version_engine_bytes(),
        ),
    ] {
        check_limit(kind, value.len(), limits.max_string_size)?;
        if value.contains(&0) {
            return Err(Error::parse(format!("{kind} contains a null byte")));
        }
    }
    Ok(())
}

pub(super) fn validate_file_system_signature(bundle: &UnityBundle) -> Result<()> {
    match bundle.signature.as_str() {
        "UnityFS" => Ok(()),
        "UnityWeb" | "UnityRaw" if bundle.bundle_version == 6 => Ok(()),
        signature => Err(Error::parse(format!(
            "file-system layout is invalid for signature {signature:?} version {}",
            bundle.bundle_version
        ))),
    }
}

pub(super) fn uses_old_archive_flags(version_engine: &str) -> bool {
    let Ok(version) = UnityVersion::parse(version_engine) else {
        return true;
    };
    match version.major {
        0..=2019 => true,
        2020 => (version.minor, version.build) < (3, 34),
        2021 => (version.minor, version.build) < (3, 2),
        2022 => (version.minor, version.build) < (1, 1),
        _ => false,
    }
}

pub(super) fn engine_requires_version_six_alignment(version_engine: &str) -> bool {
    UnityVersion::parse(version_engine)
        .is_ok_and(|version| version.major == 2019 && (version.minor, version.build) >= (4, 15))
}

pub(super) fn archive_is_encrypted(flags: u32, old_flags: bool) -> bool {
    if old_flags {
        flags & ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING != 0
    } else {
        flags & (ARCHIVE_ENCRYPTION_LEGACY_CHINA | ARCHIVE_ENCRYPTION_CHINA) != 0
    }
}

pub(super) fn strip_archive_encryption_flags(flags: u32, old_flags: bool) -> u32 {
    if old_flags {
        flags & !ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
    } else {
        flags & !(ARCHIVE_ENCRYPTION_LEGACY_CHINA | ARCHIVE_ENCRYPTION_CHINA)
    }
}

pub(super) fn read_nonnegative_i64(reader: &mut Reader<'_>, field: &'static str) -> Result<usize> {
    let value = reader.read_i64()?;
    usize::try_from(value)
        .map_err(|_| Error::parse(format!("negative or oversized {field}: {value}")))
}

pub(super) fn reserve_exact<T>(
    vector: &mut Vec<T>,
    additional: usize,
    kind: &'static str,
) -> Result<()> {
    vector
        .try_reserve_exact(additional)
        .map_err(|error| Error::parse(format!("failed to reserve {kind}: {error}")))
}

pub(super) fn compress_legacy_lzma(data: &[u8]) -> Result<Vec<u8>> {
    compress_unity_lzma(data, true)
}

pub(super) fn writer_with_capacity(
    capacity: usize,
    order: ByteOrder,
    kind: &'static str,
) -> Result<Writer> {
    let mut bytes = Vec::new();
    reserve_exact(&mut bytes, capacity, kind)?;
    Ok(Writer::with_bytes(bytes, order))
}

pub(super) fn check_limit(kind: &'static str, actual: usize, limit: usize) -> Result<()> {
    if actual > limit {
        Err(Error::limit(kind, actual, limit))
    } else {
        Ok(())
    }
}

pub(super) fn usize_to_u32(value: usize, field: &'static str) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::Overflow(field))
}

pub(super) fn usize_to_i32(value: usize, field: &'static str) -> Result<i32> {
    i32::try_from(value).map_err(|_| Error::Overflow(field))
}

pub(super) fn usize_to_i64(value: usize, field: &'static str) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::Overflow(field))
}

pub(super) fn align_value(value: usize, alignment: usize) -> Result<usize> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return Err(Error::parse(format!("invalid alignment {alignment}")));
    }
    value
        .checked_add(alignment - 1)
        .map(|aligned| aligned & !(alignment - 1))
        .ok_or(Error::Overflow("aligned value"))
}

pub(super) fn padding_for(value: usize, alignment: usize) -> Result<usize> {
    Ok(align_value(value, alignment)?.saturating_sub(value))
}

pub(super) fn path_basename(path: &str) -> &str {
    let slash = path.rfind('/');
    let backslash = path.rfind('\\');
    match (slash, backslash) {
        (Some(left), Some(right)) => &path[left.max(right) + 1..],
        (Some(index), None) | (None, Some(index)) => &path[index + 1..],
        (None, None) => path,
    }
}

pub(super) fn split_extension(path: &str) -> (&str, &str) {
    match path.rfind('.') {
        Some(index) => (&path[..index], &path[index..]),
        None => (path, ""),
    }
}

pub(super) fn is_resource_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.ends_with(".ress") || name.ends_with(".resource")
}
