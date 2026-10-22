//! Legacy and modern shader export entry points.

use super::{
    Compression, Cow, Error, Limits, Result, SHADER_EXPORT_HEADER, ShaderText, UnityVersion, Value,
    decompress_block, extract_compressed_programs, optional_field, parse_shader_program,
    render_parsed_shader_into, required_field, required_usize, value_byte_len, value_bytes,
};

/// Exports a Shader decoded by the dynamic TypeTree codec.
pub fn export_shader(
    shader: &Value,
    unity_version: &UnityVersion,
    limits: &Limits,
) -> Result<String> {
    let mut output = ShaderText::new(limits.max_decompressed_size);
    output.push(SHADER_EXPORT_HEADER)?;

    if let Some(sub_program_blob) = optional_field(shader, "m_SubProgramBlob") {
        let compressed = value_bytes(sub_program_blob, "m_SubProgramBlob", limits.max_input_size)?;
        if !compressed.is_empty() {
            let decompressed_size = required_usize(shader, "decompressedSize")?;
            let decompressed = decompress_block(
                &compressed,
                decompressed_size,
                Compression::Lz4,
                limits.max_decompressed_size,
            )?;
            let program = parse_shader_program(&decompressed, unity_version, limits)?;
            let script = shader_script(shader, limits)?;
            output.push_owned(program.patch_legacy_script(&script, limits)?)?;
            return Ok(output.finish());
        }
    }

    if let Some(compressed_blob) = optional_field(shader, "compressedBlob")
        && value_byte_len(compressed_blob, "compressedBlob", limits.max_input_size)? != 0
    {
        let (platforms, programs) = extract_compressed_programs(shader, unity_version, limits)?;
        let parsed_form = required_field(shader, "m_ParsedForm")?;
        render_parsed_shader_into(parsed_form, &platforms, &programs, limits, &mut output)?;
        return Ok(output.finish());
    }

    output.push_owned(shader_script(shader, limits)?.into_owned())?;
    Ok(output.finish())
}

fn shader_script<'a>(shader: &'a Value, limits: &Limits) -> Result<Cow<'a, str>> {
    let value = required_field(shader, "m_Script")?;
    match value {
        Value::String(value) => {
            if value.len() > limits.max_input_size {
                return Err(Error::limit(
                    "shader script",
                    value.len(),
                    limits.max_input_size,
                ));
            }
            Ok(value.to_string_lossy())
        }
        Value::Bytes(value) => {
            if value.len() > limits.max_input_size {
                return Err(Error::limit(
                    "shader script",
                    value.len(),
                    limits.max_input_size,
                ));
            }
            Ok(String::from_utf8_lossy(value))
        }
        Value::Array(_) => {
            let bytes = value_bytes(value, "shader script", limits.max_input_size)?;
            Ok(Cow::Owned(
                String::from_utf8_lossy(bytes.as_ref()).into_owned(),
            ))
        }
        _ => Err(Error::parse("m_Script is not a string or byte array")),
    }
}
