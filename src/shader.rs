//! Unity shader extraction and human-readable text output.

use crate::compression::{Compression, decompress_block};
use crate::enums::{
    PassType, SerializedPropertyType, ShaderCompilerPlatform, ShaderGpuProgramType,
    TextureDimension,
};
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::reader::{ByteOrder, Reader};
use crate::value::{UnityString, Value};
use crate::version::UnityVersion;
use std::borrow::Cow;

pub const SHADER_EXPORT_HEADER: &str = "//////////////////////////////////////////\n//\n// NOTE: This is *not* a valid shader file\n//\n///////////////////////////////////////////\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderProgramEntry {
    pub offset: usize,
    /// The remaining `entry_size / 4 - 1` words after the offset.
    /// `metadata[0]` is the entry's byte length, which the parser uses to slice
    /// the sub-program payload; later words are not interpreted and are kept
    /// only for inspection.
    pub metadata: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderProgram {
    pub entries: Vec<ShaderProgramEntry>,
    pub sub_programs: Vec<ShaderSubProgram>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderSubProgram {
    pub version: i32,
    pub program_type: ShaderGpuProgramType,
    pub keywords: Vec<UnityString>,
    pub local_keywords: Option<Vec<UnityString>>,
    pub program_code: Vec<u8>,
    /// Raw program parameters stored in this blob-table slot. Unity 2021.2+
    /// interleaves these records with GPU subprograms.
    pub parameter_blob: Option<Vec<u8>>,
}

/// Stage owning a serialized Unity 2021.2+ player-subprogram reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderProgramStage {
    Vertex,
    Fragment,
    Geometry,
    Hull,
    Domain,
    RayTracing,
}

impl ShaderProgramStage {
    const fn field_name(self) -> &'static str {
        match self {
            Self::Vertex => "progVertex",
            Self::Fragment => "progFragment",
            Self::Geometry => "progGeometry",
            Self::Hull => "progHull",
            Self::Domain => "progDomain",
            Self::RayTracing => "progRayTracing",
        }
    }
}

/// Pass-aware mapping from a modern serialized shader stage to one entry in
/// its per-platform compressed program blob.
///
/// Unity stores `m_PlayerSubPrograms` as nested groups. Their exact runtime
/// selection meaning varies by serialized schema and build target, so the
/// outer index is preserved as `group_index` rather than guessed to be a
/// graphics platform or hardware tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderPlayerSubProgram {
    pub sub_shader_index: usize,
    pub pass_index: usize,
    pub stage: ShaderProgramStage,
    pub group_index: usize,
    pub sub_program_index: usize,
    pub blob_index: usize,
    pub keyword_indices: Vec<u32>,
    pub shader_requirements: i64,
    pub gpu_program_type: ShaderGpuProgramType,
    pub parameter_blob_index: Option<usize>,
}

impl ShaderProgram {
    pub fn parse(data: &[u8], unity_version: &UnityVersion, limits: &Limits) -> Result<Self> {
        parse_shader_program(data, unity_version, limits)
    }

    pub fn sub_program(&self, index: usize) -> Result<&ShaderSubProgram> {
        let sub_program = self.sub_programs.get(index).ok_or_else(|| {
            Error::parse(format!(
                "shader subprogram index {index} exceeds count {}",
                self.sub_programs.len()
            ))
        })?;
        if sub_program.parameter_blob.is_some() {
            return Err(Error::parse(format!(
                "shader blob index {index} contains program parameters, not GPU code"
            )));
        }
        Ok(sub_program)
    }

    /// Replaces every `GpuProgramIndex N` line in a legacy shader script.
    pub fn patch_legacy_script(&self, script: &str, limits: &Limits) -> Result<String> {
        const MARKER: &str = "GpuProgramIndex ";
        let mut output = ShaderText::new(limits.max_decompressed_size);
        let mut remaining = script;
        while let Some(marker_offset) = remaining.find(MARKER) {
            output.push(
                remaining
                    .get(..marker_offset)
                    .ok_or_else(|| Error::parse("invalid shader script marker boundary"))?,
            )?;
            let index_start = marker_offset
                .checked_add(MARKER.len())
                .ok_or(Error::Overflow("shader program marker"))?;
            let tail = remaining
                .get(index_start..)
                .ok_or_else(|| Error::parse("invalid shader program marker"))?;
            let line_length = tail.find('\n').unwrap_or(tail.len());
            let token = tail
                .get(..line_length)
                .ok_or_else(|| Error::parse("invalid shader program index range"))?
                .trim();
            if token.is_empty() {
                output.push(MARKER)?;
                remaining = tail;
                continue;
            }
            let index = token
                .parse::<usize>()
                .map_err(|_| Error::parse(format!("invalid shader program index {token:?}")))?;
            self.sub_program(index)?.render_into(&mut output, limits)?;
            remaining = tail
                .get(line_length..)
                .ok_or_else(|| Error::parse("invalid shader script line range"))?;
        }
        output.push(remaining)?;
        Ok(output.finish())
    }
}

impl ShaderSubProgram {
    pub fn export_text(&self, limits: &Limits) -> Result<String> {
        let mut output = ShaderText::new(limits.max_decompressed_size);
        self.render_into(&mut output, limits)?;
        Ok(output.finish())
    }

    fn render_into(&self, output: &mut ShaderText, limits: &Limits) -> Result<()> {
        if !self.keywords.is_empty() {
            output.push("Keywords { ")?;
            for keyword in
                checked_slice(&self.keywords, "shader keyword", limits.max_collection_len)?
            {
                output.push("\"")?;
                output.push_lossy(keyword.as_bytes())?;
                output.push("\" ")?;
            }
            output.push("}\n")?;
        }
        if let Some(local_keywords) = &self.local_keywords
            && !local_keywords.is_empty()
        {
            output.push("Local Keywords { ")?;
            for keyword in checked_slice(
                local_keywords,
                "local shader keyword",
                limits.max_collection_len,
            )? {
                output.push("\"")?;
                output.push_lossy(keyword.as_bytes())?;
                output.push("\" ")?;
            }
            output.push("}\n")?;
        }

        output.push("\"")?;
        if !self.program_code.is_empty() {
            let program_type = self.program_type.value();
            if is_gl_program(program_type) || is_console_program(program_type) {
                output.push_lossy(&self.program_code)?;
            } else if is_dxbc_program(program_type) {
                output.push("// shader disassembly not supported on DXBC")?;
            } else if program_type == ShaderGpuProgramType::K_SHADER_GPU_PROGRAM_METAL_VS.value()
                || program_type == ShaderGpuProgramType::K_SHADER_GPU_PROGRAM_METAL_FS.value()
            {
                render_metal_program(&self.program_code, output, limits)?;
            } else if program_type == ShaderGpuProgramType::K_SHADER_GPU_PROGRAM_SPIRV.value() {
                // No SPIR-V disassembler; the sub-program body is emitted as an empty string.
            } else {
                output.push_owned(format!(
                    "//shader disassembly not supported on {program_type}"
                ))?;
            }
        }
        output.push("\"")
    }
}

pub fn parse_shader_program(
    data: &[u8],
    unity_version: &UnityVersion,
    limits: &Limits,
) -> Result<ShaderProgram> {
    parse_shader_program_with_parameters(data, unity_version, &[], limits)
}

fn parse_shader_program_with_parameters(
    data: &[u8],
    unity_version: &UnityVersion,
    parameter_blob_indices: &[usize],
    limits: &Limits,
) -> Result<ShaderProgram> {
    if data.len() > limits.max_decompressed_size {
        return Err(Error::limit(
            "shader program blob",
            data.len(),
            limits.max_decompressed_size,
        ));
    }
    let mut reader = Reader::new(data, ByteOrder::Little);
    let count = reader.read_count("shader subprogram", limits.max_collection_len)?;
    let entry_size = if (unity_version.major, unity_version.minor) >= (2019, 3) {
        12usize
    } else {
        8usize
    };
    let table_size = count
        .checked_mul(entry_size)
        .and_then(|size| size.checked_add(4))
        .ok_or(Error::Overflow("shader program table"))?;
    if table_size > data.len() {
        return Err(Error::NotEnoughData {
            offset: 4,
            need: table_size.saturating_sub(4),
            have: data.len().saturating_sub(4),
        });
    }

    let mut entries = reserve_vec(count, "shader program entries")?;
    let mut sub_programs = reserve_vec(count, "shader subprograms")?;
    for index in 0..count {
        let table_offset = index
            .checked_mul(entry_size)
            .and_then(|offset| offset.checked_add(4))
            .ok_or(Error::Overflow("shader program table offset"))?;
        reader.set_pos(
            u64::try_from(table_offset).map_err(|_| Error::Overflow("shader table position"))?,
        );
        let raw_offset = reader.read_i32()?;
        let offset = usize::try_from(raw_offset)
            .map_err(|_| Error::parse(format!("negative shader subprogram offset {raw_offset}")))?;
        if offset < table_size || offset >= data.len() {
            return Err(Error::parse(format!(
                "shader subprogram offset {offset} is outside payload range {table_size}..{}",
                data.len()
            )));
        }
        let metadata_words = entry_size
            .checked_div(4)
            .and_then(|words| words.checked_sub(1))
            .ok_or(Error::Overflow("shader entry metadata"))?;
        let mut metadata = reserve_vec(metadata_words, "shader entry metadata")?;
        for _ in 0..metadata_words {
            metadata.push(reader.read_u32()?);
        }
        let length = metadata
            .first()
            .copied()
            .ok_or_else(|| Error::parse("shader program entry has no declared length"))?;
        let length =
            usize::try_from(length).map_err(|_| Error::Overflow("shader program entry length"))?;
        let end = offset
            .checked_add(length)
            .ok_or(Error::Overflow("shader program entry range"))?;
        let entry_data = data.get(offset..end).ok_or_else(|| {
            Error::parse(format!(
                "shader program entry range {offset}..{end} exceeds payload size {}",
                data.len()
            ))
        })?;
        entries.push(ShaderProgramEntry { offset, metadata });

        if parameter_blob_indices.binary_search(&index).is_ok() {
            sub_programs.push(read_shader_parameter_blob(entry_data)?);
        } else {
            let mut entry_reader = Reader::new(entry_data, ByteOrder::Little);
            sub_programs.push(read_shader_subprogram(&mut entry_reader, limits)?);
        }
    }
    Ok(ShaderProgram {
        entries,
        sub_programs,
    })
}

fn read_shader_subprogram(reader: &mut Reader<'_>, limits: &Limits) -> Result<ShaderSubProgram> {
    let version = reader.read_i32()?;
    let program_type = ShaderGpuProgramType(reader.read_i32()?);
    reader.skip(12)?;
    if version >= 201_608_170 {
        reader.skip(4)?;
    }

    let keyword_count = reader.read_count("shader keyword", limits.max_collection_len)?;
    let mut keywords = reserve_vec(keyword_count, "shader keywords")?;
    for _ in 0..keyword_count {
        keywords.push(read_aligned_unity_string(reader, limits)?);
    }
    let local_keywords = if (201_806_140..202_012_090).contains(&version) {
        let count = reader.read_count("local shader keyword", limits.max_collection_len)?;
        let mut values = reserve_vec(count, "local shader keywords")?;
        for _ in 0..count {
            values.push(read_aligned_unity_string(reader, limits)?);
        }
        Some(values)
    } else {
        None
    };
    let code_size = reader.read_count("shader program code", limits.max_array_len)?;
    if code_size > limits.max_decompressed_size {
        return Err(Error::limit(
            "shader program code",
            code_size,
            limits.max_decompressed_size,
        ));
    }
    let program_code = reader.read_bytes(code_size)?;
    reader.align4()?;
    Ok(ShaderSubProgram {
        version,
        program_type,
        keywords,
        local_keywords,
        program_code,
        parameter_blob: None,
    })
}

fn read_shader_parameter_blob(data: &[u8]) -> Result<ShaderSubProgram> {
    let mut reader = Reader::new(data, ByteOrder::Little);
    let version = reader.read_i32()?;
    if version < 202_012_090 {
        return Err(Error::parse(format!(
            "shader parameter blob uses unsupported layout version {version}"
        )));
    }
    let program_type = ShaderGpuProgramType(reader.read_i32()?);
    Ok(ShaderSubProgram {
        version,
        program_type,
        keywords: Vec::new(),
        local_keywords: None,
        program_code: Vec::new(),
        parameter_blob: Some(copy_bytes(data, "shader parameter blob")?),
    })
}

fn read_aligned_unity_string(reader: &mut Reader<'_>, limits: &Limits) -> Result<UnityString> {
    let size = reader.read_count("shader string", limits.max_string_size)?;
    let bytes = reader.read_bytes(size)?;
    reader.align4()?;
    Ok(UnityString::new(bytes))
}

fn render_metal_program(code: &[u8], output: &mut ShaderText, limits: &Limits) -> Result<()> {
    let mut reader = Reader::new(code, ByteOrder::Little);
    let four_cc = reader.read_u32()?;
    if four_cc == 0xf00d_cafe {
        let raw_offset = reader.read_i32()?;
        let offset = usize::try_from(raw_offset)
            .map_err(|_| Error::parse(format!("negative Metal shader offset {raw_offset}")))?;
        if offset >= code.len() {
            return Err(Error::parse(format!(
                "Metal shader offset {offset} exceeds code size {}",
                code.len()
            )));
        }
        reader.set_pos(u64::try_from(offset).map_err(|_| Error::Overflow("Metal shader offset"))?);
    }
    let _entry_name = reader.read_cstring_bytes_limited(limits.max_string_size)?;
    let body = reader.read_slice(reader.remaining())?;
    output.push_lossy(body)
}

fn is_gl_program(value: i32) -> bool {
    matches!(value, 1..=8)
}

fn is_dxbc_program(value: i32) -> bool {
    matches!(value, 9..=22)
}

fn is_console_program(value: i32) -> bool {
    matches!(value, 26..=30)
}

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

fn shader_parameter_blob_indices(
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

fn render_parsed_shader_into(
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

fn render_property(property: &Value, limits: &Limits, output: &mut ShaderText) -> Result<()> {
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

fn render_shader_state(state: &Value, limits: &Limits, output: &mut ShaderText) -> Result<()> {
    if let Some(name) = optional_text(state, "m_Name")?
        && !name.is_empty()
    {
        output.push(" Name \"")?;
        output.push_cow(name)?;
        output.push("\"\n")?;
    }
    let lod = required_i64(state, "m_LOD")?;
    if lod != 0 {
        output.push_owned(format!("  LOD {lod}\n"))?;
    }
    render_tag_map(required_field(state, "m_Tags")?, 2, limits, output)?;

    let alpha_to_mask = shader_float(state, "alphaToMask")?;
    if alpha_to_mask.property.is_some() || alpha_to_mask.value != 0.0 {
        output.push(" AlphaToMask ")?;
        render_shader_bool(alpha_to_mask, output)?;
        output.push("\n")?;
    }

    if let Some(blend) = optional_field(state, "rtBlend0") {
        render_blend_state(
            blend,
            optional_bool(state, "rtSeparateBlend")?.unwrap_or(false),
            output,
        )?;
    }

    render_stencil_state(state, output)?;

    if let Some(z_clip) = optional_shader_float(state, "zClip")?
        && (z_clip.property.is_some() || z_clip.value != 1.0)
    {
        output.push(" ZClip ")?;
        render_shader_bool(z_clip, output)?;
        output.push("\n")?;
    }
    let z_test = shader_float(state, "zTest")?;
    if z_test.property.is_some() || z_test.value != 4.0 {
        output.push(" ZTest ")?;
        render_shader_token(z_test, comparison_name, output)?;
        output.push("\n")?;
    }
    let z_write = shader_float(state, "zWrite")?;
    if z_write.property.is_some() || z_write.value != 1.0 {
        output.push(" ZWrite ")?;
        render_shader_bool(z_write, output)?;
        output.push("\n")?;
    }
    let culling = shader_float(state, "culling")?;
    if culling.property.is_some() || culling.value != 2.0 {
        output.push(" Cull ")?;
        render_shader_token(culling, culling_name, output)?;
        output.push("\n")?;
    }
    let offset_factor = shader_float(state, "offsetFactor")?;
    let offset_units = shader_float(state, "offsetUnits")?;
    if offset_factor.property.is_some()
        || offset_units.property.is_some()
        || offset_factor.value != 0.0
        || offset_units.value != 0.0
    {
        output.push(" Offset ")?;
        render_shader_number(offset_factor, output)?;
        output.push(", ")?;
        render_shader_number(offset_units, output)?;
        output.push("\n")?;
    }
    if optional_bool(state, "lighting")?.unwrap_or(false) {
        output.push("  Lighting On\n")?;
    }
    let gpu_program_id = required_i64(state, "gpuProgramID")?;
    output.push_owned(format!("  GpuProgramID {gpu_program_id}\n"))
}

#[derive(Debug, Clone)]
struct SerializedShaderFloat<'a> {
    value: f64,
    property: Option<Cow<'a, str>>,
}

fn render_blend_state(blend: &Value, separate_alpha: bool, output: &mut ShaderText) -> Result<()> {
    let source = shader_float(blend, "srcBlend")?;
    let destination = shader_float(blend, "destBlend")?;
    let source_alpha = shader_float(blend, "srcBlendAlpha")?;
    let destination_alpha = shader_float(blend, "destBlendAlpha")?;
    let operation = shader_float(blend, "blendOp")?;
    let operation_alpha = shader_float(blend, "blendOpAlpha")?;
    let color_mask = shader_float(blend, "colMask")?;

    let operation_is_non_default = operation.property.is_some()
        || operation.value != 0.0
        || (separate_alpha && (operation_alpha.property.is_some() || operation_alpha.value != 0.0));
    let blend_is_non_default = source.property.is_some()
        || destination.property.is_some()
        || source.value != 1.0
        || destination.value != 0.0
        || (separate_alpha
            && (source_alpha.property.is_some()
                || destination_alpha.property.is_some()
                || source_alpha.value != 1.0
                || destination_alpha.value != 0.0));

    // ShaderLab requires a Blend directive for a dynamic or non-default
    // BlendOp, even when the serialized factors themselves are One/Zero.
    if blend_is_non_default || operation_is_non_default {
        output.push(" Blend ")?;
        render_shader_token(source, blend_factor_name, output)?;
        output.push(" ")?;
        render_shader_token(destination, blend_factor_name, output)?;
        if separate_alpha {
            output.push(", ")?;
            render_shader_token(source_alpha, blend_factor_name, output)?;
            output.push(" ")?;
            render_shader_token(destination_alpha, blend_factor_name, output)?;
        }
        output.push("\n")?;
    }

    if operation_is_non_default {
        output.push(" BlendOp ")?;
        render_shader_token(operation, blend_operation_name, output)?;
        if separate_alpha {
            output.push(", ")?;
            render_shader_token(operation_alpha, blend_operation_name, output)?;
        }
        output.push("\n")?;
    }

    if color_mask.property.is_some() || color_mask.value != 15.0 {
        output.push(" ColorMask ")?;
        render_shader_token(color_mask, color_mask_name, output)?;
        output.push("\n")?;
    }
    Ok(())
}

#[derive(Debug)]
struct SerializedStencilOp<'a> {
    pass: SerializedShaderFloat<'a>,
    fail: SerializedShaderFloat<'a>,
    z_fail: SerializedShaderFloat<'a>,
    comp: SerializedShaderFloat<'a>,
}

impl SerializedStencilOp<'_> {
    fn is_default(&self) -> bool {
        [&self.pass, &self.fail, &self.z_fail]
            .into_iter()
            .all(|value| value.property.is_none() && value.value == 0.0)
            && self.comp.property.is_none()
            && self.comp.value == 8.0
    }
}

fn stencil_op(value: &Value) -> Result<SerializedStencilOp<'_>> {
    Ok(SerializedStencilOp {
        pass: shader_float(value, "pass")?,
        fail: shader_float(value, "fail")?,
        z_fail: shader_float(value, "zFail")?,
        comp: shader_float(value, "comp")?,
    })
}

fn render_stencil_state(state: &Value, output: &mut ShaderText) -> Result<()> {
    let common = optional_field(state, "stencilOp")
        .map(stencil_op)
        .transpose()?;
    let front = optional_field(state, "stencilOpFront")
        .map(stencil_op)
        .transpose()?;
    let back = optional_field(state, "stencilOpBack")
        .map(stencil_op)
        .transpose()?;
    let read_mask = optional_shader_float(state, "stencilReadMask")?;
    let write_mask = optional_shader_float(state, "stencilWriteMask")?;
    let reference = optional_shader_float(state, "stencilRef")?;

    let scalar_is_default = |value: Option<&SerializedShaderFloat<'_>>, default: f64| {
        value.is_none_or(|value| value.property.is_none() && value.value == default)
    };
    if common.as_ref().is_none_or(SerializedStencilOp::is_default)
        && front.as_ref().is_none_or(SerializedStencilOp::is_default)
        && back.as_ref().is_none_or(SerializedStencilOp::is_default)
        && scalar_is_default(read_mask.as_ref(), 255.0)
        && scalar_is_default(write_mask.as_ref(), 255.0)
        && scalar_is_default(reference.as_ref(), 0.0)
    {
        return Ok(());
    }

    output.push(" Stencil {\n")?;
    if let Some(reference) = reference {
        render_stencil_scalar("Ref", reference, 0.0, render_shader_number, output)?;
    }
    if let Some(read_mask) = read_mask {
        render_stencil_scalar("ReadMask", read_mask, 255.0, render_shader_number, output)?;
    }
    if let Some(write_mask) = write_mask {
        render_stencil_scalar("WriteMask", write_mask, 255.0, render_shader_number, output)?;
    }
    if let Some(common) = common {
        render_stencil_op(&common, "", output)?;
    }
    if let Some(front) = front {
        render_stencil_op(&front, "Front", output)?;
    }
    if let Some(back) = back {
        render_stencil_op(&back, "Back", output)?;
    }
    output.push(" }\n")
}

fn render_stencil_scalar(
    name: &str,
    value: SerializedShaderFloat<'_>,
    default: f64,
    render: fn(SerializedShaderFloat<'_>, &mut ShaderText) -> Result<()>,
    output: &mut ShaderText,
) -> Result<()> {
    if value.property.is_none() && value.value == default {
        return Ok(());
    }
    output.push("  ")?;
    output.push(name)?;
    output.push(" ")?;
    render(value, output)?;
    output.push("\n")
}

fn render_stencil_op(
    stencil: &SerializedStencilOp<'_>,
    face: &str,
    output: &mut ShaderText,
) -> Result<()> {
    render_stencil_scalar(
        &format!("Comp{face}"),
        stencil.comp.clone(),
        8.0,
        |value, output| render_shader_token(value, comparison_name, output),
        output,
    )?;
    for (name, value) in [
        ("Pass", stencil.pass.clone()),
        ("Fail", stencil.fail.clone()),
        ("ZFail", stencil.z_fail.clone()),
    ] {
        render_stencil_scalar(
            &format!("{name}{face}"),
            value,
            0.0,
            |value, output| render_shader_token(value, stencil_operation_name, output),
            output,
        )?;
    }
    Ok(())
}

fn render_shader_bool(value: SerializedShaderFloat<'_>, output: &mut ShaderText) -> Result<()> {
    render_shader_token(
        value,
        |value| Some(if value == 0.0 { "Off" } else { "On" }),
        output,
    )
}

fn render_shader_number(value: SerializedShaderFloat<'_>, output: &mut ShaderText) -> Result<()> {
    render_shader_token(value, |_| None, output)
}

fn render_shader_token(
    value: SerializedShaderFloat<'_>,
    literal_name: impl FnOnce(f64) -> Option<&'static str>,
    output: &mut ShaderText,
) -> Result<()> {
    if let Some(property) = value.property {
        output.push("[")?;
        output.push_cow(property)?;
        output.push("]")?;
    } else if let Some(name) = literal_name(value.value) {
        output.push(name)?;
    } else {
        output.push_owned(format_python_float(value.value))?;
    }
    Ok(())
}

fn render_tag_map(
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

pub fn gpu_program_usable(
    platform: ShaderCompilerPlatform,
    program_type: ShaderGpuProgramType,
) -> Result<bool> {
    let platform = platform.value();
    let program_type = program_type.value();
    let usable = match platform {
        0 => program_type == 1,
        1 => matches!(program_type, 9..=12),
        2 | 10..=12 | 16..=17 | 19..=20 => is_console_program(program_type),
        4 => matches!(program_type, 15..=22),
        5 => program_type == 5,
        8 => matches!(program_type, 13..=14),
        9 => matches!(program_type, 2..=4),
        14 => matches!(program_type, 23..=24),
        15 => matches!(program_type, 6..=8),
        18 => program_type == 25,
        3 | 6 | 7 | 13 | -1 => {
            return Err(Error::unsupported(format!(
                "shader compiler platform {platform}"
            )));
        }
        other => {
            return Err(Error::unsupported(format!(
                "shader compiler platform {other}"
            )));
        }
    };
    Ok(usable)
}

pub const fn platform_name(platform: ShaderCompilerPlatform) -> &'static str {
    match platform.0 {
        0 => "openGL",
        1 => "d3d9",
        2 => "xbox360",
        3 => "ps3",
        4 => "d3d11",
        5 => "gles",
        6 => "glesdesktop",
        7 => "flash",
        8 => "d3d11_9x",
        9 => "gles3",
        10 => "psp2",
        11 => "ps4",
        12 => "xboxone",
        13 => "psm",
        14 => "metal",
        15 => "glcore",
        16 => "n3ds",
        17 => "wiiu",
        18 => "vulkan",
        19 => "switch",
        20 => "xboxone+_d3d12",
        _ => "unknown",
    }
}

fn texture_dimension_name(value: i32) -> Option<&'static str> {
    match value {
        value if value == TextureDimension::K_TEX_DIM_ANY.value() => Some("any"),
        value if value == TextureDimension::K_TEX_DIM2_D.value() => Some("2D"),
        value if value == TextureDimension::K_TEX_DIM3_D.value() => Some("3D"),
        value if value == TextureDimension::K_TEX_DIM_CUBE.value() => Some("Cube"),
        value if value == TextureDimension::K_TEX_DIM2_D_ARRAY.value() => Some("2DArray"),
        value if value == TextureDimension::K_TEX_DIM_CUBE_ARRAY.value() => Some("CubeArray"),
        _ => None,
    }
}

fn comparison_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Off")
    } else if value == 1.0 {
        Some("Never")
    } else if value == 2.0 {
        Some("Less")
    } else if value == 3.0 {
        Some("Equal")
    } else if value == 4.0 {
        Some("LEqual")
    } else if value == 5.0 {
        Some("Greater")
    } else if value == 6.0 {
        Some("NotEqual")
    } else if value == 7.0 {
        Some("GEqual")
    } else if value == 8.0 {
        Some("Always")
    } else {
        None
    }
}

fn stencil_operation_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Keep")
    } else if value == 1.0 {
        Some("Zero")
    } else if value == 2.0 {
        Some("Replace")
    } else if value == 3.0 {
        Some("IncrSat")
    } else if value == 4.0 {
        Some("DecrSat")
    } else if value == 5.0 {
        Some("Invert")
    } else if value == 6.0 {
        Some("IncrWrap")
    } else if value == 7.0 {
        Some("DecrWrap")
    } else {
        None
    }
}

fn culling_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Off")
    } else if value == 1.0 {
        Some("Front")
    } else if value == 2.0 {
        Some("Back")
    } else {
        None
    }
}

fn blend_factor_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Zero")
    } else if value == 1.0 {
        Some("One")
    } else if value == 2.0 {
        Some("DstColor")
    } else if value == 3.0 {
        Some("SrcColor")
    } else if value == 4.0 {
        Some("OneMinusDstColor")
    } else if value == 5.0 {
        Some("SrcAlpha")
    } else if value == 6.0 {
        Some("OneMinusSrcColor")
    } else if value == 7.0 {
        Some("DstAlpha")
    } else if value == 8.0 {
        Some("OneMinusDstAlpha")
    } else if value == 9.0 {
        Some("SrcAlphaSaturate")
    } else if value == 10.0 {
        Some("OneMinusSrcAlpha")
    } else {
        None
    }
}

fn blend_operation_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Add")
    } else if value == 1.0 {
        Some("Sub")
    } else if value == 2.0 {
        Some("RevSub")
    } else if value == 3.0 {
        Some("Min")
    } else if value == 4.0 {
        Some("Max")
    } else if value == 5.0 {
        Some("LogicalClear")
    } else if value == 6.0 {
        Some("LogicalSet")
    } else if value == 7.0 {
        Some("LogicalCopy")
    } else if value == 8.0 {
        Some("LogicalCopyInverted")
    } else if value == 9.0 {
        Some("LogicalNoop")
    } else if value == 10.0 {
        Some("LogicalInvert")
    } else if value == 11.0 {
        Some("LogicalAnd")
    } else if value == 12.0 {
        Some("LogicalNand")
    } else if value == 13.0 {
        Some("LogicalOr")
    } else if value == 14.0 {
        Some("LogicalNor")
    } else if value == 15.0 {
        Some("LogicalXor")
    } else if value == 16.0 {
        Some("LogicalEquiv")
    } else if value == 17.0 {
        Some("LogicalAndReverse")
    } else if value == 18.0 {
        Some("LogicalAndInverted")
    } else if value == 19.0 {
        Some("LogicalOrReverse")
    } else if value == 20.0 {
        Some("LogicalOrInverted")
    } else if value == 21.0 {
        Some("Multiply")
    } else if value == 22.0 {
        Some("Screen")
    } else if value == 23.0 {
        Some("Overlay")
    } else if value == 24.0 {
        Some("Darken")
    } else if value == 25.0 {
        Some("Lighten")
    } else if value == 26.0 {
        Some("ColorDodge")
    } else if value == 27.0 {
        Some("ColorBurn")
    } else if value == 28.0 {
        Some("HardLight")
    } else if value == 29.0 {
        Some("SoftLight")
    } else if value == 30.0 {
        Some("Difference")
    } else if value == 31.0 {
        Some("Exclusion")
    } else if value == 32.0 {
        Some("HSLHue")
    } else if value == 33.0 {
        Some("HSLSaturation")
    } else if value == 34.0 {
        Some("HSLColor")
    } else if value == 35.0 {
        Some("HSLLuminosity")
    } else {
        None
    }
}

fn color_mask_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("0")
    } else if value == 1.0 {
        Some("A")
    } else if value == 2.0 {
        Some("B")
    } else if value == 3.0 {
        Some("BA")
    } else if value == 4.0 {
        Some("G")
    } else if value == 5.0 {
        Some("GA")
    } else if value == 6.0 {
        Some("GB")
    } else if value == 7.0 {
        Some("GBA")
    } else if value == 8.0 {
        Some("R")
    } else if value == 9.0 {
        Some("RA")
    } else if value == 10.0 {
        Some("RB")
    } else if value == 11.0 {
        Some("RBA")
    } else if value == 12.0 {
        Some("RG")
    } else if value == 13.0 {
        Some("RGA")
    } else if value == 14.0 {
        Some("RGB")
    } else if value == 15.0 {
        Some("RGBA")
    } else {
        None
    }
}

fn required_field<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| Error::parse(format!("shader value is missing field {name:?}")))
}

fn optional_field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    value.get(name)
}

fn required_array<'a>(
    value: &'a Value,
    name: &'static str,
    limits: &Limits,
) -> Result<&'a [Value]> {
    value_array(required_field(value, name)?, name, limits)
}

fn value_array<'a>(value: &'a Value, kind: &'static str, limits: &Limits) -> Result<&'a [Value]> {
    let values = value
        .as_array()
        .ok_or_else(|| Error::parse(format!("{kind} is not an array")))?;
    checked_slice(values, kind, limits.max_collection_len)
}

fn checked_slice<'a, T>(values: &'a [T], kind: &'static str, limit: usize) -> Result<&'a [T]> {
    if values.len() > limit {
        return Err(Error::limit(kind, values.len(), limit));
    }
    Ok(values)
}

fn required_text<'a>(value: &'a Value, name: &str) -> Result<Cow<'a, str>> {
    value_text(required_field(value, name)?, name)
}

fn optional_text<'a>(value: &'a Value, name: &str) -> Result<Option<Cow<'a, str>>> {
    optional_field(value, name)
        .map(|value| value_text(value, name))
        .transpose()
}

fn value_text<'a>(value: &'a Value, kind: &str) -> Result<Cow<'a, str>> {
    match value {
        Value::String(value) => Ok(value.to_string_lossy()),
        Value::Bytes(value) => Ok(String::from_utf8_lossy(value)),
        _ => Err(Error::parse(format!("{kind} is not a string"))),
    }
}

fn value_bytes<'a>(value: &'a Value, kind: &'static str, limit: usize) -> Result<Cow<'a, [u8]>> {
    value_byte_len(value, kind, limit)?;
    match value {
        Value::Bytes(value) => Ok(Cow::Borrowed(value)),
        Value::String(value) => Ok(Cow::Borrowed(value.as_bytes())),
        Value::Array(values) => {
            let mut output = reserve_vec(values.len(), kind)?;
            for value in values {
                let number = value
                    .as_u64()
                    .ok_or_else(|| Error::parse(format!("{kind} contains a non-byte value")))?;
                output.push(
                    u8::try_from(number)
                        .map_err(|_| Error::parse(format!("{kind} contains a value above 255")))?,
                );
            }
            Ok(Cow::Owned(output))
        }
        _ => Err(Error::parse(format!("{kind} is not a byte array"))),
    }
}

fn value_byte_len(value: &Value, kind: &'static str, limit: usize) -> Result<usize> {
    let length = match value {
        Value::Bytes(value) => value.len(),
        Value::String(value) => value.len(),
        Value::Array(value) => value.len(),
        _ => return Err(Error::parse(format!("{kind} is not a byte array"))),
    };
    if length > limit {
        return Err(Error::limit(kind, length, limit));
    }
    Ok(length)
}

fn required_i64(value: &Value, name: &str) -> Result<i64> {
    required_field(value, name)?
        .as_i64()
        .ok_or_else(|| Error::parse(format!("shader field {name:?} is not a signed integer")))
}

fn optional_i64(value: &Value, name: &str) -> Result<Option<i64>> {
    optional_field(value, name)
        .map(|value| {
            value.as_i64().ok_or_else(|| {
                Error::parse(format!("shader field {name:?} is not a signed integer"))
            })
        })
        .transpose()
}

fn required_i32(value: &Value, name: &str) -> Result<i32> {
    let number = required_field(value, name)?
        .as_i64()
        .ok_or_else(|| Error::parse(format!("shader field {name:?} is not an integer")))?;
    i32::try_from(number).map_err(|_| Error::parse(format!("shader field {name:?} exceeds i32")))
}

fn required_usize(value: &Value, name: &str) -> Result<usize> {
    let number = required_field(value, name)?.as_u64().ok_or_else(|| {
        Error::parse(format!("shader field {name:?} is negative or non-integral"))
    })?;
    usize::try_from(number)
        .map_err(|_| Error::parse(format!("shader field {name:?} exceeds usize")))
}

fn required_f64(value: &Value, name: &str) -> Result<f64> {
    required_field(value, name)?
        .as_f64()
        .ok_or_else(|| Error::parse(format!("shader field {name:?} is not floating point")))
}

fn optional_bool(value: &Value, name: &str) -> Result<Option<bool>> {
    optional_field(value, name)
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| Error::parse(format!("shader field {name:?} is not boolean")))
        })
        .transpose()
}

fn shader_float<'a>(value: &'a Value, name: &str) -> Result<SerializedShaderFloat<'a>> {
    parse_shader_float(required_field(value, name)?, name)
}

fn optional_shader_float<'a>(
    value: &'a Value,
    name: &str,
) -> Result<Option<SerializedShaderFloat<'a>>> {
    optional_field(value, name)
        .map(|value| parse_shader_float(value, name))
        .transpose()
}

fn parse_shader_float<'a>(value: &'a Value, name: &str) -> Result<SerializedShaderFloat<'a>> {
    let (number, property) = if let Some(number) = value.as_f64() {
        (number, None)
    } else {
        let property = optional_text(value, "name")?.filter(|property| {
            let property = property.trim();
            !property.is_empty() && property != "<noninit>"
        });
        (required_f64(value, "val")?, property)
    };
    if !number.is_finite() {
        return Err(Error::parse(format!("shader field {name:?} is not finite")));
    }
    Ok(SerializedShaderFloat {
        value: number,
        property,
    })
}

fn map_entries<'a>(
    value: &'a Value,
    kind: &'static str,
    limits: &Limits,
) -> Result<Vec<(&'a Value, &'a Value)>> {
    match value {
        Value::Map(entries) => {
            checked_slice(entries, kind, limits.max_collection_len)?;
            let mut output = reserve_vec(entries.len(), kind)?;
            output.extend(entries.iter().map(|(key, value)| (key, value)));
            Ok(output)
        }
        Value::Array(entries) => {
            checked_slice(entries, kind, limits.max_collection_len)?;
            let mut output = reserve_vec(entries.len(), kind)?;
            for entry in entries {
                let (key, value) = entry
                    .as_pair()
                    .ok_or_else(|| Error::parse(format!("{kind} contains a non-pair entry")))?;
                output.push((key, value));
            }
            Ok(output)
        }
        _ => Err(Error::parse(format!("{kind} is not a map"))),
    }
}

fn numeric_sequence(value: &Value, kind: &'static str, limits: &Limits) -> Result<Vec<i32>> {
    match value {
        Value::Array(values) => {
            checked_slice(values, kind, limits.max_collection_len)?;
            let mut output = reserve_vec(values.len(), kind)?;
            for value in values {
                let number = value
                    .as_i64()
                    .ok_or_else(|| Error::parse(format!("{kind} contains a non-integer")))?;
                output.push(
                    i32::try_from(number)
                        .map_err(|_| Error::parse(format!("{kind} value exceeds i32")))?,
                );
            }
            Ok(output)
        }
        Value::Bytes(values) => {
            checked_slice(values, kind, limits.max_collection_len)?;
            let mut output = reserve_vec(values.len(), kind)?;
            output.extend(values.iter().map(|value| i32::from(*value)));
            Ok(output)
        }
        _ => Err(Error::parse(format!("{kind} is not an integer array"))),
    }
}

fn sequence_len(value: &Value, kind: &'static str, limit: usize) -> Result<usize> {
    let length = match value {
        Value::Array(values) => values.len(),
        Value::Bytes(values) => values.len(),
        _ => return Err(Error::parse(format!("{kind} is not an array"))),
    };
    if length > limit {
        return Err(Error::limit(kind, length, limit));
    }
    Ok(length)
}

fn nested_numeric_entry(
    value: &Value,
    index: usize,
    kind: &'static str,
    limit: usize,
) -> Result<usize> {
    let entry = match value {
        Value::Array(values) => {
            checked_slice(values, kind, limit)?;
            values.get(index).ok_or_else(|| {
                Error::parse(format!(
                    "{kind} index {index} exceeds count {}",
                    values.len()
                ))
            })?
        }
        Value::Bytes(values) => {
            checked_slice(values, kind, limit)?;
            return values.get(index).copied().map(usize::from).ok_or_else(|| {
                Error::parse(format!(
                    "{kind} index {index} exceeds count {}",
                    values.len()
                ))
            });
        }
        _ => return Err(Error::parse(format!("{kind} metadata is not an array"))),
    };
    let scalar = match entry {
        Value::Array(values) => {
            checked_slice(values, kind, limit)?;
            values
                .first()
                .ok_or_else(|| Error::parse(format!("{kind} nested array is empty")))?
        }
        Value::Bytes(values) => {
            checked_slice(values, kind, limit)?;
            return values
                .first()
                .copied()
                .map(usize::from)
                .ok_or_else(|| Error::parse(format!("{kind} nested byte array is empty")));
        }
        _ => entry,
    };
    let number = scalar
        .as_u64()
        .ok_or_else(|| Error::parse(format!("{kind} is negative or non-integral")))?;
    usize::try_from(number).map_err(|_| Error::parse(format!("{kind} exceeds usize")))
}

fn reserve_vec<T>(count: usize, kind: &'static str) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation {
            kind,
            requested: count,
        })?;
    Ok(values)
}

struct ShaderText {
    value: String,
    limit: usize,
}

impl ShaderText {
    fn new(limit: usize) -> Self {
        Self {
            value: String::new(),
            limit,
        }
    }

    fn push(&mut self, value: &str) -> Result<()> {
        let length = self
            .value
            .len()
            .checked_add(value.len())
            .ok_or(Error::Overflow("shader text size"))?;
        if length > self.limit {
            return Err(Error::limit("shader text", length, self.limit));
        }
        self.value
            .try_reserve(value.len())
            .map_err(|_| Error::Allocation {
                kind: "shader text",
                requested: length,
            })?;
        self.value.push_str(value);
        Ok(())
    }

    fn push_owned(&mut self, value: String) -> Result<()> {
        self.push(&value)
    }

    fn push_cow(&mut self, value: Cow<'_, str>) -> Result<()> {
        self.push(value.as_ref())
    }

    fn push_lossy(&mut self, value: &[u8]) -> Result<()> {
        self.push(String::from_utf8_lossy(value).as_ref())
    }

    fn finish(self) -> String {
        self.value
    }
}

fn format_python_float(value: f64) -> String {
    if value.is_nan() {
        "nan".to_owned()
    } else if value == f64::INFINITY {
        "inf".to_owned()
    } else if value == f64::NEG_INFINITY {
        "-inf".to_owned()
    } else {
        format!("{value:?}")
    }
}

fn format_general(value: f64) -> String {
    if !value.is_finite() {
        return format_python_float(value);
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".to_owned()
        } else {
            "0".to_owned()
        };
    }
    let exponent = value.abs().log10().floor() as i32;
    if !(-4..6).contains(&exponent) {
        let mut text = format!("{value:.5e}");
        if let Some(e_position) = text.find('e') {
            let (mantissa, exponent_text) = text.split_at(e_position);
            let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
            let exponent_value = exponent_text
                .get(1..)
                .and_then(|value| value.parse::<i32>().ok())
                .unwrap_or(exponent);
            text = format!("{mantissa}e{exponent_value:+03}");
        }
        text
    } else {
        let decimals = usize::try_from((5 - exponent).max(0)).unwrap_or(0);
        let text = format!("{value:.decimals$}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compression::compress_block;
    use crate::value::Field;
    use crate::version::UnityVersionType;
    use crate::writer::Writer;
    use proptest::prelude::*;

    fn version(major: u16, minor: u16) -> UnityVersion {
        UnityVersion::new(major, minor, 0, UnityVersionType::Final, 0)
    }

    fn object(fields: Vec<(&str, Value)>) -> Value {
        Value::Struct(
            fields
                .into_iter()
                .map(|(name, value)| Field::new(name, value))
                .collect(),
        )
    }

    fn string(value: &str) -> Value {
        Value::String(value.into())
    }

    fn array(values: Vec<Value>) -> Value {
        Value::Array(values)
    }

    fn shader_float(value: f32) -> Value {
        object(vec![("val", Value::Float32(value))])
    }

    fn bound_shader_float(value: f32, name: &str) -> Value {
        object(vec![("val", Value::Float32(value)), ("name", string(name))])
    }

    fn blend_state(
        source: Value,
        destination: Value,
        source_alpha: Value,
        destination_alpha: Value,
        operation: Value,
        operation_alpha: Value,
        color_mask: Value,
    ) -> Value {
        object(vec![
            ("srcBlend", source),
            ("destBlend", destination),
            ("srcBlendAlpha", source_alpha),
            ("destBlendAlpha", destination_alpha),
            ("blendOp", operation),
            ("blendOpAlpha", operation_alpha),
            ("colMask", color_mask),
        ])
    }

    fn stencil_state(pass: Value, fail: Value, z_fail: Value, comp: Value) -> Value {
        object(vec![
            ("pass", pass),
            ("fail", fail),
            ("zFail", z_fail),
            ("comp", comp),
        ])
    }

    fn minimal_state(extra: Vec<(&str, Value)>) -> Value {
        let mut fields = vec![
            ("m_Name", string("")),
            ("m_LOD", Value::Int(0)),
            ("m_Tags", tags(&[])),
            ("alphaToMask", shader_float(0.0)),
            ("zTest", shader_float(4.0)),
            ("zWrite", shader_float(1.0)),
            ("culling", shader_float(2.0)),
            ("offsetFactor", shader_float(0.0)),
            ("offsetUnits", shader_float(0.0)),
            ("lighting", Value::Bool(false)),
            ("gpuProgramID", Value::Int(0)),
        ];
        fields.extend(extra);
        object(fields)
    }

    fn tags(values: &[(&str, &str)]) -> Value {
        object(vec![(
            "tags",
            Value::Map(
                values
                    .iter()
                    .map(|(key, value)| (string(key), string(value)))
                    .collect(),
            ),
        )])
    }

    fn state() -> Value {
        object(vec![
            ("m_Name", string("FORWARD")),
            ("m_LOD", Value::Int(100)),
            ("m_Tags", tags(&[("LightMode", "ForwardBase")])),
            ("alphaToMask", shader_float(1.0)),
            ("zClip", shader_float(0.0)),
            ("zTest", shader_float(2.0)),
            ("zWrite", shader_float(0.0)),
            ("culling", shader_float(1.0)),
            ("offsetFactor", shader_float(1.5)),
            ("offsetUnits", shader_float(-2.0)),
            ("lighting", Value::Bool(true)),
            ("gpuProgramID", Value::Int(77)),
        ])
    }

    fn program_stage(subprograms: Vec<Value>) -> Value {
        object(vec![("m_SubPrograms", array(subprograms))])
    }

    fn serialized_subprogram(blob: u64, program_type: i64, tier: i64) -> Value {
        object(vec![
            ("m_BlobIndex", Value::UInt(blob)),
            ("m_GpuProgramType", Value::Int(program_type)),
            ("m_ShaderHardwareTier", Value::Int(tier)),
        ])
    }

    fn property(
        name: &str,
        property_type: i64,
        defaults: [f32; 4],
        texture: Option<(&str, i64)>,
    ) -> Value {
        let mut fields = vec![
            ("m_Attributes", array(vec![string("Header(Test)")])),
            ("m_Name", string(name)),
            ("m_Description", string("Description")),
            ("m_Type", Value::Int(property_type)),
            ("m_DefValue_0_", Value::Float32(defaults[0])),
            ("m_DefValue_1_", Value::Float32(defaults[1])),
            ("m_DefValue_2_", Value::Float32(defaults[2])),
            ("m_DefValue_3_", Value::Float32(defaults[3])),
        ];
        if let Some((default_name, dimension)) = texture {
            fields.push((
                "m_DefTexture",
                object(vec![
                    ("m_DefaultName", string(default_name)),
                    ("m_TexDim", Value::Int(dimension)),
                ]),
            ));
        }
        object(fields)
    }

    fn parsed_form() -> Value {
        let use_pass = object(vec![
            (
                "m_Type",
                Value::Int(PassType::K_PASS_TYPE_USE.value() as i64),
            ),
            ("m_UseName", string("Other/FORWARD")),
        ]);
        let grab_pass = object(vec![
            (
                "m_Type",
                Value::Int(PassType::K_PASS_TYPE_GRAB.value() as i64),
            ),
            ("m_TextureName", string("_Grab")),
        ]);
        let normal_pass = object(vec![
            (
                "m_Type",
                Value::Int(PassType::K_PASS_TYPE_NORMAL.value() as i64),
            ),
            ("m_State", state()),
            (
                "progVertex",
                program_stage(vec![
                    serialized_subprogram(0, 1, 0),
                    serialized_subprogram(0, 1, 1),
                ]),
            ),
            ("progFragment", program_stage(Vec::new())),
            ("progGeometry", program_stage(Vec::new())),
            ("progHull", program_stage(Vec::new())),
            ("progDomain", program_stage(Vec::new())),
        ]);
        object(vec![
            ("m_Name", string("Synthetic/Test")),
            (
                "m_PropInfo",
                object(vec![(
                    "m_Props",
                    array(vec![
                        property("_Color", 0, [1.0, 0.5, 0.25, 1.0], None),
                        property("_Vector", 1, [1.0, 2.0, 3.0, 4.0], None),
                        property("_Float", 2, [1.0, 0.0, 0.0, 0.0], None),
                        property("_Range", 3, [0.5, -1.0, 2.0, 0.0], None),
                        property("_MainTex", 4, [0.0; 4], Some(("white", 2))),
                    ]),
                )]),
            ),
            (
                "m_SubShaders",
                array(vec![object(vec![
                    ("m_LOD", Value::Int(200)),
                    ("m_Tags", tags(&[("Queue", "Geometry")])),
                    ("m_Passes", array(vec![use_pass, grab_pass, normal_pass])),
                ])]),
            ),
            ("m_FallbackName", string("Diffuse")),
            ("m_CustomEditorName", string("Example.Editor")),
        ])
    }

    fn build_program_blob(
        modern_table: bool,
        subprogram_version: i32,
        program_type: i32,
        keywords: &[&str],
        local_keywords: &[&str],
        code: &[u8],
    ) -> Vec<u8> {
        let mut writer = Writer::new(ByteOrder::Little);
        writer.write_i32(1).unwrap();
        writer.write_u32(0).unwrap();
        writer.write_u32(0).unwrap();
        if modern_table {
            writer.write_u32(0x2222_2222).unwrap();
        }
        let offset = writer.position();
        writer.patch_u32(4, u32::try_from(offset).unwrap()).unwrap();
        writer.write_i32(subprogram_version).unwrap();
        writer.write_i32(program_type).unwrap();
        writer.write_bytes(&[0; 12]).unwrap();
        if subprogram_version >= 201_608_170 {
            writer.write_u32(0).unwrap();
        }
        writer
            .write_i32(i32::try_from(keywords.len()).unwrap())
            .unwrap();
        for keyword in keywords {
            writer.write_aligned_string(keyword).unwrap();
        }
        if (201_806_140..202_012_090).contains(&subprogram_version) {
            writer
                .write_i32(i32::try_from(local_keywords.len()).unwrap())
                .unwrap();
            for keyword in local_keywords {
                writer.write_aligned_string(keyword).unwrap();
            }
        }
        writer.write_byte_array(code).unwrap();
        writer.align(4).unwrap();
        let length = writer.position() - offset;
        writer.patch_u32(8, u32::try_from(length).unwrap()).unwrap();
        writer.into_inner()
    }

    fn program_with_code(program_type: i32, code: &[u8]) -> ShaderProgram {
        ShaderProgram {
            entries: vec![ShaderProgramEntry {
                offset: 0,
                metadata: Vec::new(),
            }],
            sub_programs: vec![ShaderSubProgram {
                version: 201_509_030,
                program_type: ShaderGpuProgramType(program_type),
                keywords: Vec::new(),
                local_keywords: None,
                program_code: code.to_vec(),
                parameter_blob: None,
            }],
        }
    }

    #[test]
    fn raw_legacy_script_is_exported_safely() {
        let shader = object(vec![(
            "m_Script",
            Value::Bytes(vec![b'S', b'h', 0x80, b'd']),
        )]);
        let output = export_shader(&shader, &version(5, 2), &Limits::default()).unwrap();
        assert!(output.starts_with(SHADER_EXPORT_HEADER));
        assert!(output.contains("Sh\u{fffd}d"));

        let array_shader = object(vec![(
            "m_Script",
            array(vec![Value::UInt(b'A'.into()), Value::UInt(0xff)]),
        )]);
        let output = export_shader(&array_shader, &version(5, 2), &Limits::default()).unwrap();
        assert!(output.ends_with("A\u{fffd}"));
    }

    #[test]
    fn legacy_subprogram_blob_patches_gpu_program_indices() {
        let program_blob = build_program_blob(
            false,
            201_509_030,
            ShaderGpuProgramType::K_SHADER_GPU_PROGRAM_GL_LEGACY.value(),
            &["FOO"],
            &[],
            b"void main() {}",
        );
        let compressed = compress_block(&program_blob, Compression::Lz4).unwrap();
        let shader = object(vec![
            ("m_SubProgramBlob", Value::Bytes(compressed)),
            ("decompressedSize", Value::UInt(program_blob.len() as u64)),
            ("m_Script", string("GpuProgramIndex 0\n")),
        ]);
        let output = export_shader(&shader, &version(5, 3), &Limits::default()).unwrap();
        assert!(output.contains("Keywords { \"FOO\" }"));
        assert!(output.contains("\"void main() {}\"\n"));
        assert!(!output.contains("GpuProgramIndex"));
    }

    #[test]
    fn both_program_table_layouts_and_local_keywords_parse() {
        let old = build_program_blob(false, 201_509_030, 1, &["OLD"], &[], b"old");
        let parsed_old = parse_shader_program(&old, &version(2019, 2), &Limits::default()).unwrap();
        assert_eq!(
            usize::try_from(parsed_old.entries[0].metadata[0]).unwrap(),
            old.len() - parsed_old.entries[0].offset
        );
        assert_eq!(parsed_old.sub_programs[0].local_keywords, None);

        let modern = build_program_blob(true, 201_806_140, 1, &["GLOBAL"], &["LOCAL"], b"modern");
        let parsed_modern =
            parse_shader_program(&modern, &version(2019, 3), &Limits::default()).unwrap();
        assert_eq!(
            parsed_modern.entries[0].metadata,
            vec![
                u32::try_from(modern.len() - parsed_modern.entries[0].offset).unwrap(),
                0x2222_2222
            ]
        );
        assert_eq!(
            parsed_modern.sub_programs[0].local_keywords,
            Some(vec![UnityString::from("LOCAL")])
        );
    }

    #[test]
    fn modern_compressed_shader_renders_parsed_form_and_platform_metadata() {
        let program_blob = build_program_blob(true, 202_012_090, 1, &[], &[], b"GLSL");
        let compressed = compress_block(&program_blob, Compression::Lz4).unwrap();
        let shader = object(vec![
            ("compressedBlob", Value::Bytes(compressed.clone())),
            ("platforms", array(vec![Value::Int(0)])),
            (
                "compressedLengths",
                array(vec![array(vec![Value::UInt(compressed.len() as u64)])]),
            ),
            (
                "decompressedLengths",
                array(vec![array(vec![Value::UInt(program_blob.len() as u64)])]),
            ),
            ("offsets", array(vec![array(vec![Value::UInt(0)])])),
            ("m_ParsedForm", parsed_form()),
        ]);
        let output = export_shader(&shader, &version(2019, 3), &Limits::default()).unwrap();
        assert!(output.contains("Shader \"Synthetic/Test\""));
        assert!(output.contains("_MainTex (\"Description\", 2D) = \"white\" { }"));
        assert!(output.contains(" UsePass \"Other/FORWARD\""));
        assert!(output.contains(" GrabPass {\n \"_Grab\""));
        assert!(output.contains(" ZClip Off"));
        assert!(output.contains(" ZTest Less"));
        assert!(output.contains("SubProgram \"openGL hw_tier00 \""));
        assert!(output.contains("SubProgram \"openGL hw_tier01 \""));
        assert!(output.contains("\"GLSL\""));
        assert!(output.contains("Fall back \"Diffuse\""));
        assert!(output.contains("CustomEditor \"Example.Editor\""));
    }

    #[test]
    fn serialized_shader_state_preserves_property_bindings() {
        let state = minimal_state(vec![
            (
                "rtBlend0",
                blend_state(
                    bound_shader_float(5.0, "_BlendSrc"),
                    bound_shader_float(1.0, "_BlendDst"),
                    shader_float(1.0),
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(15.0),
                ),
            ),
            ("rtSeparateBlend", Value::Bool(false)),
            ("alphaToMask", bound_shader_float(0.0, "_AlphaToMask")),
            ("zClip", bound_shader_float(1.0, "_ZClip")),
            ("zTest", bound_shader_float(0.0, "_ZTestMode")),
            ("zWrite", bound_shader_float(1.0, "_ZWrite")),
            ("culling", bound_shader_float(2.0, "_CullMode")),
            ("offsetFactor", bound_shader_float(0.0, "_OffsetFactor")),
        ]);
        let mut output = ShaderText::new(4096);
        render_shader_state(&state, &Limits::default(), &mut output).unwrap();
        let output = output.finish();
        assert!(output.contains(" Blend [_BlendSrc] [_BlendDst]\n"));
        assert!(output.contains(" AlphaToMask [_AlphaToMask]\n"));
        assert!(output.contains(" ZClip [_ZClip]\n"));
        assert!(output.contains(" ZTest [_ZTestMode]\n"));
        assert!(output.contains(" ZWrite [_ZWrite]\n"));
        assert!(output.contains(" Cull [_CullMode]\n"));
        assert!(
            output.contains(" Offset [_OffsetFactor], 0.0\n"),
            "{output:?}"
        );
    }

    #[test]
    fn serialized_shader_state_preserves_common_stencil_property_bindings() {
        let state = minimal_state(vec![
            (
                "stencilOp",
                stencil_state(
                    bound_shader_float(0.0, "_StencilOp"),
                    shader_float(0.0),
                    shader_float(0.0),
                    bound_shader_float(8.0, "_StencilFunc"),
                ),
            ),
            (
                "stencilOpFront",
                stencil_state(
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(8.0),
                ),
            ),
            (
                "stencilOpBack",
                stencil_state(
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(8.0),
                ),
            ),
            ("stencilReadMask", shader_float(255.0)),
            ("stencilWriteMask", shader_float(255.0)),
            ("stencilRef", bound_shader_float(0.0, "_StencilRef")),
        ]);
        let mut output = ShaderText::new(4096);
        render_shader_state(&state, &Limits::default(), &mut output).unwrap();
        let output = output.finish();
        assert!(
            output.contains(
                " Stencil {\n  Ref [_StencilRef]\n  Comp [_StencilFunc]\n  Pass [_StencilOp]\n }\n"
            ),
            "{output:?}"
        );
        assert!(!output.contains("ReadMask"));
        assert!(!output.contains("WriteMask"));
        assert!(!output.contains("Front"));
        assert!(!output.contains("Back"));
    }

    #[test]
    fn serialized_shader_state_renders_two_sided_stencil_state_and_masks() {
        let state = minimal_state(vec![
            (
                "stencilOp",
                stencil_state(
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(8.0),
                ),
            ),
            (
                "stencilOpFront",
                stencil_state(
                    shader_float(2.0),
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(3.0),
                ),
            ),
            (
                "stencilOpBack",
                stencil_state(
                    shader_float(0.0),
                    shader_float(1.0),
                    shader_float(7.0),
                    shader_float(6.0),
                ),
            ),
            ("stencilReadMask", shader_float(15.0)),
            (
                "stencilWriteMask",
                bound_shader_float(255.0, "_StencilWriteMask"),
            ),
            ("stencilRef", shader_float(2.0)),
        ]);
        let mut output = ShaderText::new(4096);
        render_shader_state(&state, &Limits::default(), &mut output).unwrap();
        let output = output.finish();
        for directive in [
            "  Ref 2.0\n",
            "  ReadMask 15.0\n",
            "  WriteMask [_StencilWriteMask]\n",
            "  CompFront Equal\n",
            "  PassFront Replace\n",
            "  CompBack NotEqual\n",
            "  FailBack Zero\n",
            "  ZFailBack DecrWrap\n",
        ] {
            assert!(
                output.contains(directive),
                "missing {directive:?}: {output:?}"
            );
        }
    }

    #[test]
    fn serialized_shader_state_renders_separate_blend_operations_and_mask() {
        let state = minimal_state(vec![
            (
                "rtBlend0",
                blend_state(
                    shader_float(5.0),
                    shader_float(1.0),
                    shader_float(1.0),
                    shader_float(0.0),
                    shader_float(2.0),
                    shader_float(1.0),
                    shader_float(3.0),
                ),
            ),
            ("rtSeparateBlend", Value::Bool(true)),
        ]);
        let mut output = ShaderText::new(4096);
        render_shader_state(&state, &Limits::default(), &mut output).unwrap();
        let output = output.finish();
        assert!(output.contains(" Blend SrcAlpha One, One Zero\n"));
        assert!(output.contains(" BlendOp RevSub, Sub\n"));
        assert!(output.contains(" ColorMask BA\n"));
    }

    #[test]
    fn serialized_shader_state_omits_defaults_and_keeps_unknown_values() {
        let defaults = minimal_state(vec![
            (
                "rtBlend0",
                blend_state(
                    shader_float(1.0),
                    shader_float(0.0),
                    shader_float(1.0),
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(0.0),
                    shader_float(15.0),
                ),
            ),
            ("rtSeparateBlend", Value::Bool(false)),
            ("zClip", bound_shader_float(1.0, "<noninit>")),
        ]);
        let mut output = ShaderText::new(4096);
        render_shader_state(&defaults, &Limits::default(), &mut output).unwrap();
        let output = output.finish();
        assert!(!output.contains(" Blend"));
        assert!(!output.contains("ZClip"));
        assert!(!output.contains("ZTest"));
        assert!(!output.contains("ZWrite"));
        assert!(!output.contains("Cull"));

        let unknown = minimal_state(vec![
            (
                "rtBlend0",
                blend_state(
                    shader_float(99.0),
                    shader_float(0.0),
                    shader_float(1.0),
                    shader_float(0.0),
                    shader_float(99.0),
                    shader_float(0.0),
                    shader_float(15.0),
                ),
            ),
            ("rtSeparateBlend", Value::Bool(false)),
            ("zTest", Value::Float32(99.0)),
            ("culling", shader_float(99.0)),
        ]);
        let mut output = ShaderText::new(4096);
        render_shader_state(&unknown, &Limits::default(), &mut output).unwrap();
        let output = output.finish();
        assert!(output.contains(" Blend 99.0 Zero\n"), "{output:?}");
        assert!(output.contains(" BlendOp 99.0\n"));
        assert!(output.contains(" ZTest 99.0\n"));
        assert!(output.contains(" Cull 99.0\n"));
    }

    #[test]
    fn serialized_property_default_component_names_render() {
        let property = object(vec![
            ("m_Attributes", array(Vec::new())),
            ("m_Name", string("_Tint")),
            ("m_Description", string("Tint")),
            (
                "m_Type",
                Value::Int(SerializedPropertyType::K_COLOR.value().into()),
            ),
            ("m_DefValue[0]", Value::Float32(1.0)),
            ("m_DefValue[1]", Value::Float32(0.5)),
            ("m_DefValue[2]", Value::Float32(0.25)),
            ("m_DefValue[3]", Value::Float32(1.0)),
        ]);
        let mut output = ShaderText::new(1024);
        render_property(&property, &Limits::default(), &mut output).unwrap();
        assert_eq!(
            output.finish(),
            "_Tint (\"Tint\", Color) = (1,0.5,0.25,1)\n"
        );
    }

    #[test]
    fn unity_2021_2_parameter_blobs_are_not_parsed_as_gpu_subprograms() {
        let mut blob = Writer::new(ByteOrder::Little);
        blob.write_i32(2).unwrap();
        for _ in 0..2 {
            blob.write_u32(0).unwrap();
            blob.write_u32(0).unwrap();
            blob.write_u32(0).unwrap();
        }

        let parameter_offset = blob.position();
        blob.write_i32(202_012_090).unwrap();
        blob.write_i32(2).unwrap();
        blob.write_bytes(&[0; 16]).unwrap();
        blob.write_i32(8).unwrap();
        blob.write_bytes(b"VGlobals").unwrap();
        let parameter_length = blob.position() - parameter_offset;

        let program_offset = blob.position();
        blob.write_i32(202_012_090).unwrap();
        blob.write_i32(ShaderGpuProgramType::K_SHADER_GPU_PROGRAM_METAL_VS.value())
            .unwrap();
        blob.write_bytes(&[0; 12]).unwrap();
        blob.write_u32(0).unwrap();
        blob.write_i32(0).unwrap();
        blob.write_byte_array(b"metal").unwrap();
        blob.align(4).unwrap();
        let program_length = blob.position() - program_offset;

        blob.patch_u32(4, u32::try_from(parameter_offset).unwrap())
            .unwrap();
        blob.patch_u32(8, u32::try_from(parameter_length).unwrap())
            .unwrap();
        blob.patch_u32(16, u32::try_from(program_offset).unwrap())
            .unwrap();
        blob.patch_u32(20, u32::try_from(program_length).unwrap())
            .unwrap();
        let program_blob = blob.into_inner();

        assert!(
            parse_shader_program(&program_blob, &version(2022, 3), &Limits::default()).is_err()
        );

        let compressed = compress_block(&program_blob, Compression::Lz4).unwrap();
        let parsed_form = object(vec![(
            "m_SubShaders",
            array(vec![object(vec![(
                "m_Passes",
                array(vec![object(vec![(
                    "progVertex",
                    object(vec![(
                        "m_ParameterBlobIndices",
                        array(vec![array(vec![Value::UInt(0)])]),
                    )]),
                )])]),
            )])]),
        )]);
        let shader = object(vec![
            ("compressedBlob", Value::Bytes(compressed.clone())),
            ("platforms", array(vec![Value::Int(14)])),
            (
                "compressedLengths",
                array(vec![array(vec![Value::UInt(compressed.len() as u64)])]),
            ),
            (
                "decompressedLengths",
                array(vec![array(vec![Value::UInt(program_blob.len() as u64)])]),
            ),
            ("offsets", array(vec![array(vec![Value::UInt(0)])])),
            ("m_ParsedForm", parsed_form),
        ]);

        let (_, programs) =
            extract_compressed_programs(&shader, &version(2022, 3), &Limits::default()).unwrap();
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0].sub_programs.len(), 2);
        assert_eq!(
            programs[0].sub_programs[0].parameter_blob.as_deref(),
            Some(&program_blob[parameter_offset..parameter_offset + parameter_length])
        );
        assert!(programs[0].sub_program(0).is_err());
        assert_eq!(programs[0].sub_program(1).unwrap().program_code, b"metal");
    }

    #[test]
    fn modern_player_subprogram_mappings_preserve_pass_stage_and_group() {
        let mapping = |blob_index, program_type, keywords: &[u64]| {
            object(vec![
                ("m_BlobIndex", Value::UInt(blob_index)),
                (
                    "m_KeywordIndices",
                    array(keywords.iter().copied().map(Value::UInt).collect()),
                ),
                ("m_ShaderRequirements", Value::Int(33)),
                ("m_GpuProgramType", Value::Int(program_type)),
            ])
        };
        let vertex = object(vec![
            ("m_SubPrograms", array(Vec::new())),
            (
                "m_PlayerSubPrograms",
                array(vec![
                    array(vec![mapping(1, 23, &[7, 9])]),
                    array(Vec::new()),
                ]),
            ),
            (
                "m_ParameterBlobIndices",
                array(vec![array(vec![Value::UInt(0)]), array(Vec::new())]),
            ),
        ]);
        let fragment = object(vec![
            ("m_SubPrograms", array(Vec::new())),
            (
                "m_PlayerSubPrograms",
                array(vec![array(vec![mapping(3, 24, &[])]), array(Vec::new())]),
            ),
            (
                "m_ParameterBlobIndices",
                array(vec![array(vec![Value::UInt(2)]), array(Vec::new())]),
            ),
        ]);
        let shader = object(vec![(
            "m_ParsedForm",
            object(vec![(
                "m_SubShaders",
                array(vec![object(vec![(
                    "m_Passes",
                    array(vec![object(vec![
                        ("progVertex", vertex),
                        ("progFragment", fragment),
                    ])]),
                )])]),
            )]),
        )]);

        let mappings =
            extract_player_subprograms(&shader, &version(2022, 3), &Limits::default()).unwrap();
        assert_eq!(mappings.len(), 2);
        assert_eq!(
            mappings[0],
            ShaderPlayerSubProgram {
                sub_shader_index: 0,
                pass_index: 0,
                stage: ShaderProgramStage::Vertex,
                group_index: 0,
                sub_program_index: 0,
                blob_index: 1,
                keyword_indices: vec![7, 9],
                shader_requirements: 33,
                gpu_program_type: ShaderGpuProgramType(23),
                parameter_blob_index: Some(0),
            }
        );
        assert_eq!(mappings[1].stage, ShaderProgramStage::Fragment);
        assert_eq!(mappings[1].blob_index, 3);
        assert_eq!(mappings[1].parameter_blob_index, Some(2));
        assert!(
            extract_player_subprograms(&shader, &version(2021, 1), &Limits::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn program_export_text_varies_by_gpu_backend() {
        let limits = Limits::default();
        assert_eq!(
            program_with_code(15, b"DXBC")
                .sub_program(0)
                .unwrap()
                .export_text(&limits)
                .unwrap(),
            "\"// shader disassembly not supported on DXBC\""
        );
        assert_eq!(
            program_with_code(25, b"SPIR-V")
                .sub_program(0)
                .unwrap()
                .export_text(&limits)
                .unwrap(),
            "\"\""
        );
        assert_eq!(
            program_with_code(26, b"console text")
                .sub_program(0)
                .unwrap()
                .export_text(&limits)
                .unwrap(),
            "\"console text\""
        );
        assert!(
            program_with_code(31, b"ray")
                .sub_program(0)
                .unwrap()
                .export_text(&limits)
                .unwrap()
                .contains("not supported on 31")
        );

        let mut metal = Writer::new(ByteOrder::Little);
        metal.write_u32(0xf00d_cafe).unwrap();
        metal.write_i32(12).unwrap();
        metal.write_u32(0).unwrap();
        metal.write_cstring("entry").unwrap();
        metal.write_bytes(b"metal body").unwrap();
        assert_eq!(
            program_with_code(23, &metal.into_inner())
                .sub_program(0)
                .unwrap()
                .export_text(&limits)
                .unwrap(),
            "\"metal body\""
        );
    }

    #[test]
    fn platform_selection_and_names_cover_supported_backends() {
        assert!(gpu_program_usable(ShaderCompilerPlatform(14), ShaderGpuProgramType(24)).unwrap());
        assert!(gpu_program_usable(ShaderCompilerPlatform(18), ShaderGpuProgramType(25)).unwrap());
        assert!(!gpu_program_usable(ShaderCompilerPlatform(0), ShaderGpuProgramType(15)).unwrap());
        assert!(gpu_program_usable(ShaderCompilerPlatform(20), ShaderGpuProgramType(30)).unwrap());
        assert!(gpu_program_usable(ShaderCompilerPlatform(3), ShaderGpuProgramType(26)).is_err());
        assert_eq!(platform_name(ShaderCompilerPlatform(20)), "xboxone+_d3d12");
        assert_eq!(platform_name(ShaderCompilerPlatform(999)), "unknown");
    }

    #[test]
    fn malformed_offsets_lengths_and_output_limits_are_rejected() {
        let mut bad_table = Writer::new(ByteOrder::Little);
        bad_table.write_i32(1).unwrap();
        bad_table.write_u32(4).unwrap();
        bad_table.write_u32(0).unwrap();
        assert!(
            parse_shader_program(
                &bad_table.into_inner(),
                &version(2019, 2),
                &Limits::conservative()
            )
            .is_err()
        );

        let shader = object(vec![
            ("compressedBlob", Value::Bytes(vec![1, 2, 3])),
            ("platforms", array(vec![Value::Int(0)])),
            ("compressedLengths", array(vec![Value::UInt(8)])),
            ("decompressedLengths", array(vec![Value::UInt(8)])),
            ("offsets", array(vec![Value::UInt(1)])),
        ]);
        assert!(
            extract_compressed_programs(&shader, &version(2019, 3), &Limits::conservative())
                .is_err()
        );

        let missing_offset = object(vec![
            ("compressedBlob", Value::Bytes(Vec::new())),
            ("platforms", array(vec![Value::Int(0)])),
            ("compressedLengths", array(vec![Value::UInt(0)])),
            ("decompressedLengths", array(vec![Value::UInt(0)])),
            ("offsets", array(Vec::new())),
        ]);
        assert!(
            extract_compressed_programs(
                &missing_offset,
                &version(2019, 3),
                &Limits::conservative()
            )
            .is_err()
        );

        let tiny_limits = Limits {
            max_decompressed_size: 8,
            ..Limits::conservative()
        };
        assert!(
            export_shader(
                &object(vec![("m_Script", string("long shader text"))]),
                &version(5, 2),
                &tiny_limits
            )
            .is_err()
        );
    }

    proptest! {
        #[test]
        fn arbitrary_program_blobs_return_without_panicking(data in prop::collection::vec(any::<u8>(), 0..512)) {
            let _ = parse_shader_program(&data, &version(2019, 3), &Limits::conservative());
        }
    }
}
