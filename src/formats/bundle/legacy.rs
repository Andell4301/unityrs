//! Legacy UnityWeb and UnityRaw parsing and writing.

use super::{
    Arc, BundleEntry, BundleFormat, ByteOrder, Compression, CompressionCodecRegistry, Error,
    LegacyHeader, LegacyLevel, Limits, Reader, Result, UnityBundle, Writer, align_value,
    check_limit, collect_entry_layout, compress_legacy_lzma, decompress_block, reserve_exact,
    usize_to_i32, usize_to_u32, writer_with_capacity,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn parse_legacy(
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
        header_changed: false,
        original_signature_bytes: None,
        original_unity_version_bytes: None,
        original_unity_revision_bytes: None,
    })
}
pub(super) fn write_legacy(
    bundle: &UnityBundle,
    legacy: &LegacyHeader,
    limits: Limits,
) -> Result<Vec<u8>> {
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
