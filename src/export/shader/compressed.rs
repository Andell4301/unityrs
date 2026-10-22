//! Per-platform compressed shader program extraction.

use super::{
    Compression, Error, Limits, Result, ShaderCompilerPlatform, ShaderProgram, UnityVersion, Value,
    decompress_block, nested_numeric_entry, numeric_sequence, parse_shader_program_with_parameters,
    required_field, reserve_vec, sequence_len, shader_parameter_blob_indices, value_bytes,
};

/// Parses the per-platform LZ4 program blobs used by Unity 5.5+.
pub fn extract_compressed_programs(
    shader: &Value,
    unity_version: &UnityVersion,
    limits: &Limits,
) -> Result<(Vec<ShaderCompilerPlatform>, Vec<ShaderProgram>)> {
    let parameter_blob_indices = shader_parameter_blob_indices(shader, unity_version, limits)?;
    let raw_platforms = numeric_sequence(
        required_field(shader, "platforms")?,
        "shader platforms",
        limits,
    )?;
    let mut platforms = reserve_vec(raw_platforms.len(), "shader platforms")?;
    for platform in raw_platforms {
        platforms.push(ShaderCompilerPlatform(platform));
    }
    let compressed_lengths = required_field(shader, "compressedLengths")?;
    let decompressed_lengths = required_field(shader, "decompressedLengths")?;
    let offsets = required_field(shader, "offsets")?;
    let compressed_blob = value_bytes(
        required_field(shader, "compressedBlob")?,
        "compressedBlob",
        limits.max_input_size,
    )?;

    let compressed_count = sequence_len(
        compressed_lengths,
        "compressedLengths",
        limits.max_collection_len,
    )?;
    let decompressed_count = sequence_len(
        decompressed_lengths,
        "decompressedLengths",
        limits.max_collection_len,
    )?;
    let offset_count = sequence_len(offsets, "offsets", limits.max_collection_len)?;
    let available = platforms
        .len()
        .min(compressed_count)
        .min(decompressed_count);
    if offset_count < available {
        return Err(Error::parse(format!(
            "offset count {offset_count} is shorter than the {available} available shader platforms"
        )));
    }
    let mut programs = reserve_vec(available, "platform shader programs")?;
    let mut total_decompressed = 0usize;
    for index in 0..available {
        let compressed_size = nested_numeric_entry(
            compressed_lengths,
            index,
            "compressed shader length",
            limits.max_collection_len,
        )?;
        let decompressed_size = nested_numeric_entry(
            decompressed_lengths,
            index,
            "decompressed shader length",
            limits.max_collection_len,
        )?;
        let offset = nested_numeric_entry(
            offsets,
            index,
            "compressed shader offset",
            limits.max_collection_len,
        )?;
        let end = offset
            .checked_add(compressed_size)
            .ok_or(Error::Overflow("compressed shader range"))?;
        let compressed = compressed_blob.get(offset..end).ok_or_else(|| {
            Error::parse(format!(
                "compressed shader range {offset}..{end} exceeds blob size {}",
                compressed_blob.len()
            ))
        })?;
        total_decompressed = total_decompressed
            .checked_add(decompressed_size)
            .ok_or(Error::Overflow("total decompressed shader size"))?;
        if total_decompressed > limits.max_decompressed_size {
            return Err(Error::limit(
                "total decompressed shader size",
                total_decompressed,
                limits.max_decompressed_size,
            ));
        }
        let decompressed = decompress_block(
            compressed,
            decompressed_size,
            Compression::Lz4,
            limits.max_decompressed_size,
        )?;
        programs.push(parse_shader_program_with_parameters(
            &decompressed,
            unity_version,
            &parameter_blob_indices,
            limits,
        )?);
    }
    Ok((platforms, programs))
}
