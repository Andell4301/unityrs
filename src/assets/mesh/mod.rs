//! Unity Mesh decoding and Wavefront OBJ export.

use crate::enums::MeshTopology;
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::math::Matrix4x4f;
pub use crate::packed::PackedBitVector;
use crate::packed::PackedBitVectorView;
use crate::reader::{ByteOrder, Reader};
use crate::value::Value;
use crate::version::UnityVersion;
use std::array;
use std::borrow::Cow;
use std::fmt::Write as _;

mod compressed;
mod decode;
mod obj;
mod topology;
mod vertex;

use decode::{
    check_streamed_size, determine_index_width, has_external_vertex_stream, parse_submeshes,
};
#[cfg(test)]
use obj::push_obj_float;

/// A serialized vertex channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelInfo {
    pub stream: usize,
    pub offset: usize,
    pub format: i32,
    pub dimension: usize,
}

/// A serialized or derived vertex stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    pub channel_mask: u32,
    pub offset: usize,
    pub stride: usize,
    pub divider_op: u32,
    pub frequency: u32,
}

/// A mesh section and its index-buffer range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubMesh {
    pub first_byte: usize,
    pub index_count: usize,
    pub topology: MeshTopology,
    pub base_vertex: u32,
    pub first_vertex: u32,
    pub vertex_count: u32,
}

/// A fixed-width vertex attribute stored in four-component rows.
#[derive(Debug, Clone, PartialEq)]
pub struct VertexAttribute {
    pub dimension: usize,
    pub values: Vec<[f32; 4]>,
}

/// Decoded mesh attributes and indices.
#[derive(Debug, Clone)]
pub struct Mesh {
    pub name: String,
    pub vertex_count: usize,
    pub vertices: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub colors: Vec<[f32; 4]>,
    pub uv_channels: [Option<VertexAttribute>; 8],
    pub tangents: Vec<[f32; 4]>,
    pub bone_indices: Vec<[u32; 4]>,
    pub bone_weights: Vec<[f32; 4]>,
    pub bind_poses: Vec<[[f32; 4]; 4]>,
    pub index_buffer: Vec<u32>,
    pub use_16_bit_indices: bool,
    pub submeshes: Vec<SubMesh>,
    pub channels: Vec<ChannelInfo>,
    pub streams: Vec<StreamInfo>,
    pub version: UnityVersion,
    limits: Limits,
}

impl Mesh {
    /// Decodes a parsed Mesh with default limits.
    pub fn from_value(
        root: &Value,
        version: &UnityVersion,
        byte_order: ByteOrder,
        streamed_vertex_data: Option<&[u8]>,
    ) -> Result<Self> {
        Self::from_value_with_limits(
            root,
            version,
            byte_order,
            streamed_vertex_data,
            Limits::default(),
        )
    }

    /// Decodes a parsed Mesh under the supplied limits.
    pub fn from_value_with_limits(
        root: &Value,
        version: &UnityVersion,
        byte_order: ByteOrder,
        streamed_vertex_data: Option<&[u8]>,
        limits: Limits,
    ) -> Result<Self> {
        ensure_struct(root, "Mesh")?;
        let name = root
            .get("m_Name")
            .and_then(Value::as_unity_string)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        check_limit("mesh name", name.len(), limits.max_string_size)?;

        let submeshes = parse_submeshes(root, version, limits)?;
        let use_16_bit_indices = determine_index_width(root, version)?;
        let mut mesh = Self {
            name,
            vertex_count: 0,
            vertices: Vec::new(),
            normals: Vec::new(),
            colors: Vec::new(),
            uv_channels: array::from_fn(|_| None),
            tangents: Vec::new(),
            bone_indices: Vec::new(),
            bone_weights: Vec::new(),
            bind_poses: Vec::new(),
            index_buffer: Vec::new(),
            use_16_bit_indices,
            submeshes,
            channels: Vec::new(),
            streams: Vec::new(),
            version: version.clone(),
            limits,
        };

        mesh.copy_legacy_fields(root)?;
        mesh.read_index_buffer(root)?;
        if version_at_least(version, 3, 5) {
            mesh.read_vertex_data(root, byte_order, streamed_vertex_data)?;
        }
        if version_at_least(version, 2, 6)
            && let Some(compressed) = root.get("m_CompressedMesh")
            && !matches!(compressed, Value::Null)
        {
            mesh.decompress_compressed_mesh(compressed)?;
        }
        if mesh.vertex_count == 0 && !mesh.vertices.is_empty() {
            mesh.vertex_count = mesh.vertices.len();
        }
        mesh.synthesize_implicit_bone_weights()?;
        mesh.validate_attribute_counts()?;
        Ok(mesh)
    }
}
/// Decodes a Mesh with default limits.
pub fn parse_mesh(
    root: &Value,
    version: &UnityVersion,
    byte_order: ByteOrder,
    streamed_vertex_data: Option<&[u8]>,
) -> Result<Mesh> {
    Mesh::from_value(root, version, byte_order, streamed_vertex_data)
}

/// Decodes a Mesh and exports it as Wavefront OBJ.
pub fn export_mesh_obj(
    root: &Value,
    version: &UnityVersion,
    byte_order: ByteOrder,
    streamed_vertex_data: Option<&[u8]>,
    material_names: Option<&[String]>,
) -> Result<String> {
    Mesh::from_value(root, version, byte_order, streamed_vertex_data)?.export_obj(material_names)
}
fn ensure_struct(value: &Value, kind: &str) -> Result<()> {
    if value.as_fields().is_some() || value.as_object().is_some() {
        Ok(())
    } else {
        Err(Error::parse(format!("{kind} value is not a struct")))
    }
}

fn borrow_value_bytes(value: &Value) -> Result<Option<Cow<'_, [u8]>>> {
    match value {
        Value::Bytes(bytes) => Ok(Some(Cow::Borrowed(bytes))),
        _ => value.try_to_bytes().map(|bytes| bytes.map(Cow::Owned)),
    }
}

fn number_f32(value: &Value) -> Option<f32> {
    value
        .as_f32()
        .or_else(|| value.as_i64().map(|value| value as f32))
        .or_else(|| value.as_u64().map(|value| value as f32))
}

fn required_number(value: &Value, field: &str, kind: &str) -> Result<f32> {
    value
        .get(field)
        .and_then(number_f32)
        .ok_or_else(|| Error::parse(format!("{kind} field {field:?} is missing or not numeric")))
}

fn number_at(values: &[Value], index: usize, kind: &str) -> Result<f32> {
    values.get(index).and_then(number_f32).ok_or_else(|| {
        Error::parse(format!(
            "{kind} component {index} is missing or not numeric"
        ))
    })
}

fn required_usize(value: &Value, field: &str, kind: &str) -> Result<usize> {
    let number = value
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::parse(format!("{kind} field {field:?} is missing or negative")))?;
    usize::try_from(number).map_err(|_| Error::Overflow("mesh numeric field"))
}

fn required_u32(value: &Value, field: &str, kind: &str) -> Result<u32> {
    value
        .get(field)
        .and_then(Value::as_u32)
        .ok_or_else(|| Error::parse(format!("{kind} field {field:?} is missing or invalid")))
}

fn required_i32(value: &Value, field: &str, kind: &str) -> Result<i32> {
    value
        .get(field)
        .and_then(Value::as_i32)
        .ok_or_else(|| Error::parse(format!("{kind} field {field:?} is missing or invalid")))
}

fn boolish(value: &Value) -> Option<bool> {
    value
        .as_bool()
        .or_else(|| value.as_i64().map(|value| value != 0))
        .or_else(|| value.as_u64().map(|value| value != 0))
}

fn version_at_least(version: &UnityVersion, major: u16, minor: u16) -> bool {
    version.major > major || (version.major == major && version.minor >= minor)
}

fn align_up(value: usize, alignment: usize, kind: &'static str) -> Result<usize> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return Err(Error::parse(format!("invalid {kind} {alignment}")));
    }
    value
        .checked_add(alignment - 1)
        .map(|value| value & !(alignment - 1))
        .ok_or(Error::Overflow(kind))
}

fn add_size(total: &mut usize, count: usize, item_size: usize, kind: &'static str) -> Result<()> {
    *total = count
        .checked_mul(item_size)
        .and_then(|additional| total.checked_add(additional))
        .ok_or(Error::Overflow(kind))?;
    Ok(())
}

fn check_limit(kind: &'static str, actual: usize, limit: usize) -> Result<()> {
    if actual > limit {
        Err(Error::limit(kind, actual, limit))
    } else {
        Ok(())
    }
}

fn reserve_vec<T>(capacity: usize, kind: &'static str) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(capacity)
        .map_err(|_| Error::Allocation {
            kind,
            requested: capacity,
        })?;
    Ok(values)
}

#[derive(Debug)]
struct DecodedChannel<'a> {
    dimension: usize,
    data: &'a [u8],
    vertex_count: usize,
    stream_offset: usize,
    stream_stride: usize,
    channel_offset: usize,
    channel_size: usize,
    kind: ComponentKind,
    byte_order: ByteOrder,
}

#[derive(Debug, Clone, Copy)]
enum ComponentKind {
    Float32,
    Float16,
    UNorm8,
    SNorm8,
    UNorm16,
    SNorm16,
    Unsigned8,
    Signed8,
    Unsigned16,
    Signed16,
    Unsigned32,
    Signed32,
}

#[cfg(test)]
mod tests;
