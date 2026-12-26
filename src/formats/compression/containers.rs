//! Gzip and Brotli container compression.

use flate2::read::MultiGzDecoder;
use std::io::Write;

use super::{GzEncoder, GzipLevel, LimitedWriter, Result, read_limited};

pub fn decompress_gzip(data: &[u8], max_output_size: usize) -> Result<Vec<u8>> {
    read_limited(MultiGzDecoder::new(data), max_output_size, "gzip output")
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
