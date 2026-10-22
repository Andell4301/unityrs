//! Custom codec dispatch and size validation.

use super::{
    Compression, CompressionCodecRegistry, Error, Result, compress_block, decompress_block_into,
    extend_bytes, validate_codec_id,
};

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
