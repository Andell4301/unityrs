//! Block offsets, packing chunks, and entry data layout.

use super::{
    Arc, BLOCK_ENCRYPTED, BlockInfo, Compression, CompressionCodecRegistry, Cow, Error, Limits,
    Range, Reader, Result, UnityBundle, align_value, check_limit, compress_block_with_codecs,
    compression_chunk_size_with_codecs, reserve_exact, usize_to_u32,
};

pub(super) fn block_info_record_size(bundle_version: u32) -> usize {
    if bundle_version >= 9 { 18 } else { 10 }
}

pub(super) fn read_block_offset(
    reader: &mut Reader<'_>,
    bundle_version: u32,
) -> Result<Option<u64>> {
    if bundle_version >= 9 {
        Ok(Some(reader.read_u64()?))
    } else {
        Ok(None)
    }
}

pub(super) fn block_data_extent(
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

pub(super) fn block_data_start(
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
pub(super) struct CompressedOutputBlock<'a> {
    pub(super) uncompressed_size: u32,
    pub(super) flags: u16,
    pub(super) compressed: Cow<'a, [u8]>,
    pub(super) offset: usize,
    pub(super) stored_size: usize,
}

pub(super) fn compress_output_blocks<'a>(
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

pub(super) fn collect_entry_layout(
    bundle: &UnityBundle,
    limits: Limits,
) -> Result<(Vec<usize>, usize)> {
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

pub(super) fn collect_entry_data(
    bundle: &UnityBundle,
    limits: Limits,
) -> Result<(Cow<'_, [u8]>, Vec<usize>)> {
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
