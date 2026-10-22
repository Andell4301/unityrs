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
    /// LZ4HC-compatible blocks with the block info at the end: archive
    /// flags `0x40 | 0x80 | 3` = 195, block flags `3`.
    /// Uses the existing LZ4 encoder; codec 3 is wire-compatible with codec 2.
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
    limits: Limits,
    compression_codecs: CompressionCodecRegistry,
    original_signature_bytes: Option<Vec<u8>>,
    original_unity_version_bytes: Option<Vec<u8>>,
    original_unity_revision_bytes: Option<Vec<u8>>,
}

impl UnityBundle {
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_bytes_with_limits(data, Limits::default())
    }

    pub fn from_bytes_with_limits(data: Vec<u8>, limits: Limits) -> Result<Self> {
        check_limit("bundle input size", data.len(), limits.max_input_size)?;
        parse_bundle(&data, limits, None, &CompressionCodecRegistry::default())
    }

    /// Parses with custom compression codecs.
    pub fn from_bytes_with_codecs(
        data: Vec<u8>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::from_bytes_with_codecs_and_limits(data, codecs, Limits::default())
    }

    /// Parses with custom compression codecs and resource limits.
    pub fn from_bytes_with_codecs_and_limits(
        data: Vec<u8>,
        codecs: &CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        check_limit("bundle input size", data.len(), limits.max_input_size)?;
        parse_bundle(&data, limits, None, codecs)
    }

    /// Parses a Unity China bundle with the given AES key.
    pub fn from_bytes_with_key(data: Vec<u8>, key: [u8; 16]) -> Result<Self> {
        Self::from_bytes_with_key_and_limits(data, key, Limits::default())
    }

    /// Parses a keyed bundle with custom resource limits.
    pub fn from_bytes_with_key_and_limits(
        data: Vec<u8>,
        key: [u8; 16],
        limits: Limits,
    ) -> Result<Self> {
        check_limit("bundle input size", data.len(), limits.max_input_size)?;
        let key = AssetBundleKey::new(key);
        parse_bundle(
            &data,
            limits,
            Some(&key),
            &CompressionCodecRegistry::default(),
        )
    }

    /// Parses a keyed bundle with custom codecs and resource limits.
    pub fn from_bytes_with_key_codecs_and_limits(
        data: Vec<u8>,
        key: [u8; 16],
        codecs: &CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        check_limit("bundle input size", data.len(), limits.max_input_size)?;
        let key = AssetBundleKey::new(key);
        parse_bundle(&data, limits, Some(&key), codecs)
    }

    /// Creates a UnityFS bundle with LZ4-compressed blocks and the block info
    /// at the end of the archive.
    pub fn new_unityfs(
        bundle_version: u32,
        version_player: impl Into<String>,
        version_engine: impl Into<String>,
    ) -> Self {
        let unity_revision = version_engine.into();
        let uses_block_alignment =
            bundle_version >= 7 || engine_requires_version_six_alignment(&unity_revision);
        Self {
            signature: "UnityFS".to_owned(),
            bundle_version,
            unity_version: version_player.into(),
            unity_revision,
            archive_flags: ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
                | ARCHIVE_BLOCKS_INFO_AT_END
                | Compression::Lz4 as u32,
            block_info_hash: [0; 16],
            blocks: vec![BlockInfo {
                uncompressed_size: 0,
                compressed_size: 0,
                flags: Compression::Lz4 as u16,
                offset: None,
            }],
            entries: Vec::new(),
            format: BundleFormat::FileSystem {
                uses_block_alignment,
                header_byte: None,
            },
            limits: Limits::default(),
            compression_codecs: CompressionCodecRegistry::default(),
            original_signature_bytes: None,
            original_unity_version_bytes: None,
            original_unity_revision_bytes: None,
        }
    }

    /// Creates a legacy UnityWeb or UnityRaw bundle.
    pub fn new_legacy(
        signature: impl Into<String>,
        bundle_version: u32,
        version_player: impl Into<String>,
        version_engine: impl Into<String>,
    ) -> Result<Self> {
        let signature = signature.into();
        if !matches!(signature.as_str(), "UnityWeb" | "UnityRaw") {
            return Err(Error::parse(format!(
                "legacy bundle signature must be UnityWeb or UnityRaw, got {signature:?}"
            )));
        }
        if bundle_version == 6 {
            return Err(Error::parse(
                "UnityWeb/UnityRaw version 6 uses the file-system bundle layout",
            ));
        }
        let mut legacy = LegacyHeader::default();
        if bundle_version >= 4 {
            legacy.hash = Some([0; 16]);
            legacy.crc = Some(0);
        }
        if bundle_version >= 2 {
            legacy.complete_file_size = Some(0);
        }
        if bundle_version >= 3 {
            legacy.file_info_header_size = Some(0);
        }
        Ok(Self {
            signature,
            bundle_version,
            unity_version: version_player.into(),
            unity_revision: version_engine.into(),
            archive_flags: 0,
            block_info_hash: [0; 16],
            blocks: Vec::new(),
            entries: Vec::new(),
            format: BundleFormat::Legacy(legacy),
            limits: Limits::default(),
            compression_codecs: CompressionCodecRegistry::default(),
            original_signature_bytes: None,
            original_unity_version_bytes: None,
            original_unity_revision_bytes: None,
        })
    }

    /// Signature bytes used on save.
    pub fn signature_bytes(&self) -> &[u8] {
        preserved_text_bytes(&self.signature, &self.original_signature_bytes)
    }

    /// Player-version bytes used on save.
    pub fn version_player_bytes(&self) -> &[u8] {
        preserved_text_bytes(&self.unity_version, &self.original_unity_version_bytes)
    }

    /// Engine-version bytes used on save.
    pub fn version_engine_bytes(&self) -> &[u8] {
        preserved_text_bytes(&self.unity_revision, &self.original_unity_revision_bytes)
    }

    /// Sets the signature and drops any preserved raw bytes.
    pub fn set_signature(&mut self, signature: impl Into<String>) {
        self.signature = signature.into();
        self.original_signature_bytes = None;
    }

    /// Sets the player version and drops any preserved raw bytes.
    pub fn set_version_player(&mut self, version: impl Into<String>) {
        self.unity_version = version.into();
        self.original_unity_version_bytes = None;
    }

    /// Sets the engine version and drops any preserved raw bytes.
    pub fn set_version_engine(&mut self, version: impl Into<String>) {
        self.unity_revision = version.into();
        self.original_unity_revision_bytes = None;
    }

    pub fn version_player(&self) -> &str {
        &self.unity_version
    }

    pub fn version_engine(&self) -> &str {
        &self.unity_revision
    }

    /// Finds the last exact-name match, so a later entry shadows an earlier
    /// duplicate.
    pub fn entry(&self, name: &str) -> Option<&BundleEntry> {
        self.entries.iter().rev().find(|entry| entry.name == name)
    }

    pub fn entry_mut(&mut self, name: &str) -> Option<&mut BundleEntry> {
        self.entries
            .iter_mut()
            .rev()
            .find(|entry| entry.name == name)
    }

    /// Mutable form of [`Self::entry_by_name_bytes`].
    pub fn entry_by_name_bytes(&self, name: &[u8]) -> Option<&BundleEntry> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.name_bytes() == name)
    }

    /// Finds the last entry with this exact on-disk name.
    pub fn entry_by_name_bytes_mut(&mut self, name: &[u8]) -> Option<&mut BundleEntry> {
        self.entries
            .iter_mut()
            .rev()
            .find(|entry| entry.name_bytes() == name)
    }

    pub fn extract(&self, name: &str) -> Option<&[u8]> {
        self.entry(name).map(BundleEntry::data)
    }

    /// Borrows data from the last entry with this exact on-disk name.
    pub fn extract_by_name_bytes(&self, name: &[u8]) -> Option<&[u8]> {
        self.entry_by_name_bytes(name).map(BundleEntry::data)
    }

    pub fn push_entry(&mut self, entry: BundleEntry) {
        self.entries.push(entry);
    }

    /// Compression codecs used on save.
    pub const fn compression_codecs(&self) -> &CompressionCodecRegistry {
        &self.compression_codecs
    }

    pub fn compression_codecs_mut(&mut self) -> &mut CompressionCodecRegistry {
        &mut self.compression_codecs
    }

    /// Sets the compression codecs used on save.
    pub fn set_compression_codecs(&mut self, codecs: CompressionCodecRegistry) {
        self.compression_codecs = codecs;
    }

    /// Applies a packer preset to this bundle.
    ///
    /// Only compression flags and block templates change. Legacy bundles ignore
    /// packer settings, and UnityWeb/UnityRaw v6 is always uncompressed.
    pub fn reconfigure_packer(&mut self, packer: impl Into<BundlePacker>) -> Result<()> {
        if matches!(self.format, BundleFormat::Legacy(_)) {
            return Ok(());
        }

        let packer = if self.signature == "UnityFS" {
            packer.into()
        } else {
            BundlePacker::None
        };
        let flags = match packer {
            BundlePacker::None => BundlePackerFlags::new(
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED,
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED as u16,
            ),
            BundlePacker::Original => BundlePackerFlags::new(
                self.archive_flags,
                self.blocks
                    .first()
                    .ok_or_else(|| {
                        Error::parse("original bundle packer requires an existing data block")
                    })?
                    .flags,
            ),
            BundlePacker::Lz4 => BundlePackerFlags::new(
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
                    | ARCHIVE_BLOCKS_INFO_AT_END
                    | Compression::Lz4 as u32,
                Compression::Lz4 as u16,
            ),
            BundlePacker::Lz4Hc => BundlePackerFlags::new(
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
                    | ARCHIVE_BLOCKS_INFO_AT_END
                    | Compression::Lz4Hc as u32,
                Compression::Lz4Hc as u16,
            ),
            BundlePacker::Lzma => BundlePackerFlags::new(
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED | Compression::Lzma as u32,
                Compression::Lzma as u16,
            ),
            BundlePacker::Raw(flags) => flags,
        };
        if flags.archive_flags & ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED == 0 {
            return Err(Error::unsupported(
                "UnityFS output always writes block info and the directory together, so archive flags must include 0x40 (ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED)",
            ));
        }

        let mut blocks = Vec::new();
        reserve_exact(&mut blocks, 1, "bundle packer block template")?;
        blocks.push(BlockInfo {
            uncompressed_size: 0,
            compressed_size: 0,
            flags: flags.block_info_flags,
            offset: None,
        });
        self.archive_flags = flags.archive_flags;
        self.blocks = blocks;
        Ok(())
    }

    /// Builder form of [`Self::reconfigure_packer`].
    pub fn with_packer(mut self, packer: impl Into<BundlePacker>) -> Result<Self> {
        self.reconfigure_packer(packer)?;
        Ok(self)
    }

    pub fn nodes(&self) -> &[DirectoryNode] {
        &self.entries
    }

    pub fn nodes_mut(&mut self) -> &mut [DirectoryNode] {
        &mut self.entries
    }

    /// Tries the exact name, then a case-insensitive basename.
    pub fn find_node(&self, name: &str) -> Option<&DirectoryNode> {
        self.entry(name).or_else(|| {
            let basename = path_basename(name);
            self.entries
                .iter()
                .rev()
                .find(|entry| path_basename(&entry.name).eq_ignore_ascii_case(basename))
        })
    }

    pub fn node_data<'a>(&self, node: &'a DirectoryNode) -> Result<&'a [u8]> {
        Ok(node.data())
    }

    /// Reads a range from a streamed resource entry.
    pub fn resolve_stream(&self, raw_path: &str, offset: usize, size: usize) -> Result<Vec<u8>> {
        let basename = strip_archive_prefix(raw_path);
        let (stem, _) = split_extension(basename);
        let suffixes = [".resource", ".assets.resS", ".resS"];
        let longest_suffix = suffixes
            .iter()
            .map(|suffix| suffix.len())
            .max()
            .unwrap_or(0);
        let candidate_capacity = stem
            .len()
            .checked_add(longest_suffix)
            .ok_or(Error::Overflow("bundle resource filename"))?;
        let mut entry = self.find_node(basename);
        let mut candidate = String::new();
        if entry.is_none() {
            candidate
                .try_reserve_exact(candidate_capacity)
                .map_err(|_| Error::Allocation {
                    kind: "bundle resource filename",
                    requested: candidate_capacity,
                })?;
            for suffix in suffixes {
                candidate.clear();
                candidate.push_str(stem);
                candidate.push_str(suffix);
                if let Some(found) = self.find_node(&candidate) {
                    entry = Some(found);
                    break;
                }
            }
        }
        let entry = entry.ok_or_else(|| {
            Error::stream(format!(
                "bundle resource {basename:?} was not found for path {raw_path:?}"
            ))
        })?;
        let end = offset
            .checked_add(size)
            .ok_or(Error::Overflow("stream resource range"))?;
        let bytes = entry.data().get(offset..end).ok_or_else(|| {
            Error::stream(format!(
                "resource {:?} range {offset}..{end} exceeds {} bytes",
                entry.name,
                entry.len()
            ))
        })?;
        copy_bytes(bytes, "bundle resource slice")
    }

    /// Patches the target platform of each serialized-file entry, then saves
    /// with the original layout and compression flags.
    pub fn save_with_platform(mut self, platform: u32) -> Result<Vec<u8>> {
        for entry in &mut self.entries {
            if is_resource_name(&entry.name) {
                continue;
            }
            let data = copy_bytes(entry.data(), "serialized bundle entry")?;
            let parsed = match SerializedFile::from_bytes(data) {
                Ok(file) => file,
                Err(_) => continue,
            };
            match parsed.with_target_platform(platform) {
                Ok(data) => entry.set_data(data),
                Err(error) => warn!("failed to patch bundle entry {:?}: {error}", entry.name),
            }
        }
        self.save()
    }

    /// Saves with the detected layout and compression.
    ///
    /// Encrypted input is written unencrypted; encryption is read-only.
    pub fn save(&self) -> Result<Vec<u8>> {
        self.save_with_limits(self.limits)
    }

    pub fn save_with_limits(&self, limits: Limits) -> Result<Vec<u8>> {
        self.save_with_codecs_and_limits(&self.compression_codecs, limits)
    }

    /// Saves with a packer preset.
    pub fn save_with_packer(&self, packer: impl Into<BundlePacker>) -> Result<Vec<u8>> {
        self.save_with_packer_and_limits(packer, self.limits)
    }

    pub fn save_with_packer_and_limits(
        &self,
        packer: impl Into<BundlePacker>,
        limits: Limits,
    ) -> Result<Vec<u8>> {
        let configured = self.clone().with_packer(packer)?;
        configured.save_with_limits(limits)
    }

    /// Saves with a packer preset and custom compression codecs.
    pub fn save_with_packer_and_codecs(
        &self,
        packer: impl Into<BundlePacker>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<Vec<u8>> {
        self.save_with_packer_codecs_and_limits(packer, codecs, self.limits)
    }

    pub fn save_with_packer_codecs_and_limits(
        &self,
        packer: impl Into<BundlePacker>,
        codecs: &CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Vec<u8>> {
        let configured = self.clone().with_packer(packer)?;
        configured.save_with_codecs_and_limits(codecs, limits)
    }

    /// Saves with custom compression codecs.
    pub fn save_with_codecs(&self, codecs: &CompressionCodecRegistry) -> Result<Vec<u8>> {
        self.save_with_codecs_and_limits(codecs, self.limits)
    }

    /// Saves with custom compression codecs and resource limits.
    pub fn save_with_codecs_and_limits(
        &self,
        codecs: &CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Vec<u8>> {
        validate_common_header(self, limits)?;
        match &self.format {
            BundleFormat::FileSystem {
                uses_block_alignment,
                header_byte,
            } => write_file_system(self, *uses_block_alignment, *header_byte, limits, codecs),
            BundleFormat::Legacy(header) => write_legacy(self, header, limits),
        }
    }
}

pub fn strip_archive_prefix(raw_path: &str) -> &str {
    let path = raw_path.strip_prefix("archive:/").unwrap_or(raw_path);
    path_basename(path)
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

fn parse_bundle(
    raw: &[u8],
    limits: Limits,
    key: Option<&AssetBundleKey>,
    codecs: &CompressionCodecRegistry,
) -> Result<UnityBundle> {
    let mut reader = Reader::new(raw, ByteOrder::Big);
    let signature_bytes = reader.read_cstring_bytes_limited(limits.max_string_size)?;
    let (signature, original_signature_bytes) = decode_preserved_text(signature_bytes);
    if signature == "UnityArchive" {
        return Err(Error::unsupported("UnityArchive bundles are not supported"));
    }
    let bundle_version = reader.read_u32()?;
    let version_player_bytes = reader.read_cstring_bytes_limited(limits.max_string_size)?;
    let (version_player, original_version_player_bytes) =
        decode_preserved_text(version_player_bytes);
    let version_engine_bytes = reader.read_cstring_bytes_limited(limits.max_string_size)?;
    let (version_engine, original_version_engine_bytes) =
        decode_preserved_text(version_engine_bytes);

    let mut bundle = match signature.as_str() {
        "UnityFS" => parse_file_system(
            raw,
            reader,
            signature,
            bundle_version,
            version_player,
            version_engine,
            limits,
            key,
            codecs,
        ),
        "UnityWeb" | "UnityRaw" if bundle_version == 6 => parse_file_system(
            raw,
            reader,
            signature,
            bundle_version,
            version_player,
            version_engine,
            limits,
            key,
            codecs,
        ),
        "UnityWeb" | "UnityRaw" => parse_legacy(
            raw,
            reader,
            signature,
            bundle_version,
            version_player,
            version_engine,
            limits,
        ),
        _ => Err(Error::unsupported(format!(
            "unknown bundle signature {signature:?}"
        ))),
    }?;
    bundle.original_signature_bytes = original_signature_bytes;
    bundle.original_unity_version_bytes = original_version_player_bytes;
    bundle.original_unity_revision_bytes = original_version_engine_bytes;
    bundle.compression_codecs = codecs.clone();
    Ok(bundle)
}

/// Result of trying the low-memory parser for a seekable host file.
///
/// The streaming path is deliberately limited to ordinary UnityFS bundles
/// using built-in codecs. Callers must retry through the byte-buffered parser
/// when [`Self::BufferedFallback`] is returned.
// This result is short-lived. Boxing the parsed bundle would add a heap
// allocation and indirection to the optimized host-file path.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SeekableBundleParse {
    Parsed {
        bundle: UnityBundle,
        physical_size: usize,
    },
    BufferedFallback,
}

/// Parses an unencrypted UnityFS bundle without retaining its compressed file
/// bytes while data blocks are expanded.
///
/// LZMA blocks are decoded directly from the seekable source. Other built-in
/// codecs retain at most one compressed block at a time. Custom codecs and
/// encrypted bundles use the existing byte-buffered path so their public
/// slice-based APIs and error behavior remain unchanged.
pub(crate) fn parse_seekable_unityfs<R: Read + Seek>(
    source: &mut R,
    limits: Limits,
    codecs: &CompressionCodecRegistry,
) -> Result<SeekableBundleParse> {
    if !codecs.is_empty() {
        return Ok(SeekableBundleParse::BufferedFallback);
    }

    let mut reader = BufReader::new(source);
    let physical_size = reader.seek(SeekFrom::End(0))?;
    let physical_size =
        usize::try_from(physical_size).map_err(|_| Error::Overflow("bundle input size"))?;
    check_limit("bundle input size", physical_size, limits.max_input_size)?;
    reader.seek(SeekFrom::Start(0))?;

    let mut signature_probe = [0u8; 8];
    let probe_size = physical_size.min(signature_probe.len());
    reader.read_exact(
        signature_probe
            .get_mut(..probe_size)
            .ok_or(Error::Overflow("bundle signature probe"))?,
    )?;
    if probe_size != signature_probe.len() || &signature_probe != b"UnityFS\0" {
        return Ok(SeekableBundleParse::BufferedFallback);
    }
    reader.seek(SeekFrom::Start(0))?;

    let signature_bytes = read_seek_cstring(&mut reader, limits.max_string_size)?;
    let (signature, original_signature_bytes) = decode_preserved_text(signature_bytes);
    if signature != "UnityFS" {
        return Ok(SeekableBundleParse::BufferedFallback);
    }
    let bundle_version = read_seek_u32(&mut reader)?;
    let version_player_bytes = read_seek_cstring(&mut reader, limits.max_string_size)?;
    let (version_player, original_version_player_bytes) =
        decode_preserved_text(version_player_bytes);
    let version_engine_bytes = read_seek_cstring(&mut reader, limits.max_string_size)?;
    let (version_engine, original_version_engine_bytes) =
        decode_preserved_text(version_engine_bytes);

    let declared_size = read_seek_i64(&mut reader)?;
    if declared_size < 0 {
        return Err(Error::parse(format!(
            "negative bundle file size {declared_size}"
        )));
    }
    let declared_size =
        usize::try_from(declared_size).map_err(|_| Error::Overflow("bundle file size"))?;
    let file_end = if declared_size == 0 {
        physical_size
    } else {
        if declared_size > physical_size {
            return Err(Error::parse(format!(
                "bundle declares {declared_size} bytes but input has {physical_size}"
            )));
        }
        declared_size
    };

    let compressed_info_size = usize::try_from(read_seek_u32(&mut reader)?)
        .map_err(|_| Error::Overflow("compressed block-info size"))?;
    let uncompressed_info_size = usize::try_from(read_seek_u32(&mut reader)?)
        .map_err(|_| Error::Overflow("block-info size"))?;
    let archive_flags = read_seek_u32(&mut reader)?;
    check_limit(
        "bundle block-info output size",
        uncompressed_info_size,
        limits.max_decompressed_size,
    )?;

    let old_flags = uses_old_archive_flags(&version_engine);
    if archive_is_encrypted(archive_flags, old_flags)
        || archive_flags & u32::from(BLOCK_ENCRYPTED) != 0
    {
        return Ok(SeekableBundleParse::BufferedFallback);
    }

    let uses_block_alignment =
        bundle_version >= 7 || engine_requires_version_six_alignment(&version_engine);
    if uses_block_alignment {
        seek_align(&mut reader, 16, file_end, "bundle header alignment")?;
    }
    let header_end = usize::try_from(reader.stream_position()?)
        .map_err(|_| Error::Overflow("block-info offset"))?;

    let info_at_end = archive_flags & ARCHIVE_BLOCKS_INFO_AT_END != 0;
    let info_start = if info_at_end {
        file_end
            .checked_sub(compressed_info_size)
            .ok_or_else(|| Error::parse("compressed block info exceeds bundle size"))?
    } else {
        header_end
    };
    let info_end = info_start
        .checked_add(compressed_info_size)
        .ok_or(Error::Overflow("block-info range"))?;
    if info_end > file_end {
        return Err(Error::parse(format!(
            "block-info range {info_start}..{info_end} exceeds bundle size {file_end}"
        )));
    }
    reader.seek(SeekFrom::Start(
        u64::try_from(info_start).map_err(|_| Error::Overflow("block-info offset"))?,
    ))?;
    let compressed_info = read_seek_bytes(
        &mut reader,
        compressed_info_size,
        "compressed bundle block info",
    )?;
    let info_codec_id = u8::try_from(archive_flags & ARCHIVE_COMPRESSION_MASK)
        .map_err(|_| Error::Overflow("bundle block-info compression ID"))?;
    ensure_bundle_codec_available(info_codec_id, codecs)?;
    let info = if info_codec_id == Compression::None as u8 {
        if compressed_info.len() != uncompressed_info_size {
            return Err(Error::parse(format!(
                "uncompressed block has {} bytes; expected {uncompressed_info_size}",
                compressed_info.len()
            )));
        }
        Cow::Borrowed(compressed_info.as_slice())
    } else {
        Cow::Owned(decompress_block_with_codecs(
            &compressed_info,
            uncompressed_info_size,
            info_codec_id,
            limits.max_decompressed_size,
            codecs,
        )?)
    };

    let needs_padding =
        !old_flags && archive_flags & ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING != 0;
    let mut data_start = if info_at_end {
        header_end
    } else {
        header_end
            .checked_add(compressed_info_size)
            .ok_or(Error::Overflow("bundle data offset"))?
    };
    if needs_padding {
        data_start = align_offset(data_start, 16, "bundle data alignment")?;
    }
    let data_limit = if info_at_end { info_start } else { file_end };
    if data_start > data_limit {
        return Err(Error::parse(format!(
            "bundle data starts at {data_start}, after its limit {data_limit}"
        )));
    }

    let mut info_reader = Reader::new(&info, ByteOrder::Big);
    let block_info_hash = info_reader.read_bytes_fixed::<16>()?;
    let block_count = info_reader.read_count("bundle block count", limits.max_bundle_blocks)?;
    let minimum_block_bytes = block_count
        .checked_mul(block_info_record_size(bundle_version))
        .ok_or(Error::Overflow("bundle block table size"))?;
    if minimum_block_bytes > info_reader.remaining() {
        return Err(Error::parse(format!(
            "{block_count} bundle blocks need at least {minimum_block_bytes} metadata bytes; {} remain",
            info_reader.remaining()
        )));
    }
    let mut blocks = Vec::new();
    reserve_exact(&mut blocks, block_count, "bundle block table")?;
    let mut total_uncompressed = 0usize;
    let mut total_compressed = 0usize;
    for _ in 0..block_count {
        let uncompressed_size = info_reader.read_u32()?;
        let compressed_size = info_reader.read_u32()?;
        let flags = info_reader.read_u16()?;
        let offset = read_block_offset(&mut info_reader, bundle_version)?;
        let codec_id = (flags & u16::from(crate::compression::COMPRESSION_ID_MASK)) as u8;
        if uncompressed_size != 0 {
            ensure_bundle_codec_available(codec_id, codecs)?;
        }
        if uncompressed_size != 0 && flags & BLOCK_ENCRYPTED != 0 {
            return Ok(SeekableBundleParse::BufferedFallback);
        }
        if uncompressed_size != 0 && codec_id == Compression::Lzham as u8 {
            return Err(Error::unsupported(
                "LZHAM-compressed blocks are not supported; Unity removed the codec",
            ));
        }
        total_uncompressed = total_uncompressed
            .checked_add(uncompressed_size as usize)
            .ok_or(Error::Overflow("bundle decompressed size"))?;
        total_compressed = block_data_extent(total_compressed, compressed_size as usize, offset)?;
        blocks.push(BlockInfo {
            uncompressed_size,
            compressed_size,
            flags,
            offset,
        });
    }
    check_limit(
        "bundle decompressed block data",
        total_uncompressed,
        limits.max_decompressed_size,
    )?;
    let compressed_data_end = data_start
        .checked_add(total_compressed)
        .ok_or(Error::Overflow("bundle compressed block range"))?;
    if compressed_data_end > data_limit {
        return Err(Error::parse(format!(
            "compressed block data ends at {compressed_data_end}, after its limit {data_limit}"
        )));
    }

    let entry_count =
        info_reader.read_count("bundle directory entry count", limits.max_bundle_entries)?;
    let minimum_entry_bytes = entry_count
        .checked_mul(21)
        .ok_or(Error::Overflow("bundle directory table size"))?;
    if minimum_entry_bytes > info_reader.remaining() {
        return Err(Error::parse(format!(
            "{entry_count} bundle entries need at least {minimum_entry_bytes} metadata bytes; {} remain",
            info_reader.remaining()
        )));
    }
    let mut records = Vec::new();
    reserve_exact(&mut records, entry_count, "bundle directory")?;
    for _ in 0..entry_count {
        let offset = read_nonnegative_i64(&mut info_reader, "bundle entry offset")?;
        let size = read_nonnegative_i64(&mut info_reader, "bundle entry size")?;
        let flags = info_reader.read_u32()?;
        let name_bytes = info_reader.read_cstring_bytes_limited(limits.max_string_size)?;
        records.push((name_bytes, flags, offset, size));
    }

    let mut decompressed = Vec::new();
    reserve_exact(
        &mut decompressed,
        total_uncompressed,
        "bundle decompressed block data",
    )?;
    reader.seek(SeekFrom::Start(
        u64::try_from(data_start).map_err(|_| Error::Overflow("bundle block-data offset"))?,
    ))?;
    let mut compressed_offset = data_start;
    for block in &blocks {
        compressed_offset = block_data_start(data_start, compressed_offset, block.offset)?;
        let compressed_size = block.compressed_size as usize;
        let block_end = compressed_offset
            .checked_add(compressed_size)
            .ok_or(Error::Overflow("bundle compressed block range"))?;
        if block.offset.is_some() {
            reader.seek(SeekFrom::Start(
                u64::try_from(compressed_offset)
                    .map_err(|_| Error::Overflow("bundle block offset"))?,
            ))?;
        }
        if block.uncompressed_size == 0 {
            reader.seek(SeekFrom::Start(
                u64::try_from(block_end).map_err(|_| Error::Overflow("bundle block offset"))?,
            ))?;
            compressed_offset = block_end;
            continue;
        }
        let codec_id = (block.flags & u16::from(crate::compression::COMPRESSION_ID_MASK)) as u8;
        match Compression::try_from(u32::from(codec_id))? {
            Compression::None => {
                let expected_size = block.uncompressed_size as usize;
                if compressed_size != expected_size {
                    return Err(Error::parse(format!(
                        "uncompressed block has {compressed_size} bytes; expected {expected_size}"
                    )));
                }
                let original_len = decompressed.len();
                let final_len = original_len
                    .checked_add(expected_size)
                    .ok_or(Error::Overflow("decompressed block output size"))?;
                decompressed.resize(final_len, 0);
                reader.read_exact(
                    decompressed
                        .get_mut(original_len..final_len)
                        .ok_or(Error::Overflow("uncompressed block output range"))?,
                )?;
            }
            Compression::Lzma => decompress_unity_lzma_reader_into(
                &mut reader,
                compressed_size,
                block.uncompressed_size as usize,
                limits.max_decompressed_size,
                &mut decompressed,
            )?,
            Compression::Lz4 | Compression::Lz4Hc => {
                let compressed =
                    read_seek_bytes(&mut reader, compressed_size, "compressed bundle block")?;
                decompress_block_with_codecs_into(
                    &compressed,
                    block.uncompressed_size as usize,
                    codec_id,
                    limits.max_decompressed_size,
                    codecs,
                    &mut decompressed,
                )?;
            }
            Compression::Lzham => unreachable!("LZHAM was rejected while parsing block metadata"),
        }
        reader.seek(SeekFrom::Start(
            u64::try_from(block_end).map_err(|_| Error::Overflow("bundle block offset"))?,
        ))?;
        compressed_offset = block_end;
    }
    if decompressed.len() != total_uncompressed {
        return Err(Error::parse(format!(
            "decoded bundle has {} bytes; block table declared {total_uncompressed}",
            decompressed.len()
        )));
    }

    let storage = Arc::new(decompressed);
    let mut entries = Vec::new();
    reserve_exact(&mut entries, records.len(), "bundle entries")?;
    for (name, flags, offset, size) in records {
        entries.push(BundleEntry::from_source(
            name,
            flags,
            offset,
            size,
            Arc::clone(&storage),
        )?);
    }

    Ok(SeekableBundleParse::Parsed {
        bundle: UnityBundle {
            signature,
            bundle_version,
            unity_version: version_player,
            unity_revision: version_engine,
            archive_flags,
            block_info_hash,
            blocks,
            entries,
            format: BundleFormat::FileSystem {
                uses_block_alignment,
                header_byte: None,
            },
            limits,
            compression_codecs: codecs.clone(),
            original_signature_bytes,
            original_unity_version_bytes: original_version_player_bytes,
            original_unity_revision_bytes: original_version_engine_bytes,
        },
        physical_size,
    })
}

/// Reads the UnityFS directory without decompressing any data blocks.
///
/// Dependency discovery uses this to associate an arbitrarily named bundle
/// on disk with the serialized-file names stored in its directory. The input
/// remains seekable so block info stored at the end of a large bundle can be
/// inspected without reading the intervening payload.
pub(crate) fn probe_file_system_entry_names<R: Read + Seek>(
    source: &mut R,
    limits: Limits,
    key: Option<&AssetBundleKey>,
    codecs: &CompressionCodecRegistry,
) -> Result<Vec<String>> {
    let mut reader = BufReader::new(source);
    let physical_size = reader.seek(SeekFrom::End(0))?;
    let physical_size =
        usize::try_from(physical_size).map_err(|_| Error::Overflow("bundle probe input size"))?;
    if physical_size > limits.max_input_size {
        return Err(Error::limit(
            "bundle probe input size",
            physical_size,
            limits.max_input_size,
        ));
    }
    reader.seek(SeekFrom::Start(0))?;

    // Reject ordinary resources after one small read instead of scanning up
    // to max_string_size looking for a terminator that may not exist.
    let mut signature_probe = [0u8; 9];
    let probe_size = physical_size.min(signature_probe.len());
    reader.read_exact(
        signature_probe
            .get_mut(..probe_size)
            .ok_or(Error::Overflow("bundle signature probe"))?,
    )?;
    if !(signature_probe.starts_with(b"UnityFS\0")
        || signature_probe.starts_with(b"UnityWeb\0")
        || signature_probe.starts_with(b"UnityRaw\0"))
    {
        return Err(Error::unsupported(
            "input is not a Unity file-system bundle",
        ));
    }
    reader.seek(SeekFrom::Start(0))?;

    let signature_bytes = read_seek_cstring(&mut reader, limits.max_string_size)?;
    let signature = String::from_utf8_lossy(&signature_bytes).into_owned();
    let bundle_version = read_seek_u32(&mut reader)?;
    let _version_player = read_seek_cstring(&mut reader, limits.max_string_size)?;
    let version_engine_bytes = read_seek_cstring(&mut reader, limits.max_string_size)?;
    let version_engine = String::from_utf8_lossy(&version_engine_bytes).into_owned();
    if signature != "UnityFS" && !matches!(signature.as_str(), "UnityWeb" | "UnityRaw") {
        return Err(Error::unsupported(format!(
            "unknown bundle signature {signature:?}"
        )));
    }
    if signature != "UnityFS" && bundle_version != 6 {
        return Err(Error::unsupported(format!(
            "legacy {signature} bundles do not use a UnityFS directory"
        )));
    }

    let declared_size = read_seek_i64(&mut reader)?;
    if declared_size < 0 {
        return Err(Error::parse(format!(
            "negative bundle file size {declared_size}"
        )));
    }
    let declared_size =
        usize::try_from(declared_size).map_err(|_| Error::Overflow("bundle probe file size"))?;
    let file_end = if declared_size == 0 {
        physical_size
    } else {
        if declared_size > physical_size {
            return Err(Error::parse(format!(
                "bundle declares {declared_size} bytes but input has {physical_size}"
            )));
        }
        declared_size
    };
    let compressed_info_size = usize::try_from(read_seek_u32(&mut reader)?)
        .map_err(|_| Error::Overflow("bundle probe compressed block-info size"))?;
    let uncompressed_info_size = usize::try_from(read_seek_u32(&mut reader)?)
        .map_err(|_| Error::Overflow("bundle probe block-info size"))?;
    check_limit(
        "bundle block-info output size",
        uncompressed_info_size,
        limits.max_decompressed_size,
    )?;
    let archive_flags = read_seek_u32(&mut reader)?;
    let old_flags = uses_old_archive_flags(&version_engine);
    if signature != "UnityFS" {
        let mut header_byte = [0u8; 1];
        reader.read_exact(&mut header_byte)?;
    }

    let decryptor = if archive_is_encrypted(archive_flags, old_flags) {
        let mut header_bytes = [0u8; crate::encryption::ARCHIVE_STORAGE_HEADER_SIZE];
        reader.read_exact(&mut header_bytes)?;
        let mut header_reader = Reader::new(&header_bytes, ByteOrder::Big);
        let header = ArchiveStorageHeader::read(&mut header_reader)?;
        let key = key.ok_or_else(|| missing_key_error(&header))?;
        Some(ArchiveStorageDecryptor::new(header, *key)?)
    } else {
        None
    };

    let uses_block_alignment =
        bundle_version >= 7 || engine_requires_version_six_alignment(&version_engine);
    if uses_block_alignment {
        seek_align(&mut reader, 16, file_end, "bundle probe header alignment")?;
    }
    let header_end = usize::try_from(reader.stream_position()?)
        .map_err(|_| Error::Overflow("bundle probe header offset"))?;

    let info_at_end = archive_flags & ARCHIVE_BLOCKS_INFO_AT_END != 0;
    let info_start = if info_at_end {
        file_end
            .checked_sub(compressed_info_size)
            .ok_or_else(|| Error::parse("compressed block info exceeds bundle size"))?
    } else {
        header_end
    };
    let info_end = info_start
        .checked_add(compressed_info_size)
        .ok_or(Error::Overflow("bundle probe block-info range"))?;
    if info_end > file_end {
        return Err(Error::parse(format!(
            "block-info range {info_start}..{info_end} exceeds bundle size {file_end}"
        )));
    }
    reader.seek(SeekFrom::Start(
        u64::try_from(info_start).map_err(|_| Error::Overflow("bundle probe block-info offset"))?,
    ))?;
    let compressed_info = read_seek_bytes(
        &mut reader,
        compressed_info_size,
        "bundle probe compressed block info",
    )?;
    let info_codec_id = u8::try_from(archive_flags & ARCHIVE_COMPRESSION_MASK)
        .map_err(|_| Error::Overflow("bundle block-info compression ID"))?;
    ensure_bundle_codec_available(info_codec_id, codecs)?;
    let decrypted_info = if archive_flags & u32::from(BLOCK_ENCRYPTED) != 0
        && info_codec_id != Compression::None as u8
    {
        decryptor
            .as_ref()
            .map(|decryptor| decryptor.decrypt_block(&compressed_info, 0))
            .transpose()?
    } else {
        None
    };
    let compressed_info = decrypted_info.as_deref().unwrap_or(&compressed_info);
    let info = if info_codec_id == Compression::None as u8 && !codecs.contains(info_codec_id) {
        if compressed_info.len() != uncompressed_info_size {
            return Err(Error::parse(format!(
                "uncompressed block has {} bytes; expected {uncompressed_info_size}",
                compressed_info.len()
            )));
        }
        Cow::Borrowed(compressed_info)
    } else {
        Cow::Owned(decompress_block_with_codecs(
            compressed_info,
            uncompressed_info_size,
            info_codec_id,
            limits.max_decompressed_size,
            codecs,
        )?)
    };

    let mut info_reader = Reader::new(&info, ByteOrder::Big);
    let _block_info_hash = info_reader.read_bytes_fixed::<16>()?;
    let block_count = info_reader.read_count("bundle block count", limits.max_bundle_blocks)?;
    let minimum_block_bytes = block_count
        .checked_mul(block_info_record_size(bundle_version))
        .ok_or(Error::Overflow("bundle block table size"))?;
    if minimum_block_bytes > info_reader.remaining() {
        return Err(Error::parse(format!(
            "{block_count} bundle blocks need at least {minimum_block_bytes} metadata bytes; {} remain",
            info_reader.remaining()
        )));
    }
    let mut total_uncompressed = 0usize;
    let mut total_compressed = 0usize;
    for index in 0..block_count {
        let uncompressed_size = info_reader.read_u32()? as usize;
        let compressed_size = info_reader.read_u32()? as usize;
        let flags = info_reader.read_u16()?;
        let offset = read_block_offset(&mut info_reader, bundle_version)?;
        let codec_id = (flags & u16::from(crate::compression::COMPRESSION_ID_MASK)) as u8;
        if uncompressed_size != 0 {
            ensure_bundle_codec_available(codec_id, codecs)?;
        }
        if uncompressed_size != 0
            && flags & BLOCK_ENCRYPTED != 0
            && codec_id != Compression::None as u8
            && decryptor.is_none()
        {
            return Err(Error::unsupported(format!(
                "bundle block {index} is marked encrypted, but the archive has no Unity China encryption header"
            )));
        }
        total_uncompressed = total_uncompressed
            .checked_add(uncompressed_size)
            .ok_or(Error::Overflow("bundle probe decompressed size"))?;
        total_compressed = block_data_extent(total_compressed, compressed_size, offset)?;
    }
    check_limit(
        "bundle decompressed block data",
        total_uncompressed,
        limits.max_decompressed_size,
    )?;

    let needs_padding =
        !old_flags && archive_flags & ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING != 0;
    let mut data_start = if info_at_end {
        header_end
    } else {
        header_end
            .checked_add(compressed_info_size)
            .ok_or(Error::Overflow("bundle probe data offset"))?
    };
    if needs_padding {
        data_start = align_offset(data_start, 16, "bundle probe data alignment")?;
    }
    let data_limit = if info_at_end { info_start } else { file_end };
    let compressed_data_end = data_start
        .checked_add(total_compressed)
        .ok_or(Error::Overflow("bundle probe compressed block range"))?;
    if compressed_data_end > data_limit {
        return Err(Error::parse(format!(
            "compressed block data ends at {compressed_data_end}, after its limit {data_limit}"
        )));
    }

    let entry_count =
        info_reader.read_count("bundle directory entry count", limits.max_bundle_entries)?;
    let minimum_entry_bytes = entry_count
        .checked_mul(21)
        .ok_or(Error::Overflow("bundle directory table size"))?;
    if minimum_entry_bytes > info_reader.remaining() {
        return Err(Error::parse(format!(
            "{entry_count} bundle entries need at least {minimum_entry_bytes} metadata bytes; {} remain",
            info_reader.remaining()
        )));
    }
    let mut names = Vec::new();
    reserve_exact(&mut names, entry_count, "bundle probe entry names")?;
    for _ in 0..entry_count {
        let offset = read_nonnegative_i64(&mut info_reader, "bundle entry offset")?;
        let size = read_nonnegative_i64(&mut info_reader, "bundle entry size")?;
        let _flags = info_reader.read_u32()?;
        let name_bytes = info_reader.read_cstring_bytes_limited(limits.max_string_size)?;
        let entry_end = offset
            .checked_add(size)
            .ok_or(Error::Overflow("bundle probe entry range"))?;
        if entry_end > total_uncompressed {
            return Err(Error::parse(format!(
                "bundle entry range {offset}..{entry_end} exceeds decompressed size {total_uncompressed}"
            )));
        }
        names.push(decode_preserved_text(name_bytes).0);
    }
    Ok(names)
}

fn block_info_record_size(bundle_version: u32) -> usize {
    if bundle_version >= 9 { 18 } else { 10 }
}

fn read_block_offset(reader: &mut Reader<'_>, bundle_version: u32) -> Result<Option<u64>> {
    if bundle_version >= 9 {
        Ok(Some(reader.read_u64()?))
    } else {
        Ok(None)
    }
}

fn block_data_extent(
    previous_end: usize,
    compressed_size: usize,
    offset: Option<u64>,
) -> Result<usize> {
    let start = match offset {
        Some(offset) => {
            usize::try_from(offset).map_err(|_| Error::Overflow("bundle block offset"))?
        }
        None => previous_end,
    };
    let end = start
        .checked_add(compressed_size)
        .ok_or(Error::Overflow("bundle compressed block range"))?;
    Ok(previous_end.max(end))
}

fn block_data_start(
    data_start: usize,
    sequential_start: usize,
    offset: Option<u64>,
) -> Result<usize> {
    match offset {
        Some(offset) => data_start
            .checked_add(
                usize::try_from(offset).map_err(|_| Error::Overflow("bundle block offset"))?,
            )
            .ok_or(Error::Overflow("bundle compressed block range")),
        None => Ok(sequential_start),
    }
}

fn read_seek_cstring<R: Read>(reader: &mut R, max_len: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        if byte[0] == 0 {
            return Ok(output);
        }
        if output.len() >= max_len {
            return Err(Error::limit(
                "bundle probe null-terminated string",
                output.len().saturating_add(1),
                max_len,
            ));
        }
        output.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "bundle probe null-terminated string",
            requested: output.len().saturating_add(1),
        })?;
        output.push(byte[0]);
    }
}

fn read_seek_u32<R: Read>(reader: &mut R) -> Result<u32> {
    let mut bytes = [0u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_be_bytes(bytes))
}

fn read_seek_i64<R: Read>(reader: &mut R) -> Result<i64> {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(i64::from_be_bytes(bytes))
}

fn read_seek_bytes<R: Read>(reader: &mut R, size: usize, kind: &'static str) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(size)
        .map_err(|_| Error::Allocation {
            kind,
            requested: size,
        })?;
    output.resize(size, 0);
    reader.read_exact(&mut output)?;
    Ok(output)
}

fn seek_align<R: Seek>(
    reader: &mut R,
    alignment: usize,
    file_end: usize,
    field: &'static str,
) -> Result<()> {
    let position = usize::try_from(reader.stream_position()?)
        .map_err(|_| Error::Overflow("bundle probe stream position"))?;
    let aligned = align_offset(position, alignment, field)?;
    if aligned > file_end {
        return Err(Error::parse(format!(
            "{field} {aligned} exceeds bundle size {file_end}"
        )));
    }
    reader.seek(SeekFrom::Start(
        u64::try_from(aligned).map_err(|_| Error::Overflow("bundle probe aligned offset"))?,
    ))?;
    Ok(())
}

fn align_offset(value: usize, alignment: usize, field: &'static str) -> Result<usize> {
    let mask = alignment
        .checked_sub(1)
        .ok_or_else(|| Error::parse(format!("{field} has zero alignment")))?;
    value
        .checked_add(mask)
        .map(|value| value & !mask)
        .ok_or(Error::Overflow(field))
}

#[allow(clippy::too_many_arguments)]
fn parse_file_system(
    raw: &[u8],
    mut reader: Reader<'_>,
    signature: String,
    bundle_version: u32,
    version_player: String,
    version_engine: String,
    limits: Limits,
    key: Option<&AssetBundleKey>,
    codecs: &CompressionCodecRegistry,
) -> Result<UnityBundle> {
    let declared_size = reader.read_i64()?;
    if declared_size < 0 {
        return Err(Error::parse(format!(
            "negative bundle file size {declared_size}"
        )));
    }
    let declared_size =
        usize::try_from(declared_size).map_err(|_| Error::Overflow("bundle file size"))?;
    let file_end = if declared_size == 0 {
        raw.len()
    } else {
        if declared_size > raw.len() {
            return Err(Error::parse(format!(
                "bundle declares {declared_size} bytes but input has {}",
                raw.len()
            )));
        }
        declared_size
    };

    let compressed_info_size = reader.read_u32()? as usize;
    let uncompressed_info_size = reader.read_u32()? as usize;
    let archive_flags = reader.read_u32()?;
    check_limit(
        "bundle block-info output size",
        uncompressed_info_size,
        limits.max_decompressed_size,
    )?;

    let old_flags = uses_old_archive_flags(&version_engine);
    let header_byte = if signature == "UnityFS" {
        None
    } else {
        Some(reader.read_u8()?)
    };
    let decryptor = if archive_is_encrypted(archive_flags, old_flags) {
        let header_start =
            usize::try_from(reader.pos()).map_err(|_| Error::Overflow("encryption header"))?;
        let header_end = header_start
            .checked_add(crate::encryption::ARCHIVE_STORAGE_HEADER_SIZE)
            .ok_or(Error::Overflow("encryption header"))?;
        if header_end > file_end {
            return Err(Error::parse(format!(
                "Unity China encryption header range {header_start}..{header_end} exceeds bundle size {file_end}"
            )));
        }
        let header = ArchiveStorageHeader::read(&mut reader)?;
        let key = key.ok_or_else(|| missing_key_error(&header))?;
        Some(ArchiveStorageDecryptor::new(header, *key)?)
    } else {
        None
    };
    let uses_block_alignment =
        bundle_version >= 7 || engine_requires_version_six_alignment(&version_engine);
    if uses_block_alignment {
        reader.align16()?;
    }

    let info_at_end = archive_flags & ARCHIVE_BLOCKS_INFO_AT_END != 0;
    let info_start = if info_at_end {
        file_end
            .checked_sub(compressed_info_size)
            .ok_or_else(|| Error::parse("compressed block info exceeds bundle size"))?
    } else {
        usize::try_from(reader.pos()).map_err(|_| Error::Overflow("block-info offset"))?
    };
    let info_end = info_start
        .checked_add(compressed_info_size)
        .ok_or(Error::Overflow("block-info range"))?;
    if info_end > file_end {
        return Err(Error::parse(format!(
            "block-info range {info_start}..{info_end} exceeds bundle size {file_end}"
        )));
    }
    let compressed_info = raw
        .get(info_start..info_end)
        .ok_or_else(|| Error::parse("invalid compressed block-info range"))?;
    let info_codec_id = u8::try_from(archive_flags & ARCHIVE_COMPRESSION_MASK)
        .map_err(|_| Error::Overflow("bundle block-info compression ID"))?;
    ensure_bundle_codec_available(info_codec_id, codecs)?;
    let decrypted_info = if archive_flags & u32::from(BLOCK_ENCRYPTED) != 0
        && info_codec_id != Compression::None as u8
    {
        decryptor
            .as_ref()
            .map(|decryptor| decryptor.decrypt_block(compressed_info, 0))
            .transpose()?
    } else {
        None
    };
    let compressed_info = decrypted_info.as_deref().unwrap_or(compressed_info);
    let info = if info_codec_id == Compression::None as u8 && !codecs.contains(info_codec_id) {
        if compressed_info.len() != uncompressed_info_size {
            return Err(Error::parse(format!(
                "uncompressed block has {} bytes; expected {uncompressed_info_size}",
                compressed_info.len()
            )));
        }
        Cow::Borrowed(compressed_info)
    } else {
        Cow::Owned(decompress_block_with_codecs(
            compressed_info,
            uncompressed_info_size,
            info_codec_id,
            limits.max_decompressed_size,
            codecs,
        )?)
    };

    if !info_at_end {
        reader.skip(compressed_info_size)?;
    }
    let needs_padding =
        !old_flags && archive_flags & ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING != 0;
    if needs_padding {
        reader.align16()?;
    }
    let data_start =
        usize::try_from(reader.pos()).map_err(|_| Error::Overflow("bundle block-data offset"))?;
    let data_limit = if info_at_end { info_start } else { file_end };
    if data_start > data_limit {
        return Err(Error::parse(format!(
            "bundle data starts at {data_start}, after its limit {data_limit}"
        )));
    }

    let mut info_reader = Reader::new(&info, ByteOrder::Big);
    let block_info_hash = info_reader.read_bytes_fixed::<16>()?;
    let block_count = info_reader.read_count("bundle block count", limits.max_bundle_blocks)?;
    let minimum_block_bytes = block_count
        .checked_mul(block_info_record_size(bundle_version))
        .ok_or(Error::Overflow("bundle block table size"))?;
    if minimum_block_bytes > info_reader.remaining() {
        return Err(Error::parse(format!(
            "{block_count} bundle blocks need at least {minimum_block_bytes} metadata bytes; {} remain",
            info_reader.remaining()
        )));
    }
    let mut blocks = Vec::new();
    reserve_exact(&mut blocks, block_count, "bundle block table")?;
    let mut total_uncompressed = 0usize;
    let mut total_compressed = 0usize;
    for index in 0..block_count {
        let uncompressed_size = info_reader.read_u32()?;
        let compressed_size = info_reader.read_u32()?;
        let flags = info_reader.read_u16()?;
        let offset = read_block_offset(&mut info_reader, bundle_version)?;
        let codec_id = (flags & u16::from(crate::compression::COMPRESSION_ID_MASK)) as u8;
        if uncompressed_size != 0 {
            ensure_bundle_codec_available(codec_id, codecs)?;
        }
        if uncompressed_size != 0
            && flags & BLOCK_ENCRYPTED != 0
            && codec_id != Compression::None as u8
            && decryptor.is_none()
        {
            return Err(Error::unsupported(format!(
                "bundle block {index} is marked encrypted, but the archive has no Unity China encryption header"
            )));
        }
        total_uncompressed = total_uncompressed
            .checked_add(uncompressed_size as usize)
            .ok_or(Error::Overflow("bundle decompressed size"))?;
        total_compressed = block_data_extent(total_compressed, compressed_size as usize, offset)?;
        blocks.push(BlockInfo {
            uncompressed_size,
            compressed_size,
            flags,
            offset,
        });
    }
    check_limit(
        "bundle decompressed block data",
        total_uncompressed,
        limits.max_decompressed_size,
    )?;
    let compressed_data_end = data_start
        .checked_add(total_compressed)
        .ok_or(Error::Overflow("bundle compressed block range"))?;
    if compressed_data_end > data_limit {
        return Err(Error::parse(format!(
            "compressed block data ends at {compressed_data_end}, after its limit {data_limit}"
        )));
    }

    let entry_count =
        info_reader.read_count("bundle directory entry count", limits.max_bundle_entries)?;
    let minimum_entry_bytes = entry_count
        .checked_mul(21)
        .ok_or(Error::Overflow("bundle directory table size"))?;
    if minimum_entry_bytes > info_reader.remaining() {
        return Err(Error::parse(format!(
            "{entry_count} bundle entries need at least {minimum_entry_bytes} metadata bytes; {} remain",
            info_reader.remaining()
        )));
    }
    let mut records = Vec::new();
    reserve_exact(&mut records, entry_count, "bundle directory")?;
    for _ in 0..entry_count {
        let offset = read_nonnegative_i64(&mut info_reader, "bundle entry offset")?;
        let size = read_nonnegative_i64(&mut info_reader, "bundle entry size")?;
        let flags = info_reader.read_u32()?;
        let name_bytes = info_reader.read_cstring_bytes_limited(limits.max_string_size)?;
        records.push((name_bytes, flags, offset, size));
    }

    let mut decompressed = Vec::new();
    reserve_exact(
        &mut decompressed,
        total_uncompressed,
        "bundle decompressed block data",
    )?;
    let mut compressed_offset = data_start;
    for (index, block) in blocks.iter().enumerate() {
        compressed_offset = block_data_start(data_start, compressed_offset, block.offset)?;
        let end = compressed_offset
            .checked_add(block.compressed_size as usize)
            .ok_or(Error::Overflow("bundle compressed block range"))?;
        let compressed = raw.get(compressed_offset..end).ok_or_else(|| {
            Error::parse(format!("bundle block {index} range is outside the input"))
        })?;
        if block.uncompressed_size == 0 {
            compressed_offset = end;
            continue;
        }
        let codec_id = (block.flags & u16::from(crate::compression::COMPRESSION_ID_MASK)) as u8;
        let decrypted = if block.flags & BLOCK_ENCRYPTED != 0 && codec_id != Compression::None as u8
        {
            let decryptor = decryptor.as_ref().ok_or_else(|| {
                Error::unsupported(format!(
                    "bundle block {index} requires a Unity China encryption header"
                ))
            })?;
            Some(decryptor.decrypt_block(
                compressed,
                u64::try_from(index).map_err(|_| Error::Overflow("bundle block index"))?,
            )?)
        } else {
            None
        };
        let compressed = decrypted.as_deref().unwrap_or(compressed);
        decompress_block_with_codecs_into(
            compressed,
            block.uncompressed_size as usize,
            codec_id,
            limits.max_decompressed_size,
            codecs,
            &mut decompressed,
        )?;
        compressed_offset = end;
    }
    if decompressed.len() != total_uncompressed {
        return Err(Error::parse(format!(
            "decoded bundle has {} bytes; block table declared {total_uncompressed}",
            decompressed.len()
        )));
    }

    let storage = Arc::new(decompressed);
    let mut entries = Vec::new();
    reserve_exact(&mut entries, records.len(), "bundle entries")?;
    for (name, flags, offset, size) in records {
        entries.push(BundleEntry::from_source(
            name,
            flags,
            offset,
            size,
            Arc::clone(&storage),
        )?);
    }

    Ok(UnityBundle {
        signature,
        bundle_version,
        unity_version: version_player,
        unity_revision: version_engine,
        archive_flags,
        block_info_hash,
        blocks,
        entries,
        format: BundleFormat::FileSystem {
            uses_block_alignment,
            header_byte,
        },
        limits,
        compression_codecs: codecs.clone(),
        original_signature_bytes: None,
        original_unity_version_bytes: None,
        original_unity_revision_bytes: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn parse_legacy(
    raw: &[u8],
    mut reader: Reader<'_>,
    signature: String,
    bundle_version: u32,
    version_player: String,
    version_engine: String,
    limits: Limits,
) -> Result<UnityBundle> {
    let (hash, crc) = if bundle_version >= 4 {
        (
            Some(reader.read_bytes_fixed::<16>()?),
            Some(reader.read_u32()?),
        )
    } else {
        (None, None)
    };
    let minimum_streamed_bytes = reader.read_u32()?;
    let header_size = reader.read_u32()? as usize;
    let number_of_levels_before_streaming = reader.read_u32()?;
    let level_count = reader.read_count("legacy bundle level count", limits.max_bundle_blocks)?;
    if level_count == 0 {
        return Err(Error::parse("legacy bundle has no streamed levels"));
    }
    let level_bytes = level_count
        .checked_mul(8)
        .ok_or(Error::Overflow("legacy level table size"))?;
    if level_bytes > reader.remaining() {
        return Err(Error::parse(format!(
            "legacy level table needs {level_bytes} bytes; {} remain",
            reader.remaining()
        )));
    }
    let mut levels = Vec::new();
    reserve_exact(&mut levels, level_count, "legacy level table")?;
    for _ in 0..level_count {
        levels.push(LegacyLevel {
            compressed_size: reader.read_u32()?,
            uncompressed_size: reader.read_u32()?,
        });
    }
    let payload_level = levels
        .last()
        .copied()
        .ok_or_else(|| Error::parse("legacy bundle has no payload level"))?;
    let complete_file_size = if bundle_version >= 2 {
        Some(reader.read_u32()?)
    } else {
        None
    };
    let file_info_header_size = if bundle_version >= 3 {
        Some(reader.read_u32()?)
    } else {
        None
    };

    let metadata_end =
        usize::try_from(reader.pos()).map_err(|_| Error::Overflow("legacy header position"))?;
    if header_size < metadata_end || header_size > raw.len() {
        return Err(Error::parse(format!(
            "legacy header size {header_size} is outside {metadata_end}..={} ",
            raw.len()
        )));
    }
    if let Some(complete) = complete_file_size
        && complete as usize > raw.len()
    {
        return Err(Error::parse(format!(
            "legacy bundle declares complete size {complete}, input has {}",
            raw.len()
        )));
    }
    let payload_end = header_size
        .checked_add(payload_level.compressed_size as usize)
        .ok_or(Error::Overflow("legacy payload range"))?;
    let payload = raw.get(header_size..payload_end).ok_or_else(|| {
        Error::parse(format!(
            "legacy payload range {header_size}..{payload_end} exceeds input size {}",
            raw.len()
        ))
    })?;
    let expected = payload_level.uncompressed_size as usize;
    check_limit(
        "legacy bundle decompressed payload",
        expected,
        limits.max_decompressed_size,
    )?;
    let compression = if signature == "UnityWeb" {
        Compression::Lzma
    } else {
        Compression::None
    };
    let decompressed =
        decompress_block(payload, expected, compression, limits.max_decompressed_size)?;

    let mut directory = Reader::new(&decompressed, ByteOrder::Big);
    let entry_count = directory.read_count(
        "legacy bundle directory entry count",
        limits.max_bundle_entries,
    )?;
    let mut records = Vec::new();
    reserve_exact(&mut records, entry_count, "legacy bundle directory")?;
    for _ in 0..entry_count {
        let name_bytes = directory.read_cstring_bytes_limited(limits.max_string_size)?;
        let name = String::from_utf8_lossy(&name_bytes);
        let offset = directory.read_u32()? as usize;
        let size = directory.read_u32()? as usize;
        let end = offset
            .checked_add(size)
            .ok_or(Error::Overflow("legacy bundle entry range"))?;
        if decompressed.get(offset..end).is_none() {
            return Err(Error::parse(format!(
                "legacy bundle entry {name:?} range {offset}..{end} exceeds decoded size {}",
                decompressed.len()
            )));
        }
        records.push((name_bytes, offset, size));
    }

    let storage = Arc::new(decompressed);
    let mut entries = Vec::new();
    reserve_exact(&mut entries, records.len(), "legacy bundle entries")?;
    for (name, offset, size) in records {
        entries.push(BundleEntry::from_source(
            name,
            0,
            offset,
            size,
            Arc::clone(&storage),
        )?);
    }

    Ok(UnityBundle {
        signature,
        bundle_version,
        unity_version: version_player,
        unity_revision: version_engine,
        archive_flags: 0,
        block_info_hash: [0; 16],
        blocks: Vec::new(),
        entries,
        format: BundleFormat::Legacy(LegacyHeader {
            hash,
            crc,
            minimum_streamed_bytes,
            number_of_levels_before_streaming,
            levels,
            complete_file_size,
            file_info_header_size,
        }),
        limits,
        compression_codecs: CompressionCodecRegistry::default(),
        original_signature_bytes: None,
        original_unity_version_bytes: None,
        original_unity_revision_bytes: None,
    })
}

fn write_file_system(
    bundle: &UnityBundle,
    uses_block_alignment: bool,
    header_byte: Option<u8>,
    limits: Limits,
    codecs: &CompressionCodecRegistry,
) -> Result<Vec<u8>> {
    validate_file_system_signature(bundle)?;
    let old_flags = uses_old_archive_flags(&bundle.unity_revision);
    let archive_flags = strip_archive_encryption_flags(bundle.archive_flags, old_flags);

    let (block_data, directory_offsets) = collect_entry_data(bundle, limits)?;
    let output_blocks = compress_output_blocks(bundle, &block_data, limits, codecs)?;

    let mut block_info_size = 16usize
        .checked_add(4)
        .and_then(|size| {
            size.checked_add(
                output_blocks
                    .len()
                    .checked_mul(block_info_record_size(bundle.bundle_version))?,
            )
        })
        .and_then(|size| size.checked_add(4))
        .ok_or(Error::Overflow("bundle block-info size"))?;
    for entry in &bundle.entries {
        block_info_size = block_info_size
            .checked_add(21)
            .and_then(|size| size.checked_add(entry.name_bytes().len()))
            .ok_or(Error::Overflow("bundle block-info size"))?;
    }
    check_limit(
        "bundle block-info size",
        block_info_size,
        limits.max_decompressed_size,
    )?;
    let _ = usize_to_u32(block_info_size, "bundle block-info size")?;
    let mut block_info =
        writer_with_capacity(block_info_size, ByteOrder::Big, "bundle block-info")?;
    block_info.write_bytes(&bundle.block_info_hash)?;
    block_info.write_i32(usize_to_i32(output_blocks.len(), "bundle block count")?)?;
    for block in &output_blocks {
        block_info.write_u32(block.uncompressed_size)?;
        block_info.write_u32(usize_to_u32(
            block.compressed.len(),
            "compressed bundle block size",
        )?)?;
        block_info.write_u16(block.flags)?;
        if bundle.bundle_version >= 9 {
            block_info.write_u64(
                u64::try_from(block.offset).map_err(|_| Error::Overflow("bundle block offset"))?,
            )?;
        }
    }
    block_info.write_i32(usize_to_i32(
        bundle.entries.len(),
        "bundle directory entry count",
    )?)?;
    for (entry, &offset) in bundle.entries.iter().zip(&directory_offsets) {
        block_info.write_i64(usize_to_i64(offset, "bundle entry offset")?)?;
        block_info.write_i64(usize_to_i64(entry.len(), "bundle entry size")?)?;
        block_info.write_u32(entry.flags)?;
        block_info.write_cstring_bytes(entry.name_bytes())?;
    }
    let uncompressed_info = block_info.into_inner();
    if uncompressed_info.len() != block_info_size {
        return Err(Error::parse(format!(
            "constructed bundle block info has {} bytes; expected {block_info_size}",
            uncompressed_info.len()
        )));
    }
    check_limit(
        "bundle block-info size",
        uncompressed_info.len(),
        limits.max_decompressed_size,
    )?;
    let info_codec_id = u8::try_from(archive_flags & ARCHIVE_COMPRESSION_MASK)
        .map_err(|_| Error::Overflow("bundle block-info compression ID"))?;
    let compressed_info = compress_block_with_codecs(
        &uncompressed_info,
        info_codec_id,
        limits.max_input_size,
        codecs,
    )?;
    let compressed_info_size =
        usize_to_u32(compressed_info.len(), "compressed bundle block-info size")?;
    let uncompressed_info_size = usize_to_u32(uncompressed_info.len(), "bundle block-info size")?;

    let total_compressed_blocks = output_blocks.iter().try_fold(0usize, |sum, block| {
        sum.checked_add(block.stored_size)
            .ok_or(Error::Overflow("compressed bundle block data"))
    })?;

    let mut header = Writer::new(ByteOrder::Big);
    header.write_cstring_bytes(bundle.signature_bytes())?;
    header.write_u32(bundle.bundle_version)?;
    header.write_cstring_bytes(bundle.version_player_bytes())?;
    header.write_cstring_bytes(bundle.version_engine_bytes())?;
    let size_offset = header.position();
    header.write_i64(0)?;
    header.write_u32(compressed_info_size)?;
    header.write_u32(uncompressed_info_size)?;
    header.write_u32(archive_flags)?;
    if bundle.signature != "UnityFS" {
        header.write_u8(header_byte.unwrap_or(0))?;
    }
    if uses_block_alignment {
        header.align(16)?;
    }
    let mut output = header.into_inner();

    let info_at_end = archive_flags & ARCHIVE_BLOCKS_INFO_AT_END != 0;
    let needs_padding =
        !old_flags && archive_flags & ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING != 0;
    let padding = if needs_padding {
        padding_for(
            if info_at_end {
                output.len()
            } else {
                output
                    .len()
                    .checked_add(compressed_info.len())
                    .ok_or(Error::Overflow("bundle output size"))?
            },
            16,
        )?
    } else {
        0
    };
    let final_size = output
        .len()
        .checked_add(compressed_info.len())
        .and_then(|size| size.checked_add(total_compressed_blocks))
        .and_then(|size| size.checked_add(padding))
        .ok_or(Error::Overflow("bundle output size"))?;
    check_limit("bundle output size", final_size, limits.max_input_size)?;
    let total_i64 = usize_to_i64(final_size, "bundle output size")?;
    let remaining_output = final_size.saturating_sub(output.len());
    reserve_exact(&mut output, remaining_output, "bundle output")?;
    if info_at_end {
        output.resize(output.len() + padding, 0);
        for block in &output_blocks {
            output.extend_from_slice(&block.compressed);
            output.resize(
                output.len() + (block.stored_size - block.compressed.len()),
                0,
            );
        }
        output.extend_from_slice(&compressed_info);
    } else {
        output.extend_from_slice(&compressed_info);
        output.resize(output.len() + padding, 0);
        for block in &output_blocks {
            output.extend_from_slice(&block.compressed);
            output.resize(
                output.len() + (block.stored_size - block.compressed.len()),
                0,
            );
        }
    }
    let size_end = size_offset
        .checked_add(8)
        .ok_or(Error::Overflow("bundle size field"))?;
    output
        .get_mut(size_offset..size_end)
        .ok_or_else(|| Error::parse("bundle size field is outside the header"))?
        .copy_from_slice(&total_i64.to_be_bytes());
    Ok(output)
}

fn write_legacy(bundle: &UnityBundle, legacy: &LegacyHeader, limits: Limits) -> Result<Vec<u8>> {
    if !matches!(bundle.signature.as_str(), "UnityWeb" | "UnityRaw") {
        return Err(Error::parse(format!(
            "legacy layout cannot be written with signature {:?}",
            bundle.signature
        )));
    }
    if bundle.bundle_version == 6 {
        return Err(Error::parse(
            "UnityWeb/UnityRaw version 6 requires the file-system layout",
        ));
    }
    let (offsets, entry_data_len) = collect_entry_layout(bundle, limits)?;

    let mut directory_size = 4usize;
    for entry in &bundle.entries {
        directory_size = directory_size
            .checked_add(entry.name_bytes().len())
            .and_then(|size| size.checked_add(9))
            .ok_or(Error::Overflow("legacy directory size"))?;
    }
    directory_size = align_value(directory_size, 4)?;
    let total_payload = directory_size
        .checked_add(entry_data_len)
        .ok_or(Error::Overflow("legacy payload size"))?;
    check_limit(
        "legacy bundle payload size",
        total_payload,
        limits.max_decompressed_size,
    )?;

    let mut payload = writer_with_capacity(total_payload, ByteOrder::Big, "legacy bundle payload")?;
    payload.write_i32(usize_to_i32(
        bundle.entries.len(),
        "legacy directory entry count",
    )?)?;
    for (entry, &relative_offset) in bundle.entries.iter().zip(&offsets) {
        payload.write_cstring_bytes(entry.name_bytes())?;
        let absolute_offset = directory_size
            .checked_add(relative_offset)
            .ok_or(Error::Overflow("legacy entry offset"))?;
        payload.write_u32(usize_to_u32(absolute_offset, "legacy entry offset")?)?;
        payload.write_u32(usize_to_u32(entry.len(), "legacy entry size")?)?;
    }
    payload.align(4)?;
    if payload.position() != directory_size {
        return Err(Error::parse(format!(
            "legacy directory has {} bytes; expected {directory_size}",
            payload.position()
        )));
    }
    for entry in &bundle.entries {
        payload.write_bytes(entry.data())?;
    }
    let payload = payload.into_inner();
    let payload_len = payload.len();

    let encoded_payload = if bundle.signature == "UnityWeb" {
        compress_legacy_lzma(&payload)?
    } else {
        payload
    };
    let compressed_size = usize_to_u32(encoded_payload.len(), "legacy compressed size")?;
    let uncompressed_size = usize_to_u32(payload_len, "legacy uncompressed size")?;

    let level_count = legacy.levels.len().max(1);
    if level_count > limits.max_bundle_blocks {
        return Err(Error::limit(
            "legacy bundle level count",
            level_count,
            limits.max_bundle_blocks,
        ));
    }

    let mut header = Writer::new(ByteOrder::Big);
    header.write_cstring_bytes(bundle.signature_bytes())?;
    header.write_u32(bundle.bundle_version)?;
    header.write_cstring_bytes(bundle.version_player_bytes())?;
    header.write_cstring_bytes(bundle.version_engine_bytes())?;
    if bundle.bundle_version >= 4 {
        header.write_bytes(&legacy.hash.unwrap_or([0; 16]))?;
        header.write_u32(legacy.crc.unwrap_or(0))?;
    }
    let minimum_streamed_offset = header.position();
    header.write_u32(0)?;
    let header_size_offset = header.position();
    header.write_u32(0)?;
    header.write_u32(legacy.number_of_levels_before_streaming)?;
    header.write_i32(usize_to_i32(level_count, "legacy level count")?)?;
    if legacy.levels.is_empty() {
        header.write_u32(compressed_size)?;
        header.write_u32(uncompressed_size)?;
    } else {
        for (index, level) in legacy.levels.iter().enumerate() {
            let is_last = index == level_count - 1;
            header.write_u32(if is_last {
                compressed_size
            } else {
                level.compressed_size
            })?;
            header.write_u32(if is_last {
                uncompressed_size
            } else {
                level.uncompressed_size
            })?;
        }
    }
    let complete_size_offset = if bundle.bundle_version >= 2 {
        let offset = header.position();
        header.write_u32(0)?;
        Some(offset)
    } else {
        None
    };
    if bundle.bundle_version >= 3 {
        header.write_u32(usize_to_u32(
            directory_size,
            "legacy file-info header size",
        )?)?;
    }
    header.align(4)?;
    let header_size = header.len();
    let final_size = header_size
        .checked_add(encoded_payload.len())
        .ok_or(Error::Overflow("legacy bundle output size"))?;
    check_limit(
        "legacy bundle output size",
        final_size,
        limits.max_input_size,
    )?;
    let final_u32 = usize_to_u32(final_size, "legacy bundle output size")?;
    header.patch_u32(minimum_streamed_offset, final_u32)?;
    header.patch_u32(
        header_size_offset,
        usize_to_u32(header_size, "legacy header size")?,
    )?;
    if let Some(offset) = complete_size_offset {
        header.patch_u32(offset, final_u32)?;
    }
    let mut output = header.into_inner();
    reserve_exact(&mut output, encoded_payload.len(), "legacy bundle output")?;
    output.extend_from_slice(&encoded_payload);
    Ok(output)
}

struct CompressedOutputBlock<'a> {
    uncompressed_size: u32,
    flags: u16,
    compressed: Cow<'a, [u8]>,
    offset: usize,
    stored_size: usize,
}

fn compress_output_blocks<'a>(
    bundle: &UnityBundle,
    data: &'a [u8],
    limits: Limits,
    codecs: &CompressionCodecRegistry,
) -> Result<Vec<CompressedOutputBlock<'a>>> {
    let slices = output_block_slices(&bundle.blocks, data.len(), limits, codecs)?;
    let mut output = Vec::new();
    reserve_exact(&mut output, slices.len(), "bundle output blocks")?;
    let mut encoded_total = 0usize;
    for (range, flags) in slices {
        let mut flags = flags & !BLOCK_ENCRYPTED;
        let bytes = data
            .get(range)
            .ok_or_else(|| Error::parse("invalid output block range"))?;
        let codec_id = (flags & u16::from(crate::compression::COMPRESSION_ID_MASK)) as u8;
        let mut compressed: Cow<'a, [u8]> = Cow::Owned(compress_block_with_codecs(
            bytes,
            codec_id,
            limits.max_input_size,
            codecs,
        )?);
        // A block that grew under compression is stored uncompressed (codec 0).
        // If codec 0 is a custom codec, keep the compressed bytes rather than
        // guessing its id.
        if compressed.len() > bytes.len() && !codecs.contains(Compression::None as u8) {
            flags &= !u16::from(crate::compression::COMPRESSION_ID_MASK);
            compressed = Cow::Borrowed(bytes);
        }
        let uncompressed_size = usize_to_u32(bytes.len(), "bundle block size")?;
        let _ = usize_to_u32(compressed.len(), "compressed bundle block size")?;
        let offset = encoded_total;
        let stored_size = if bundle.bundle_version >= 9 {
            align_value(compressed.len(), 16)?
        } else {
            compressed.len()
        };
        encoded_total = encoded_total
            .checked_add(stored_size)
            .ok_or(Error::Overflow("compressed bundle block data"))?;
        check_limit(
            "compressed bundle block data",
            encoded_total,
            limits.max_input_size,
        )?;
        output.push(CompressedOutputBlock {
            uncompressed_size,
            flags,
            compressed,
            offset,
            stored_size,
        });
    }
    Ok(output)
}

fn output_block_slices(
    templates: &[BlockInfo],
    data_len: usize,
    limits: Limits,
    codecs: &CompressionCodecRegistry,
) -> Result<Vec<(Range<usize>, u16)>> {
    check_limit(
        "bundle block template count",
        templates.len(),
        limits.max_bundle_blocks,
    )?;
    if data_len == 0 {
        return Ok(Vec::new());
    }
    let template_total = templates.iter().try_fold(0usize, |sum, block| {
        sum.checked_add(block.uncompressed_size as usize)
            .ok_or(Error::Overflow("bundle block template size"))
    })?;
    let mut slices = Vec::new();
    if template_total == data_len && !templates.is_empty() {
        reserve_exact(&mut slices, templates.len(), "bundle output block slices")?;
        let mut offset = 0usize;
        for block in templates {
            let end = offset
                .checked_add(block.uncompressed_size as usize)
                .ok_or(Error::Overflow("bundle output block range"))?;
            slices.push((offset..end, block.flags));
            offset = end;
        }
        return Ok(slices);
    }

    reserve_exact(&mut slices, templates.len(), "bundle output block slices")?;
    let mut offset = 0usize;
    for block in templates {
        if offset >= data_len {
            break;
        }
        let requested = block.uncompressed_size as usize;
        if requested == 0 {
            continue;
        }
        let end = offset
            .checked_add(requested.min(data_len - offset))
            .ok_or(Error::Overflow("bundle output block range"))?;
        slices.push((offset..end, block.flags));
        offset = end;
    }
    let fallback_flags = templates
        .last()
        .map_or(Compression::None as u16, |block| block.flags);
    let template_chunk_size = templates
        .iter()
        .rev()
        .map(|block| block.uncompressed_size as usize)
        .find(|&size| size != 0);
    let codec_id = (fallback_flags & u16::from(crate::compression::COMPRESSION_ID_MASK)) as u8;
    let chunk_size = template_chunk_size
        .map(Ok)
        .unwrap_or_else(|| compression_chunk_size_with_codecs(codec_id, codecs))?
        .min(u32::MAX as usize)
        .max(1);
    let remaining = data_len.saturating_sub(offset);
    let extra_blocks = remaining
        .checked_add(chunk_size - 1)
        .ok_or(Error::Overflow("bundle output block count"))?
        / chunk_size;
    let total_blocks = slices
        .len()
        .checked_add(extra_blocks)
        .ok_or(Error::Overflow("bundle output block count"))?;
    check_limit(
        "bundle output block count",
        total_blocks,
        limits.max_bundle_blocks,
    )?;
    reserve_exact(&mut slices, extra_blocks, "bundle output block slices")?;
    while offset < data_len {
        let end = offset
            .checked_add(chunk_size.min(data_len - offset))
            .ok_or(Error::Overflow("bundle output block range"))?;
        slices.push((offset..end, fallback_flags));
        offset = end;
    }
    Ok(slices)
}

fn collect_entry_layout(bundle: &UnityBundle, limits: Limits) -> Result<(Vec<usize>, usize)> {
    check_limit(
        "bundle directory entry count",
        bundle.entries.len(),
        limits.max_bundle_entries,
    )?;
    let mut total = 0usize;
    let mut offsets = Vec::new();
    reserve_exact(&mut offsets, bundle.entries.len(), "bundle entry offsets")?;
    for entry in &bundle.entries {
        let name_bytes = entry.name_bytes();
        check_limit(
            "bundle entry name length",
            name_bytes.len(),
            limits.max_string_size,
        )?;
        if name_bytes.contains(&0) {
            return Err(Error::parse(format!(
                "bundle entry name {:?} contains a null byte",
                entry.name
            )));
        }
        offsets.push(total);
        total = total
            .checked_add(entry.len())
            .ok_or(Error::Overflow("bundle entry data size"))?;
    }
    check_limit(
        "bundle entry data size",
        total,
        limits.max_decompressed_size,
    )?;
    Ok((offsets, total))
}

fn collect_entry_data(bundle: &UnityBundle, limits: Limits) -> Result<(Cow<'_, [u8]>, Vec<usize>)> {
    let (offsets, total) = collect_entry_layout(bundle, limits)?;
    if let Some(data) = contiguous_entry_data(bundle, &offsets, total) {
        return Ok((Cow::Borrowed(data), offsets));
    }
    let mut data = Vec::new();
    reserve_exact(&mut data, total, "bundle entry data")?;
    for entry in &bundle.entries {
        data.extend_from_slice(entry.data());
    }
    Ok((Cow::Owned(data), offsets))
}

fn contiguous_entry_data<'a>(
    bundle: &'a UnityBundle,
    offsets: &[usize],
    total: usize,
) -> Option<&'a [u8]> {
    let Some(first) = bundle.entries.first() else {
        return Some(&[]);
    };
    let base = first.range.start;
    for (entry, &offset) in bundle.entries.iter().zip(offsets) {
        if !Arc::ptr_eq(&first.storage, &entry.storage)
            || entry.range.start != base.checked_add(offset)?
        {
            return None;
        }
    }
    first.storage.get(base..base.checked_add(total)?)
}

fn validate_common_header(bundle: &UnityBundle, limits: Limits) -> Result<()> {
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

fn validate_file_system_signature(bundle: &UnityBundle) -> Result<()> {
    match bundle.signature.as_str() {
        "UnityFS" => Ok(()),
        "UnityWeb" | "UnityRaw" if bundle.bundle_version == 6 => Ok(()),
        signature => Err(Error::parse(format!(
            "file-system layout is invalid for signature {signature:?} version {}",
            bundle.bundle_version
        ))),
    }
}

fn uses_old_archive_flags(version_engine: &str) -> bool {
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

fn engine_requires_version_six_alignment(version_engine: &str) -> bool {
    UnityVersion::parse(version_engine)
        .is_ok_and(|version| version.major == 2019 && (version.minor, version.build) >= (4, 15))
}

fn archive_is_encrypted(flags: u32, old_flags: bool) -> bool {
    if old_flags {
        flags & ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING != 0
    } else {
        flags & (ARCHIVE_ENCRYPTION_LEGACY_CHINA | ARCHIVE_ENCRYPTION_CHINA) != 0
    }
}

fn strip_archive_encryption_flags(flags: u32, old_flags: bool) -> u32 {
    if old_flags {
        flags & !ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
    } else {
        flags & !(ARCHIVE_ENCRYPTION_LEGACY_CHINA | ARCHIVE_ENCRYPTION_CHINA)
    }
}

fn read_nonnegative_i64(reader: &mut Reader<'_>, field: &'static str) -> Result<usize> {
    let value = reader.read_i64()?;
    usize::try_from(value)
        .map_err(|_| Error::parse(format!("negative or oversized {field}: {value}")))
}

fn reserve_exact<T>(vector: &mut Vec<T>, additional: usize, kind: &'static str) -> Result<()> {
    vector
        .try_reserve_exact(additional)
        .map_err(|error| Error::parse(format!("failed to reserve {kind}: {error}")))
}

fn compress_legacy_lzma(data: &[u8]) -> Result<Vec<u8>> {
    compress_unity_lzma(data, true)
}

fn writer_with_capacity(capacity: usize, order: ByteOrder, kind: &'static str) -> Result<Writer> {
    let mut bytes = Vec::new();
    reserve_exact(&mut bytes, capacity, kind)?;
    Ok(Writer::with_bytes(bytes, order))
}

fn check_limit(kind: &'static str, actual: usize, limit: usize) -> Result<()> {
    if actual > limit {
        Err(Error::limit(kind, actual, limit))
    } else {
        Ok(())
    }
}

fn usize_to_u32(value: usize, field: &'static str) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::Overflow(field))
}

fn usize_to_i32(value: usize, field: &'static str) -> Result<i32> {
    i32::try_from(value).map_err(|_| Error::Overflow(field))
}

fn usize_to_i64(value: usize, field: &'static str) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::Overflow(field))
}

fn align_value(value: usize, alignment: usize) -> Result<usize> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return Err(Error::parse(format!("invalid alignment {alignment}")));
    }
    value
        .checked_add(alignment - 1)
        .map(|aligned| aligned & !(alignment - 1))
        .ok_or(Error::Overflow("aligned value"))
}

fn padding_for(value: usize, alignment: usize) -> Result<usize> {
    Ok(align_value(value, alignment)?.saturating_sub(value))
}

fn path_basename(path: &str) -> &str {
    let slash = path.rfind('/');
    let backslash = path.rfind('\\');
    match (slash, backslash) {
        (Some(left), Some(right)) => &path[left.max(right) + 1..],
        (Some(index), None) | (None, Some(index)) => &path[index + 1..],
        (None, None) => path,
    }
}

fn split_extension(path: &str) -> (&str, &str) {
    match path.rfind('.') {
        Some(index) => (&path[..index], &path[index..]),
        None => (path, ""),
    }
}

fn is_resource_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.ends_with(".ress") || name.ends_with(".resource")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compression::{BundleCompressionCodec, compress_block};
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TEST_CHINA_KEY: [u8; 16] = *b"unityrs-test-key";

    struct CountingCursor {
        inner: Cursor<Vec<u8>>,
        bytes_read: usize,
        largest_request: usize,
    }

    impl CountingCursor {
        fn new(data: Vec<u8>) -> Self {
            Self {
                inner: Cursor::new(data),
                bytes_read: 0,
                largest_request: 0,
            }
        }
    }

    impl Read for CountingCursor {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.largest_request = self.largest_request.max(buffer.len());
            let read = self.inner.read(buffer)?;
            self.bytes_read += read;
            Ok(read)
        }
    }

    impl Seek for CountingCursor {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(position)
        }
    }

    fn assert_seekable_bundle_parity(encoded: Vec<u8>) -> UnityBundle {
        let encoded_len = encoded.len();
        let buffered = UnityBundle::from_bytes(encoded.clone()).unwrap();
        let mut source = CountingCursor::new(encoded);
        let SeekableBundleParse::Parsed {
            bundle: streamed,
            physical_size,
        } = parse_seekable_unityfs(
            &mut source,
            Limits::default(),
            &CompressionCodecRegistry::default(),
        )
        .unwrap()
        else {
            panic!("ordinary built-in UnityFS bundle unexpectedly required fallback")
        };
        assert_eq!(physical_size, encoded_len);

        assert_eq!(streamed.signature, buffered.signature);
        assert_eq!(streamed.bundle_version, buffered.bundle_version);
        assert_eq!(streamed.unity_version, buffered.unity_version);
        assert_eq!(streamed.unity_revision, buffered.unity_revision);
        assert_eq!(streamed.archive_flags, buffered.archive_flags);
        assert_eq!(streamed.block_info_hash, buffered.block_info_hash);
        assert_eq!(streamed.blocks, buffered.blocks);
        assert_eq!(streamed.format, buffered.format);
        assert_eq!(
            streamed.original_signature_bytes,
            buffered.original_signature_bytes
        );
        assert_eq!(
            streamed.original_unity_version_bytes,
            buffered.original_unity_version_bytes
        );
        assert_eq!(
            streamed.original_unity_revision_bytes,
            buffered.original_unity_revision_bytes
        );
        assert_eq!(streamed.entries.len(), buffered.entries.len());
        for (streamed_entry, buffered_entry) in streamed.entries.iter().zip(&buffered.entries) {
            assert_eq!(streamed_entry.name, buffered_entry.name);
            assert_eq!(streamed_entry.name_bytes(), buffered_entry.name_bytes());
            assert_eq!(streamed_entry.flags, buffered_entry.flags);
            assert_eq!(streamed_entry.source_offset, buffered_entry.source_offset);
            assert_eq!(streamed_entry.data(), buffered_entry.data());
        }
        streamed
    }

    // Construct the record table independently of the bundle writer. Logical
    // order differs from physical order, and the middle block has no output.
    fn version_nine_offset_fixture(info_at_end: bool, first_offset: u64) -> Vec<u8> {
        let mut info = Writer::new(ByteOrder::Big);
        info.write_bytes(&[0; 16]).unwrap();
        info.write_i32(3).unwrap();
        for (uncompressed, compressed, flags, offset) in [
            (3, 3, Compression::None as u16, first_offset),
            (0, 1, Compression::Lzma as u16 | BLOCK_ENCRYPTED, 16),
            (2, 2, Compression::None as u16, 0),
        ] {
            info.write_u32(uncompressed).unwrap();
            info.write_u32(compressed).unwrap();
            info.write_u16(flags).unwrap();
            info.write_u64(offset).unwrap();
        }
        info.write_i32(1).unwrap();
        info.write_i64(0).unwrap();
        info.write_i64(5).unwrap();
        info.write_u32(0).unwrap();
        info.write_cstring("payload.resource").unwrap();
        let info = info.into_inner();

        let mut header = Writer::new(ByteOrder::Big);
        header.write_cstring("UnityFS").unwrap();
        header.write_u32(9).unwrap();
        header.write_cstring("6000.3.0f1").unwrap();
        header.write_cstring("6000.3.0f1").unwrap();
        let size_offset = header.position();
        header.write_i64(0).unwrap();
        header.write_u32(info.len() as u32).unwrap();
        header.write_u32(info.len() as u32).unwrap();
        header
            .write_u32(
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
                    | ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
                    | if info_at_end {
                        ARCHIVE_BLOCKS_INFO_AT_END
                    } else {
                        0
                    },
            )
            .unwrap();
        header.align(16).unwrap();
        if !info_at_end {
            header.write_bytes(&info).unwrap();
            header.align(16).unwrap();
        }
        let mut data = [0x55; 64];
        data[..2].copy_from_slice(b"de");
        data[32..35].copy_from_slice(b"abc");
        header.write_bytes(&data).unwrap();
        if info_at_end {
            header.write_bytes(&info).unwrap();
        }
        let mut encoded = header.into_inner();
        let size = encoded.len() as i64;
        encoded[size_offset..size_offset + 8].copy_from_slice(&size.to_be_bytes());
        encoded
    }

    #[test]
    fn unityfs_v9_follows_offsets_and_skips_zero_output_blocks() {
        for info_at_end in [false, true] {
            let encoded = version_nine_offset_fixture(info_at_end, 32);
            let mut parsed = assert_seekable_bundle_parity(encoded.clone());
            assert_eq!(parsed.extract("payload.resource"), Some(&b"abcde"[..]));
            assert_eq!(
                parsed
                    .blocks
                    .iter()
                    .map(|block| block.offset)
                    .collect::<Vec<_>>(),
                [Some(32), Some(16), Some(0)]
            );
            let names = probe_file_system_entry_names(
                &mut Cursor::new(encoded),
                Limits::default(),
                None,
                &CompressionCodecRegistry::default(),
            )
            .unwrap();
            assert_eq!(names, ["payload.resource"]);

            parsed
                .entry_mut("payload.resource")
                .unwrap()
                .set_data(b"changed payload".to_vec());
            let saved = parsed.save().unwrap();
            let rebuilt = assert_seekable_bundle_parity(saved);
            assert_eq!(rebuilt.bundle_version, 9);
            assert_eq!(
                rebuilt.extract("payload.resource"),
                Some(&b"changed payload"[..])
            );
            assert!(
                rebuilt
                    .blocks
                    .iter()
                    .all(|block| block.offset.unwrap() % 16 == 0)
            );
        }
    }

    #[test]
    fn unityfs_v9_rejects_offsets_outside_its_block_data() {
        for info_at_end in [false, true] {
            for offset in [64, u64::MAX] {
                let encoded = version_nine_offset_fixture(info_at_end, offset);
                assert!(UnityBundle::from_bytes(encoded.clone()).is_err());
                assert!(
                    parse_seekable_unityfs(
                        &mut Cursor::new(encoded.clone()),
                        Limits::default(),
                        &CompressionCodecRegistry::default(),
                    )
                    .is_err()
                );
                assert!(
                    probe_file_system_entry_names(
                        &mut Cursor::new(encoded),
                        Limits::default(),
                        None,
                        &CompressionCodecRegistry::default(),
                    )
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn unityfs_lz4_chunk_boundaries_and_fallback_use_each_chunks_size() {
        const CHUNK: usize = 0x20_000;
        for version in [7, 9] {
            for packer in [BundlePacker::Lz4, BundlePacker::Lz4Hc] {
                // Incompressible leading data makes encoded offsets exceed a
                // chunk; a compressible trailing chunk must still use LZ4.
                let mut state = 0x1234_5678u32;
                let mut payload = Vec::with_capacity(CHUNK * 3);
                for _ in 0..CHUNK * 2 {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    payload.push(state as u8);
                }
                payload.resize(CHUNK * 3, 7);
                let mut bundle = UnityBundle::new_unityfs(version, "6000.3.0f1", "6000.3.0f1");
                bundle.entries = vec![BundleEntry::new("chunks.resource", 0, payload.clone())];
                let parsed =
                    assert_seekable_bundle_parity(bundle.save_with_packer(packer).unwrap());
                assert_eq!(parsed.extract("chunks.resource"), Some(payload.as_slice()));
                assert_eq!(parsed.blocks.len(), 3);
                assert!(
                    parsed
                        .blocks
                        .iter()
                        .all(|block| block.uncompressed_size as usize == CHUNK)
                );
                assert_eq!(parsed.blocks[0].flags & 0x3f, 0);
                assert_eq!(parsed.blocks[1].flags & 0x3f, 0);
                let compressed_id = if packer == BundlePacker::Lz4 { 2 } else { 3 };
                assert_eq!(parsed.blocks[2].flags & 0x3f, compressed_id);
                if version >= 9 {
                    assert_eq!(parsed.blocks[0].offset, Some(0));
                    assert_eq!(parsed.blocks[1].offset, Some(CHUNK as u64));
                    assert_eq!(parsed.blocks[2].offset, Some((CHUNK * 2) as u64));
                } else {
                    assert!(parsed.blocks.iter().all(|block| block.offset.is_none()));
                }
            }
        }
    }

    #[derive(Clone)]
    struct TestCodec {
        chunk_size: usize,
        compress_calls: Option<Arc<AtomicUsize>>,
        decompress_calls: Option<Arc<AtomicUsize>>,
    }

    impl TestCodec {
        fn new(chunk_size: usize) -> Self {
            Self {
                chunk_size,
                compress_calls: None,
                decompress_calls: None,
            }
        }
    }

    impl BundleCompressionCodec for TestCodec {
        fn decompress(
            &self,
            data: &[u8],
            _expected_size: usize,
            _max_output_size: usize,
        ) -> Result<Vec<u8>> {
            if let Some(calls) = &self.decompress_calls {
                calls.fetch_add(1, Ordering::Relaxed);
            }
            Ok(data.iter().map(|byte| byte ^ 0x6d).collect())
        }

        fn compress(&self, data: &[u8], _max_output_size: usize) -> Result<Vec<u8>> {
            if let Some(calls) = &self.compress_calls {
                calls.fetch_add(1, Ordering::Relaxed);
            }
            Ok(data.iter().map(|byte| byte ^ 0x6d).collect())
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
            16
        }
    }

    fn custom_codecs(codec_id: u8, chunk_size: usize) -> CompressionCodecRegistry {
        let mut codecs = CompressionCodecRegistry::new();
        codecs
            .register(codec_id, TestCodec::new(chunk_size))
            .unwrap();
        codecs
    }

    fn entry(name: &str, flags: u32, byte: u8, len: usize) -> BundleEntry {
        BundleEntry::new(name, flags, vec![byte; len])
    }

    fn replace_unique(bytes: &mut [u8], old: &[u8], new: &[u8]) {
        assert_eq!(old.len(), new.len());
        let matches = bytes
            .windows(old.len())
            .enumerate()
            .filter_map(|(offset, candidate)| (candidate == old).then_some(offset))
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1, "expected one occurrence of {old:?}");
        let offset = matches[0];
        bytes[offset..offset + new.len()].copy_from_slice(new);
    }

    fn test_archive_storage_header(
        key: AssetBundleKey,
    ) -> (ArchiveStorageHeader, ArchiveStorageDecryptor) {
        let index = [3, 14, 1, 12, 7, 9, 0, 15, 5, 10, 4, 13, 2, 8, 11, 6];
        let substitute = [1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15, 4, 8, 12, 0];
        let mut nibbles = [0u8; 32];
        nibbles[..16].copy_from_slice(&index);
        for column in 0..4usize {
            for row in 0..4usize {
                nibbles[16 + row * 4 + column] = substitute[column * 4 + row];
            }
        }
        let mut table_data = [0u8; 16];
        for index in 0..16usize {
            table_data[index] = (nibbles[index * 2] << 4) | nibbles[index * 2 + 1];
        }

        let key_vector = [0x31; 16];
        let encrypted_key_vector =
            crate::encryption::derive_aes_xor_vector(&key_vector, &[0; 16], key).unwrap();
        let mut data_vector = [0u8; 16];
        for index in 0..16usize {
            data_vector[index] = encrypted_key_vector[index] ^ table_data[index];
        }

        let signature_key_vector = [0xa7; 16];
        let encrypted_signature =
            crate::encryption::derive_aes_xor_vector(&signature_key_vector, &[0; 16], key).unwrap();
        let mut signature_data_vector = [0u8; 16];
        for index in 0..16usize {
            signature_data_vector[index] =
                encrypted_signature[index] ^ crate::encryption::UNITY_CHINA_SIGNATURE[index];
        }

        let header = ArchiveStorageHeader {
            unknown: 0x1020_3040,
            data_vector,
            key_vector,
            data_vector_marker: 0,
            signature_data_vector,
            signature_key_vector,
            signature_vector_marker: 0,
        };
        let decryptor = ArchiveStorageDecryptor::new(header.clone(), key).unwrap();
        assert_eq!(decryptor.index_table(), &index);
        assert_eq!(decryptor.substitute_table(), &substitute);
        (header, decryptor)
    }

    fn write_archive_storage_header(
        writer: &mut Writer,
        header: &ArchiveStorageHeader,
    ) -> Result<()> {
        writer.write_u32(header.unknown)?;
        writer.write_bytes(&header.data_vector)?;
        writer.write_bytes(&header.key_vector)?;
        writer.write_u8(header.data_vector_marker)?;
        writer.write_bytes(&header.signature_data_vector)?;
        writer.write_bytes(&header.signature_key_vector)?;
        writer.write_u8(header.signature_vector_marker)
    }

    fn encrypt_block_for_test(
        decryptor: &ArchiveStorageDecryptor,
        plain: &[u8],
        block_index: u64,
    ) -> Vec<u8> {
        let mut inverse = [0u8; 16];
        for (input, &output) in decryptor.index_table().iter().enumerate() {
            inverse[usize::from(output)] = input as u8;
        }
        let mut encrypted = plain.to_vec();
        let mut offset = 0usize;
        let mut sequence_index = block_index;
        while offset < plain.len() {
            let start = offset;
            let mut byte_index = sequence_index;
            let token = encrypt_byte_for_test(
                decryptor,
                &inverse,
                plain,
                &mut encrypted,
                &mut offset,
                &mut byte_index,
            );
            let mut literal_length = usize::from(token >> 4);
            if literal_length == 0x0f {
                loop {
                    let extension = encrypt_byte_for_test(
                        decryptor,
                        &inverse,
                        plain,
                        &mut encrypted,
                        &mut offset,
                        &mut byte_index,
                    );
                    literal_length += usize::from(extension);
                    if extension != 0xff {
                        break;
                    }
                }
            }
            offset += literal_length;
            assert!(offset <= plain.len());
            if offset < plain.len() {
                encrypt_byte_for_test(
                    decryptor,
                    &inverse,
                    plain,
                    &mut encrypted,
                    &mut offset,
                    &mut byte_index,
                );
                encrypt_byte_for_test(
                    decryptor,
                    &inverse,
                    plain,
                    &mut encrypted,
                    &mut offset,
                    &mut byte_index,
                );
                if token & 0x0f == 0x0f {
                    loop {
                        let extension = encrypt_byte_for_test(
                            decryptor,
                            &inverse,
                            plain,
                            &mut encrypted,
                            &mut offset,
                            &mut byte_index,
                        );
                        if extension != 0xff {
                            break;
                        }
                    }
                }
            }
            assert!(offset > start);
            sequence_index += 1;
        }
        assert_eq!(
            decryptor.decrypt_block(&encrypted, block_index).unwrap(),
            plain
        );
        encrypted
    }

    fn encrypt_byte_for_test(
        decryptor: &ArchiveStorageDecryptor,
        inverse: &[u8; 16],
        plain: &[u8],
        encrypted: &mut [u8],
        offset: &mut usize,
        index: &mut u64,
    ) -> u8 {
        let byte = plain[*offset];
        let substitute = decryptor.substitute_table();
        let adjustment = u16::from(substitute[(((*index >> 2) & 3) + 4) as usize])
            + u16::from(substitute[(*index & 3) as usize])
            + u16::from(substitute[(((*index >> 4) & 3) + 8) as usize])
            + u16::from(substitute[usize::from((*index as u8) >> 6) + 12]);
        let adjustment = (adjustment & 0x0f) as u8;
        let low = inverse[usize::from((byte & 0x0f).wrapping_add(adjustment) & 0x0f)];
        let high = inverse[usize::from((byte >> 4).wrapping_add(adjustment) & 0x0f)];
        encrypted[*offset] = (high << 4) | low;
        *offset += 1;
        *index += 1;
        byte
    }

    fn synthetic_encrypted_bundle(
        engine_version: &str,
        encryption_flag: u32,
        info_at_end: bool,
        block_info_padding: bool,
    ) -> Vec<u8> {
        let key = AssetBundleKey::new(TEST_CHINA_KEY);
        let (encryption_header, decryptor) = test_archive_storage_header(key);
        let mut bundle = UnityBundle::new_unityfs(7, engine_version, engine_version);
        bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
            | Compression::Lz4 as u32
            | if info_at_end {
                ARCHIVE_BLOCKS_INFO_AT_END
            } else {
                0
            }
            | if block_info_padding {
                ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
            } else {
                0
            };
        let first = (0..333usize)
            .map(|index| (index.wrapping_mul(29) & 0xff) as u8)
            .collect::<Vec<_>>();
        let second = (0..367usize)
            .map(|index| ((index / 7).wrapping_mul(11) & 0xff) as u8)
            .collect::<Vec<_>>();
        bundle.entries = vec![
            BundleEntry::new("CAB-encrypted", 4, first),
            BundleEntry::new("CAB-encrypted.resS", 0, second),
        ];
        bundle.blocks = vec![
            BlockInfo {
                uncompressed_size: 333,
                compressed_size: 0,
                flags: Compression::Lz4 as u16,
                offset: None,
            },
            BlockInfo {
                uncompressed_size: 367,
                compressed_size: 0,
                flags: Compression::Lz4 as u16,
                offset: None,
            },
        ];
        let plain = bundle.save().unwrap();

        let mut reader = Reader::new(&plain, ByteOrder::Big);
        let signature = reader.read_cstring().unwrap();
        let bundle_version = reader.read_u32().unwrap();
        let version_player = reader.read_cstring().unwrap();
        let version_engine = reader.read_cstring().unwrap();
        reader.read_i64().unwrap();
        let compressed_info_size = reader.read_u32().unwrap() as usize;
        let uncompressed_info_size = reader.read_u32().unwrap() as usize;
        let plain_archive_flags = reader.read_u32().unwrap();
        reader.align16().unwrap();
        let plain_header_end = reader.pos() as usize;
        let plain_info_start = if info_at_end {
            plain.len() - compressed_info_size
        } else {
            plain_header_end
        };
        let plain_info_end = plain_info_start + compressed_info_size;
        let compressed_info = &plain[plain_info_start..plain_info_end];
        let info_compression =
            Compression::try_from(plain_archive_flags & ARCHIVE_COMPRESSION_MASK).unwrap();
        let mut info = decompress_block(
            compressed_info,
            uncompressed_info_size,
            info_compression,
            Limits::default().max_decompressed_size,
        )
        .unwrap();

        let block_records = {
            let mut info_reader = Reader::new(&info, ByteOrder::Big);
            info_reader.skip(16).unwrap();
            let block_count = info_reader.read_count("test blocks", 16).unwrap();
            let mut block_records = Vec::new();
            for _ in 0..block_count {
                let uncompressed_size = info_reader.read_u32().unwrap();
                let compressed_size = info_reader.read_u32().unwrap();
                let flags_offset = info_reader.pos() as usize;
                let flags = info_reader.read_u16().unwrap();
                block_records.push((uncompressed_size, compressed_size, flags_offset, flags));
            }
            block_records
        };
        for &(_, _, flags_offset, flags) in &block_records {
            info[flags_offset..flags_offset + 2]
                .copy_from_slice(&(flags | BLOCK_ENCRYPTED).to_be_bytes());
        }

        let compressed_info = compress_block(&info, info_compression).unwrap();
        let encrypted_info = encrypt_block_for_test(&decryptor, &compressed_info, 0);
        let plain_data_start = if info_at_end {
            if block_info_padding {
                (plain_header_end + 15) & !15
            } else {
                plain_header_end
            }
        } else if block_info_padding {
            (plain_info_end + 15) & !15
        } else {
            plain_info_end
        };
        let mut compressed_offset = plain_data_start;
        let mut encrypted_blocks = Vec::new();
        for (index, &(_, compressed_size, _, _)) in block_records.iter().enumerate() {
            let end = compressed_offset + compressed_size as usize;
            let compressed = &plain[compressed_offset..end];
            encrypted_blocks.extend_from_slice(&encrypt_block_for_test(
                &decryptor,
                compressed,
                index as u64,
            ));
            compressed_offset = end;
        }

        let encrypted_archive_flags =
            plain_archive_flags | encryption_flag | u32::from(BLOCK_ENCRYPTED);
        let mut header = Writer::new(ByteOrder::Big);
        header.write_cstring(&signature).unwrap();
        header.write_u32(bundle_version).unwrap();
        header.write_cstring(&version_player).unwrap();
        header.write_cstring(&version_engine).unwrap();
        let size_offset = header.position();
        header.write_i64(0).unwrap();
        header.write_u32(encrypted_info.len() as u32).unwrap();
        header.write_u32(info.len() as u32).unwrap();
        header.write_u32(encrypted_archive_flags).unwrap();
        write_archive_storage_header(&mut header, &encryption_header).unwrap();
        header.align(16).unwrap();
        let mut output = header.into_inner();
        if info_at_end {
            if block_info_padding {
                let aligned = (output.len() + 15) & !15;
                output.resize(aligned, 0);
            }
            output.extend_from_slice(&encrypted_blocks);
            output.extend_from_slice(&encrypted_info);
        } else {
            output.extend_from_slice(&encrypted_info);
            if block_info_padding {
                let aligned = (output.len() + 15) & !15;
                output.resize(aligned, 0);
            }
            output.extend_from_slice(&encrypted_blocks);
        }
        let output_size = output.len() as i64;
        output[size_offset..size_offset + 8].copy_from_slice(&output_size.to_be_bytes());
        output
    }

    #[test]
    fn file_system_directory_probe_skips_bundle_data_blocks() {
        let mut state = 0x1234_5678u32;
        let payload = (0..512 * 1024)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect::<Vec<_>>();
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.62f2", "2022.3.62f2");
        bundle.entries = vec![
            BundleEntry::new("CAB-target", 4, payload),
            BundleEntry::new("CAB-target.resS", 0, vec![1, 2, 3]),
        ];
        let bytes = bundle.save().unwrap();
        let encoded_size = bytes.len();
        let mut source = CountingCursor::new(bytes);

        let names = probe_file_system_entry_names(
            &mut source,
            Limits::default(),
            None,
            &CompressionCodecRegistry::default(),
        )
        .unwrap();

        assert_eq!(names, ["CAB-target", "CAB-target.resS"]);
        assert!(
            source.bytes_read < encoded_size / 8,
            "metadata probe read {} of {encoded_size} bytes",
            source.bytes_read
        );
    }

    #[test]
    fn seekable_parser_streams_lzma_blocks_with_buffered_parser_parity() {
        let mut state = 0x9e37_79b9u32;
        let payload = (0..256 * 1024)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect::<Vec<_>>();
        let mut bundle = UnityBundle::new_unityfs(8, "5.x.x", "6000.0.68f1");
        bundle.entries = vec![
            BundleEntry::new("CAB-streamed", 4, payload.clone()),
            BundleEntry::new("CAB-streamed.resS", 0, vec![9; 4096]),
        ];
        bundle.reconfigure_packer(BundlePacker::Lzma).unwrap();
        let encoded = bundle.save().unwrap();
        let buffered = UnityBundle::from_bytes(encoded.clone()).unwrap();
        let mut source = CountingCursor::new(encoded.clone());

        let SeekableBundleParse::Parsed {
            bundle: streamed,
            physical_size,
        } = parse_seekable_unityfs(
            &mut source,
            Limits::default(),
            &CompressionCodecRegistry::default(),
        )
        .unwrap()
        else {
            panic!("ordinary built-in UnityFS bundle unexpectedly required fallback")
        };
        assert_eq!(physical_size, encoded.len());

        assert_eq!(streamed.signature, buffered.signature);
        assert_eq!(streamed.bundle_version, buffered.bundle_version);
        assert_eq!(streamed.archive_flags, buffered.archive_flags);
        assert_eq!(streamed.blocks, buffered.blocks);
        assert_eq!(streamed.entries.len(), buffered.entries.len());
        for (streamed, buffered) in streamed.entries.iter().zip(&buffered.entries) {
            assert_eq!(streamed.name_bytes(), buffered.name_bytes());
            assert_eq!(streamed.flags, buffered.flags);
            assert_eq!(streamed.source_offset, buffered.source_offset);
            assert_eq!(streamed.data(), buffered.data());
        }
        assert_eq!(streamed.entries[0].data(), payload);
        assert!(
            source.largest_request < encoded.len() / 4,
            "stream parser requested {} bytes at once for a {}-byte file",
            source.largest_request,
            encoded.len()
        );
    }

    #[test]
    fn seekable_parser_matches_buffered_for_raw_lz4_and_padded_mixed_blocks() {
        let payload = (0..350_000usize)
            .map(|index| (((index / 97) ^ (index / 8192)) & 0xff) as u8)
            .collect::<Vec<_>>();
        let mut base = UnityBundle::new_unityfs(7, "2022.3.62f2", "2022.3.62f2");
        base.entries = vec![BundleEntry::new("CAB-builtins", 4, payload.clone())];

        let mut raw = base.clone();
        raw.reconfigure_packer(BundlePacker::None).unwrap();
        let raw = assert_seekable_bundle_parity(raw.save().unwrap());
        assert!(raw.blocks.iter().all(|block| {
            block.flags & u16::from(crate::compression::COMPRESSION_ID_MASK)
                == Compression::None as u16
        }));

        let mut lz4 = base.clone();
        lz4.reconfigure_packer(BundlePacker::Lz4).unwrap();
        let lz4 = assert_seekable_bundle_parity(lz4.save().unwrap());
        assert!(lz4.archive_flags & ARCHIVE_BLOCKS_INFO_AT_END != 0);
        assert!(lz4.blocks.len() >= 3);
        assert!(lz4.blocks.iter().all(|block| {
            block.flags & u16::from(crate::compression::COMPRESSION_ID_MASK)
                == Compression::Lz4 as u16
        }));

        base.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
            | ARCHIVE_BLOCKS_INFO_AT_END
            | ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
            | Compression::Lz4 as u32;
        base.blocks = vec![
            BlockInfo {
                uncompressed_size: 80_000,
                compressed_size: 0,
                flags: ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED as u16 | Compression::Lz4 as u16,
                offset: None,
            },
            BlockInfo {
                uncompressed_size: 90_000,
                compressed_size: 0,
                flags: Compression::None as u16,
                offset: None,
            },
            BlockInfo {
                uncompressed_size: 180_000,
                compressed_size: 0,
                flags: Compression::Lz4Hc as u16,
                offset: None,
            },
        ];
        let mixed = assert_seekable_bundle_parity(base.save().unwrap());
        assert_eq!(mixed.blocks.len(), 3);
        assert_eq!(mixed.blocks[0].flags, 0x42);
        assert_eq!(mixed.blocks[1].flags, Compression::None as u16);
        assert_eq!(mixed.blocks[2].flags, Compression::Lz4Hc as u16);
        assert_eq!(mixed.entries[0].data(), payload);
    }

    #[test]
    fn seekable_lzma_decoder_accepts_unity_streams_with_or_without_size() {
        let payload = (0..64 * 1024)
            .map(|index| ((index / 31) & 0xff) as u8)
            .collect::<Vec<_>>();
        for include_size in [false, true] {
            let compressed = compress_unity_lzma(&payload, include_size).unwrap();
            let mut source = Cursor::new(compressed.clone());
            let mut output = b"prefix".to_vec();
            decompress_unity_lzma_reader_into(
                &mut source,
                compressed.len(),
                payload.len(),
                payload.len(),
                &mut output,
            )
            .unwrap();
            assert_eq!(&output[b"prefix".len()..], payload);
        }
    }

    #[test]
    fn seekable_parser_leaves_custom_codec_registries_on_buffered_path() {
        let mut source = CountingCursor::new(b"UnityFS\0".to_vec());
        let codecs = custom_codecs(37, 64);
        assert!(matches!(
            parse_seekable_unityfs(&mut source, Limits::default(), &codecs).unwrap(),
            SeekableBundleParse::BufferedFallback
        ));
        assert_eq!(source.bytes_read, 0);
    }

    #[test]
    fn custom_codec_round_trips_unknown_ids_and_is_retained_for_save() {
        const CODEC_ID: u8 = 27;
        let codecs = custom_codecs(CODEC_ID, 16);
        let payload = (0..70u8).collect::<Vec<_>>();
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
            | ARCHIVE_BLOCKS_INFO_AT_END
            | u32::from(CODEC_ID);
        bundle.blocks = vec![BlockInfo {
            uncompressed_size: 0,
            compressed_size: 0,
            flags: u16::from(CODEC_ID),
            offset: None,
        }];
        bundle.entries = vec![BundleEntry::new("custom.resource", 0, payload.clone())];

        assert!(matches!(bundle.save(), Err(Error::Unsupported(_))));
        let saved = bundle.save_with_codecs(&codecs).unwrap();
        assert!(matches!(
            UnityBundle::from_bytes(saved.clone()),
            Err(Error::Unsupported(_))
        ));

        let parsed = UnityBundle::from_bytes_with_codecs(saved.clone(), &codecs).unwrap();
        assert_eq!(parsed.extract("custom.resource"), Some(payload.as_slice()));
        assert_eq!(
            parsed.blocks.len(),
            5,
            "custom chunk size controls rebuilding"
        );
        assert!(
            parsed
                .blocks
                .iter()
                .all(|block| block.flags & 0x3f == u16::from(CODEC_ID))
        );
        assert!(parsed.compression_codecs().contains(CODEC_ID));

        let resaved = parsed.save().unwrap();
        let reparsed = UnityBundle::from_bytes_with_codecs(resaved, &codecs).unwrap();
        assert_eq!(
            reparsed.extract("custom.resource"),
            Some(payload.as_slice())
        );

        let crate::UnityFile::Bundle(top_level) =
            crate::UnityFile::from_named_bytes_with_codecs("custom.bundle", saved.clone(), &codecs)
                .unwrap()
        else {
            panic!("UnityFile did not retain the custom bundle parse path");
        };
        assert_eq!(
            top_level.extract("custom.resource"),
            Some(payload.as_slice())
        );

        let environment = crate::Environment::from_named_bytes_with_codecs(
            "custom.bundle",
            saved,
            codecs.clone(),
        )
        .unwrap();
        let crate::environment::EnvironmentFile::Bundle { bundle, entries } =
            &environment.entries[0].file
        else {
            panic!("custom bundle was not parsed by Environment");
        };
        assert!(bundle.compression_codecs().contains(CODEC_ID));
        assert_eq!(entries[0].file.as_resource().unwrap().data(), payload);
        let environment_saved = environment.save().unwrap();
        assert!(UnityBundle::from_bytes_with_codecs(environment_saved, &codecs).is_ok());
    }

    #[test]
    fn registered_codec_overrides_a_builtin_id_for_parse_and_save() {
        let compress_calls = Arc::new(AtomicUsize::new(0));
        let decompress_calls = Arc::new(AtomicUsize::new(0));
        let codec = TestCodec {
            chunk_size: 24,
            compress_calls: Some(Arc::clone(&compress_calls)),
            decompress_calls: Some(Arc::clone(&decompress_calls)),
        };
        let mut codecs = CompressionCodecRegistry::new();
        codecs.register(Compression::Lz4 as u8, codec).unwrap();

        let payload = vec![0x31; 80];
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.entries = vec![BundleEntry::new("override.resource", 0, payload.clone())];
        let saved = bundle.save_with_codecs(&codecs).unwrap();
        assert!(compress_calls.load(Ordering::Relaxed) >= 2);
        assert!(UnityBundle::from_bytes(saved.clone()).is_err());

        let parsed = UnityBundle::from_bytes_with_codecs(saved, &codecs).unwrap();
        assert_eq!(
            parsed.extract("override.resource"),
            Some(payload.as_slice())
        );
        assert!(decompress_calls.load(Ordering::Relaxed) >= 2);
    }

    #[test]
    fn custom_codec_outputs_remain_subject_to_bundle_limits_and_exact_sizes() {
        const CODEC_ID: u8 = 41;
        let good = custom_codecs(CODEC_ID, 16);
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED | u32::from(CODEC_ID);
        bundle.blocks = vec![BlockInfo {
            uncompressed_size: 0,
            compressed_size: 0,
            flags: u16::from(CODEC_ID),
            offset: None,
        }];
        bundle.entries = vec![BundleEntry::new("limited.resource", 0, vec![7; 32])];
        let saved = bundle.save_with_codecs(&good).unwrap();

        let mut wrong = CompressionCodecRegistry::new();
        wrong.register(CODEC_ID, WrongSizeCodec).unwrap();
        assert!(matches!(
            UnityBundle::from_bytes_with_codecs(saved, &wrong),
            Err(Error::Parse(_))
        ));

        let limits = Limits {
            max_input_size: 4096,
            ..Limits::default()
        };
        assert!(matches!(
            bundle.save_with_codecs_and_limits(&wrong, limits),
            Err(Error::LimitExceeded { .. })
        ));
    }

    #[test]
    fn packer_presets_emit_their_documented_flag_pairs() {
        let payload = vec![0x5a; 300_000];
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.entries = vec![BundleEntry::new("CAB-packer", 4, payload.clone())];

        for (packer, archive_flags, block_flags, block_count) in [
            (
                BundlePacker::None,
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED,
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED as u16,
                1,
            ),
            (
                BundlePacker::Lz4,
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
                    | ARCHIVE_BLOCKS_INFO_AT_END
                    | Compression::Lz4 as u32,
                Compression::Lz4 as u16,
                3,
            ),
            (
                BundlePacker::Lz4Hc,
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
                    | ARCHIVE_BLOCKS_INFO_AT_END
                    | Compression::Lz4Hc as u32,
                Compression::Lz4Hc as u16,
                3,
            ),
            (
                BundlePacker::Lzma,
                ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED | Compression::Lzma as u32,
                Compression::Lzma as u16,
                1,
            ),
        ] {
            let saved = bundle.save_with_packer(packer).unwrap();
            let parsed = UnityBundle::from_bytes(saved).unwrap();
            assert_eq!(parsed.archive_flags, archive_flags);
            assert_eq!(parsed.blocks.len(), block_count);
            assert!(parsed.blocks.iter().all(|block| block.flags == block_flags));
            assert_eq!(parsed.extract("CAB-packer"), Some(payload.as_slice()));
        }
        assert_eq!(BundlePacker::default(), BundlePacker::None);
    }

    #[test]
    fn original_packer_rechunks_with_the_first_original_block_flags() {
        let payload = vec![0x33; 300_000];
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
            | ARCHIVE_BLOCKS_INFO_AT_END
            | ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
            | Compression::Lz4 as u32;
        bundle.blocks = vec![
            BlockInfo {
                uncompressed_size: 100,
                compressed_size: 0,
                flags: 0x40 | Compression::Lz4 as u16,
                offset: None,
            },
            BlockInfo {
                uncompressed_size: 200,
                compressed_size: 0,
                flags: Compression::None as u16,
                offset: None,
            },
        ];
        bundle.entries = vec![BundleEntry::new("CAB-original", 0, payload.clone())];
        let original_format = bundle.format.clone();

        let configured = bundle.clone().with_packer(BundlePacker::Original).unwrap();
        assert_eq!(configured.format, original_format);
        assert_eq!(configured.archive_flags, bundle.archive_flags);
        assert_eq!(configured.blocks.len(), 1);
        assert_eq!(configured.blocks[0].uncompressed_size, 0);
        assert_eq!(configured.blocks[0].flags, 0x42);

        let saved = configured.save().unwrap();
        let parsed = UnityBundle::from_bytes(saved).unwrap();
        assert_eq!(parsed.archive_flags, bundle.archive_flags);
        assert_eq!(parsed.blocks.len(), 3);
        assert!(parsed.blocks.iter().all(|block| block.flags == 0x42));
        assert_eq!(parsed.extract("CAB-original"), Some(payload.as_slice()));
    }

    #[test]
    fn raw_packer_tuple_uses_custom_codec_chunk_sizes() {
        const CODEC_ID: u8 = 27;
        let codecs = custom_codecs(CODEC_ID, 16);
        let payload = (0..70u8).collect::<Vec<_>>();
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.entries = vec![BundleEntry::new("custom.resource", 0, payload.clone())];
        let archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
            | ARCHIVE_BLOCKS_INFO_AT_END
            | u32::from(CODEC_ID);
        let block_flags = 0x40 | u16::from(CODEC_ID);

        let saved = bundle
            .save_with_packer_and_codecs((archive_flags, block_flags), &codecs)
            .unwrap();
        let parsed = UnityBundle::from_bytes_with_codecs(saved, &codecs).unwrap();
        assert_eq!(parsed.archive_flags, archive_flags);
        assert_eq!(parsed.blocks.len(), 5);
        assert!(parsed.blocks.iter().all(|block| block.flags == block_flags));
        assert_eq!(parsed.extract("custom.resource"), Some(payload.as_slice()));
    }

    #[test]
    fn packer_rejects_unrepresentable_raw_flags_transactionally() {
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        let original_flags = bundle.archive_flags;
        let original_blocks = bundle.blocks.clone();
        let error = bundle
            .reconfigure_packer(BundlePacker::Raw(BundlePackerFlags::new(0, 0)))
            .unwrap_err();
        assert!(matches!(error, Error::Unsupported(_)));
        assert_eq!(bundle.archive_flags, original_flags);
        assert_eq!(bundle.blocks, original_blocks);

        bundle.blocks.clear();
        assert!(matches!(
            bundle.reconfigure_packer(BundlePacker::Original),
            Err(Error::Parse(_))
        ));
    }

    #[test]
    fn legacy_and_web_signatures_ignore_packer_presets() {
        let mut legacy = UnityBundle::new_legacy("UnityRaw", 3, "5.x.x", "5.6.7f1").unwrap();
        legacy.entries = vec![BundleEntry::new("legacy", 0, vec![1, 2, 3])];
        assert_eq!(
            legacy.save_with_packer(BundlePacker::Lz4).unwrap(),
            legacy.save().unwrap()
        );

        let mut web_v6 = UnityBundle::new_unityfs(6, "5.x.x", "5.6.7f1");
        web_v6.set_signature("UnityWeb");
        web_v6.entries = vec![BundleEntry::new("CAB-web", 0, vec![4; 128])];
        let saved = web_v6.save_with_packer(BundlePacker::Lz4).unwrap();
        let parsed = UnityBundle::from_bytes(saved).unwrap();
        assert_eq!(parsed.archive_flags, ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED);
        assert!(
            parsed
                .blocks
                .iter()
                .all(|block| { block.flags == ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED as u16 })
        );
    }

    #[test]
    fn unityfs_round_trip_preserves_headers_flags_blocks_and_entries() {
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.archive_flags |= ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING;
        bundle.block_info_hash = [0x5a; 16];
        bundle.entries = vec![
            entry("CAB-main", 4, 0x11, 700),
            entry("CAB-main.resS", 0x80, 0x22, 350),
        ];
        bundle.blocks = vec![
            BlockInfo {
                uncompressed_size: 500,
                compressed_size: 0,
                flags: Compression::Lz4 as u16,
                offset: None,
            },
            BlockInfo {
                uncompressed_size: 550,
                compressed_size: 0,
                flags: Compression::None as u16,
                offset: None,
            },
        ];

        let saved = bundle.save().unwrap();
        let parsed = UnityBundle::from_bytes(saved).unwrap();
        assert_eq!(parsed.signature, "UnityFS");
        assert_eq!(parsed.bundle_version, 7);
        assert_eq!(parsed.version_player(), "2022.3.1f1");
        assert_eq!(parsed.version_engine(), "2022.3.1f1");
        assert_eq!(parsed.archive_flags, bundle.archive_flags);
        assert_eq!(parsed.block_info_hash, [0x5a; 16]);
        assert_eq!(
            parsed
                .blocks
                .iter()
                .map(|block| block.flags)
                .collect::<Vec<_>>(),
            vec![Compression::Lz4 as u16, Compression::None as u16]
        );
        assert_eq!(parsed.entry("CAB-main").unwrap().flags, 4);
        assert_eq!(parsed.entry("CAB-main").unwrap().data(), vec![0x11; 700]);
        assert_eq!(parsed.entry("CAB-main.resS").unwrap().flags, 0x80);
        assert_eq!(
            parsed
                .resolve_stream("archive:/CAB-main/CAB-main.resS", 10, 8)
                .unwrap(),
            vec![0x22; 8]
        );

        let (shared_data, _) = collect_entry_data(&parsed, Limits::default()).unwrap();
        assert!(matches!(shared_data, Cow::Borrowed(_)));
        let mut edited = parsed.clone();
        edited.entries[0].set_data(vec![0x33; 700]);
        let (rebuilt_data, _) = collect_entry_data(&edited, Limits::default()).unwrap();
        assert!(matches!(rebuilt_data, Cow::Owned(_)));
    }

    #[test]
    fn mutable_entries_rebuild_offsets_and_beginning_padding() {
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
            | ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
            | Compression::Lz4 as u32;
        bundle.entries = vec![entry("first", 4, 1, 3), entry("second", 7, 2, 5)];
        bundle.entry_mut("first").unwrap().set_data(vec![9; 41]);

        let saved = bundle.save().unwrap();
        let parsed = UnityBundle::from_bytes(saved).unwrap();
        assert_eq!(parsed.extract("first").unwrap(), vec![9; 41]);
        assert_eq!(parsed.extract("second").unwrap(), vec![2; 5]);
        assert_eq!(parsed.entry("second").unwrap().source_offset, 41);
        assert_eq!(parsed.entry("second").unwrap().flags, 7);
        assert_eq!(parsed.archive_flags, bundle.archive_flags);
    }

    #[test]
    fn legacy_raw_and_web_round_trip() {
        for signature in ["UnityRaw", "UnityWeb"] {
            let mut bundle = UnityBundle::new_legacy(signature, 3, "5.x.x", "5.6.7f1").unwrap();
            bundle.entries = vec![
                entry("one.assets", 0, 0x33, 47),
                entry("one.resS", 0, 0x44, 91),
            ];
            let saved = bundle.save().unwrap();
            let parsed = UnityBundle::from_bytes(saved).unwrap();
            assert_eq!(parsed.signature, signature);
            assert_eq!(parsed.unity_version, "5.x.x");
            assert_eq!(parsed.unity_revision, "5.6.7f1");
            assert!(matches!(parsed.format, BundleFormat::Legacy(_)));
            assert_eq!(parsed.extract("one.assets").unwrap(), vec![0x33; 47]);
            assert_eq!(parsed.extract("one.resS").unwrap(), vec![0x44; 91]);
        }

        let mut version_four = UnityBundle::new_legacy("UnityRaw", 4, "5.x.x", "5.6.7f1").unwrap();
        if let BundleFormat::Legacy(header) = &mut version_four.format {
            header.hash = Some([0x6d; 16]);
            header.crc = Some(0x1234_5678);
            header.levels.insert(
                0,
                LegacyLevel {
                    compressed_size: 7,
                    uncompressed_size: 9,
                },
            );
        }
        version_four.entries.push(entry("v4", 0, 0x55, 23));
        let parsed = UnityBundle::from_bytes(version_four.save().unwrap()).unwrap();
        let BundleFormat::Legacy(header) = parsed.format else {
            panic!("expected legacy layout");
        };
        assert_eq!(header.hash, Some([0x6d; 16]));
        assert_eq!(header.crc, Some(0x1234_5678));
        assert_eq!(header.levels.len(), 2);
        assert_eq!(
            header.levels[0],
            LegacyLevel {
                compressed_size: 7,
                uncompressed_size: 9,
            }
        );
    }

    #[test]
    fn legacy_invalid_utf8_headers_and_entry_names_round_trip_and_track_edits() {
        let mut bundle = UnityBundle::new_legacy("UnityRaw", 3, "player-x", "engine-y").unwrap();
        bundle.entries.push(entry("entry-z", 0, 0x42, 17));
        let mut encoded = bundle.save().unwrap();
        replace_unique(&mut encoded, b"player-x", b"player-\xff");
        replace_unique(&mut encoded, b"engine-y", b"engine-\xfe");
        replace_unique(&mut encoded, b"entry-z", b"entry-\x80");

        let parsed = UnityBundle::from_bytes(encoded.clone()).unwrap();
        assert_eq!(parsed.version_player_bytes(), b"player-\xff");
        assert_eq!(parsed.version_engine_bytes(), b"engine-\xfe");
        assert_eq!(parsed.entries[0].name_bytes(), b"entry-\x80");
        assert_eq!(
            parsed.entry_by_name_bytes(b"entry-\x80").unwrap().data(),
            &[0x42; 17]
        );
        assert_eq!(parsed.save().unwrap(), encoded);

        let mut edited = parsed.clone();
        edited.unity_version.push_str("-edited");
        edited.entries[0].name.push_str(".assets");
        let reparsed = UnityBundle::from_bytes(edited.save().unwrap()).unwrap();
        assert_eq!(
            reparsed.version_player_bytes(),
            edited.unity_version.as_bytes()
        );
        assert_eq!(reparsed.version_engine_bytes(), b"engine-\xfe");
        assert_eq!(
            reparsed.entries[0].name_bytes(),
            edited.entries[0].name.as_bytes()
        );

        let mut explicitly_replaced = parsed;
        let display_name = explicitly_replaced.entries[0].name.clone();
        explicitly_replaced.entries[0].set_name(display_name.clone());
        assert_eq!(
            explicitly_replaced.entries[0].name_bytes(),
            display_name.as_bytes()
        );
    }

    #[test]
    fn unityfs_invalid_utf8_entry_name_round_trips() {
        let mut bundle = UnityBundle::new_unityfs(7, "5.x.x", "5.6.7f1");
        bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED;
        bundle.blocks = vec![BlockInfo {
            uncompressed_size: 0,
            compressed_size: 0,
            flags: Compression::None as u16,
            offset: None,
        }];
        bundle.entries.push(entry("CAB-entry-z", 4, 0x35, 31));
        let mut encoded = bundle.save().unwrap();
        replace_unique(&mut encoded, b"CAB-entry-z", b"CAB-entry-\xff");

        let parsed = UnityBundle::from_bytes(encoded.clone()).unwrap();
        assert_eq!(parsed.entries[0].name_bytes(), b"CAB-entry-\xff");
        assert_eq!(parsed.save().unwrap(), encoded);
        let reparsed = UnityBundle::from_bytes(parsed.save().unwrap()).unwrap();
        assert_eq!(reparsed.entries[0].name_bytes(), b"CAB-entry-\xff");
    }

    #[test]
    fn version_six_web_routes_through_file_system_layout() {
        let mut bundle = UnityBundle::new_unityfs(6, "5.x.x", "2018.4.0f1");
        bundle.signature = "UnityWeb".to_owned();
        bundle.format = BundleFormat::FileSystem {
            uses_block_alignment: false,
            header_byte: Some(0x7f),
        };
        bundle.entries.push(entry("CAB-v6", 4, 0xaa, 64));

        let parsed = UnityBundle::from_bytes(bundle.save().unwrap()).unwrap();
        assert_eq!(parsed.signature, "UnityWeb");
        assert!(matches!(
            parsed.format,
            BundleFormat::FileSystem {
                header_byte: Some(0x7f),
                ..
            }
        ));
        assert_eq!(parsed.extract("CAB-v6").unwrap(), vec![0xaa; 64]);

        let mut aligned = UnityBundle::new_unityfs(6, "5.x.x", "2019.4.15f1");
        aligned.signature = "UnityRaw".to_owned();
        if let BundleFormat::FileSystem { header_byte, .. } = &mut aligned.format {
            *header_byte = Some(0);
        }
        aligned.entries.push(entry("CAB-aligned-v6", 4, 0xbb, 31));
        let parsed = UnityBundle::from_bytes(aligned.save().unwrap()).unwrap();
        assert!(matches!(
            parsed.format,
            BundleFormat::FileSystem {
                uses_block_alignment: true,
                ..
            }
        ));
        assert_eq!(parsed.extract("CAB-aligned-v6").unwrap(), vec![0xbb; 31]);
    }

    #[test]
    fn malformed_exact_block_size_and_limits_are_rejected() {
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED;
        bundle.blocks = vec![BlockInfo {
            uncompressed_size: 16,
            compressed_size: 0,
            flags: Compression::None as u16,
            offset: None,
        }];
        bundle.entries.push(entry("file", 4, 1, 16));
        let mut saved = bundle.save().unwrap();

        let mut reader = Reader::new(&saved, ByteOrder::Big);
        reader.read_cstring().unwrap();
        reader.read_u32().unwrap();
        reader.read_cstring().unwrap();
        reader.read_cstring().unwrap();
        reader.skip(8).unwrap();
        let compressed_info_size = reader.read_u32().unwrap() as usize;
        let _uncompressed_info_size = reader.read_u32().unwrap();
        let _flags = reader.read_u32().unwrap();
        reader.align16().unwrap();
        let info_start = reader.pos() as usize;
        assert!(compressed_info_size >= 30);
        let block_size_offset = info_start + 16 + 4;
        saved[block_size_offset..block_size_offset + 4].copy_from_slice(&17u32.to_be_bytes());
        assert!(UnityBundle::from_bytes(saved).is_err());

        let encoded = bundle.save().unwrap();
        let limits = Limits {
            max_input_size: encoded.len() - 1,
            ..Limits::conservative()
        };
        assert!(UnityBundle::from_bytes_with_limits(encoded, limits).is_err());
    }

    #[test]
    fn unity_archive_signature_remains_unsupported() {
        let archive = b"UnityArchive\0\0\0\0\x01player\0engine\0".to_vec();
        assert!(matches!(
            UnityBundle::from_bytes(archive),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn china_encrypted_bundles_require_the_key_and_strip_encryption_when_saved() {
        let cases = [
            (
                "2019.4.40f1",
                ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING,
                true,
                false,
            ),
            ("2022.3.1f1", ARCHIVE_ENCRYPTION_LEGACY_CHINA, true, false),
            ("2022.3.1f1", ARCHIVE_ENCRYPTION_CHINA, false, true),
        ];
        for (engine, encryption_flag, info_at_end, block_info_padding) in cases {
            let encrypted = synthetic_encrypted_bundle(
                engine,
                encryption_flag,
                info_at_end,
                block_info_padding,
            );
            let mut seekable = Cursor::new(encrypted.clone());
            assert!(matches!(
                parse_seekable_unityfs(
                    &mut seekable,
                    Limits::default(),
                    &CompressionCodecRegistry::default(),
                )
                .unwrap(),
                SeekableBundleParse::BufferedFallback
            ));

            let missing = UnityBundle::from_bytes(encrypted.clone()).unwrap_err();
            let Error::Unsupported(message) = missing else {
                panic!("expected a missing-key error, got {missing}");
            };
            assert!(message.contains("explicit 16-byte key"));
            assert!(message.contains("key signature vector="));

            let invalid = UnityBundle::from_bytes_with_key(encrypted.clone(), [0; 16]).unwrap_err();
            let Error::Parse(message) = invalid else {
                panic!("expected an invalid-key error, got {invalid}");
            };
            assert!(message.contains("invalid Unity China AssetBundle key"));

            let parsed = UnityBundle::from_bytes_with_key(encrypted, TEST_CHINA_KEY).unwrap();
            assert_eq!(parsed.archive_flags & encryption_flag, encryption_flag);
            assert!(
                parsed
                    .blocks
                    .iter()
                    .all(|block| block.flags & BLOCK_ENCRYPTED != 0)
            );
            assert_eq!(
                parsed.extract("CAB-encrypted").unwrap(),
                (0..333usize)
                    .map(|index| (index.wrapping_mul(29) & 0xff) as u8)
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                parsed.extract("CAB-encrypted.resS").unwrap(),
                (0..367usize)
                    .map(|index| ((index / 7).wrapping_mul(11) & 0xff) as u8)
                    .collect::<Vec<_>>()
            );

            let saved = parsed.save().unwrap();
            let reparsed = UnityBundle::from_bytes(saved).unwrap();
            let encryption_mask = if uses_old_archive_flags(engine) {
                ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
            } else {
                ARCHIVE_ENCRYPTION_LEGACY_CHINA | ARCHIVE_ENCRYPTION_CHINA
            };
            assert_eq!(reparsed.archive_flags & encryption_mask, 0);
            assert_eq!(
                reparsed.archive_flags & ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING != 0,
                block_info_padding
            );
            assert!(
                reparsed
                    .blocks
                    .iter()
                    .all(|block| block.flags & BLOCK_ENCRYPTED == 0)
            );
            assert_eq!(
                reparsed.extract("CAB-encrypted").unwrap(),
                parsed.extract("CAB-encrypted").unwrap()
            );
            assert_eq!(
                reparsed.extract("CAB-encrypted.resS").unwrap(),
                parsed.extract("CAB-encrypted.resS").unwrap()
            );
        }
    }
}
