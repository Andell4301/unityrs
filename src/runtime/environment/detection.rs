//! File signatures, archive names and bounded ZIP directory inspection.

use super::{Error, FileKind, PathBuf, RESOURCE_SUFFIXES, Result};

/// Detects a file type without allocating or trusting header lengths.
pub fn detect_file_kind(data: &[u8], name: Option<&str>) -> FileKind {
    if has_bundle_signature(data) || data.starts_with(&[0xfa; 8]) {
        return FileKind::Bundle;
    }
    if has_web_signature(data)
        || data.starts_with(b"\x1f\x8b")
        || data
            .get(0x20..0x26)
            .is_some_and(|marker| marker == b"brotli")
    {
        return FileKind::Web;
    }
    if matches!(
        data.get(..4),
        Some(b"PK\x03\x04" | b"PK\x05\x06" | b"PK\x07\x08")
    ) {
        return FileKind::Zip;
    }
    if !has_resource_suffix(name) && looks_like_serialized_file(data) {
        return FileKind::Serialized;
    }
    FileKind::Resource
}

pub(super) fn has_bundle_signature(data: &[u8]) -> bool {
    ["UnityFS", "UnityRaw", "UnityWeb", "UnityArchive"]
        .iter()
        .any(|signature| {
            data.starts_with(signature.as_bytes())
                && data.get(signature.len()).is_some_and(|byte| *byte == 0)
        })
}

pub(super) fn has_web_signature(data: &[u8]) -> bool {
    data.starts_with(b"UnityWebData") || data.starts_with(b"TuanjieWebData")
}

pub(super) fn looks_like_serialized_file(data: &[u8]) -> bool {
    if data.len() < 20 {
        return false;
    }
    let Some(metadata_old) = read_be_u32(data, 0).map(u64::from) else {
        return false;
    };
    let Some(file_size_old) = read_be_u32(data, 4).map(u64::from) else {
        return false;
    };
    let Some(version) = read_be_u32(data, 8) else {
        return false;
    };
    let Some(data_offset_old) = read_be_u32(data, 12).map(u64::from) else {
        return false;
    };
    if !(1..=100).contains(&version) {
        return false;
    }

    let (metadata_size, file_size, data_offset, header_size) = if version >= 22 {
        if data.len() < 48 {
            return false;
        }
        let Some(metadata_size) = read_be_u32(data, 20).map(u64::from) else {
            return false;
        };
        let Some(file_size) = read_be_u64(data, 24) else {
            return false;
        };
        let Some(data_offset) = read_be_u64(data, 32) else {
            return false;
        };
        (metadata_size, file_size, data_offset, 48u64)
    } else {
        (metadata_old, file_size_old, data_offset_old, 20u64)
    };

    let Ok(input_len) = u64::try_from(data.len()) else {
        return false;
    };
    if file_size == 0
        || file_size > input_len
        || metadata_size > file_size
        || data_offset > file_size
    {
        return false;
    }
    if version >= 9 {
        header_size
            .checked_add(metadata_size)
            .is_some_and(|metadata_end| metadata_end <= file_size)
    } else {
        metadata_size
            .checked_add(1)
            .is_some_and(|metadata_with_endian| metadata_with_endian <= file_size)
    }
}

pub(super) fn read_be_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

pub(super) fn read_be_u64(data: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = data.get(offset..offset.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

pub(super) fn has_resource_suffix(name: Option<&str>) -> bool {
    let Some(name) = name else {
        return false;
    };
    RESOURCE_SUFFIXES.iter().any(|suffix| {
        name.len()
            .checked_sub(suffix.len())
            .and_then(|start| name.as_bytes().get(start..))
            .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix.as_bytes()))
    })
}

pub(super) fn safe_archive_name(name: &str) -> Result<String> {
    if name.is_empty() || name.contains('\0') {
        return Err(Error::InvalidPath(PathBuf::from(name)));
    }
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(Error::InvalidPath(PathBuf::from(name)));
    }

    let mut safe = String::new();
    for segment in normalized.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." || segment.contains(':') {
            return Err(Error::InvalidPath(PathBuf::from(name)));
        }
        if !safe.is_empty() {
            safe.push('/');
        }
        safe.push_str(segment);
    }
    if safe.is_empty() {
        return Err(Error::InvalidPath(PathBuf::from(name)));
    }
    Ok(safe)
}

pub(super) fn zip_declared_entry_count(data: &[u8]) -> Result<Option<usize>> {
    let minimum = data.len().saturating_sub(65_557);
    let Some(relative) = data
        .get(minimum..)
        .and_then(|tail| tail.windows(4).rposition(|bytes| bytes == b"PK\x05\x06"))
    else {
        return Ok(None);
    };
    let offset = minimum
        .checked_add(relative)
        .ok_or(Error::Overflow("ZIP end record offset"))?;
    let end_record = data
        .get(offset..offset.saturating_add(22))
        .ok_or_else(|| Error::parse("truncated ZIP end-of-central-directory record"))?;
    let entries = u16::from_le_bytes(
        end_record
            .get(10..12)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| Error::parse("invalid ZIP entry count"))?,
    );
    if entries != u16::MAX {
        return Ok(Some(usize::from(entries)));
    }

    let locator_offset = offset
        .checked_sub(20)
        .ok_or_else(|| Error::parse("ZIP64 archive is missing its locator"))?;
    let locator = data
        .get(locator_offset..offset)
        .ok_or_else(|| Error::parse("truncated ZIP64 locator"))?;
    if locator.get(..4) != Some(b"PK\x06\x07") {
        return Err(Error::parse("ZIP64 archive is missing its locator"));
    }
    let record_offset = u64::from_le_bytes(
        locator
            .get(8..16)
            .ok_or_else(|| Error::parse("invalid ZIP64 locator"))?
            .try_into()
            .map_err(|_| Error::parse("invalid ZIP64 locator"))?,
    );
    let record_offset =
        usize::try_from(record_offset).map_err(|_| Error::Overflow("ZIP64 end record offset"))?;
    let record = data
        .get(record_offset..record_offset.saturating_add(40))
        .ok_or_else(|| Error::parse("truncated ZIP64 end record"))?;
    if record.get(..4) != Some(b"PK\x06\x06") {
        return Err(Error::parse("invalid ZIP64 end record signature"));
    }
    let count = u64::from_le_bytes(
        record
            .get(32..40)
            .ok_or_else(|| Error::parse("invalid ZIP64 entry count"))?
            .try_into()
            .map_err(|_| Error::parse("invalid ZIP64 entry count"))?,
    );
    Ok(Some(
        usize::try_from(count).map_err(|_| Error::Overflow("ZIP64 entry count"))?,
    ))
}
