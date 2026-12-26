//! Unity LZMA properties, streaming, and encoding.

use super::{AppendingWriter, Cursor, Error, LimitedWriter, Read, Result};

pub fn decompress_unity_lzma(
    data: &[u8],
    expected_size: usize,
    max_output_size: usize,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    decompress_unity_lzma_slice_into_named(
        data,
        expected_size,
        max_output_size,
        "LZMA output size",
        "LZMA output",
        &mut output,
    )?;
    Ok(output)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn decompress_unity_lzma_slice_into_named(
    data: &[u8],
    expected_size: usize,
    max_output_size: usize,
    limit_kind: &'static str,
    output_kind: &'static str,
    output: &mut Vec<u8>,
) -> Result<()> {
    if expected_size > max_output_size {
        return Err(Error::limit(limit_kind, expected_size, max_output_size));
    }
    if data.len() < 5 {
        return Err(Error::parse(
            "LZMA stream is shorter than its five-byte properties",
        ));
    }

    let properties = data
        .get(..5)
        .and_then(|bytes| <&[u8; 5]>::try_from(bytes).ok())
        .ok_or_else(|| Error::parse("invalid LZMA properties"))?;
    let dictionary_size = u32::from_le_bytes(
        properties
            .get(1..5)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
            .ok_or_else(|| Error::parse("invalid LZMA dictionary size"))?,
    );
    check_lzma_dictionary_size(dictionary_size)?;

    let expected_size_u64 =
        u64::try_from(expected_size).map_err(|_| Error::Overflow("LZMA expected size"))?;
    let payload = if data.len() >= 13 {
        let possible_size = data
            .get(5..13)
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
            .ok_or_else(|| Error::parse("invalid LZMA size field"))?;
        if u64::from_le_bytes(possible_size) == expected_size_u64 {
            data.get(13..).ok_or(Error::Overflow("LZMA payload size"))?
        } else {
            data.get(5..).ok_or(Error::Overflow("LZMA payload size"))?
        }
    } else {
        data.get(5..).ok_or(Error::Overflow("LZMA payload size"))?
    };
    decode_unity_lzma_payload_into(
        payload,
        expected_size,
        expected_size_u64,
        properties[0],
        dictionary_size,
        output_kind,
        output,
    )
}

/// Appends one bounded Unity-framed LZMA stream read from `reader`.
///
/// The reader may contain later bundle blocks. At most `compressed_size`
/// bytes are exposed to the decoder, and callers can reposition after this
/// function if the decoder finishes before consuming its whole block.
pub(crate) fn decompress_unity_lzma_reader_into<R: Read>(
    reader: &mut R,
    compressed_size: usize,
    expected_size: usize,
    max_output_size: usize,
    output: &mut Vec<u8>,
) -> Result<()> {
    decompress_unity_lzma_reader_into_named(
        reader,
        compressed_size,
        expected_size,
        max_output_size,
        "decompressed block size",
        "decompressed block",
        output,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn decompress_unity_lzma_reader_into_named<R: Read>(
    reader: &mut R,
    compressed_size: usize,
    expected_size: usize,
    max_output_size: usize,
    limit_kind: &'static str,
    output_kind: &'static str,
    output: &mut Vec<u8>,
) -> Result<()> {
    if expected_size > max_output_size {
        return Err(Error::limit(limit_kind, expected_size, max_output_size));
    }
    if compressed_size < 5 {
        return Err(Error::parse(
            "LZMA stream is shorter than its five-byte properties",
        ));
    }

    let mut properties = [0u8; 5];
    reader.read_exact(&mut properties)?;
    let dictionary_size = u32::from_le_bytes(
        properties
            .get(1..5)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
            .ok_or_else(|| Error::parse("invalid LZMA dictionary size"))?,
    );
    check_lzma_dictionary_size(dictionary_size)?;

    let expected_size_u64 =
        u64::try_from(expected_size).map_err(|_| Error::Overflow("LZMA expected size"))?;
    let mut possible_size = [0u8; 8];
    let (payload_prefix, bytes_read_after_properties) = if compressed_size >= 13 {
        reader.read_exact(&mut possible_size)?;
        if u64::from_le_bytes(possible_size) == expected_size_u64 {
            (&[][..], 8usize)
        } else {
            (&possible_size[..], 8usize)
        }
    } else {
        (&[][..], 0usize)
    };
    let remaining = compressed_size
        .checked_sub(5)
        .and_then(|size| size.checked_sub(bytes_read_after_properties))
        .ok_or(Error::Overflow("LZMA payload size"))?;
    let payload = payload_prefix.chain(
        reader.take(u64::try_from(remaining).map_err(|_| Error::Overflow("LZMA payload size"))?),
    );
    decode_unity_lzma_payload_into(
        payload,
        expected_size,
        expected_size_u64,
        properties[0],
        dictionary_size,
        output_kind,
        output,
    )
}

pub(crate) fn check_lzma_dictionary_size(dictionary_size: u32) -> Result<()> {
    let dictionary_size_usize =
        usize::try_from(dictionary_size).map_err(|_| Error::Overflow("LZMA dictionary size"))?;
    // Small outputs can still declare an 8 MiB dictionary, so cap dictionary
    // memory separately from the output limit.
    let dictionary_limit = 64 * 1024 * 1024;
    if dictionary_size_usize > dictionary_limit {
        return Err(Error::limit(
            "LZMA dictionary size",
            dictionary_size_usize,
            dictionary_limit,
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_unity_lzma_payload_into<R: Read>(
    payload: R,
    expected_size: usize,
    expected_size_u64: u64,
    properties: u8,
    dictionary_size: u32,
    output_kind: &'static str,
    output: &mut Vec<u8>,
) -> Result<()> {
    let mut decoder = lzma_rust2::LzmaReader::new_with_props(
        payload,
        expected_size_u64,
        properties,
        dictionary_size,
        None,
    )
    .map_err(|error| Error::parse(format!("LZMA decompression failed: {error}")))?;

    let original_len = output.len();
    let final_len = original_len
        .checked_add(expected_size)
        .ok_or(Error::Overflow("decompressed block output size"))?;
    output
        .try_reserve_exact(expected_size)
        .map_err(|_| Error::Allocation {
            kind: "LZMA output",
            requested: final_len,
        })?;
    let mut writer = AppendingWriter::new(output, final_len);
    let result = std::io::copy(&mut decoder, &mut writer)
        .map_err(|error| Error::parse(format!("LZMA decompression failed: {error}")));
    if let Err(error) = result {
        writer.bytes.truncate(original_len);
        return Err(error);
    }
    if writer.bytes.len() != final_len {
        let actual = writer.bytes.len().saturating_sub(original_len);
        writer.bytes.truncate(original_len);
        return Err(Error::parse(format!(
            "{output_kind} has {actual} bytes; expected {expected_size}",
        )));
    }
    Ok(())
}

pub fn compress_unity_lzma(data: &[u8], include_size: bool) -> Result<Vec<u8>> {
    let mut framed = LimitedWriter::new(usize::MAX);
    lzma_rs::lzma_compress(&mut Cursor::new(data), &mut framed)?;
    let mut framed = framed.into_inner();
    if framed.len() < 13 {
        return Err(Error::parse("LZMA encoder produced an incomplete header"));
    }
    if include_size {
        let size = u64::try_from(data.len())
            .map_err(|_| Error::Overflow("LZMA uncompressed size"))?
            .to_le_bytes();
        framed
            .get_mut(5..13)
            .ok_or_else(|| Error::parse("LZMA encoder size field is missing"))?
            .copy_from_slice(&size);
        Ok(framed)
    } else {
        let mut unity = framed;
        drop(unity.drain(5..13));
        Ok(unity)
    }
}
