//! Modern player-stage references and parameter-blob indices.

use super::{
    Error, Limits, Result, ShaderGpuProgramType, ShaderPlayerSubProgram, ShaderProgramStage,
    UnityVersion, Value, numeric_sequence, optional_field, required_field, required_i32,
    required_i64, required_usize, reserve_vec, value_array,
};

/// Extracts Unity 2021.2+ `m_PlayerSubPrograms` without flattening away its
/// subshader, pass, stage, or outer-group identity.
///
/// `render_parsed_shader` intentionally retains its legacy text format; code
/// which needs to certify the actual runtime pass-to-blob mapping should use
/// this API instead of inferring it from exported ShaderLab text.
pub fn extract_player_subprograms(
    shader: &Value,
    unity_version: &UnityVersion,
    limits: &Limits,
) -> Result<Vec<ShaderPlayerSubProgram>> {
    if (unity_version.major, unity_version.minor) < (2021, 2) {
        return Ok(Vec::new());
    }
    let Some(parsed_form) = optional_field(shader, "m_ParsedForm") else {
        return Ok(Vec::new());
    };
    let Some(sub_shaders) = optional_field(parsed_form, "m_SubShaders") else {
        return Ok(Vec::new());
    };

    let stages = [
        ShaderProgramStage::Vertex,
        ShaderProgramStage::Fragment,
        ShaderProgramStage::Geometry,
        ShaderProgramStage::Hull,
        ShaderProgramStage::Domain,
        ShaderProgramStage::RayTracing,
    ];
    let mut output = Vec::new();
    for (sub_shader_index, sub_shader) in
        value_array(sub_shaders, "shader player subprogram subshaders", limits)?
            .iter()
            .enumerate()
    {
        let Some(passes) = optional_field(sub_shader, "m_Passes") else {
            continue;
        };
        for (pass_index, pass) in value_array(passes, "shader player subprogram passes", limits)?
            .iter()
            .enumerate()
        {
            for stage in stages {
                let Some(program) = optional_field(pass, stage.field_name()) else {
                    continue;
                };
                let Some(groups) = optional_field(program, "m_PlayerSubPrograms") else {
                    continue;
                };
                let groups = value_array(groups, "shader player subprogram groups", limits)?;
                let parameter_groups = optional_field(program, "m_ParameterBlobIndices")
                    .map(|values| value_array(values, "shader parameter blob index groups", limits))
                    .transpose()?;
                if let Some(parameter_groups) = parameter_groups
                    && parameter_groups.len() != groups.len()
                {
                    return Err(Error::parse(format!(
                        "shader stage {} has {} player-subprogram groups but {} parameter-index groups",
                        stage.field_name(),
                        groups.len(),
                        parameter_groups.len()
                    )));
                }
                for (group_index, group) in groups.iter().enumerate() {
                    let mappings =
                        value_array(group, "shader player subprogram group entries", limits)?;
                    let parameter_indices = parameter_groups
                        .and_then(|groups| groups.get(group_index))
                        .map(|values| value_array(values, "shader parameter blob indices", limits))
                        .transpose()?;
                    if let Some(parameter_indices) = parameter_indices
                        && parameter_indices.len() != mappings.len()
                    {
                        return Err(Error::parse(format!(
                            "shader stage {} group {group_index} has {} player subprograms but {} parameter indices",
                            stage.field_name(),
                            mappings.len(),
                            parameter_indices.len()
                        )));
                    }
                    for (sub_program_index, mapping) in mappings.iter().enumerate() {
                        if output.len() >= limits.max_collection_len {
                            return Err(Error::limit(
                                "shader player subprogram mappings",
                                output.len().saturating_add(1),
                                limits.max_collection_len,
                            ));
                        }
                        let raw_keywords = numeric_sequence(
                            required_field(mapping, "m_KeywordIndices")?,
                            "shader player subprogram keyword indices",
                            limits,
                        )?;
                        let mut keyword_indices = reserve_vec(
                            raw_keywords.len(),
                            "shader player subprogram keyword indices",
                        )?;
                        for keyword in raw_keywords {
                            keyword_indices.push(u32::try_from(keyword).map_err(|_| {
                                Error::parse(format!("negative shader keyword index {keyword}"))
                            })?);
                        }
                        let parameter_blob_index = parameter_indices
                            .and_then(|indices| indices.get(sub_program_index))
                            .map(|value| {
                                value.as_u64().ok_or_else(|| {
                                    Error::parse(
                                        "shader parameter blob index is negative or non-integral",
                                    )
                                })
                            })
                            .transpose()?
                            .map(|value| {
                                usize::try_from(value).map_err(|_| {
                                    Error::parse("shader parameter blob index exceeds usize")
                                })
                            })
                            .transpose()?;
                        output.push(ShaderPlayerSubProgram {
                            sub_shader_index,
                            pass_index,
                            stage,
                            group_index,
                            sub_program_index,
                            blob_index: required_usize(mapping, "m_BlobIndex")?,
                            keyword_indices,
                            shader_requirements: required_i64(mapping, "m_ShaderRequirements")?,
                            gpu_program_type: ShaderGpuProgramType(required_i32(
                                mapping,
                                "m_GpuProgramType",
                            )?),
                            parameter_blob_index,
                        });
                    }
                }
            }
        }
    }
    Ok(output)
}

pub(super) fn shader_parameter_blob_indices(
    shader: &Value,
    unity_version: &UnityVersion,
    limits: &Limits,
) -> Result<Vec<usize>> {
    if (unity_version.major, unity_version.minor) < (2021, 2) {
        return Ok(Vec::new());
    }
    let Some(parsed_form) = optional_field(shader, "m_ParsedForm") else {
        return Ok(Vec::new());
    };
    let Some(sub_shaders) = optional_field(parsed_form, "m_SubShaders") else {
        return Ok(Vec::new());
    };

    let mut indices = Vec::new();
    for sub_shader in value_array(sub_shaders, "m_SubShaders", limits)? {
        let Some(passes) = optional_field(sub_shader, "m_Passes") else {
            continue;
        };
        for pass in value_array(passes, "m_Passes", limits)? {
            for stage in [
                "progVertex",
                "progFragment",
                "progGeometry",
                "progHull",
                "progDomain",
                "progRayTracing",
            ] {
                let Some(program) = optional_field(pass, stage) else {
                    continue;
                };
                let Some(values) = optional_field(program, "m_ParameterBlobIndices") else {
                    continue;
                };
                collect_shader_indices(values, &mut indices, limits)?;
            }
        }
    }
    indices.sort_unstable();
    indices.dedup();
    Ok(indices)
}

fn collect_shader_indices(value: &Value, output: &mut Vec<usize>, limits: &Limits) -> Result<()> {
    let mut pending = Vec::new();
    pending.try_reserve(1).map_err(|_| Error::Allocation {
        kind: "shader parameter index traversal",
        requested: 1,
    })?;
    pending.push(value);
    let mut visited = 0usize;
    while let Some(value) = pending.pop() {
        visited = visited
            .checked_add(1)
            .ok_or(Error::Overflow("shader parameter index traversal"))?;
        if visited > limits.max_collection_len {
            return Err(Error::limit(
                "shader parameter index traversal",
                visited,
                limits.max_collection_len,
            ));
        }
        match value {
            Value::Array(values) => {
                let requested = pending
                    .len()
                    .checked_add(values.len())
                    .ok_or(Error::Overflow("shader parameter index traversal"))?;
                if requested > limits.max_collection_len {
                    return Err(Error::limit(
                        "shader parameter index traversal",
                        requested,
                        limits.max_collection_len,
                    ));
                }
                pending
                    .try_reserve(values.len())
                    .map_err(|_| Error::Allocation {
                        kind: "shader parameter index traversal",
                        requested,
                    })?;
                pending.extend(values);
            }
            Value::Int(value) => {
                let index = usize::try_from(*value).map_err(|_| {
                    Error::parse(format!("negative shader parameter blob index {value}"))
                })?;
                push_shader_parameter_index(output, index, limits)?;
            }
            Value::UInt(value) => {
                let index = usize::try_from(*value)
                    .map_err(|_| Error::Overflow("shader parameter blob index"))?;
                push_shader_parameter_index(output, index, limits)?;
            }
            _ => {
                return Err(Error::parse(
                    "shader parameter blob indices contain a non-numeric value",
                ));
            }
        }
    }
    Ok(())
}

fn push_shader_parameter_index(
    output: &mut Vec<usize>,
    index: usize,
    limits: &Limits,
) -> Result<()> {
    let requested = output
        .len()
        .checked_add(1)
        .ok_or(Error::Overflow("shader parameter blob indices"))?;
    if requested > limits.max_collection_len {
        return Err(Error::limit(
            "shader parameter blob indices",
            requested,
            limits.max_collection_len,
        ));
    }
    output.try_reserve(1).map_err(|_| Error::Allocation {
        kind: "shader parameter blob indices",
        requested,
    })?;
    output.push(index);
    Ok(())
}
