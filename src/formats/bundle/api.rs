//! Public bundle loading, editing, and packing operations.

use super::{
    ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED, ARCHIVE_BLOCKS_INFO_AT_END, AssetBundleKey, BlockInfo,
    BundleEntry, BundleFormat, BundlePacker, BundlePackerFlags, Compression,
    CompressionCodecRegistry, DirectoryNode, Error, LegacyHeader, Limits, Result, UnityBundle,
    check_limit, copy_bytes, engine_requires_version_six_alignment, is_resource_name, parse_bundle,
    path_basename, preserved_text_bytes, reserve_exact, split_extension, strip_archive_prefix,
    validate_common_header, warn, write_file_system, write_legacy,
};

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
            header_changed: false,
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
            header_changed: false,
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
        self.header_changed = true;
        self.signature = signature.into();
        self.original_signature_bytes = None;
    }

    /// Sets the player version and drops any preserved raw bytes.
    pub fn set_version_player(&mut self, version: impl Into<String>) {
        self.header_changed = true;
        self.unity_version = version.into();
        self.original_unity_version_bytes = None;
    }

    /// Sets the engine version and drops any preserved raw bytes.
    pub fn set_version_engine(&mut self, version: impl Into<String>) {
        self.header_changed = true;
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
        self.header_changed = true;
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
        let bytes = self.resolve_stream_slice(raw_path, offset, size)?;
        copy_bytes(bytes, "bundle resource slice")
    }

    /// Borrows the checked byte range from the matching resource in this bundle.
    /// Uses the same filename and suffix fallbacks as [`Self::resolve_stream`].
    pub fn resolve_stream_slice(
        &self,
        raw_path: &str,
        offset: usize,
        size: usize,
    ) -> Result<&[u8]> {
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
        entry.data().get(offset..end).ok_or_else(|| {
            Error::stream(format!(
                "resource {:?} range {offset}..{end} exceeds {} bytes",
                entry.name,
                entry.len()
            ))
        })
    }

    /// Patches the target platform of each serialized-file entry, then saves
    /// with the original layout and compression flags.
    /// Use [`Self::save_with_platform_report`] to inspect individual outcomes.
    pub fn save_with_platform(mut self, platform: u32) -> Result<Vec<u8>> {
        for entry in &mut self.entries {
            if is_resource_name(&entry.name) {
                continue;
            }
            // Preserve this API's original per-file defaults. The report API
            // inherits the bundle limits and exposes any per-file errors.
            let parsed = match entry.parse_serialized(Limits::default()) {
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
