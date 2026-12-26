//! Built-in Unity bundle block compression and decompression.

use super::{
    Compression, Error, Result, compress_unity_lzma, decompress_unity_lzma_slice_into_named,
    extend_bytes, try_copy_bytes, try_zeroed_bytes,
};

pub fn decompress_block(
    data: &[u8],
    expected_size: usize,
    compression: Compression,
    max_output_size: usize,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    decompress_block_into(
        data,
        expected_size,
        compression,
        max_output_size,
        &mut output,
    )?;
    Ok(output)
}

/// Appends a decompressed block to `output`.
///
/// On error, `output` is truncated back to its original length. Writing in
/// place avoids a temporary block-sized buffer while assembling a bundle.
pub(crate) fn decompress_block_into(
    data: &[u8],
    expected_size: usize,
    compression: Compression,
    max_output_size: usize,
    output: &mut Vec<u8>,
) -> Result<()> {
    if expected_size > max_output_size {
        return Err(Error::limit(
            "decompressed block size",
            expected_size,
            max_output_size,
        ));
    }
    let original_len = output.len();
    let final_len = original_len
        .checked_add(expected_size)
        .ok_or(Error::Overflow("decompressed block output size"))?;

    let result = (|| match compression {
        Compression::None => {
            if data.len() != expected_size {
                return Err(Error::parse(format!(
                    "uncompressed block has {} bytes; expected {expected_size}",
                    data.len()
                )));
            }
            extend_bytes(output, data, "uncompressed block output")
        }
        Compression::Lz4 | Compression::Lz4Hc => {
            output
                .try_reserve_exact(expected_size)
                .map_err(|_| Error::Allocation {
                    kind: "LZ4 output",
                    requested: final_len,
                })?;
            output.resize(final_len, 0);
            let destination = output
                .get_mut(original_len..final_len)
                .ok_or(Error::Overflow("LZ4 output range"))?;
            let written = lz4_flex::block::decompress_into(data, destination)
                .map_err(|error| Error::parse(format!("LZ4 decompression failed: {error}")))?;
            if written != expected_size {
                return Err(Error::parse(format!(
                    "LZ4 output has {written} bytes; expected {expected_size}"
                )));
            }
            Ok(())
        }
        Compression::Lzma => decompress_unity_lzma_slice_into_named(
            data,
            expected_size,
            max_output_size,
            "decompressed block size",
            "decompressed block",
            output,
        ),
        Compression::Lzham => Err(Error::unsupported(
            "LZHAM-compressed blocks are not supported; Unity removed the codec",
        )),
    })();

    if let Err(error) = result {
        output.truncate(original_len);
        return Err(error);
    }
    if output.len() != final_len {
        output.truncate(original_len);
        return Err(Error::parse(format!(
            "decompressed block has {} bytes; expected {expected_size}",
            output.len().saturating_sub(original_len)
        )));
    }
    Ok(())
}

pub fn compress_block(data: &[u8], compression: Compression) -> Result<Vec<u8>> {
    match compression {
        Compression::None => try_copy_bytes(data, "uncompressed block"),
        Compression::Lzma => compress_unity_lzma(data, false),
        Compression::Lz4Hc => {
            // Unity stores the raw block length separately. Match UnityPy's
            // level 9, leaving the regular LZ4 preset on the fast encoder.
            let capacity = lz4::block::compress_bound(data.len())?;
            let mut output = try_zeroed_bytes(capacity, "LZ4HC compressed output")?;
            let mode = lz4::block::CompressionMode::HIGHCOMPRESSION(9);
            let written = lz4::block::compress_to_buffer(data, Some(mode), false, &mut output)?;
            output.truncate(written);
            Ok(output)
        }
        Compression::Lz4 => {
            let maximum_size = data
                .len()
                .checked_mul(110)
                .and_then(|size| size.checked_div(100))
                .and_then(|size| size.checked_add(20))
                .ok_or(Error::Overflow("LZ4 maximum output size"))?;
            let mut output = try_zeroed_bytes(maximum_size, "LZ4 compressed output")?;
            let written = lz4_flex::block::compress_into(data, &mut output)
                .map_err(|error| Error::parse(format!("LZ4 compression failed: {error}")))?;
            output.truncate(written);
            Ok(output)
        }
        Compression::Lzham => Err(Error::unsupported(
            "LZHAM compression is not supported; Unity removed the codec",
        )),
    }
}
