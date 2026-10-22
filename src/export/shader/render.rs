//! ShaderLab properties, passes, tags, and subprogram rendering.

use super::{
    Error, Limits, PassType, Result, SerializedPropertyType, ShaderCompilerPlatform,
    ShaderGpuProgramType, ShaderProgram, ShaderText, Value, checked_slice, format_general,
    format_python_float, gpu_program_usable, map_entries, optional_field, optional_i64,
    optional_text, platform_name, render_shader_state, required_array, required_field,
    required_i32, required_i64, required_text, required_usize, reserve_vec, texture_dimension_name,
    value_array, value_text,
};

/// Renders the ShaderLab form used by Unity 5.5+.
pub fn render_parsed_shader(
    parsed_form: &Value,
    platforms: &[ShaderCompilerPlatform],
    programs: &[ShaderProgram],
    limits: &Limits,
) -> Result<String> {
    let mut output = ShaderText::new(limits.max_decompressed_size);
    render_parsed_shader_into(parsed_form, platforms, programs, limits, &mut output)?;
    Ok(output.finish())
}

pub(super) fn render_parsed_shader_into(
    parsed_form: &Value,
    platforms: &[ShaderCompilerPlatform],
    programs: &[ShaderProgram],
    limits: &Limits,
    output: &mut ShaderText,
) -> Result<()> {
    checked_slice(platforms, "shader platforms", limits.max_collection_len)?;
    checked_slice(
        programs,
        "shader platform programs",
        limits.max_collection_len,
    )?;
    output.push("Shader \"")?;
    output.push_cow(required_text(parsed_form, "m_Name")?)?;
    output.push("\" {\n")?;
    render_properties(required_field(parsed_form, "m_PropInfo")?, limits, output)?;

    let sub_shaders = required_array(parsed_form, "m_SubShaders", limits)?;
    for sub_shader in sub_shaders {
        render_sub_shader(sub_shader, platforms, programs, limits, output)?;
    }
    if let Some(fallback) = optional_text(parsed_form, "m_FallbackName")?
        && !fallback.is_empty()
    {
        output.push("Fall back \"")?;
        output.push_cow(fallback)?;
        output.push("\"\n")?;
    }
    if let Some(custom_editor) = optional_text(parsed_form, "m_CustomEditorName")?
        && !custom_editor.is_empty()
    {
        output.push("CustomEditor \"")?;
        output.push_cow(custom_editor)?;
        output.push("\"\n")?;
    }
    output.push("}")
}

fn render_properties(properties: &Value, limits: &Limits, output: &mut ShaderText) -> Result<()> {
    output.push("Properties {\n\n")?;
    let values = required_array(properties, "m_Props", limits)?;
    for property in values {
        render_property(property, limits, output)?;
        output.push("\n")?;
    }
    output.push("}\n")
}

pub(super) fn render_property(
    property: &Value,
    limits: &Limits,
    output: &mut ShaderText,
) -> Result<()> {
    if let Some(attributes) = optional_field(property, "m_Attributes") {
        for attribute in value_array(attributes, "m_Attributes", limits)? {
            output.push("[")?;
            output.push_cow(value_text(attribute, "shader property attribute")?)?;
            output.push("] ")?;
        }
    }
    output.push_cow(required_text(property, "m_Name")?)?;
    output.push(" (\"")?;
    output.push_cow(required_text(property, "m_Description")?)?;
    output.push("\", ")?;

    let property_type = required_i32(property, "m_Type")?;
    match property_type {
        value if value == SerializedPropertyType::K_COLOR.value() => output.push("Color")?,
        value if value == SerializedPropertyType::K_VECTOR.value() => output.push("Vector")?,
        value if value == SerializedPropertyType::K_FLOAT.value() => output.push("Float")?,
        value if value == SerializedPropertyType::K_RANGE.value() => {
            output.push("Range(")?;
            output.push_owned(format_general(required_property_default(property, 1)?))?;
            output.push(", ")?;
            output.push_owned(format_general(required_property_default(property, 2)?))?;
            output.push(")")?;
        }
        value if value == SerializedPropertyType::K_TEXTURE.value() => {
            let texture = required_field(property, "m_DefTexture")?;
            let dimension = required_i32(texture, "m_TexDim")?;
            output.push(texture_dimension_name(dimension).ok_or_else(|| {
                Error::unsupported(format!("shader texture dimension {dimension}"))
            })?)?;
        }
        other => {
            return Err(Error::unsupported(format!(
                "serialized shader property type {other}"
            )));
        }
    }
    output.push(") = ")?;

    if property_type == SerializedPropertyType::K_COLOR.value()
        || property_type == SerializedPropertyType::K_VECTOR.value()
    {
        output.push("(")?;
        for index in 0..4 {
            if index != 0 {
                output.push(",")?;
            }
            output.push_owned(format_general(required_property_default(property, index)?))?;
        }
        output.push(")")?;
    } else if property_type == SerializedPropertyType::K_FLOAT.value()
        || property_type == SerializedPropertyType::K_RANGE.value()
    {
        output.push_owned(format_python_float(required_property_default(property, 0)?))?;
    } else {
        let texture = required_field(property, "m_DefTexture")?;
        output.push("\"")?;
        output.push_cow(required_text(texture, "m_DefaultName")?)?;
        output.push("\" { }")?;
    }
    output.push("\n")
}

fn required_property_default(property: &Value, index: usize) -> Result<f64> {
    let serialized_name = format!("m_DefValue[{index}]");
    let generated_name = format!("m_DefValue_{index}_");
    let value = optional_field(property, &serialized_name)
        .or_else(|| optional_field(property, &generated_name))
        .ok_or_else(|| {
            Error::parse(format!(
                "shader property is missing default value component {index}"
            ))
        })?;
    value.as_f64().ok_or_else(|| {
        Error::parse(format!(
            "shader property default value component {index} is not numeric"
        ))
    })
}

fn render_sub_shader(
    sub_shader: &Value,
    platforms: &[ShaderCompilerPlatform],
    programs: &[ShaderProgram],
    limits: &Limits,
    output: &mut ShaderText,
) -> Result<()> {
    output.push("SubShader {\n")?;
    let lod = required_i64(sub_shader, "m_LOD")?;
    if lod != 0 {
        output.push_owned(format!(" LOD {lod}\n"))?;
    }
    render_tag_map(required_field(sub_shader, "m_Tags")?, 1, limits, output)?;
    let passes = required_array(sub_shader, "m_Passes", limits)?;
    for pass in passes {
        render_pass(pass, platforms, programs, limits, output)?;
    }
    output.push("}\n")
}

fn render_pass(
    pass: &Value,
    platforms: &[ShaderCompilerPlatform],
    programs: &[ShaderProgram],
    limits: &Limits,
    output: &mut ShaderText,
) -> Result<()> {
    let pass_type = required_i32(pass, "m_Type")?;
    if pass_type == PassType::K_PASS_TYPE_NORMAL.value() {
        output.push(" Pass ")?;
    } else if pass_type == PassType::K_PASS_TYPE_USE.value() {
        output.push(" UsePass ")?;
    } else if pass_type == PassType::K_PASS_TYPE_GRAB.value() {
        output.push(" GrabPass ")?;
    } else {
        return Err(Error::unsupported(format!("shader pass type {pass_type}")));
    }

    if pass_type == PassType::K_PASS_TYPE_USE.value() {
        output.push("\"")?;
        output.push_cow(required_text(pass, "m_UseName")?)?;
        return output.push("\"\n");
    }

    output.push("{\n")?;
    if pass_type == PassType::K_PASS_TYPE_GRAB.value() {
        if let Some(texture_name) = optional_text(pass, "m_TextureName")?
            && !texture_name.is_empty()
        {
            output.push(" \"")?;
            output.push_cow(texture_name)?;
            output.push("\"\n")?;
        }
    } else {
        render_shader_state(required_field(pass, "m_State")?, limits, output)?;
        for (field, stage) in [
            ("progVertex", "vp"),
            ("progFragment", "fp"),
            ("progGeometry", "gp"),
            ("progHull", "hp"),
            ("progDomain", "dp"),
        ] {
            if let Some(program) = optional_field(pass, field) {
                let subprograms = optional_field(program, "m_SubPrograms")
                    .map(|value| value_array(value, "m_SubPrograms", limits))
                    .transpose()?
                    .unwrap_or_default();
                if !subprograms.is_empty() {
                    output.push_owned(format!("Program \"{stage}\" {{\n"))?;
                    render_serialized_subprograms(
                        subprograms,
                        platforms,
                        programs,
                        limits,
                        output,
                    )?;
                    output.push("}\n")?;
                }
            }
        }
    }
    output.push("}\n")
}
pub(super) fn render_tag_map(
    tag_map: &Value,
    indent: usize,
    limits: &Limits,
    output: &mut ShaderText,
) -> Result<()> {
    let Some(tags_value) = optional_field(tag_map, "tags") else {
        return Ok(());
    };
    let tags = map_entries(tags_value, "shader tags", limits)?;
    if tags.is_empty() {
        return Ok(());
    }
    for _ in 0..indent {
        output.push(" ")?;
    }
    output.push("Tags { ")?;
    for (key, value) in tags {
        output.push("\"")?;
        output.push_cow(value_text(key, "shader tag key")?)?;
        output.push("\" = \"")?;
        output.push_cow(value_text(value, "shader tag value")?)?;
        output.push("\" ")?;
    }
    output.push("}\n")
}

#[derive(Debug, Clone, Copy)]
struct SerializedSubProgramRef {
    blob_index: usize,
    program_type: i32,
    hardware_tier: i64,
}

fn render_serialized_subprograms(
    serialized: &[Value],
    platforms: &[ShaderCompilerPlatform],
    programs: &[ShaderProgram],
    limits: &Limits,
    output: &mut ShaderText,
) -> Result<()> {
    if serialized.len() > limits.max_collection_len {
        return Err(Error::limit(
            "serialized shader subprogram",
            serialized.len(),
            limits.max_collection_len,
        ));
    }
    let mut values = reserve_vec(serialized.len(), "serialized shader subprograms")?;
    for value in serialized {
        values.push(SerializedSubProgramRef {
            blob_index: required_usize(value, "m_BlobIndex")?,
            program_type: required_i32(value, "m_GpuProgramType")?,
            hardware_tier: optional_i64(value, "m_ShaderHardwareTier")?.unwrap_or(0),
        });
    }
    values.sort_by_key(|value| (value.blob_index, value.program_type));

    let mut blob_start = 0usize;
    while blob_start < values.len() {
        let blob_index = values
            .get(blob_start)
            .ok_or_else(|| Error::parse("invalid serialized subprogram blob group"))?
            .blob_index;
        let mut blob_end = blob_start.saturating_add(1);
        while values
            .get(blob_end)
            .is_some_and(|value| value.blob_index == blob_index)
        {
            blob_end += 1;
        }

        let mut type_start = blob_start;
        while type_start < blob_end {
            let program_type = values
                .get(type_start)
                .ok_or_else(|| Error::parse("invalid serialized subprogram type group"))?
                .program_type;
            let mut type_end = type_start.saturating_add(1);
            while type_end < blob_end
                && values
                    .get(type_end)
                    .is_some_and(|value| value.program_type == program_type)
            {
                type_end += 1;
            }
            let group = values
                .get(type_start..type_end)
                .ok_or_else(|| Error::parse("invalid serialized subprogram group"))?;
            let is_tier = group.len() > 1;

            for (platform_index, platform) in platforms.iter().copied().enumerate() {
                let Some(program) = programs.get(platform_index) else {
                    break;
                };
                if gpu_program_usable(platform, ShaderGpuProgramType(program_type))? {
                    for subprogram in group {
                        output.push("SubProgram \"")?;
                        output.push(platform_name(platform))?;
                        output.push(" ")?;
                        if is_tier {
                            output
                                .push_owned(format!("hw_tier{:02} ", subprogram.hardware_tier))?;
                        }
                        output.push("\" {\n")?;
                        program
                            .sub_program(subprogram.blob_index)?
                            .render_into(output, limits)?;
                        output.push("\n}\n")?;
                    }
                    break;
                }
            }
            type_start = type_end;
        }
        blob_start = blob_end;
    }
    Ok(())
}
