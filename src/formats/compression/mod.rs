//! Compression codecs used by Unity bundles and web containers.

use crate::{Error, Result};
use flate2::Compression as GzipLevel;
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

mod codecs;
pub use codecs::{
    compress_block_with_codecs, compression_chunk_size_with_codecs, decompress_block_with_codecs,
};
pub(crate) use codecs::{decompress_block_with_codecs_into, ensure_bundle_codec_available};
mod block;
pub(crate) use block::decompress_block_into;
pub use block::{compress_block, decompress_block};
mod lzma;
pub(crate) use lzma::check_lzma_dictionary_size;
pub(crate) use lzma::decompress_unity_lzma_reader_into;
#[cfg(test)]
use lzma::decompress_unity_lzma_reader_into_named;
use lzma::decompress_unity_lzma_slice_into_named;
pub use lzma::{compress_unity_lzma, decompress_unity_lzma};
mod containers;
pub use containers::{compress_brotli, compress_gzip, decompress_brotli, decompress_gzip};
mod io;
use io::{AppendingWriter, LimitedWriter};
use io::{extend_bytes, read_limited, try_copy_bytes, try_zeroed_bytes};

#[cfg(test)]
mod tests;
