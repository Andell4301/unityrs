//! Buffered UnityFS header, directory, and block parsing.

use super::{
    ARCHIVE_BLOCKS_INFO_AT_END, ARCHIVE_COMPRESSION_MASK,
    ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING, Arc, ArchiveStorageDecryptor,
    ArchiveStorageHeader, AssetBundleKey, BLOCK_ENCRYPTED, BlockInfo, BundleEntry, BundleFormat,
    ByteOrder, Compression, CompressionCodecRegistry, Cow, Error, Limits, Reader, Result,
    UnityBundle, archive_is_encrypted, block_data_extent, block_data_start, block_info_record_size,
    check_limit, decode_preserved_text, decompress_block_with_codecs,
    decompress_block_with_codecs_into, engine_requires_version_six_alignment,
    ensure_bundle_codec_available, missing_key_error, parse_legacy, read_block_offset,
    read_nonnegative_i64, reserve_exact, uses_old_archive_flags,
};

pub(super) fn parse_bundle(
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
        header_changed: false,
        original_signature_bytes: None,
        original_unity_version_bytes: None,
        original_unity_revision_bytes: None,
    })
}
