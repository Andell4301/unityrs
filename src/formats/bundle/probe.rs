//! Directory discovery without expanding bundle payloads.

use super::{
    ARCHIVE_BLOCKS_INFO_AT_END, ARCHIVE_COMPRESSION_MASK,
    ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING, ArchiveStorageDecryptor, ArchiveStorageHeader,
    AssetBundleKey, BLOCK_ENCRYPTED, BufReader, ByteOrder, Compression, CompressionCodecRegistry,
    Cow, Error, Limits, Read, Reader, Result, Seek, SeekFrom, align_offset, archive_is_encrypted,
    block_data_extent, block_info_record_size, check_limit, decode_preserved_text,
    decompress_block_with_codecs, engine_requires_version_six_alignment,
    ensure_bundle_codec_available, missing_key_error, read_block_offset, read_nonnegative_i64,
    read_seek_bytes, read_seek_cstring, read_seek_i64, read_seek_u32, reserve_exact, seek_align,
    uses_old_archive_flags,
};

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
