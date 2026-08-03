//! Compression codecs used by Unity bundles and web containers.

use crate::{Error, Result};
use flate2::Compression as GzipLevel;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use std::collections::BTreeMap;
use std::fmt;
use std::io::{Cursor, Read, Write};
use std::sync::Arc;

/// Mask for compression IDs stored in archive flags.
pub const COMPRESSION_ID_MASK: u8 = 0x3f;

/// Codec for UnityFS block info and data blocks.
///
/// Each entry groups decompression, compression, and chunk size. Any six-bit
/// ID is valid; IDs `0..=4` override the built-in codecs.
pub trait BundleCompressionCodec: Send + Sync {
    /// Decompresses one bundle block.
    ///
    /// The registry checks the returned length against both size arguments.
    fn decompress(
        &self,
        data: &[u8],
        expected_size: usize,
        max_output_size: usize,
    ) -> Result<Vec<u8>>;

    /// Compresses one bundle block.
    ///
    /// The registry rejects a returned buffer larger than `max_output_size`.
    fn compress(&self, data: &[u8], max_output_size: usize) -> Result<Vec<u8>>;

    /// Largest input passed to one compression call.
    fn chunk_size(&self) -> usize;
}

/// Custom codecs keyed by Unity's raw six-bit codec ID.
///
/// A custom codec takes precedence over the built-in codec with the same ID.
/// The registry is not global, so different bundles can use different codecs.
#[derive(Clone, Default)]
pub struct CompressionCodecRegistry {
    codecs: BTreeMap<u8, Arc<dyn BundleCompressionCodec>>,
}

impl fmt::Debug for CompressionCodecRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompressionCodecRegistry")
            .field("codec_ids", &self.codecs.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl CompressionCodecRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a codec, returning the previous codec for that ID.
    pub fn register<C>(
        &mut self,
        codec_id: u8,
        codec: C,
    ) -> Result<Option<Arc<dyn BundleCompressionCodec>>>
    where
        C: BundleCompressionCodec + 'static,
    {
        self.register_arc(codec_id, Arc::new(codec))
    }

    /// Registers a shared codec.
    pub fn register_arc(
        &mut self,
        codec_id: u8,
        codec: Arc<dyn BundleCompressionCodec>,
    ) -> Result<Option<Arc<dyn BundleCompressionCodec>>> {
        validate_codec_id(codec_id)?;
        let chunk_size = codec.chunk_size();
        if chunk_size == 0 {
            return Err(Error::parse(format!(
                "compression codec {codec_id} has a zero chunk size"
            )));
        }
        Ok(self.codecs.insert(codec_id, codec))
    }

    pub fn remove(&mut self, codec_id: u8) -> Option<Arc<dyn BundleCompressionCodec>> {
        self.codecs.remove(&codec_id)
    }

    pub fn get(&self, codec_id: u8) -> Option<&Arc<dyn BundleCompressionCodec>> {
        self.codecs.get(&codec_id)
    }

    pub fn contains(&self, codec_id: u8) -> bool {
        self.codecs.contains_key(&codec_id)
    }

    pub fn is_empty(&self) -> bool {
        self.codecs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.codecs.len()
    }

    pub fn codec_ids(&self) -> impl ExactSizeIterator<Item = u8> + '_ {
        self.codecs.keys().copied()
    }
}

fn validate_codec_id(codec_id: u8) -> Result<()> {
    if codec_id > COMPRESSION_ID_MASK {
        return Err(Error::parse(format!(
            "compression codec ID {codec_id} exceeds Unity's six-bit range"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Compression {
    None = 0,
    Lzma = 1,
    Lz4 = 2,
    Lz4Hc = 3,
    Lzham = 4,
}

impl TryFrom<u32> for Compression {
    type Error = Error;

    fn try_from(value: u32) -> Result<Self> {
        match value & 0x3f {
            0 => Ok(Self::None),
            1 => Ok(Self::Lzma),
            2 => Ok(Self::Lz4),
            3 => Ok(Self::Lz4Hc),
            4 => Ok(Self::Lzham),
            other => Err(Error::unsupported(format!("compression type {other}"))),
        }
    }
}

/// Decompresses a block by its raw six-bit codec ID.
///
/// Custom codecs take precedence over built-ins.
pub fn decompress_block_with_codecs(
    data: &[u8],
    expected_size: usize,
    codec_id: u8,
    max_output_size: usize,
    codecs: &CompressionCodecRegistry,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    decompress_block_with_codecs_into(
        data,
        expected_size,
        codec_id,
        max_output_size,
        codecs,
        &mut output,
    )?;
    Ok(output)
}

/// Compresses a block by its raw six-bit codec ID.
pub fn compress_block_with_codecs(
    data: &[u8],
    codec_id: u8,
    max_output_size: usize,
    codecs: &CompressionCodecRegistry,
) -> Result<Vec<u8>> {
    validate_codec_id(codec_id)?;
    let output = if let Some(codec) = codecs.get(codec_id) {
        codec.compress(data, max_output_size)?
    } else {
        let compression = Compression::try_from(u32::from(codec_id))
            .map_err(|_| missing_codec_error(codec_id, "compression"))?;
        compress_block(data, compression)?
    };
    if output.len() > max_output_size {
        return Err(Error::limit(
            "compressed bundle block size",
            output.len(),
            max_output_size,
        ));
    }
    Ok(output)
}

/// Returns the block size to use when saving with a raw codec ID.
pub fn compression_chunk_size_with_codecs(
    codec_id: u8,
    codecs: &CompressionCodecRegistry,
) -> Result<usize> {
    validate_codec_id(codec_id)?;
    if let Some(codec) = codecs.get(codec_id) {
        let chunk_size = codec.chunk_size();
        if chunk_size == 0 {
            return Err(Error::parse(format!(
                "compression codec {codec_id} has a zero chunk size"
            )));
        }
        return Ok(chunk_size);
    }
    match Compression::try_from(u32::from(codec_id)) {
        Ok(Compression::None | Compression::Lzma) => Ok(u32::MAX as usize),
        Ok(Compression::Lz4 | Compression::Lz4Hc) => Ok(0x20_000),
        Ok(Compression::Lzham) => Err(Error::unsupported(
            "LZHAM has no built-in compression chunk size; register a custom codec",
        )),
        Err(_) => Err(missing_codec_error(codec_id, "compression chunk size")),
    }
}

pub(crate) fn ensure_bundle_codec_available(
    codec_id: u8,
    codecs: &CompressionCodecRegistry,
) -> Result<()> {
    validate_codec_id(codec_id)?;
    if codecs.contains(codec_id) || Compression::try_from(u32::from(codec_id)).is_ok() {
        Ok(())
    } else {
        Err(missing_codec_error(codec_id, "decompression"))
    }
}

pub(crate) fn decompress_block_with_codecs_into(
    data: &[u8],
    expected_size: usize,
    codec_id: u8,
    max_output_size: usize,
    codecs: &CompressionCodecRegistry,
    output: &mut Vec<u8>,
) -> Result<()> {
    validate_codec_id(codec_id)?;
    if expected_size > max_output_size {
        return Err(Error::limit(
            "decompressed block size",
            expected_size,
            max_output_size,
        ));
    }
    let Some(codec) = codecs.get(codec_id) else {
        let compression = Compression::try_from(u32::from(codec_id))
            .map_err(|_| missing_codec_error(codec_id, "decompression"))?;
        return decompress_block_into(data, expected_size, compression, max_output_size, output);
    };

    let decoded = codec.decompress(data, expected_size, max_output_size)?;
    if decoded.len() > max_output_size {
        return Err(Error::limit(
            "custom decompressed block size",
            decoded.len(),
            max_output_size,
        ));
    }
    if decoded.len() != expected_size {
        return Err(Error::parse(format!(
            "custom codec {codec_id} output has {} bytes; expected {expected_size}",
            decoded.len()
        )));
    }
    extend_bytes(output, &decoded, "custom decompressed block output")
}

fn missing_codec_error(codec_id: u8, operation: &str) -> Error {
    Error::unsupported(format!(
        "no bundle {operation} codec is registered for compression ID {codec_id}"
    ))
}

pub fn decompress_block(
    data: &[u8],
    expected_size: usize,
    compression: Compression,
    max_output_size: usize,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    decompress_block_into(
        data,
        expected_size,
        compression,
        max_output_size,
        &mut output,
    )?;
    Ok(output)
}

/// Appends a decompressed block to `output`.
///
/// On error, `output` is truncated back to its original length. Writing in
/// place avoids a temporary block-sized buffer while assembling a bundle.
pub(crate) fn decompress_block_into(
    data: &[u8],
    expected_size: usize,
    compression: Compression,
    max_output_size: usize,
    output: &mut Vec<u8>,
) -> Result<()> {
    if expected_size > max_output_size {
        return Err(Error::limit(
            "decompressed block size",
            expected_size,
            max_output_size,
        ));
    }
    let original_len = output.len();
    let final_len = original_len
        .checked_add(expected_size)
        .ok_or(Error::Overflow("decompressed block output size"))?;

    let result = (|| match compression {
        Compression::None => {
            if data.len() != expected_size {
                return Err(Error::parse(format!(
                    "uncompressed block has {} bytes; expected {expected_size}",
                    data.len()
                )));
            }
            extend_bytes(output, data, "uncompressed block output")
        }
        Compression::Lz4 | Compression::Lz4Hc => {
            output
                .try_reserve_exact(expected_size)
                .map_err(|_| Error::Allocation {
                    kind: "LZ4 output",
                    requested: final_len,
                })?;
            output.resize(final_len, 0);
            let destination = output
                .get_mut(original_len..final_len)
                .ok_or(Error::Overflow("LZ4 output range"))?;
            let written = lz4_flex::block::decompress_into(data, destination)
                .map_err(|error| Error::parse(format!("LZ4 decompression failed: {error}")))?;
            if written != expected_size {
                return Err(Error::parse(format!(
                    "LZ4 output has {written} bytes; expected {expected_size}"
                )));
            }
            Ok(())
        }
        Compression::Lzma => decompress_unity_lzma_slice_into_named(
            data,
            expected_size,
            max_output_size,
            "decompressed block size",
            "decompressed block",
            output,
        ),
        Compression::Lzham => Err(Error::unsupported(
            "LZHAM-compressed blocks are not supported; Unity removed the codec",
        )),
    })();

    if let Err(error) = result {
        output.truncate(original_len);
        return Err(error);
    }
    if output.len() != final_len {
        output.truncate(original_len);
        return Err(Error::parse(format!(
            "decompressed block has {} bytes; expected {expected_size}",
            output.len().saturating_sub(original_len)
        )));
    }
    Ok(())
}

pub fn compress_block(data: &[u8], compression: Compression) -> Result<Vec<u8>> {
    match compression {
        Compression::None => try_copy_bytes(data, "uncompressed block"),
        Compression::Lzma => compress_unity_lzma(data, false),
        Compression::Lz4 | Compression::Lz4Hc => {
            let maximum_size = data
                .len()
                .checked_mul(110)
                .and_then(|size| size.checked_div(100))
                .and_then(|size| size.checked_add(20))
                .ok_or(Error::Overflow("LZ4 maximum output size"))?;
            let mut output = try_zeroed_bytes(maximum_size, "LZ4 compressed output")?;
            let written = lz4_flex::block::compress_into(data, &mut output)
                .map_err(|error| Error::parse(format!("LZ4 compression failed: {error}")))?;
            output.truncate(written);
            Ok(output)
        }
        Compression::Lzham => Err(Error::unsupported(
            "LZHAM compression is not supported; Unity removed the codec",
        )),
    }
}

pub fn decompress_unity_lzma(
    data: &[u8],
    expected_size: usize,
    max_output_size: usize,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    decompress_unity_lzma_slice_into_named(
        data,
        expected_size,
        max_output_size,
        "LZMA output size",
        "LZMA output",
        &mut output,
    )?;
    Ok(output)
}

#[allow(clippy::too_many_arguments)]
fn decompress_unity_lzma_slice_into_named(
    data: &[u8],
    expected_size: usize,
    max_output_size: usize,
    limit_kind: &'static str,
    output_kind: &'static str,
    output: &mut Vec<u8>,
) -> Result<()> {
    if expected_size > max_output_size {
        return Err(Error::limit(limit_kind, expected_size, max_output_size));
    }
    if data.len() < 5 {
        return Err(Error::parse(
            "LZMA stream is shorter than its five-byte properties",
        ));
    }

    let properties = data
        .get(..5)
        .and_then(|bytes| <&[u8; 5]>::try_from(bytes).ok())
        .ok_or_else(|| Error::parse("invalid LZMA properties"))?;
    let dictionary_size = u32::from_le_bytes(
        properties
            .get(1..5)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
            .ok_or_else(|| Error::parse("invalid LZMA dictionary size"))?,
    );
    check_lzma_dictionary_size(dictionary_size)?;

    let expected_size_u64 =
        u64::try_from(expected_size).map_err(|_| Error::Overflow("LZMA expected size"))?;
    let payload = if data.len() >= 13 {
        let possible_size = data
            .get(5..13)
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
            .ok_or_else(|| Error::parse("invalid LZMA size field"))?;
        if u64::from_le_bytes(possible_size) == expected_size_u64 {
            data.get(13..).ok_or(Error::Overflow("LZMA payload size"))?
        } else {
            data.get(5..).ok_or(Error::Overflow("LZMA payload size"))?
        }
    } else {
        data.get(5..).ok_or(Error::Overflow("LZMA payload size"))?
    };
    decode_unity_lzma_payload_into(
        payload,
        expected_size,
        expected_size_u64,
        properties[0],
        dictionary_size,
        output_kind,
        output,
    )
}

/// Appends one bounded Unity-framed LZMA stream read from `reader`.
///
/// The reader may contain later bundle blocks. At most `compressed_size`
/// bytes are exposed to the decoder, and callers can reposition after this
/// function if the decoder finishes before consuming its whole block.
pub(crate) fn decompress_unity_lzma_reader_into<R: Read>(
    reader: &mut R,
    compressed_size: usize,
    expected_size: usize,
    max_output_size: usize,
    output: &mut Vec<u8>,
) -> Result<()> {
    decompress_unity_lzma_reader_into_named(
        reader,
        compressed_size,
        expected_size,
        max_output_size,
        "decompressed block size",
        "decompressed block",
        output,
    )
}

#[allow(clippy::too_many_arguments)]
fn decompress_unity_lzma_reader_into_named<R: Read>(
    reader: &mut R,
    compressed_size: usize,
    expected_size: usize,
    max_output_size: usize,
    limit_kind: &'static str,
    output_kind: &'static str,
    output: &mut Vec<u8>,
) -> Result<()> {
    if expected_size > max_output_size {
        return Err(Error::limit(limit_kind, expected_size, max_output_size));
    }
    if compressed_size < 5 {
        return Err(Error::parse(
            "LZMA stream is shorter than its five-byte properties",
        ));
    }

    let mut properties = [0u8; 5];
    reader.read_exact(&mut properties)?;
    let dictionary_size = u32::from_le_bytes(
        properties
            .get(1..5)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
            .ok_or_else(|| Error::parse("invalid LZMA dictionary size"))?,
    );
    check_lzma_dictionary_size(dictionary_size)?;

    let expected_size_u64 =
        u64::try_from(expected_size).map_err(|_| Error::Overflow("LZMA expected size"))?;
    let mut possible_size = [0u8; 8];
    let (payload_prefix, bytes_read_after_properties) = if compressed_size >= 13 {
        reader.read_exact(&mut possible_size)?;
        if u64::from_le_bytes(possible_size) == expected_size_u64 {
            (&[][..], 8usize)
        } else {
            (&possible_size[..], 8usize)
        }
    } else {
        (&[][..], 0usize)
    };
    let remaining = compressed_size
        .checked_sub(5)
        .and_then(|size| size.checked_sub(bytes_read_after_properties))
        .ok_or(Error::Overflow("LZMA payload size"))?;
    let payload = payload_prefix.chain(
        reader.take(u64::try_from(remaining).map_err(|_| Error::Overflow("LZMA payload size"))?),
    );
    decode_unity_lzma_payload_into(
        payload,
        expected_size,
        expected_size_u64,
        properties[0],
        dictionary_size,
        output_kind,
        output,
    )
}

fn check_lzma_dictionary_size(dictionary_size: u32) -> Result<()> {
    let dictionary_size_usize =
        usize::try_from(dictionary_size).map_err(|_| Error::Overflow("LZMA dictionary size"))?;
    // Small outputs can still declare an 8 MiB dictionary, so cap dictionary
    // memory separately from the output limit.
    let dictionary_limit = 64 * 1024 * 1024;
    if dictionary_size_usize > dictionary_limit {
        return Err(Error::limit(
            "LZMA dictionary size",
            dictionary_size_usize,
            dictionary_limit,
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_unity_lzma_payload_into<R: Read>(
    payload: R,
    expected_size: usize,
    expected_size_u64: u64,
    properties: u8,
    dictionary_size: u32,
    output_kind: &'static str,
    output: &mut Vec<u8>,
) -> Result<()> {
    let mut decoder = lzma_rust2::LzmaReader::new_with_props(
        payload,
        expected_size_u64,
        properties,
        dictionary_size,
        None,
    )
    .map_err(|error| Error::parse(format!("LZMA decompression failed: {error}")))?;

    let original_len = output.len();
    let final_len = original_len
        .checked_add(expected_size)
        .ok_or(Error::Overflow("decompressed block output size"))?;
    output
        .try_reserve_exact(expected_size)
        .map_err(|_| Error::Allocation {
            kind: "LZMA output",
            requested: final_len,
        })?;
    let mut writer = AppendingWriter::new(output, final_len);
    let result = std::io::copy(&mut decoder, &mut writer)
        .map_err(|error| Error::parse(format!("LZMA decompression failed: {error}")));
    if let Err(error) = result {
        writer.bytes.truncate(original_len);
        return Err(error);
    }
    if writer.bytes.len() != final_len {
        let actual = writer.bytes.len().saturating_sub(original_len);
        writer.bytes.truncate(original_len);
        return Err(Error::parse(format!(
            "{output_kind} has {actual} bytes; expected {expected_size}",
        )));
    }
    Ok(())
}

pub fn compress_unity_lzma(data: &[u8], include_size: bool) -> Result<Vec<u8>> {
    let mut framed = LimitedWriter::new(usize::MAX);
    lzma_rs::lzma_compress(&mut Cursor::new(data), &mut framed)?;
    let mut framed = framed.into_inner();
    if framed.len() < 13 {
        return Err(Error::parse("LZMA encoder produced an incomplete header"));
    }
    if include_size {
        let size = u64::try_from(data.len())
            .map_err(|_| Error::Overflow("LZMA uncompressed size"))?
            .to_le_bytes();
        framed
            .get_mut(5..13)
            .ok_or_else(|| Error::parse("LZMA encoder size field is missing"))?
            .copy_from_slice(&size);
        Ok(framed)
    } else {
        let mut unity = framed;
        drop(unity.drain(5..13));
        Ok(unity)
    }
}

pub fn decompress_gzip(data: &[u8], max_output_size: usize) -> Result<Vec<u8>> {
    read_limited(GzDecoder::new(data), max_output_size, "gzip output")
}

pub fn compress_gzip(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(LimitedWriter::new(usize::MAX), GzipLevel::default());
    encoder.write_all(data)?;
    Ok(encoder.finish()?.into_inner())
}

pub fn decompress_brotli(data: &[u8], max_output_size: usize) -> Result<Vec<u8>> {
    read_limited(
        brotli::Decompressor::new(data, 4096),
        max_output_size,
        "Brotli output",
    )
}

pub fn compress_brotli(data: &[u8]) -> Result<Vec<u8>> {
    let mut output = LimitedWriter::new(usize::MAX);
    {
        let mut compressor = brotli::CompressorWriter::new(&mut output, 4096, 11, 22);
        compressor.write_all(data)?;
    }
    Ok(output.into_inner())
}

fn read_limited(
    mut reader: impl Read,
    max_output_size: usize,
    kind: &'static str,
) -> Result<Vec<u8>> {
    let mut output = LimitedWriter::new(max_output_size);
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        let bytes = buffer
            .get(..read)
            .ok_or(Error::Overflow("decompression read size"))?;
        output.append(bytes, kind)?;
    }
    Ok(output.into_inner())
}

struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
}

impl LimitedWriter {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }

    fn reserve_for_end(
        &mut self,
        end: usize,
    ) -> std::result::Result<(), std::collections::TryReserveError> {
        if end <= self.bytes.capacity() {
            return Ok(());
        }
        let minimum_growth = 8 * 1024;
        let target = end
            .max(self.bytes.capacity().saturating_mul(2))
            .max(minimum_growth.min(self.limit))
            .min(self.limit);
        self.bytes
            .try_reserve_exact(target.saturating_sub(self.bytes.len()))
    }

    fn append(&mut self, buffer: &[u8], kind: &'static str) -> Result<()> {
        let end = self
            .bytes
            .len()
            .checked_add(buffer.len())
            .ok_or(Error::Overflow("compressed stream output size"))?;
        if end > self.limit {
            return Err(Error::limit(kind, end, self.limit));
        }
        self.reserve_for_end(end).map_err(|_| Error::Allocation {
            kind,
            requested: end,
        })?;
        self.bytes.extend_from_slice(buffer);
        Ok(())
    }

    fn into_inner(self) -> Vec<u8> {
        self.bytes
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let end = self
            .bytes
            .len()
            .checked_add(buffer.len())
            .ok_or_else(|| std::io::Error::other("decompressed output size overflow"))?;
        if end > self.limit {
            return Err(std::io::Error::other("decompressed output exceeds limit"));
        }
        self.reserve_for_end(end)
            .map_err(|_| std::io::Error::other("unable to reserve output memory"))?;
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct AppendingWriter<'a> {
    bytes: &'a mut Vec<u8>,
    limit: usize,
}

impl<'a> AppendingWriter<'a> {
    fn new(bytes: &'a mut Vec<u8>, limit: usize) -> Self {
        Self { bytes, limit }
    }
}

impl Write for AppendingWriter<'_> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let end = self
            .bytes
            .len()
            .checked_add(buffer.len())
            .ok_or_else(|| std::io::Error::other("decompressed output size overflow"))?;
        if end > self.limit {
            return Err(std::io::Error::other("decompressed output exceeds limit"));
        }
        self.bytes
            .try_reserve_exact(buffer.len())
            .map_err(|_| std::io::Error::other("unable to reserve output memory"))?;
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn try_zeroed_bytes(len: usize, kind: &'static str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| Error::Allocation {
            kind,
            requested: len,
        })?;
    bytes.resize(len, 0);
    Ok(bytes)
}

fn try_copy_bytes(data: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(data.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: data.len(),
        })?;
    bytes.extend_from_slice(data);
    Ok(bytes)
}

fn extend_bytes(output: &mut Vec<u8>, data: &[u8], kind: &'static str) -> Result<()> {
    let requested = output
        .len()
        .checked_add(data.len())
        .ok_or(Error::Overflow("byte buffer size"))?;
    output
        .try_reserve_exact(data.len())
        .map_err(|_| Error::Allocation { kind, requested })?;
    output.extend_from_slice(data);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct XorCodec {
        chunk_size: usize,
    }

    impl BundleCompressionCodec for XorCodec {
        fn decompress(
            &self,
            data: &[u8],
            _expected_size: usize,
            _max_output_size: usize,
        ) -> Result<Vec<u8>> {
            Ok(data.iter().map(|byte| byte ^ 0xa5).collect())
        }

        fn compress(&self, data: &[u8], _max_output_size: usize) -> Result<Vec<u8>> {
            Ok(data.iter().map(|byte| byte ^ 0xa5).collect())
        }

        fn chunk_size(&self) -> usize {
            self.chunk_size
        }
    }

    struct WrongSizeCodec;

    impl BundleCompressionCodec for WrongSizeCodec {
        fn decompress(
            &self,
            _data: &[u8],
            expected_size: usize,
            _max_output_size: usize,
        ) -> Result<Vec<u8>> {
            Ok(vec![0; expected_size.saturating_add(1)])
        }

        fn compress(&self, _data: &[u8], max_output_size: usize) -> Result<Vec<u8>> {
            Ok(vec![0; max_output_size.saturating_add(1)])
        }

        fn chunk_size(&self) -> usize {
            32
        }
    }

    #[test]
    fn codecs_round_trip() {
        let data = b"unityrs testing\0".repeat(1024);
        for codec in [
            Compression::None,
            Compression::Lzma,
            Compression::Lz4,
            Compression::Lz4Hc,
        ] {
            let compressed = compress_block(&data, codec).unwrap();
            let decoded = decompress_block(&compressed, data.len(), codec, data.len()).unwrap();
            assert_eq!(decoded, data);
        }
        let gzip = compress_gzip(&data).unwrap();
        assert_eq!(decompress_gzip(&gzip, data.len()).unwrap(), data);
        let brotli = compress_brotli(&data).unwrap();
        assert_eq!(decompress_brotli(&brotli, data.len()).unwrap(), data);
    }

    #[test]
    fn custom_registry_round_trips_raw_ids_and_overrides_builtins() {
        let mut codecs = CompressionCodecRegistry::new();
        codecs.register(37, XorCodec { chunk_size: 17 }).unwrap();
        codecs
            .register(Compression::None as u8, XorCodec { chunk_size: 23 })
            .unwrap();

        let data = b"game-specific bundle codec";
        for codec_id in [37, Compression::None as u8] {
            let encoded = compress_block_with_codecs(data, codec_id, 1024, &codecs).unwrap();
            assert_ne!(encoded, data);
            let decoded =
                decompress_block_with_codecs(&encoded, data.len(), codec_id, 1024, &codecs)
                    .unwrap();
            assert_eq!(decoded, data);
        }
        assert_eq!(compression_chunk_size_with_codecs(37, &codecs).unwrap(), 17);
        assert_eq!(codecs.codec_ids().collect::<Vec<_>>(), vec![0, 37]);
    }

    #[test]
    fn registry_validates_ids_chunk_sizes_and_callback_output() {
        let mut codecs = CompressionCodecRegistry::new();
        assert!(matches!(
            codecs.register(64, XorCodec { chunk_size: 1 }),
            Err(Error::Parse(_))
        ));
        assert!(matches!(
            codecs.register(5, XorCodec { chunk_size: 0 }),
            Err(Error::Parse(_))
        ));
        codecs.register(5, WrongSizeCodec).unwrap();

        let decode_error = decompress_block_with_codecs(b"x", 4, 5, 4, &codecs).unwrap_err();
        assert!(matches!(decode_error, Error::LimitExceeded { .. }));
        let compress_error = compress_block_with_codecs(b"x", 5, 4, &codecs).unwrap_err();
        assert!(matches!(compress_error, Error::LimitExceeded { .. }));

        let missing = decompress_block_with_codecs(b"x", 1, 63, 1, &codecs).unwrap_err();
        assert!(matches!(missing, Error::Unsupported(_)));
    }

    #[test]
    fn output_limit_is_enforced() {
        let data = vec![0; 1024];
        let gzip = compress_gzip(&data).unwrap();
        assert!(decompress_gzip(&gzip, 128).is_err());
    }

    #[test]
    fn uncompressed_blocks_must_match_their_declared_size() {
        let error = decompress_block(b"short", 10, Compression::None, 10)
            .expect_err("mismatched uncompressed block is rejected");
        assert!(matches!(error, Error::Parse(_)));
    }

    #[test]
    fn impossible_lz4_allocation_is_reported() {
        let error = decompress_block(&[], usize::MAX, Compression::Lz4, usize::MAX)
            .expect_err("capacity overflow is reported");
        assert!(matches!(error, Error::Allocation { .. }));
    }

    #[test]
    fn lzma_dictionary_has_an_independent_ceiling() {
        let mut properties = [0u8; 5];
        properties[1..].copy_from_slice(&(65u32 * 1024 * 1024).to_le_bytes());
        let error = decompress_unity_lzma(&properties, 0, usize::MAX)
            .expect_err("oversized dictionary is rejected");
        assert!(matches!(error, Error::LimitExceeded { .. }));
    }

    #[test]
    fn block_decode_can_append_directly_and_rolls_back_on_error() {
        let data = b"direct block output".repeat(128);
        for codec in [
            Compression::None,
            Compression::Lzma,
            Compression::Lz4,
            Compression::Lz4Hc,
        ] {
            let compressed = compress_block(&data, codec).unwrap();
            let mut output = b"prefix".to_vec();
            decompress_block_into(&compressed, data.len(), codec, data.len(), &mut output).unwrap();
            assert_eq!(output.get(..6), Some(b"prefix".as_slice()));
            assert_eq!(output.get(6..), Some(data.as_slice()));
        }

        let mut output = b"unchanged".to_vec();
        assert!(decompress_block_into(b"bad", 4, Compression::None, 4, &mut output).is_err());
        assert_eq!(output, b"unchanged");
    }

    #[test]
    fn slice_lzma_matches_reader_for_valid_and_malformed_streams() {
        fn decode_with_reader(
            data: &[u8],
            expected_size: usize,
            max_output_size: usize,
            prefix: &[u8],
        ) -> (Result<()>, Vec<u8>) {
            let mut output = prefix.to_vec();
            let mut reader = Cursor::new(data);
            let result = decompress_unity_lzma_reader_into_named(
                &mut reader,
                data.len(),
                expected_size,
                max_output_size,
                "LZMA output size",
                "LZMA output",
                &mut output,
            );
            (result, output)
        }

        fn decode_with_slice(
            data: &[u8],
            expected_size: usize,
            max_output_size: usize,
            prefix: &[u8],
        ) -> (Result<()>, Vec<u8>) {
            let mut output = prefix.to_vec();
            let result = decompress_unity_lzma_slice_into_named(
                data,
                expected_size,
                max_output_size,
                "LZMA output size",
                "LZMA output",
                &mut output,
            );
            (result, output)
        }

        fn assert_same(data: &[u8], expected_size: usize, max_output_size: usize, prefix: &[u8]) {
            let (reader_result, reader_output) =
                decode_with_reader(data, expected_size, max_output_size, prefix);
            let (slice_result, slice_output) =
                decode_with_slice(data, expected_size, max_output_size, prefix);
            match (reader_result, slice_result) {
                (Ok(()), Ok(())) => {}
                (Err(reader), Err(slice)) => {
                    assert_eq!(
                        std::mem::discriminant(&slice),
                        std::mem::discriminant(&reader)
                    );
                    assert_eq!(slice.to_string(), reader.to_string());
                }
                (reader, slice) => panic!("reader={reader:?}, slice={slice:?}"),
            }
            assert_eq!(slice_output, reader_output);
        }

        let decoded = b"slice and reader LZMA parity".repeat(32);
        for include_size in [false, true] {
            let compressed = compress_unity_lzma(&decoded, include_size).unwrap();
            assert_same(&compressed, decoded.len(), decoded.len(), b"prefix");
            assert_same(
                &compressed,
                decoded.len(),
                decoded.len().saturating_sub(1),
                b"prefix",
            );
            assert_same(
                &compressed,
                decoded.len().saturating_add(1),
                decoded.len().saturating_add(1),
                b"prefix",
            );
            for length in 0..=compressed.len() {
                assert_same(
                    &compressed[..length],
                    decoded.len(),
                    decoded.len(),
                    b"prefix",
                );
            }
        }

        let mut oversized_dictionary = compress_unity_lzma(&decoded, false).unwrap();
        oversized_dictionary[1..5].copy_from_slice(&(64 * 1024 * 1024_u32 + 1).to_le_bytes());
        assert_same(
            &oversized_dictionary,
            decoded.len(),
            decoded.len(),
            b"prefix",
        );
    }

    #[test]
    fn sized_lzma_stream_records_the_actual_input_length() {
        let data = b"known-size LZMA stream".repeat(32);
        let compressed = compress_unity_lzma(&data, true).unwrap();
        let declared = compressed
            .get(5..13)
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
            .map(u64::from_le_bytes);
        assert_eq!(declared, u64::try_from(data.len()).ok());
        assert_eq!(
            decompress_unity_lzma(&compressed, data.len(), data.len()).unwrap(),
            data
        );
    }
}
