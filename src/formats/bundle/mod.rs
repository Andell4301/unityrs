//! Reading and writing Unity asset bundles.

use crate::compression::{
    Compression, CompressionCodecRegistry, compress_block_with_codecs, compress_unity_lzma,
    compression_chunk_size_with_codecs, decompress_block, decompress_block_with_codecs,
    decompress_block_with_codecs_into, decompress_unity_lzma_reader_into,
    ensure_bundle_codec_available,
};
use crate::encryption::{
    ArchiveStorageDecryptor, ArchiveStorageHeader, AssetBundleKey, missing_key_error,
};
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::reader::{ByteOrder, Reader};
use crate::serialized::SerializedFile;
use crate::version::UnityVersion;
use crate::writer::Writer;
use std::borrow::Cow;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::Arc;
use tracing::warn;

pub const ARCHIVE_COMPRESSION_MASK: u32 = 0x3f;
pub const ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED: u32 = 0x40;
pub const ARCHIVE_BLOCKS_INFO_AT_END: u32 = 0x80;
pub const ARCHIVE_OLD_WEB_PLUGIN_COMPATIBILITY: u32 = 0x100;
pub const ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING: u32 = 0x200;
pub const ARCHIVE_ENCRYPTION_LEGACY_CHINA: u32 = 0x400;
pub const ARCHIVE_ENCRYPTION_CHINA: u32 = 0x1000;

pub const BLOCK_ENCRYPTED: u16 = 0x100;

/// Compression metadata for one UnityFS block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockInfo {
    pub uncompressed_size: u32,
    pub compressed_size: u32,
    pub flags: u16,
    /// Compressed-data offset relative to the block-data start (UnityFS v9+).
    pub offset: Option<u64>,
}

/// Raw `(archive_flags, block_info_flags)` for UnityFS packing.
///
/// The pair is ordered archive flags first, data-block flags second:
/// `archive_flags` is written into the UnityFS header, and `block_info_flags`
/// is stamped on every data block in the block-info table.
/// `archive_flags` must include [`ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundlePackerFlags {
    pub archive_flags: u32,
    pub block_info_flags: u16,
}

impl BundlePackerFlags {
    pub const fn new(archive_flags: u32, block_info_flags: u16) -> Self {
        Self {
            archive_flags,
            block_info_flags,
        }
    }
}

impl From<(u32, u16)> for BundlePackerFlags {
    fn from((archive_flags, block_info_flags): (u32, u16)) -> Self {
        Self::new(archive_flags, block_info_flags)
    }
}

/// Compression presets for UnityFS output.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum BundlePacker {
    /// Uncompressed block info and data: archive flags `0x40` = 64, block
    /// flags `64`.
    ///
    /// The block flags repeat `0x40`, which falls outside
    /// [`COMPRESSION_ID_MASK`](crate::compression::COMPRESSION_ID_MASK)
    /// (`0x3f`), so the codec id reads back as 0 and every block decodes as
    /// uncompressed.
    #[default]
    None,
    /// Reuse the archive flags and the first data block's flags.
    Original,
    /// LZ4 blocks with the block info stored at the end of the archive:
    /// archive flags `0x40 | 0x80 | 2` = 194, block flags `2`.
    Lz4,
    /// LZ4 high compression (level 9) with the block info at the end: archive
    /// flags `0x40 | 0x80 | 3` = 195, block flags `3`.
    Lz4Hc,
    /// LZMA blocks with the block info in the header: archive flags
    /// `0x40 | 1` = 65, block flags `1`.
    Lzma,
    /// Explicit archive and data-block flags.
    Raw(BundlePackerFlags),
}

impl From<BundlePackerFlags> for BundlePacker {
    fn from(flags: BundlePackerFlags) -> Self {
        Self::Raw(flags)
    }
}

impl From<(u32, u16)> for BundlePacker {
    fn from(flags: (u32, u16)) -> Self {
        Self::Raw(flags.into())
    }
}

/// A streamed level from a legacy UnityWeb or UnityRaw header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyLevel {
    pub compressed_size: u32,
    pub uncompressed_size: u32,
}

/// Header fields used by pre-v6 UnityWeb and UnityRaw bundles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyHeader {
    pub hash: Option<[u8; 16]>,
    pub crc: Option<u32>,
    pub minimum_streamed_bytes: u32,
    pub number_of_levels_before_streaming: u32,
    pub levels: Vec<LegacyLevel>,
    pub complete_file_size: Option<u32>,
    pub file_info_header_size: Option<u32>,
}

impl Default for LegacyHeader {
    fn default() -> Self {
        Self {
            hash: None,
            crc: None,
            minimum_streamed_bytes: 0,
            number_of_levels_before_streaming: 1,
            levels: vec![LegacyLevel {
                compressed_size: 0,
                uncompressed_size: 0,
            }],
            complete_file_size: None,
            file_info_header_size: None,
        }
    }
}

/// The bundle's on-disk layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleFormat {
    /// UnityFS and the version-6 UnityWeb/UnityRaw block-and-directory layout.
    FileSystem {
        uses_block_alignment: bool,
        /// UnityWeb/UnityRaw v6 stores one extra byte after the archive flags.
        header_byte: Option<u8>,
    },
    Legacy(LegacyHeader),
}

/// A file in a [`UnityBundle`].
///
/// Parsed entries share the decompressed block buffer. Replacing the data
/// detaches that entry from the buffer.
#[derive(Debug, Clone)]
pub struct BundleEntry {
    pub name: String,
    pub flags: u32,
    /// Offset in the original decompressed block stream.
    pub source_offset: usize,
    storage: Arc<Vec<u8>>,
    range: Range<usize>,
    original_name_bytes: Option<Vec<u8>>,
}

impl BundleEntry {
    pub fn new(name: impl Into<String>, flags: u32, data: Vec<u8>) -> Self {
        let len = data.len();
        Self {
            name: name.into(),
            flags,
            source_offset: 0,
            storage: Arc::new(data),
            range: 0..len,
            original_name_bytes: None,
        }
    }

    /// Name bytes used on save.
    ///
    /// Invalid UTF-8 from a parsed bundle is preserved until [`Self::name`]
    /// changes.
    pub fn name_bytes(&self) -> &[u8] {
        preserved_text_bytes(&self.name, &self.original_name_bytes)
    }

    /// Sets a UTF-8 name and drops any preserved raw name bytes.
    pub fn set_name(&mut self, name: impl Into<String>) {
        self.name = name.into();
        self.original_name_bytes = None;
    }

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

    /// Replaces the payload; its offset and size are recomputed on save.
    pub fn set_data(&mut self, data: Vec<u8>) {
        let len = data.len();
        self.storage = Arc::new(data);
        self.range = 0..len;
        self.source_offset = 0;
    }

    fn from_source(
        name_bytes: Vec<u8>,
        flags: u32,
        source_offset: usize,
        size: usize,
        storage: Arc<Vec<u8>>,
    ) -> Result<Self> {
        let (name, original_name_bytes) = decode_preserved_text(name_bytes);
        let end = source_offset
            .checked_add(size)
            .ok_or(Error::Overflow("bundle entry range"))?;
        if storage.get(source_offset..end).is_none() {
            return Err(Error::parse(format!(
                "bundle entry {name:?} range {source_offset}..{end} exceeds decompressed size {}",
                storage.len()
            )));
        }
        Ok(Self {
            name,
            flags,
            source_offset,
            storage,
            range: source_offset..end,
            original_name_bytes,
        })
    }
}

/// Backward-compatible name for a bundle entry.
pub type DirectoryNode = BundleEntry;

/// A UnityFS, UnityWeb, or UnityRaw bundle.
#[derive(Debug, Clone)]
pub struct UnityBundle {
    pub signature: String,
    pub bundle_version: u32,
    /// Unity's player-version header string; also available as
    /// [`Self::version_player`].
    pub unity_version: String,
    /// Unity's engine-version header string; also available as
    /// [`Self::version_engine`].
    pub unity_revision: String,
    /// Raw file-system archive flags, including block-info compression/layout.
    pub archive_flags: u32,
    pub block_info_hash: [u8; 16],
    /// Original block sizes and flags, used as templates when rebuilding.
    pub blocks: Vec<BlockInfo>,
    pub entries: Vec<BundleEntry>,
    pub format: BundleFormat,
    pub(crate) header_changed: bool,
    limits: Limits,
    compression_codecs: CompressionCodecRegistry,
    original_signature_bytes: Option<Vec<u8>>,
    original_unity_version_bytes: Option<Vec<u8>>,
    original_unity_revision_bytes: Option<Vec<u8>>,
}

mod api;
mod assets;
pub use assets::{PlatformRewrite, PlatformRewriteReport};
mod read;
use read::parse_bundle;
mod seek;
pub(crate) use seek::{SeekableBundleParse, parse_seekable_unityfs};
mod probe;
pub(crate) use probe::probe_file_system_entry_names;
mod layout;
use layout::{
    block_data_extent, block_data_start, block_info_record_size, collect_entry_data,
    collect_entry_layout, compress_output_blocks, read_block_offset,
};
mod io;
use io::{
    align_offset, read_seek_bytes, read_seek_cstring, read_seek_i64, read_seek_u32, seek_align,
};
mod legacy;
use legacy::{parse_legacy, write_legacy};
mod write;
use write::write_file_system;
mod util;
pub use util::strip_archive_prefix;
use util::{
    align_value, archive_is_encrypted, check_limit, compress_legacy_lzma, decode_preserved_text,
    engine_requires_version_six_alignment, is_resource_name, padding_for, path_basename,
    preserved_text_bytes, read_nonnegative_i64, reserve_exact, split_extension,
    strip_archive_encryption_flags, uses_old_archive_flags, usize_to_i32, usize_to_i64,
    usize_to_u32, validate_common_header, validate_file_system_signature, writer_with_capacity,
};

#[cfg(test)]
mod tests;
