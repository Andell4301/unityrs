//! GPU subprogram tables, bytecode parsing, and program text.

use super::{
    ByteOrder, Error, Limits, Reader, Result, ShaderGpuProgramType, ShaderProgram,
    ShaderProgramEntry, ShaderSubProgram, ShaderText, UnityString, UnityVersion, checked_slice,
    copy_bytes, reserve_vec,
};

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

    pub(super) fn render_into(&self, output: &mut ShaderText, limits: &Limits) -> Result<()> {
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

pub(super) fn parse_shader_program_with_parameters(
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

pub(super) fn is_console_program(value: i32) -> bool {
    matches!(value, 26..=30)
}
