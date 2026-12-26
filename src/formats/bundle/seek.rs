//! Streaming UnityFS parsing from a seekable source.

use super::{
    ARCHIVE_BLOCKS_INFO_AT_END, ARCHIVE_COMPRESSION_MASK,
    ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING, Arc, BLOCK_ENCRYPTED, BlockInfo, BufReader,
    BundleEntry, BundleFormat, ByteOrder, Compression, CompressionCodecRegistry, Cow, Error,
    Limits, Read, Reader, Result, Seek, SeekFrom, UnityBundle, align_offset, archive_is_encrypted,
    block_data_extent, block_data_start, block_info_record_size, check_limit,
    decode_preserved_text, decompress_block_with_codecs, decompress_block_with_codecs_into,
    decompress_unity_lzma_reader_into, engine_requires_version_six_alignment,
    ensure_bundle_codec_available, read_block_offset, read_nonnegative_i64, read_seek_bytes,
    read_seek_cstring, read_seek_i64, read_seek_u32, reserve_exact, seek_align,
    uses_old_archive_flags,
};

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
            header_changed: false,
            original_signature_bytes,
            original_unity_version_bytes: original_version_player_bytes,
            original_unity_revision_bytes: original_version_engine_bytes,
        },
        physical_size,
    })
}
