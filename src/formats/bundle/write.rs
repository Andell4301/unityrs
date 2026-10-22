//! UnityFS archive serialization.

use super::{
    ARCHIVE_BLOCKS_INFO_AT_END, ARCHIVE_COMPRESSION_MASK,
    ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING, ByteOrder, CompressionCodecRegistry, Error,
    Limits, Result, UnityBundle, Writer, block_info_record_size, check_limit, collect_entry_data,
    compress_block_with_codecs, compress_output_blocks, padding_for, reserve_exact,
    strip_archive_encryption_flags, uses_old_archive_flags, usize_to_i32, usize_to_i64,
    usize_to_u32, validate_file_system_signature, writer_with_capacity,
};

pub(super) fn write_file_system(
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
