//! Checked FSB5 headers, metadata chunks, and stream ranges.

use super::*;

#[cfg(feature = "audio-fsb5")]
pub(super) fn parse_fsb5_layout(data: &[u8], limits: Limits) -> Result<Fsb5Layout> {
    let version = read_fsb_u32(data, 4, "FSB5 version")?;
    let base_header_size = match version {
        0 => 64usize,
        1 => 60usize,
        _ => {
            return Err(Error::parse(format!(
                "unsupported FSB5 header version {version}"
            )));
        }
    };
    let stream_count = read_fsb_u32(data, 8, "FSB5 stream count")? as usize;
    if stream_count == 0 {
        return Err(Error::parse("FSB5 bank contains no streams"));
    }
    if stream_count > limits.max_collection_len {
        return Err(Error::limit(
            "FSB5 stream count",
            stream_count,
            limits.max_collection_len,
        ));
    }
    let stream_headers_size = read_fsb_u32(data, 12, "FSB5 stream headers size")? as usize;
    let name_table_size = read_fsb_u32(data, 16, "FSB5 name table size")? as usize;
    let total_stream_size = read_fsb_u32(data, 20, "FSB5 stream data size")? as usize;
    if total_stream_size == 0 {
        return Err(Error::parse("FSB5 bank contains no stream data"));
    }
    let flags = if version == 1 {
        read_fsb_u32(data, 32, "FSB5 encoding flags")?
    } else {
        0
    };

    let stream_headers_end = base_header_size
        .checked_add(stream_headers_size)
        .ok_or(Error::Overflow("FSB5 stream headers end"))?;
    let data_start = stream_headers_end
        .checked_add(name_table_size)
        .ok_or(Error::Overflow("FSB5 stream data start"))?;
    let data_end = data_start
        .checked_add(total_stream_size)
        .ok_or(Error::Overflow("FSB5 stream data end"))?;
    if data_end > data.len() {
        return Err(Error::NotEnoughData {
            offset: data_start as u64,
            need: total_stream_size,
            have: data.len().saturating_sub(data_start),
        });
    }

    let mut cursor = base_header_size;
    let mut stream_offsets = Vec::new();
    stream_offsets
        .try_reserve_exact(stream_count)
        .map_err(|_| Error::Allocation {
            kind: "FSB5 stream offsets",
            requested: stream_count,
        })?;
    for _ in 0..stream_count {
        let header = read_fsb_u64(data, cursor, "FSB5 stream header")?;
        cursor = cursor
            .checked_add(8)
            .ok_or(Error::Overflow("FSB5 stream header cursor"))?;
        let offset_units = (header >> 7) & 0x07ff_ffff;
        let offset = usize::try_from(offset_units)
            .map_err(|_| Error::Overflow("FSB5 stream offset"))?
            .checked_mul(32)
            .ok_or(Error::Overflow("FSB5 stream offset"))?;
        stream_offsets.push(offset);

        if header & 1 != 0 {
            loop {
                let chunk = read_fsb_u32(data, cursor, "FSB5 stream metadata chunk")?;
                cursor = cursor
                    .checked_add(4)
                    .ok_or(Error::Overflow("FSB5 metadata cursor"))?;
                let chunk_size = ((chunk >> 1) & 0x00ff_ffff) as usize;
                cursor = cursor
                    .checked_add(chunk_size)
                    .ok_or(Error::Overflow("FSB5 metadata chunk end"))?;
                if cursor > stream_headers_end {
                    return Err(Error::parse(
                        "FSB5 metadata chunk exceeds the stream-header table",
                    ));
                }
                if chunk & 1 == 0 {
                    break;
                }
            }
        }
    }
    if cursor > stream_headers_end {
        return Err(Error::parse(
            "FSB5 stream headers exceed their declared table size",
        ));
    }

    let mut stream_ranges = Vec::new();
    stream_ranges
        .try_reserve_exact(stream_count)
        .map_err(|_| Error::Allocation {
            kind: "FSB5 stream ranges",
            requested: stream_count,
        })?;
    for index in 0..stream_count {
        let start_offset = *stream_offsets
            .get(index)
            .ok_or_else(|| Error::parse("FSB5 stream offset disappeared"))?;
        let end_offset = stream_offsets
            .get(index.saturating_add(1))
            .copied()
            .unwrap_or(total_stream_size);
        if start_offset >= end_offset || end_offset > total_stream_size {
            return Err(Error::parse(format!(
                "invalid FSB5 stream {index} data range {start_offset}..{end_offset}"
            )));
        }
        let start = data_start
            .checked_add(start_offset)
            .ok_or(Error::Overflow("FSB5 stream start"))?;
        let end = data_start
            .checked_add(end_offset)
            .ok_or(Error::Overflow("FSB5 stream end"))?;
        stream_ranges.push(start..end);
    }
    Ok(Fsb5Layout {
        flags,
        stream_ranges,
    })
}

#[cfg(feature = "audio-fsb5")]
pub(super) fn read_fsb_u32(data: &[u8], offset: usize, context: &'static str) -> Result<u32> {
    let end = offset.checked_add(4).ok_or(Error::Overflow(context))?;
    let bytes = data.get(offset..end).ok_or(Error::NotEnoughData {
        offset: offset as u64,
        need: 4,
        have: data.len().saturating_sub(offset),
    })?;
    let array: [u8; 4] = bytes.try_into().map_err(|_| Error::parse(context))?;
    Ok(u32::from_le_bytes(array))
}

#[cfg(feature = "audio-fsb5")]
fn read_fsb_u64(data: &[u8], offset: usize, context: &'static str) -> Result<u64> {
    let end = offset.checked_add(8).ok_or(Error::Overflow(context))?;
    let bytes = data.get(offset..end).ok_or(Error::NotEnoughData {
        offset: offset as u64,
        need: 8,
        have: data.len().saturating_sub(offset),
    })?;
    let array: [u8; 8] = bytes.try_into().map_err(|_| Error::parse(context))?;
    Ok(u64::from_le_bytes(array))
}
