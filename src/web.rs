//! Reading and writing Unity WebData containers.
//!
//! WebData is a little-endian archive, optionally wrapped in gzip or Brotli.

use crate::compression::{compress_brotli, compress_gzip, decompress_brotli, decompress_gzip};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::{ByteOrder, Reader};
use crate::writer::Writer;
use std::ops::Range;
use std::sync::Arc;

const GZIP_MAGIC: &[u8; 2] = b"\x1f\x8b";
const BROTLI_MARKER: &[u8; 6] = b"brotli";
const BROTLI_MARKER_OFFSET: usize = 0x20;
const DEFAULT_SIGNATURE: &str = "UnityWebData1.0";

/// Outer compression for a WebData container.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WebCompression {
    #[default]
    None,
    Gzip,
    Brotli,
}

/// A file in a [`WebFile`].
///
/// Parsed entries share the decoded container buffer. Replacing the data
/// detaches that entry from the buffer.
#[derive(Debug, Clone)]
pub struct WebFileEntry {
    pub path: String,
    /// Offset in the decoded source container.
    pub source_offset: usize,
    storage: Arc<Vec<u8>>,
    range: Range<usize>,
    original_path_bytes: Option<Vec<u8>>,
}

impl WebFileEntry {
    /// Creates an entry backed by its own buffer.
    pub fn new(path: impl Into<String>, data: Vec<u8>) -> Self {
        let len = data.len();
        Self {
            path: path.into(),
            source_offset: 0,
            storage: Arc::new(data),
            range: 0..len,
            original_path_bytes: None,
        }
    }

    /// Path bytes used on save.
    ///
    /// Invalid UTF-8 from a parsed archive is preserved until [`Self::path`]
    /// changes.
    pub fn path_bytes(&self) -> &[u8] {
        preserved_text_bytes(&self.path, &self.original_path_bytes)
    }

    /// Sets a UTF-8 path and drops any preserved raw path bytes.
    pub fn set_path(&mut self, path: impl Into<String>) {
        self.path = path.into();
        self.original_path_bytes = None;
    }

    /// Borrows the entry data.
    pub fn data(&self) -> &[u8] {
        self.storage.get(self.range.clone()).unwrap_or_default()
    }

    pub(crate) fn shared_storage(&self) -> (Arc<Vec<u8>>, Range<usize>) {
        (Arc::clone(&self.storage), self.range.clone())
    }

    pub fn len(&self) -> usize {
        self.data().len()
    }

    pub fn is_empty(&self) -> bool {
        self.data().is_empty()
    }

    /// Replaces the entry data; its offset is recomputed on save.
    pub fn set_data(&mut self, data: Vec<u8>) {
        let len = data.len();
        self.storage = Arc::new(data);
        self.range = 0..len;
        self.source_offset = 0;
    }

    fn from_source(
        path_bytes: Vec<u8>,
        source_offset: usize,
        size: usize,
        storage: Arc<Vec<u8>>,
    ) -> Result<Self> {
        let (path, original_path_bytes) = decode_preserved_text(path_bytes);
        let end = source_offset
            .checked_add(size)
            .ok_or(Error::Overflow("WebFile entry range"))?;
        if storage.get(source_offset..end).is_none() {
            return Err(Error::parse(format!(
                "WebFile entry {path:?} range {source_offset}..{end} exceeds decoded size {}",
                storage.len()
            )));
        }
        Ok(Self {
            path,
            source_offset,
            storage,
            range: source_offset..end,
            original_path_bytes,
        })
    }
}

/// A `UnityWebData*` or `TuanjieWebData*` archive.
#[derive(Debug, Clone)]
pub struct WebFile {
    pub signature: String,
    pub compression: WebCompression,
    pub entries: Vec<WebFileEntry>,
    limits: Limits,
    original_signature_bytes: Option<Vec<u8>>,
}

impl WebFile {
    /// Parses with the default resource limits.
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_bytes_with_limits(data, Limits::default())
    }

    /// Parses with custom resource limits.
    pub fn from_bytes_with_limits(data: Vec<u8>, limits: Limits) -> Result<Self> {
        check_limit("WebFile input size", data.len(), limits.max_input_size)?;
        let (compression, decoded) = decode_container(data, limits)?;
        check_limit(
            "WebFile decoded size",
            decoded.len(),
            limits.max_decompressed_size,
        )?;

        let mut reader = Reader::new(&decoded, ByteOrder::Little);
        let signature_bytes = reader.read_cstring_bytes_limited(limits.max_string_size)?;
        validate_signature_bytes(&signature_bytes)?;
        let (signature, original_signature_bytes) = decode_preserved_text(signature_bytes);

        let header_length = read_nonnegative_i32(&mut reader, "WebFile header length")?;
        if header_length > decoded.len() {
            return Err(Error::parse(format!(
                "WebFile header length {header_length} exceeds decoded size {}",
                decoded.len()
            )));
        }
        let header_start = usize::try_from(reader.pos())
            .map_err(|_| Error::Overflow("WebFile header position"))?;
        if header_length < header_start {
            return Err(Error::parse(format!(
                "WebFile header ends at {header_length}, before its entries begin at {header_start}"
            )));
        }

        let header = decoded
            .get(..header_length)
            .ok_or_else(|| Error::parse("invalid WebFile header range"))?;
        let mut header_reader = Reader::new(header, ByteOrder::Little);
        header_reader.set_pos(header_start as u64);

        let mut records = Vec::new();
        while header_reader.pos() < header_length as u64 {
            if records.len() >= limits.max_archive_entries {
                return Err(Error::limit(
                    "WebFile entry count",
                    records.len().saturating_add(1),
                    limits.max_archive_entries,
                ));
            }
            if header_reader.remaining() < 12 {
                return Err(Error::parse(format!(
                    "WebFile directory has {} trailing bytes; an entry needs at least 12",
                    header_reader.remaining()
                )));
            }

            let offset = read_nonnegative_i32(&mut header_reader, "WebFile entry offset")?;
            let size = read_nonnegative_i32(&mut header_reader, "WebFile entry size")?;
            let path_length =
                read_nonnegative_i32(&mut header_reader, "WebFile entry path length")?;
            check_limit(
                "WebFile entry path length",
                path_length,
                limits.max_string_size,
            )?;
            if path_length > header_reader.remaining() {
                return Err(Error::parse(format!(
                    "WebFile entry path length {path_length} exceeds the remaining {} header bytes",
                    header_reader.remaining()
                )));
            }
            let path_bytes = header_reader.read_bytes(path_length)?;
            let path = String::from_utf8_lossy(&path_bytes);

            if offset < header_length {
                return Err(Error::parse(format!(
                    "WebFile entry {path:?} starts at {offset}, inside the {header_length}-byte header"
                )));
            }
            let end = offset
                .checked_add(size)
                .ok_or(Error::Overflow("WebFile entry range"))?;
            if end > decoded.len() {
                return Err(Error::parse(format!(
                    "WebFile entry {path:?} range {offset}..{end} exceeds decoded size {}",
                    decoded.len()
                )));
            }
            records.push((path_bytes, offset, size));
        }

        if header_reader.pos() != header_length as u64 {
            return Err(Error::parse(
                "WebFile directory did not end at its declared boundary",
            ));
        }

        let storage = Arc::new(decoded);
        let mut entries = Vec::new();
        reserve_exact(&mut entries, records.len(), "WebFile entries")?;
        for (path_bytes, offset, size) in records {
            entries.push(WebFileEntry::from_source(
                path_bytes,
                offset,
                size,
                Arc::clone(&storage),
            )?);
        }

        Ok(Self {
            signature,
            compression,
            entries,
            limits,
            original_signature_bytes,
        })
    }

    /// Creates an uncompressed archive with Unity's default signature.
    pub fn new(entries: Vec<WebFileEntry>) -> Self {
        Self {
            signature: DEFAULT_SIGNATURE.to_owned(),
            compression: WebCompression::None,
            entries,
            limits: Limits::default(),
            original_signature_bytes: None,
        }
    }

    /// Signature bytes used on save.
    pub fn signature_bytes(&self) -> &[u8] {
        preserved_text_bytes(&self.signature, &self.original_signature_bytes)
    }

    /// Sets the signature and drops any preserved raw bytes.
    pub fn set_signature(&mut self, signature: impl Into<String>) {
        self.signature = signature.into();
        self.original_signature_bytes = None;
    }

    /// Finds the last matching path.
    pub fn entry(&self, path: &str) -> Option<&WebFileEntry> {
        self.entries.iter().rev().find(|entry| entry.path == path)
    }

    /// Finds the last matching path.
    pub fn entry_mut(&mut self, path: &str) -> Option<&mut WebFileEntry> {
        self.entries
            .iter_mut()
            .rev()
            .find(|entry| entry.path == path)
    }

    /// Mutable form of [`Self::entry_by_path_bytes`].
    pub fn entry_by_path_bytes(&self, path: &[u8]) -> Option<&WebFileEntry> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.path_bytes() == path)
    }

    /// Finds the last entry with this exact on-disk path.
    pub fn entry_by_path_bytes_mut(&mut self, path: &[u8]) -> Option<&mut WebFileEntry> {
        self.entries
            .iter_mut()
            .rev()
            .find(|entry| entry.path_bytes() == path)
    }

    /// Borrows data from the last matching path.
    pub fn extract(&self, path: &str) -> Option<&[u8]> {
        self.entry(path).map(WebFileEntry::data)
    }

    /// Borrows data from the last matching on-disk path.
    pub fn extract_by_path_bytes(&self, path: &[u8]) -> Option<&[u8]> {
        self.entry_by_path_bytes(path).map(WebFileEntry::data)
    }

    /// Saves with the current signature and compression.
    pub fn save(&self) -> Result<Vec<u8>> {
        self.save_with_options(self.compression, &self.signature, self.limits)
    }

    /// Saves with the selected outer compression.
    pub fn repack(&self, compression: WebCompression) -> Result<Vec<u8>> {
        self.save_with_options(compression, &self.signature, self.limits)
    }

    /// Saves with explicit output settings and resource limits.
    pub fn save_with_options(
        &self,
        compression: WebCompression,
        signature: &str,
        limits: Limits,
    ) -> Result<Vec<u8>> {
        let signature_bytes = if signature == self.signature {
            self.signature_bytes()
        } else {
            signature.as_bytes()
        };
        validate_signature_bytes(signature_bytes)?;
        check_limit(
            "WebFile signature length",
            signature_bytes.len(),
            limits.max_string_size,
        )?;
        check_limit(
            "WebFile entry count",
            self.entries.len(),
            limits.max_archive_entries,
        )?;

        let mut header_length = signature_bytes
            .len()
            .checked_add(1)
            .and_then(|value| value.checked_add(4))
            .ok_or(Error::Overflow("WebFile header length"))?;
        for entry in &self.entries {
            let path_bytes = entry.path_bytes();
            check_limit(
                "WebFile entry path length",
                path_bytes.len(),
                limits.max_string_size,
            )?;
            header_length = header_length
                .checked_add(12)
                .and_then(|value| value.checked_add(path_bytes.len()))
                .ok_or(Error::Overflow("WebFile header length"))?;
        }
        let _ = usize_to_i32(header_length, "WebFile header length")?;

        let mut raw_length = header_length;
        for entry in &self.entries {
            let _ = usize_to_i32(entry.len(), "WebFile entry size")?;
            raw_length = raw_length
                .checked_add(entry.len())
                .ok_or(Error::Overflow("WebFile output length"))?;
        }
        check_limit(
            "WebFile decoded output size",
            raw_length,
            limits.max_decompressed_size,
        )?;

        let mut writer = Writer::with_capacity(raw_length, ByteOrder::Little)?;
        writer.write_cstring_bytes(signature_bytes)?;
        writer.write_i32(usize_to_i32(header_length, "WebFile header length")?)?;

        let mut data_offset = header_length;
        for entry in &self.entries {
            let path_bytes = entry.path_bytes();
            writer.write_i32(usize_to_i32(data_offset, "WebFile entry offset")?)?;
            writer.write_i32(usize_to_i32(entry.len(), "WebFile entry size")?)?;
            writer.write_i32(usize_to_i32(path_bytes.len(), "WebFile entry path length")?)?;
            writer.write_bytes(path_bytes)?;
            data_offset = data_offset
                .checked_add(entry.len())
                .ok_or(Error::Overflow("WebFile entry offset"))?;
        }
        if writer.position() != header_length {
            return Err(Error::parse(format!(
                "constructed WebFile header has {} bytes; expected {header_length}",
                writer.position()
            )));
        }
        for entry in &self.entries {
            writer.write_bytes(entry.data())?;
        }
        let raw = writer.into_inner();
        if raw.len() != raw_length {
            return Err(Error::parse(format!(
                "constructed WebFile has {} bytes; expected {raw_length}",
                raw.len()
            )));
        }

        let output = match compression {
            WebCompression::None => raw,
            WebCompression::Gzip => compress_gzip(&raw)?,
            WebCompression::Brotli => compress_brotli(&raw)?,
        };
        check_limit(
            "WebFile encoded output size",
            output.len(),
            limits.max_input_size,
        )?;
        Ok(output)
    }
}

fn decode_container(data: Vec<u8>, limits: Limits) -> Result<(WebCompression, Vec<u8>)> {
    if data.starts_with(GZIP_MAGIC) {
        let decoded = decompress_gzip(&data, limits.max_decompressed_size)?;
        return Ok((WebCompression::Gzip, decoded));
    }

    let has_brotli_marker = data
        .get(BROTLI_MARKER_OFFSET..BROTLI_MARKER_OFFSET + BROTLI_MARKER.len())
        == Some(BROTLI_MARKER.as_slice());
    if has_brotli_marker {
        let decoded = decompress_brotli(&data, limits.max_decompressed_size)?;
        return Ok((WebCompression::Brotli, decoded));
    }

    if has_web_signature(&data) {
        return Ok((WebCompression::None, data));
    }

    // Brotli has no fixed magic bytes and not every producer writes the marker
    // checked above - this crate's own writer does not - so try a bounded decode
    // and validate the WebData signature.
    if let Ok(decoded) = decompress_brotli(&data, limits.max_decompressed_size)
        && has_web_signature(&decoded)
    {
        return Ok((WebCompression::Brotli, decoded));
    }

    Ok((WebCompression::None, data))
}

fn validate_signature_bytes(signature: &[u8]) -> Result<()> {
    if signature.starts_with(b"UnityWebData") || signature.starts_with(b"TuanjieWebData") {
        Ok(())
    } else {
        Err(Error::parse(format!(
            "invalid WebFile signature {:?}; expected UnityWebData* or TuanjieWebData*",
            String::from_utf8_lossy(signature)
        )))
    }
}

fn has_web_signature(data: &[u8]) -> bool {
    data.starts_with(b"UnityWebData") || data.starts_with(b"TuanjieWebData")
}

fn preserved_text_bytes<'a>(current: &'a str, original: &'a Option<Vec<u8>>) -> &'a [u8] {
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

fn decode_preserved_text(bytes: Vec<u8>) -> (String, Option<Vec<u8>>) {
    match String::from_utf8(bytes) {
        Ok(text) => (text, None),
        Err(error) => {
            let bytes = error.into_bytes();
            let text = String::from_utf8_lossy(&bytes).into_owned();
            (text, Some(bytes))
        }
    }
}

fn read_nonnegative_i32(reader: &mut Reader<'_>, field: &'static str) -> Result<usize> {
    let value = reader.read_i32()?;
    usize::try_from(value).map_err(|_| Error::parse(format!("negative {field}: {value}")))
}

fn usize_to_i32(value: usize, field: &'static str) -> Result<i32> {
    i32::try_from(value).map_err(|_| Error::Overflow(field))
}

fn check_limit(kind: &'static str, actual: usize, limit: usize) -> Result<()> {
    if actual > limit {
        Err(Error::limit(kind, actual, limit))
    } else {
        Ok(())
    }
}

fn reserve_exact<T>(values: &mut Vec<T>, additional: usize, kind: &'static str) -> Result<()> {
    values
        .try_reserve_exact(additional)
        .map_err(|_| Error::Allocation {
            kind,
            requested: additional,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_fixture(signature: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let files = files
            .iter()
            .map(|(path, data)| (path.as_bytes(), *data))
            .collect::<Vec<_>>();
        raw_fixture_bytes(signature.as_bytes(), &files)
    }

    fn raw_fixture_bytes(signature: &[u8], files: &[(&[u8], &[u8])]) -> Vec<u8> {
        let header_length =
            signature.len() + 1 + 4 + files.iter().map(|(path, _)| 12 + path.len()).sum::<usize>();
        let mut raw = Vec::new();
        raw.extend_from_slice(signature);
        raw.push(0);
        raw.extend_from_slice(&(header_length as i32).to_le_bytes());

        let mut offset = header_length;
        for (path, data) in files {
            raw.extend_from_slice(&(offset as i32).to_le_bytes());
            raw.extend_from_slice(&(data.len() as i32).to_le_bytes());
            raw.extend_from_slice(&(path.len() as i32).to_le_bytes());
            raw.extend_from_slice(path);
            offset += data.len();
        }
        for (_, data) in files {
            raw.extend_from_slice(data);
        }
        raw
    }

    fn assert_fixture(web: &WebFile, signature: &str, compression: WebCompression) {
        assert_eq!(web.signature, signature);
        assert_eq!(web.compression, compression);
        assert_eq!(web.entries.len(), 2);
        assert_eq!(web.extract("CAB-main"), Some(b"asset bytes".as_slice()));
        assert_eq!(
            web.extract("CAB-main.resS"),
            Some(b"resource bytes".as_slice())
        );
    }

    #[test]
    fn parses_and_rebuilds_raw_unity_webdata() {
        let raw = raw_fixture(
            "UnityWebData1.0",
            &[
                ("CAB-main", b"asset bytes"),
                ("CAB-main.resS", b"resource bytes"),
            ],
        );
        let web = WebFile::from_bytes(raw.clone()).unwrap();
        assert_fixture(&web, "UnityWebData1.0", WebCompression::None);
        assert_eq!(web.save().unwrap(), raw);
    }

    #[test]
    fn parses_and_rebuilds_gzip_tuanjie_webdata() {
        let raw = raw_fixture(
            "TuanjieWebData1.0",
            &[
                ("CAB-main", b"asset bytes"),
                ("CAB-main.resS", b"resource bytes"),
            ],
        );
        let compressed = compress_gzip(&raw).unwrap();
        let web = WebFile::from_bytes(compressed).unwrap();
        assert_fixture(&web, "TuanjieWebData1.0", WebCompression::Gzip);

        let saved = web.save().unwrap();
        let reparsed = WebFile::from_bytes(saved).unwrap();
        assert_fixture(&reparsed, "TuanjieWebData1.0", WebCompression::Gzip);
    }

    #[test]
    fn parses_and_rebuilds_brotli_webdata_without_magic_marker() {
        let raw = raw_fixture(
            "UnityWebData1.0",
            &[
                ("CAB-main", b"asset bytes"),
                ("CAB-main.resS", b"resource bytes"),
            ],
        );
        let compressed = compress_brotli(&raw).unwrap();
        assert_ne!(
            compressed.get(BROTLI_MARKER_OFFSET..BROTLI_MARKER_OFFSET + 6),
            Some(BROTLI_MARKER.as_slice())
        );

        let web = WebFile::from_bytes(compressed).unwrap();
        assert_fixture(&web, "UnityWebData1.0", WebCompression::Brotli);
        let reparsed = WebFile::from_bytes(web.save().unwrap()).unwrap();
        assert_fixture(&reparsed, "UnityWebData1.0", WebCompression::Brotli);
    }

    #[test]
    fn replacement_is_used_when_repacking() {
        let raw = raw_fixture("UnityWebData1.0", &[("file", b"old")]);
        let mut web = WebFile::from_bytes(raw).unwrap();
        web.entry_mut("file")
            .unwrap()
            .set_data(b"new payload".to_vec());

        let reparsed = WebFile::from_bytes(web.repack(WebCompression::None).unwrap()).unwrap();
        assert_eq!(reparsed.extract("file"), Some(b"new payload".as_slice()));
    }

    #[test]
    fn invalid_utf8_signature_and_paths_round_trip_and_track_edits() {
        let signature = b"UnityWebData1.0\xff";
        let first_path = b"CAB-\x80";
        let second_path = b"CAB-\x81";
        let raw = raw_fixture_bytes(
            signature,
            &[
                (first_path.as_slice(), b"first"),
                (second_path.as_slice(), b"second"),
            ],
        );

        let web = WebFile::from_bytes(raw.clone()).unwrap();
        assert_eq!(web.signature_bytes(), signature);
        assert_eq!(web.entries[0].path_bytes(), first_path);
        assert_eq!(web.entries[1].path_bytes(), second_path);
        assert_eq!(web.entries[0].path, web.entries[1].path);
        assert_eq!(
            web.entry_by_path_bytes(first_path).unwrap().data(),
            b"first"
        );
        assert_eq!(
            web.entry_by_path_bytes(second_path).unwrap().data(),
            b"second"
        );
        assert_eq!(web.save().unwrap(), raw);

        let mut edited = web.clone();
        edited.signature.push_str("-edited");
        edited.entries[0].path.push_str(".assets");
        let reparsed = WebFile::from_bytes(edited.save().unwrap()).unwrap();
        assert_eq!(reparsed.signature_bytes(), edited.signature.as_bytes());
        assert_eq!(
            reparsed.entries[0].path_bytes(),
            edited.entries[0].path.as_bytes()
        );
        assert_eq!(reparsed.entries[1].path_bytes(), second_path);

        let mut explicitly_replaced = web;
        let display_path = explicitly_replaced.entries[0].path.clone();
        explicitly_replaced.entries[0].set_path(display_path.clone());
        assert_eq!(
            explicitly_replaced.entries[0].path_bytes(),
            display_path.as_bytes()
        );
    }

    #[test]
    fn rejects_entry_ranges_outside_the_container() {
        let mut raw = raw_fixture("UnityWebData1.0", &[("file", b"data")]);
        let offset_position = "UnityWebData1.0".len() + 1 + 4;
        raw[offset_position..offset_position + 4].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(WebFile::from_bytes(raw).is_err());
    }

    #[test]
    fn enforces_decode_limit() {
        let raw = raw_fixture("UnityWebData1.0", &[("file", &[7; 256])]);
        let compressed = compress_gzip(&raw).unwrap();
        let limits = Limits {
            max_decompressed_size: 64,
            ..Limits::conservative()
        };
        assert!(WebFile::from_bytes_with_limits(compressed, limits).is_err());
    }
}
