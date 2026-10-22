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

#[derive(Debug, Clone)]
struct SerializedShaderFloat<'a> {
    value: f64,
    property: Option<Cow<'a, str>>,
}

struct ShaderText {
    value: String,
    limit: usize,
}

mod program;
pub use program::parse_shader_program;
use program::{is_console_program, parse_shader_program_with_parameters};
mod compressed;
pub use compressed::extract_compressed_programs;
mod player;
pub use player::extract_player_subprograms;
use player::shader_parameter_blob_indices;
mod export;
pub use export::export_shader;
mod render;
pub use render::render_parsed_shader;
#[cfg(test)]
use render::render_property;
use render::{render_parsed_shader_into, render_tag_map};
mod state;
use state::render_shader_state;
mod platform;
use platform::{
    blend_factor_name, blend_operation_name, color_mask_name, comparison_name, culling_name,
    stencil_operation_name, texture_dimension_name,
};
pub use platform::{gpu_program_usable, platform_name};
mod values;
use values::{
    checked_slice, map_entries, nested_numeric_entry, numeric_sequence, optional_bool,
    optional_field, optional_i64, optional_shader_float, optional_text, required_array,
    required_field, required_i32, required_i64, required_text, required_usize, reserve_vec,
    sequence_len, shader_float, value_array, value_byte_len, value_bytes, value_text,
};
mod text;
use text::{format_general, format_python_float};

#[cfg(test)]
mod tests;
