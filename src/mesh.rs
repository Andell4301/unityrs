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

    /// Expands each supported submesh topology into indexed triangles.
    pub fn triangles(&self) -> Result<Vec<Vec<[u32; 3]>>> {
        let mut groups = reserve_vec(self.submeshes.len(), "mesh triangle groups")?;
        let mut total_triangles = 0usize;
        for submesh in &self.submeshes {
            let indices = self.submesh_indices(submesh)?;
            if indices.is_empty() {
                groups.push(Vec::new());
                continue;
            }
            let capacity = triangle_capacity(submesh.topology, indices.len())?;
            let mut triangles = reserve_vec(capacity, "mesh triangles")?;
            self.visit_submesh_triangles(submesh, indices, |triangle| {
                triangles.push(triangle);
                Ok(())
            })?;
            total_triangles = total_triangles
                .checked_add(triangles.len())
                .ok_or(Error::Overflow("mesh triangle count"))?;
            check_limit(
                "mesh triangle count",
                total_triangles,
                self.limits.max_array_len,
            )?;
            groups.push(triangles);
        }
        Ok(groups)
    }

    /// Exports the decoded mesh as OBJ: negates X on positions and normals to
    /// convert Unity's left-handed space to OBJ's right-handed one, reverses
    /// triangle winding, and writes 1-based `v/vt/vn` index triples.
    pub fn export_obj(&self, material_names: Option<&[String]>) -> Result<String> {
        if self.vertices.is_empty() {
            return Err(Error::parse("mesh has no vertices to export"));
        }
        let mut estimate = 64usize;
        add_size(&mut estimate, self.vertices.len(), 64, "OBJ vertex output")?;
        if let Some(uv0) = self.uv_channels.first().and_then(Option::as_ref) {
            add_size(&mut estimate, uv0.values.len(), 48, "OBJ UV output")?;
        }
        add_size(&mut estimate, self.normals.len(), 64, "OBJ normal output")?;
        let mut triangle_count = 0usize;
        for submesh in &self.submeshes {
            let indices = self.submesh_indices(submesh)?;
            let count = self.visit_submesh_triangles(submesh, indices, |_| Ok(()))?;
            triangle_count = triangle_count
                .checked_add(count)
                .ok_or(Error::Overflow("OBJ triangle count"))?;
            check_limit(
                "mesh triangle count",
                triangle_count,
                self.limits.max_array_len,
            )?;
        }
        add_size(&mut estimate, triangle_count, 112, "OBJ face output")?;
        add_size(
            &mut estimate,
            self.submeshes.len().saturating_add(2),
            self.name.len(),
            "OBJ group names",
        )?;
        add_size(&mut estimate, self.submeshes.len(), 32, "OBJ group headers")?;
        if let Some(material_names) = material_names {
            for material in material_names.iter().take(self.submeshes.len()) {
                estimate = estimate
                    .checked_add(material.len())
                    .and_then(|value| value.checked_add(16))
                    .ok_or(Error::Overflow("OBJ material names"))?;
            }
        }
        check_limit(
            "OBJ output size",
            estimate,
            self.limits.max_decompressed_size,
        )?;
        let mut output = String::new();
        output
            .try_reserve(estimate)
            .map_err(|_| Error::Allocation {
                kind: "OBJ output",
                requested: estimate,
            })?;
        output.push_str("g ");
        output.push_str(&self.name);
        output.push('\n');
        let mut number_buffer = String::with_capacity(32);
        if material_names.is_some() {
            output.push_str("mtllib ");
            output.push_str(&self.name);
            output.push_str(".mtl\n");
        }
        for &[x, y, z] in &self.vertices {
            output.push_str("v ");
            push_obj_float(&mut output, &mut number_buffer, -x);
            output.push(' ');
            push_obj_float(&mut output, &mut number_buffer, y);
            output.push(' ');
            push_obj_float(&mut output, &mut number_buffer, z);
            output.push('\n');
        }
        if let Some(uv0) = self.uv_channels.first().and_then(Option::as_ref) {
            if uv0.dimension < 2 {
                return Err(Error::parse("UV0 has fewer than two components"));
            }
            for &[u, v, _, _] in &uv0.values {
                output.push_str("vt ");
                push_obj_float(&mut output, &mut number_buffer, u);
                output.push(' ');
                push_obj_float(&mut output, &mut number_buffer, v);
                output.push('\n');
            }
        }
        for &[x, y, z] in &self.normals {
            output.push_str("vn ");
            push_obj_float(&mut output, &mut number_buffer, -x);
            output.push(' ');
            push_obj_float(&mut output, &mut number_buffer, y);
            output.push(' ');
            push_obj_float(&mut output, &mut number_buffer, z);
            output.push('\n');
        }
        for (submesh_index, submesh) in self.submeshes.iter().enumerate() {
            output.push_str("g ");
            output.push_str(&self.name);
            output.push('_');
            write!(&mut output, "{submesh_index}").expect("writing to a String cannot fail");
            output.push('\n');
            if let Some(material_names) = material_names
                && let Some(material) = material_names.get(submesh_index)
                && !material.is_empty()
            {
                output.push_str("usemtl ");
                output.push_str(material);
                output.push('\n');
            }
            let indices = self.submesh_indices(submesh)?;
            self.visit_submesh_triangles(submesh, indices, |[a, b, c]| {
                let a = a
                    .checked_add(1)
                    .ok_or(Error::Overflow("OBJ vertex index"))?;
                let b = b
                    .checked_add(1)
                    .ok_or(Error::Overflow("OBJ vertex index"))?;
                let c = c
                    .checked_add(1)
                    .ok_or(Error::Overflow("OBJ vertex index"))?;
                output.push_str("f ");
                push_obj_index(&mut output, &mut number_buffer, c);
                output.push(' ');
                push_obj_index(&mut output, &mut number_buffer, b);
                output.push(' ');
                push_obj_index(&mut output, &mut number_buffer, a);
                output.push('\n');
                Ok(())
            })?;
        }
        if output.len() > self.limits.max_decompressed_size {
            return Err(Error::limit(
                "OBJ output size",
                output.len(),
                self.limits.max_decompressed_size,
            ));
        }
        Ok(output)
    }

    fn submesh_indices<'a>(&'a self, submesh: &SubMesh) -> Result<&'a [u32]> {
        if self.index_buffer.is_empty() {
            return if submesh.index_count == 0 {
                Ok(&[])
            } else {
                Err(Error::parse(
                    "submesh has indices, but the mesh has no index buffer",
                ))
            };
        }
        let index_size = if self.use_16_bit_indices { 2 } else { 4 };
        if !submesh.first_byte.is_multiple_of(index_size) {
            return Err(Error::parse(format!(
                "submesh first byte {} is not aligned to {index_size}-byte indices",
                submesh.first_byte
            )));
        }
        let first_index = submesh.first_byte / index_size;
        let end = first_index
            .checked_add(submesh.index_count)
            .ok_or(Error::Overflow("submesh index range"))?;
        self.index_buffer.get(first_index..end).ok_or_else(|| {
            Error::parse(format!(
                "submesh index range {first_index}..{end} exceeds {} indices",
                self.index_buffer.len()
            ))
        })
    }

    fn visit_submesh_triangles<F>(
        &self,
        submesh: &SubMesh,
        indices: &[u32],
        mut visit: F,
    ) -> Result<usize>
    where
        F: FnMut([u32; 3]) -> Result<()>,
    {
        if indices.is_empty() {
            return Ok(0);
        }
        let mut count = 0usize;
        let mut emit = |triangle| -> Result<()> {
            visit(triangle)?;
            count = count
                .checked_add(1)
                .ok_or(Error::Overflow("mesh triangle count"))?;
            Ok(())
        };
        match submesh.topology {
            MeshTopology::TRIANGLES => {
                if !indices.len().is_multiple_of(3) {
                    return Err(Error::parse(format!(
                        "triangle submesh has {} indices, which is not divisible by 3",
                        indices.len()
                    )));
                }
                for triangle in indices.chunks_exact(3) {
                    let &[a, b, c] = triangle else {
                        return Err(Error::parse("triangle index group is truncated"));
                    };
                    emit(self.checked_triangle(a, b, c, submesh.base_vertex)?)?;
                }
            }
            MeshTopology::TRIANGLE_STRIP => {
                for (index, window) in indices.windows(3).enumerate() {
                    let &[a, b, c] = window else {
                        return Err(Error::parse("triangle strip window is truncated"));
                    };
                    if a == b || a == c || b == c {
                        continue;
                    }
                    let triangle = if index & 1 == 1 {
                        self.checked_triangle(b, a, c, submesh.base_vertex)?
                    } else {
                        self.checked_triangle(a, b, c, submesh.base_vertex)?
                    };
                    emit(triangle)?;
                }
            }
            MeshTopology::QUADS => {
                if !indices.len().is_multiple_of(4) {
                    return Err(Error::parse(format!(
                        "quad submesh has {} indices, which is not divisible by 4",
                        indices.len()
                    )));
                }
                for quad in indices.chunks_exact(4) {
                    let &[a, b, c, d] = quad else {
                        return Err(Error::parse("quad index group is truncated"));
                    };
                    emit(self.checked_triangle(a, b, c, submesh.base_vertex)?)?;
                    emit(self.checked_triangle(a, c, d, submesh.base_vertex)?)?;
                }
            }
            topology => {
                return Err(Error::unsupported(format!(
                    "triangle expansion for mesh topology {topology}"
                )));
            }
        }
        Ok(count)
    }

    fn checked_triangle(&self, a: u32, b: u32, c: u32, base: u32) -> Result<[u32; 3]> {
        let add_base = |index: u32| {
            index
                .checked_add(base)
                .ok_or(Error::Overflow("submesh base vertex"))
        };
        let triangle = [add_base(a)?, add_base(b)?, add_base(c)?];
        if self.vertex_count > 0 {
            let vertex_count = u64::try_from(self.vertex_count)
                .map_err(|_| Error::Overflow("mesh vertex count"))?;
            for index in triangle {
                if u64::from(index) >= vertex_count {
                    return Err(Error::parse(format!(
                        "mesh index {index} exceeds vertex count {}",
                        self.vertex_count
                    )));
                }
            }
        }
        Ok(triangle)
    }

    fn copy_legacy_fields(&mut self, root: &Value) -> Result<()> {
        if let Some(values) = root.get_array("m_BindPose") {
            check_limit("mesh bind poses", values.len(), self.limits.max_array_len)?;
            self.bind_poses = reserve_vec(values.len(), "mesh bind poses")?;
            for value in values {
                self.bind_poses.push(Matrix4x4f::from_value(value)?.rows());
            }
        }
        if let Some(values) = root.get_array("m_Vertices") {
            self.vertices = parse_vec3_array(values, self.limits, "mesh vertices")?;
        }
        if let Some(values) = root.get_array("m_Normals") {
            self.normals = parse_vec3_array(values, self.limits, "mesh normals")?;
        }
        if let Some(values) = root.get_array("m_Tangents") {
            self.tangents = parse_vec4_array(values, self.limits, "mesh tangents")?;
        }
        if let Some(values) = root.get_array("m_UV") {
            let uv = parse_legacy_uv(values, self.limits, "mesh UV0")?;
            self.set_uv_channel(0, uv)?;
        }
        if let Some(values) = root.get_array("m_UV1") {
            let uv = parse_legacy_uv(values, self.limits, "mesh UV1")?;
            self.set_uv_channel(1, uv)?;
        }
        if let Some(values) = root.get_array("m_Colors") {
            check_limit("mesh colors", values.len(), self.limits.max_array_len)?;
            self.colors = reserve_vec(values.len(), "mesh colors")?;
            for color in values {
                self.colors.push([
                    color_component(color, "r")?,
                    color_component(color, "g")?,
                    color_component(color, "b")?,
                    color_component(color, "a")?,
                ]);
            }
        }
        if let Some(values) = root.get_array("m_Skin") {
            check_limit("mesh skin weights", values.len(), self.limits.max_array_len)?;
            self.bone_indices = reserve_vec(values.len(), "mesh bone indices")?;
            self.bone_weights = reserve_vec(values.len(), "mesh bone weights")?;
            for skin in values {
                self.bone_indices.push([
                    required_u32(skin, "boneIndex_0_", "bone index")?,
                    required_u32(skin, "boneIndex_1_", "bone index")?,
                    required_u32(skin, "boneIndex_2_", "bone index")?,
                    required_u32(skin, "boneIndex_3_", "bone index")?,
                ]);
                self.bone_weights.push([
                    required_number(skin, "weight_0_", "bone weight")?,
                    required_number(skin, "weight_1_", "bone weight")?,
                    required_number(skin, "weight_2_", "bone weight")?,
                    required_number(skin, "weight_3_", "bone weight")?,
                ]);
            }
        }
        Ok(())
    }

    fn read_index_buffer(&mut self, root: &Value) -> Result<()> {
        let raw = root
            .get("m_IndexBuffer")
            .map(borrow_value_bytes)
            .transpose()?
            .flatten()
            .unwrap_or(Cow::Borrowed(&[]));
        check_limit(
            "mesh index buffer size",
            raw.len(),
            self.limits.max_input_size,
        )?;
        let index_size = if self.use_16_bit_indices { 2 } else { 4 };
        if !raw.len().is_multiple_of(index_size) {
            return Err(Error::parse(format!(
                "mesh index buffer has {} bytes, not divisible by index width {index_size}",
                raw.len()
            )));
        }
        let count = raw.len() / index_size;
        check_limit("mesh index count", count, self.limits.max_array_len)?;
        self.index_buffer = reserve_vec(count, "mesh index buffer")?;
        let mut reader = Reader::new(&raw, ByteOrder::Little);
        for _ in 0..count {
            self.index_buffer.push(if self.use_16_bit_indices {
                u32::from(reader.read_u16()?)
            } else {
                reader.read_u32()?
            });
        }
        Ok(())
    }

    fn read_vertex_data(
        &mut self,
        root: &Value,
        byte_order: ByteOrder,
        streamed_vertex_data: Option<&[u8]>,
    ) -> Result<()> {
        let Some(vertex_data) = root.get("m_VertexData") else {
            return Ok(());
        };
        if matches!(vertex_data, Value::Null) {
            return Ok(());
        }
        ensure_struct(vertex_data, "VertexData")?;
        let vertex_count = required_usize(vertex_data, "m_VertexCount", "mesh vertex count")?;
        check_limit("mesh vertex count", vertex_count, self.limits.max_array_len)?;
        let (channels, streams) = if self.version.major < 4 {
            let streams = parse_legacy_streams(vertex_data)?;
            let channels = derive_legacy_channels(&streams, &self.version)?;
            (channels, streams)
        } else if self.version.major == 4 {
            (
                parse_channels(vertex_data, self.limits)?,
                parse_stream_array(vertex_data, self.limits)?,
            )
        } else {
            let channels = parse_channels(vertex_data, self.limits)?;
            let streams = derive_streams(&channels, vertex_count, &self.version, self.limits)?;
            (channels, streams)
        };
        self.channels = channels;
        self.streams = streams;

        let inline_data = vertex_data
            .get("m_DataSize")
            .map(borrow_value_bytes)
            .transpose()?
            .flatten()
            .unwrap_or(Cow::Borrowed(&[]));
        let vertex_bytes = if let Some(streamed) = streamed_vertex_data {
            check_streamed_size(root, streamed)?;
            streamed
        } else {
            if inline_data.is_empty() && has_external_vertex_stream(root) {
                return Err(Error::parse(
                    "mesh vertex data is streamed; resolved bytes were not supplied",
                ));
            }
            inline_data.as_ref()
        };
        check_limit(
            "mesh vertex data size",
            vertex_bytes.len(),
            self.limits.max_input_size,
        )?;
        if vertex_count == 0 || vertex_bytes.is_empty() {
            return Ok(());
        }
        self.vertex_count = vertex_count;
        for channel_index in 0..self.channels.len() {
            let channel = self
                .channels
                .get(channel_index)
                .cloned()
                .ok_or_else(|| Error::parse("invalid vertex channel index"))?;
            if channel.dimension == 0 {
                continue;
            }
            let stream = self.streams.get(channel.stream).ok_or_else(|| {
                Error::parse(format!(
                    "vertex channel {channel_index} references missing stream {}",
                    channel.stream
                ))
            })?;
            if channel_index >= 32 || stream.channel_mask & (1_u32 << channel_index) == 0 {
                continue;
            }
            let decoded = decode_vertex_channel(
                vertex_bytes,
                vertex_count,
                &channel,
                stream,
                &self.version,
                byte_order,
            )?;
            self.assign_vertex_channel(channel_index, decoded)?;
        }
        Ok(())
    }

    fn assign_vertex_channel(
        &mut self,
        channel_index: usize,
        decoded: DecodedChannel<'_>,
    ) -> Result<()> {
        if self.version.major >= 2018 {
            match channel_index {
                0 => self.vertices = decoded.to_vec3("vertices")?,
                1 => self.normals = decoded.to_vec3("normals")?,
                2 => self.tangents = decoded.to_vec4("tangents")?,
                3 => self.colors = decoded.to_vec4("colors")?,
                4..=11 => {
                    self.set_uv_channel(channel_index - 4, decoded.to_attribute()?)?;
                }
                // Unity may serialize fewer than four influences. The public
                // Mesh representation remains fixed-width, so unused slots are
                // zero-filled instead of rejecting valid short channels.
                12 => self.bone_weights = decoded.to_padded_vec4("bone weights")?,
                13 => self.bone_indices = decoded.to_padded_u32_vec4("bone indices")?,
                _ => {
                    return Err(Error::unsupported(format!(
                        "mesh vertex channel {channel_index}"
                    )));
                }
            }
        } else {
            match channel_index {
                0 => self.vertices = decoded.to_vec3("vertices")?,
                1 => self.normals = decoded.to_vec3("normals")?,
                2 => self.colors = decoded.to_vec4("colors")?,
                3 => self.set_uv_channel(0, decoded.to_attribute()?)?,
                4 => self.set_uv_channel(1, decoded.to_attribute()?)?,
                5 if self.version.major >= 5 => {
                    self.set_uv_channel(2, decoded.to_attribute()?)?;
                }
                5 => self.tangents = decoded.to_vec4("tangents")?,
                6 => self.set_uv_channel(3, decoded.to_attribute()?)?,
                7 => self.tangents = decoded.to_vec4("tangents")?,
                _ => {
                    return Err(Error::unsupported(format!(
                        "mesh vertex channel {channel_index}"
                    )));
                }
            }
        }
        Ok(())
    }

    fn set_uv_channel(&mut self, index: usize, attribute: VertexAttribute) -> Result<()> {
        let destination = self.uv_channels.get_mut(index).ok_or_else(|| {
            Error::parse(format!("mesh UV channel index {index} is out of range"))
        })?;
        *destination = Some(attribute);
        Ok(())
    }

    fn decompress_compressed_mesh(&mut self, value: &Value) -> Result<()> {
        ensure_struct(value, "CompressedMesh")?;
        let vertices = packed_from_field(value, "m_Vertices", self.limits)?;
        if vertices.num_items > 0 {
            if vertices.num_items % 3 != 0 {
                return Err(Error::parse(format!(
                    "compressed vertex vector has {} items, not divisible by 3",
                    vertices.num_items
                )));
            }
            self.vertex_count = vertices.num_items / 3;
            check_limit(
                "mesh vertex count",
                self.vertex_count,
                self.limits.max_array_len,
            )?;
            self.vertices = unpack_float_vec3(
                &vertices,
                self.vertex_count,
                "compressed vertices",
                &self.limits,
            )?;
        }

        let uv = packed_from_field(value, "m_UV", self.limits)?;
        if uv.num_items > 0 {
            let uv_info = value.get("m_UVInfo").and_then(Value::as_u32).unwrap_or(0);
            if uv_info != 0 {
                let mut source_offset = 0usize;
                for channel in 0..8 {
                    let bits = (uv_info >> (channel * 4)) & 0xf;
                    if bits & 4 == 0 {
                        continue;
                    }
                    let dimension = 1 + usize::try_from(bits & 3)
                        .map_err(|_| Error::Overflow("compressed UV dimension"))?;
                    let count = self
                        .vertex_count
                        .checked_mul(dimension)
                        .ok_or(Error::Overflow("compressed UV item count"))?;
                    let attribute = unpack_float_attribute(
                        &uv,
                        source_offset,
                        dimension,
                        self.vertex_count,
                        "compressed UV channel",
                        &self.limits,
                    )?;
                    self.set_uv_channel(channel, attribute)?;
                    source_offset = source_offset
                        .checked_add(count)
                        .ok_or(Error::Overflow("compressed UV source offset"))?;
                }
            } else {
                let count = self
                    .vertex_count
                    .checked_mul(2)
                    .ok_or(Error::Overflow("compressed UV0 count"))?;
                let uv0 = unpack_float_attribute(
                    &uv,
                    0,
                    2,
                    self.vertex_count,
                    "compressed UV0",
                    &self.limits,
                )?;
                self.set_uv_channel(0, uv0)?;
                let second_end = count
                    .checked_mul(2)
                    .ok_or(Error::Overflow("compressed UV1 range"))?;
                if uv.num_items >= second_end {
                    let uv1 = unpack_float_attribute(
                        &uv,
                        count,
                        2,
                        self.vertex_count,
                        "compressed UV1",
                        &self.limits,
                    )?;
                    self.set_uv_channel(1, uv1)?;
                }
            }
        }

        if self.version.major < 5 {
            let bind_poses = packed_from_field(value, "m_BindPoses", self.limits)?;
            if bind_poses.num_items > 0 {
                if bind_poses.num_items % 16 != 0 {
                    return Err(Error::parse(
                        "compressed bind-pose vector is not divisible into 4x4 matrices",
                    ));
                }
                let matrix_count = bind_poses.num_items / 16;
                let mut values =
                    bind_poses.iter_floats_range(0, bind_poses.num_items, &self.limits)?;
                self.bind_poses = reserve_vec(matrix_count, "compressed bind poses")?;
                for _ in 0..matrix_count {
                    let mut matrix = [[0.0; 4]; 4];
                    for row in &mut matrix {
                        for component in row {
                            *component = next_packed(
                                &mut values,
                                "compressed bind-pose matrix is truncated",
                            )?;
                        }
                    }
                    self.bind_poses.push(matrix);
                }
            }
        }

        let normals = packed_from_field(value, "m_Normals", self.limits)?;
        if normals.num_items > 0 {
            let item_count = self
                .vertex_count
                .checked_mul(2)
                .ok_or(Error::Overflow("packed pair item count"))?;
            let mut source = normals.iter_floats_range(0, item_count, &self.limits)?;
            let normal_signs = packed_from_field(value, "m_NormalSigns", self.limits)?;
            let mut signs = normal_signs.iter_ints_range(0, self.vertex_count, &self.limits)?;
            self.normals = reserve_vec(self.vertex_count, "compressed normals")?;
            for _ in 0..self.vertex_count {
                let x = next_packed(&mut source, "packed vector pair is truncated")?;
                let y = next_packed(&mut source, "packed vector pair is truncated")?;
                let sign = next_packed(&mut signs, "compressed normal signs are truncated")?;
                let z_squared = 1.0 - x * x - y * y;
                let (x, y, mut z) = if z_squared >= 0.0 {
                    (x, y, z_squared.sqrt())
                } else {
                    normalize3(x, y, 0.0)
                };
                if sign == 0 {
                    z = -z;
                }
                self.normals.push([x, y, z]);
            }
        }

        let tangents = packed_from_field(value, "m_Tangents", self.limits)?;
        if tangents.num_items > 0 {
            let item_count = self
                .vertex_count
                .checked_mul(2)
                .ok_or(Error::Overflow("packed pair item count"))?;
            let mut source = tangents.iter_floats_range(0, item_count, &self.limits)?;
            let sign_count = self
                .vertex_count
                .checked_mul(2)
                .ok_or(Error::Overflow("compressed tangent sign count"))?;
            let tangent_signs = packed_from_field(value, "m_TangentSigns", self.limits)?;
            let mut signs = tangent_signs.iter_ints_range(0, sign_count, &self.limits)?;
            self.tangents = reserve_vec(self.vertex_count, "compressed tangents")?;
            for _ in 0..self.vertex_count {
                let mut x = next_packed(&mut source, "packed vector pair is truncated")?;
                let mut y = next_packed(&mut source, "packed vector pair is truncated")?;
                let z_sign = next_packed(&mut signs, "compressed tangent signs are truncated")?;
                let w_sign = next_packed(&mut signs, "compressed tangent signs are truncated")?;
                let z_squared = 1.0 - x * x - y * y;
                let mut z;
                if z_squared >= 0.0 {
                    z = z_squared.sqrt();
                } else {
                    (x, y, z) = normalize3(x, y, 0.0);
                }
                if z_sign == 0 {
                    z = -z;
                }
                let w = if w_sign > 0 { 1.0 } else { -1.0 };
                self.tangents.push([x, y, z, w]);
            }
        }

        if self.version.major >= 5 {
            let colors = packed_from_field(value, "m_FloatColors", self.limits)?;
            if colors.num_items > 0 {
                self.colors = unpack_float_vec4(
                    &colors,
                    self.vertex_count,
                    "compressed colors",
                    &self.limits,
                )?;
            }
        }

        let weights = packed_from_field(value, "m_Weights", self.limits)?;
        if weights.num_items > 0 {
            let indices = packed_from_field(value, "m_BoneIndices", self.limits)?;
            self.decode_compressed_skin(&weights, &indices)?;
        }

        let triangles = packed_from_field(value, "m_Triangles", self.limits)?;
        if triangles.num_items > 0 {
            let values = triangles.iter_ints_range(0, triangles.num_items, &self.limits)?;
            check_limit(
                "mesh index count",
                triangles.num_items,
                self.limits.max_array_len,
            )?;
            self.index_buffer = reserve_vec(triangles.num_items, "compressed mesh indices")?;
            for value in values {
                let value = value?;
                self.index_buffer.push(u32::try_from(value).map_err(|_| {
                    Error::parse(format!("compressed mesh index {value} exceeds u32"))
                })?);
            }
        }

        let colors = packed_from_field(value, "m_Colors", self.limits)?;
        if colors.num_items > 0 {
            let values = colors.iter_ints_range(0, colors.num_items, &self.limits)?;
            self.colors = reserve_vec(colors.num_items, "compressed byte colors")?;
            for rgba in values {
                let rgba = rgba?;
                let rgba = u32::try_from(rgba).map_err(|_| {
                    Error::parse(format!("compressed color {rgba} exceeds 32 bits"))
                })?;
                self.colors.push([
                    ((rgba >> 24) & 0xff) as f32 / 255.0,
                    ((rgba >> 16) & 0xff) as f32 / 255.0,
                    ((rgba >> 8) & 0xff) as f32 / 255.0,
                    (rgba & 0xff) as f32 / 255.0,
                ]);
            }
        }
        Ok(())
    }

    fn decode_compressed_skin(
        &mut self,
        weights: &PackedBitVectorView<'_>,
        indices: &PackedBitVectorView<'_>,
    ) -> Result<()> {
        let mut weights = weights.iter_ints_range(0, weights.num_items, &self.limits)?;
        let mut indices = indices.iter_ints_range(0, indices.num_items, &self.limits)?;
        self.bone_weights = reserve_vec(self.vertex_count, "compressed bone weights")?;
        self.bone_indices = reserve_vec(self.vertex_count, "compressed bone indices")?;
        for vertex in 0..self.vertex_count {
            let mut vertex_weights = [0.0; 4];
            let mut vertex_indices = [0_u32; 4];
            let mut sum = 0_u64;
            let mut completed = false;
            for slot in 0..3 {
                let weight = weights.next().transpose()?.ok_or_else(|| {
                    Error::parse(format!(
                        "compressed skin weights ended at vertex {vertex}, slot {slot}"
                    ))
                })?;
                let bone = indices.next().transpose()?.ok_or_else(|| {
                    Error::parse(format!(
                        "compressed bone indices ended at vertex {vertex}, slot {slot}"
                    ))
                })?;
                if weight > 31 {
                    return Err(Error::parse(format!(
                        "compressed bone weight {weight} exceeds 31"
                    )));
                }
                let vertex_weight = vertex_weights.get_mut(slot).ok_or_else(|| {
                    Error::parse(format!(
                        "compressed skin weight slot {slot} is out of range"
                    ))
                })?;
                *vertex_weight = weight as f32 / 31.0;
                let vertex_index = vertex_indices.get_mut(slot).ok_or_else(|| {
                    Error::parse(format!("compressed skin index slot {slot} is out of range"))
                })?;
                *vertex_index = u32::try_from(bone).map_err(|_| {
                    Error::parse(format!("compressed bone index {bone} exceeds u32"))
                })?;
                sum += weight;
                if sum > 31 {
                    return Err(Error::parse(format!(
                        "compressed bone weights exceed 31 at vertex {vertex}"
                    )));
                }
                if sum >= 31 {
                    completed = true;
                    break;
                }
            }
            if !completed {
                let bone = indices.next().transpose()?.ok_or_else(|| {
                    Error::parse(format!(
                        "compressed implicit bone index is missing for vertex {vertex}"
                    ))
                })?;
                let implicit_weight = vertex_weights
                    .last_mut()
                    .ok_or_else(|| Error::parse("compressed skin weight row is empty"))?;
                *implicit_weight = (31 - sum) as f32 / 31.0;
                let implicit_index = vertex_indices
                    .last_mut()
                    .ok_or_else(|| Error::parse("compressed skin index row is empty"))?;
                *implicit_index = u32::try_from(bone).map_err(|_| {
                    Error::parse(format!("compressed bone index {bone} exceeds u32"))
                })?;
            }
            self.bone_weights.push(vertex_weights);
            self.bone_indices.push(vertex_indices);
        }
        Ok(())
    }

    fn synthesize_implicit_bone_weights(&mut self) -> Result<()> {
        if self.bone_weights.is_empty() && !self.bone_indices.is_empty() {
            let channel = self.channels.get(13).ok_or_else(|| {
                Error::parse("mesh has bone indices without bone weights or a BlendIndices channel")
            })?;
            if channel.dimension != 1 {
                return Err(Error::parse(format!(
                    "mesh has bone indices without bone weights, but the BlendIndices channel dimension is {} instead of 1",
                    channel.dimension
                )));
            }
            // Rigidly skinned meshes may omit BlendWeight while retaining a
            // single BlendIndices component. Unity treats that sole influence
            // as having unit weight.
            self.bone_weights = reserve_vec(self.bone_indices.len(), "implicit bone weights")?;
            self.bone_weights
                .resize(self.bone_indices.len(), [1.0, 0.0, 0.0, 0.0]);
        }
        Ok(())
    }

    fn validate_attribute_counts(&self) -> Result<()> {
        let check = |kind: &str, actual: usize| {
            if actual != 0 && self.vertex_count != 0 && actual != self.vertex_count {
                Err(Error::parse(format!(
                    "mesh has {actual} {kind} entries for {} vertices",
                    self.vertex_count
                )))
            } else {
                Ok(())
            }
        };
        check("position", self.vertices.len())?;
        check("normal", self.normals.len())?;
        check("color", self.colors.len())?;
        check("tangent", self.tangents.len())?;
        check("bone-index", self.bone_indices.len())?;
        check("bone-weight", self.bone_weights.len())?;
        for (index, uv) in self.uv_channels.iter().enumerate() {
            if let Some(uv) = uv {
                check(&format!("UV{index}"), uv.values.len())?;
            }
        }
        Ok(())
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

#[derive(Debug, Clone, Copy)]
enum VertexComponent {
    Float(f32),
    Unsigned(u32),
    Signed(i32),
}

impl VertexComponent {
    fn as_f32(self) -> f32 {
        match self {
            Self::Float(value) => value,
            Self::Unsigned(value) => value as f32,
            Self::Signed(value) => value as f32,
        }
    }

    fn as_u32(self) -> Result<u32> {
        match self {
            Self::Unsigned(value) => Ok(value),
            Self::Signed(value) => u32::try_from(value)
                .map_err(|_| Error::parse(format!("negative vertex component {value}"))),
            Self::Float(value) if value.is_finite() && value >= 0.0 && value.fract() == 0.0 => {
                if f64::from(value) > f64::from(u32::MAX) {
                    Err(Error::parse(format!(
                        "vertex component {value} exceeds u32"
                    )))
                } else {
                    Ok(value as u32)
                }
            }
            Self::Float(value) => Err(Error::parse(format!(
                "vertex component {value} is not an unsigned integer"
            ))),
        }
    }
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

impl DecodedChannel<'_> {
    fn row(&self, vertex: usize) -> Result<[VertexComponent; 4]> {
        let vertex_offset = self
            .stream_offset
            .checked_add(
                vertex
                    .checked_mul(self.stream_stride)
                    .ok_or(Error::Overflow("vertex stream offset"))?,
            )
            .and_then(|offset| offset.checked_add(self.channel_offset))
            .ok_or(Error::Overflow("vertex channel offset"))?;
        let bytes = self
            .data
            .get(vertex_offset..vertex_offset + self.channel_size)
            .ok_or_else(|| Error::parse("vertex channel range is truncated"))?;
        let mut reader = Reader::new(bytes, self.byte_order);
        let mut row = [VertexComponent::Unsigned(0); 4];
        for component in row.iter_mut().take(self.dimension) {
            *component = match self.kind {
                ComponentKind::Float32 => VertexComponent::Float(reader.read_f32()?),
                ComponentKind::Float16 => VertexComponent::Float(reader.read_f16()?),
                ComponentKind::Unsigned8 => VertexComponent::Unsigned(u32::from(reader.read_u8()?)),
                ComponentKind::Signed8 => VertexComponent::Signed(i32::from(reader.read_i8()?)),
                ComponentKind::Unsigned16 => {
                    VertexComponent::Unsigned(u32::from(reader.read_u16()?))
                }
                ComponentKind::Signed16 => VertexComponent::Signed(i32::from(reader.read_i16()?)),
                ComponentKind::Unsigned32 => VertexComponent::Unsigned(reader.read_u32()?),
                ComponentKind::Signed32 => VertexComponent::Signed(reader.read_i32()?),
            };
        }
        Ok(row)
    }

    fn to_vec3(&self, kind: &str) -> Result<Vec<[f32; 3]>> {
        if self.dimension < 3 {
            return Err(Error::parse(format!(
                "mesh {kind} channel has dimension {}",
                self.dimension
            )));
        }
        let mut output = reserve_vec(self.vertex_count, "mesh vector attribute")?;
        for vertex in 0..self.vertex_count {
            let [x, y, z, _] = self.row(vertex)?;
            output.push([x.as_f32(), y.as_f32(), z.as_f32()]);
        }
        Ok(output)
    }

    fn to_vec4(&self, kind: &str) -> Result<Vec<[f32; 4]>> {
        if self.dimension < 4 {
            return Err(Error::parse(format!(
                "mesh {kind} channel has dimension {}",
                self.dimension
            )));
        }
        let mut output = reserve_vec(self.vertex_count, "mesh vector attribute")?;
        for vertex in 0..self.vertex_count {
            output.push(self.row(vertex)?.map(VertexComponent::as_f32));
        }
        Ok(output)
    }

    fn to_padded_vec4(&self, kind: &str) -> Result<Vec<[f32; 4]>> {
        if !(1..=4).contains(&self.dimension) {
            return Err(Error::parse(format!(
                "mesh {kind} channel has dimension {}",
                self.dimension
            )));
        }
        let mut output = reserve_vec(self.vertex_count, "mesh padded vector attribute")?;
        for vertex in 0..self.vertex_count {
            let row = self.row(vertex)?;
            let mut padded = [0.0; 4];
            for (destination, source) in padded.iter_mut().zip(row).take(self.dimension) {
                *destination = source.as_f32();
            }
            output.push(padded);
        }
        Ok(output)
    }

    fn to_padded_u32_vec4(&self, kind: &str) -> Result<Vec<[u32; 4]>> {
        if !(1..=4).contains(&self.dimension) {
            return Err(Error::parse(format!(
                "mesh {kind} channel has dimension {}",
                self.dimension
            )));
        }
        let mut output = reserve_vec(self.vertex_count, "mesh padded integer attribute")?;
        for vertex in 0..self.vertex_count {
            let row = self.row(vertex)?;
            let mut padded = [0; 4];
            for (destination, source) in padded.iter_mut().zip(row).take(self.dimension) {
                *destination = source.as_u32()?;
            }
            output.push(padded);
        }
        Ok(output)
    }

    fn to_attribute(&self) -> Result<VertexAttribute> {
        if !(1..=4).contains(&self.dimension) {
            return Err(Error::parse(format!(
                "vertex attribute dimension {} is invalid",
                self.dimension
            )));
        }
        let mut values = reserve_vec(self.vertex_count, "mesh vertex attribute")?;
        for vertex in 0..self.vertex_count {
            values.push(self.row(vertex)?.map(VertexComponent::as_f32));
        }
        Ok(VertexAttribute {
            dimension: self.dimension,
            values,
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum ComponentKind {
    Float32,
    Float16,
    Unsigned8,
    Signed8,
    Unsigned16,
    Signed16,
    Unsigned32,
    Signed32,
}

impl ComponentKind {
    fn size(self) -> usize {
        match self {
            Self::Unsigned8 | Self::Signed8 => 1,
            Self::Float16 | Self::Unsigned16 | Self::Signed16 => 2,
            Self::Float32 | Self::Unsigned32 | Self::Signed32 => 4,
        }
    }
}

fn vertex_component_kind(format: i32, version: &UnityVersion) -> Result<ComponentKind> {
    let kind = if version.major < 2017 {
        match format {
            0 => ComponentKind::Float32,
            1 => ComponentKind::Float16,
            2 | 3 => ComponentKind::Unsigned8,
            4 => ComponentKind::Unsigned32,
            _ => {
                return Err(Error::unsupported(format!(
                    "pre-2017 vertex channel format {format}"
                )));
            }
        }
    } else if version.major < 2019 {
        match format {
            0 => ComponentKind::Float32,
            1 => ComponentKind::Float16,
            2 | 3 | 7 => ComponentKind::Unsigned8,
            4 | 8 => ComponentKind::Signed8,
            5 | 9 => ComponentKind::Unsigned16,
            6 | 10 => ComponentKind::Signed16,
            11 => ComponentKind::Unsigned32,
            12 => ComponentKind::Signed32,
            _ => {
                return Err(Error::unsupported(format!("2017 vertex format {format}")));
            }
        }
    } else {
        match format {
            0 => ComponentKind::Float32,
            1 => ComponentKind::Float16,
            2 | 6 => ComponentKind::Unsigned8,
            3 | 7 => ComponentKind::Signed8,
            4 | 8 => ComponentKind::Unsigned16,
            5 | 9 => ComponentKind::Signed16,
            10 => ComponentKind::Unsigned32,
            11 => ComponentKind::Signed32,
            _ => {
                return Err(Error::unsupported(format!("vertex format {format}")));
            }
        }
    };
    Ok(kind)
}

fn decode_vertex_channel<'a>(
    data: &'a [u8],
    vertex_count: usize,
    channel: &ChannelInfo,
    stream: &StreamInfo,
    version: &UnityVersion,
    byte_order: ByteOrder,
) -> Result<DecodedChannel<'a>> {
    let dimension = channel.dimension & 0xf;
    if !(1..=4).contains(&dimension) {
        return Err(Error::parse(format!(
            "vertex channel dimension {dimension} is invalid"
        )));
    }
    let kind = vertex_component_kind(channel.format, version)?;
    let component_size = kind.size();
    let channel_size = dimension
        .checked_mul(component_size)
        .ok_or(Error::Overflow("vertex channel size"))?;
    let within_stride = channel
        .offset
        .checked_add(channel_size)
        .ok_or(Error::Overflow("vertex channel stride range"))?;
    if within_stride > stream.stride {
        return Err(Error::parse(format!(
            "vertex channel range {}..{} exceeds stream stride {}",
            channel.offset, within_stride, stream.stride
        )));
    }
    let required_end = if vertex_count == 0 {
        stream.offset
    } else {
        stream
            .offset
            .checked_add(
                (vertex_count - 1)
                    .checked_mul(stream.stride)
                    .ok_or(Error::Overflow("vertex stream range"))?,
            )
            .and_then(|offset| offset.checked_add(within_stride))
            .ok_or(Error::Overflow("vertex channel data range"))?
    };
    if required_end > data.len() {
        return Err(Error::parse(format!(
            "vertex channel needs bytes through {required_end}, but vertex data has {}",
            data.len()
        )));
    }
    Ok(DecodedChannel {
        dimension,
        data,
        vertex_count,
        stream_offset: stream.offset,
        stream_stride: stream.stride,
        channel_offset: channel.offset,
        channel_size,
        kind,
        byte_order,
    })
}

fn parse_channels(vertex_data: &Value, limits: Limits) -> Result<Vec<ChannelInfo>> {
    let values = vertex_data
        .get_array("m_Channels")
        .ok_or_else(|| Error::parse("VertexData is missing m_Channels"))?;
    check_limit(
        "mesh vertex channel count",
        values.len(),
        limits.max_collection_len,
    )?;
    let mut channels = reserve_vec(values.len(), "mesh vertex channels")?;
    for value in values {
        ensure_struct(value, "ChannelInfo")?;
        channels.push(ChannelInfo {
            stream: required_usize(value, "stream", "vertex channel stream")?,
            offset: required_usize(value, "offset", "vertex channel offset")?,
            format: required_i32(value, "format", "vertex channel format")?,
            dimension: required_usize(value, "dimension", "vertex channel dimension")?,
        });
    }
    Ok(channels)
}

fn parse_stream_array(vertex_data: &Value, limits: Limits) -> Result<Vec<StreamInfo>> {
    let values = vertex_data
        .get_array("m_Streams")
        .ok_or_else(|| Error::parse("VertexData is missing m_Streams"))?;
    check_limit(
        "mesh vertex stream count",
        values.len(),
        limits.max_collection_len,
    )?;
    let mut streams = reserve_vec(values.len(), "mesh vertex streams")?;
    for value in values {
        streams.push(parse_stream(value)?);
    }
    Ok(streams)
}

fn parse_legacy_streams(vertex_data: &Value) -> Result<Vec<StreamInfo>> {
    let mut streams = reserve_vec(4, "legacy mesh vertex streams")?;
    for index in 0..4 {
        let field = format!("m_Streams_{index}_");
        let value = vertex_data
            .get(&field)
            .ok_or_else(|| Error::parse(format!("VertexData is missing {field}")))?;
        streams.push(parse_stream(value)?);
    }
    Ok(streams)
}

fn parse_stream(value: &Value) -> Result<StreamInfo> {
    ensure_struct(value, "StreamInfo")?;
    Ok(StreamInfo {
        channel_mask: required_u32(value, "channelMask", "vertex stream channel mask")?,
        offset: required_usize(value, "offset", "vertex stream offset")?,
        stride: required_usize(value, "stride", "vertex stream stride")?,
        divider_op: value.get_u32("dividerOp").unwrap_or(0),
        frequency: value.get_u32("frequency").unwrap_or(0),
    })
}

fn derive_legacy_channels(
    streams: &[StreamInfo],
    version: &UnityVersion,
) -> Result<Vec<ChannelInfo>> {
    let mut channels = vec![
        ChannelInfo {
            stream: 0,
            offset: 0,
            format: 0,
            dimension: 0,
        };
        6
    ];
    for (stream_index, stream) in streams.iter().enumerate() {
        let mut offset = 0usize;
        for channel_index in 0..6 {
            if stream.channel_mask & (1_u32 << channel_index) == 0 {
                continue;
            }
            let (format, dimension) = match channel_index {
                0 | 1 => (0, 3),
                2 => (2, 4),
                3 | 4 => (0, 2),
                5 => (0, 4),
                _ => return Err(Error::parse("invalid legacy vertex channel")),
            };
            let component_size = vertex_component_kind(format, version)?.size();
            let channel = channels
                .get_mut(channel_index)
                .ok_or_else(|| Error::parse("invalid legacy channel index"))?;
            *channel = ChannelInfo {
                stream: stream_index,
                offset,
                format,
                dimension,
            };
            offset = offset
                .checked_add(
                    dimension
                        .checked_mul(component_size)
                        .ok_or(Error::Overflow("legacy vertex channel size"))?,
                )
                .ok_or(Error::Overflow("legacy vertex channel offset"))?;
        }
    }
    Ok(channels)
}

fn derive_streams(
    channels: &[ChannelInfo],
    vertex_count: usize,
    version: &UnityVersion,
    limits: Limits,
) -> Result<Vec<StreamInfo>> {
    let stream_count = channels
        .iter()
        .map(|channel| channel.stream)
        .max()
        .map_or(0, |maximum| maximum.saturating_add(1));
    check_limit(
        "mesh vertex stream count",
        stream_count,
        limits.max_collection_len,
    )?;
    let mut streams = reserve_vec(stream_count, "mesh vertex streams")?;
    let mut offset = 0usize;
    for stream_index in 0..stream_count {
        let mut channel_mask = 0_u32;
        let mut stride = 0usize;
        for (channel_index, channel) in channels.iter().enumerate() {
            if channel.stream != stream_index || channel.dimension == 0 {
                continue;
            }
            if channel_index >= 32 {
                return Err(Error::unsupported(format!(
                    "vertex channel mask index {channel_index}"
                )));
            }
            channel_mask |= 1_u32 << channel_index;
            let component_size = vertex_component_kind(channel.format, version)?.size();
            stride = stride
                .checked_add(
                    (channel.dimension & 0xf)
                        .checked_mul(component_size)
                        .ok_or(Error::Overflow("vertex stream stride"))?,
                )
                .ok_or(Error::Overflow("vertex stream stride"))?;
        }
        streams.push(StreamInfo {
            channel_mask,
            offset,
            stride,
            divider_op: 0,
            frequency: 0,
        });
        offset = offset
            .checked_add(
                vertex_count
                    .checked_mul(stride)
                    .ok_or(Error::Overflow("vertex stream size"))?,
            )
            .ok_or(Error::Overflow("vertex stream offset"))?;
        offset = align_up(offset, 16, "vertex stream alignment")?;
    }
    Ok(streams)
}

fn parse_submeshes(root: &Value, version: &UnityVersion, limits: Limits) -> Result<Vec<SubMesh>> {
    let values = root
        .get_array("m_SubMeshes")
        .ok_or_else(|| Error::parse("Mesh is missing m_SubMeshes"))?;
    check_limit(
        "mesh submesh count",
        values.len(),
        limits.max_collection_len,
    )?;
    let mut submeshes = reserve_vec(values.len(), "mesh submeshes")?;
    for value in values {
        ensure_struct(value, "SubMesh")?;
        let topology = if let Some(topology) = value.get_i32("topology") {
            MeshTopology(topology)
        } else if value
            .get_u32("isTriStrip")
            .unwrap_or(u32::from(version.major < 4))
            != 0
        {
            MeshTopology::TRIANGLE_STRIP
        } else {
            MeshTopology::TRIANGLES
        };
        submeshes.push(SubMesh {
            first_byte: required_usize(value, "firstByte", "submesh first byte")?,
            index_count: required_usize(value, "indexCount", "submesh index count")?,
            topology,
            base_vertex: value.get_u32("baseVertex").unwrap_or(0),
            first_vertex: value.get_u32("firstVertex").unwrap_or(0),
            vertex_count: value.get_u32("vertexCount").unwrap_or(0),
        });
    }
    Ok(submeshes)
}

fn determine_index_width(root: &Value, version: &UnityVersion) -> Result<bool> {
    if let Some(value) = root.get("m_Use16BitIndices") {
        return boolish(value).ok_or_else(|| Error::parse("m_Use16BitIndices is not numeric"));
    }
    let mesh_compression = root.get_i32("m_MeshCompression").unwrap_or(0);
    if version_at_least(version, 2017, 4)
        || (version.major == 2017 && version.minor == 3 && mesh_compression == 0)
    {
        return Ok(root.get_i32("m_IndexFormat").unwrap_or(0) == 0);
    }
    Ok(true)
}

fn has_external_vertex_stream(root: &Value) -> bool {
    root.get("m_StreamData").is_some_and(|stream| {
        let path_present = stream
            .get("path")
            .and_then(Value::as_unity_string)
            .is_some_and(|path| !path.is_empty());
        path_present && stream.get_u64("size").unwrap_or(0) > 0
    })
}

fn check_streamed_size(root: &Value, data: &[u8]) -> Result<()> {
    let Some(stream) = root.get("m_StreamData") else {
        return Ok(());
    };
    let Some(size) = stream.get_u64("size") else {
        return Ok(());
    };
    let size = usize::try_from(size).map_err(|_| Error::Overflow("streamed vertex data size"))?;
    if data.len() < size {
        return Err(Error::parse(format!(
            "resolved vertex stream has {} bytes, declared size is {size}",
            data.len()
        )));
    }
    Ok(())
}

fn parse_vec3_array(values: &[Value], limits: Limits, kind: &'static str) -> Result<Vec<[f32; 3]>> {
    check_limit(kind, values.len(), limits.max_array_len)?;
    let mut output = reserve_vec(values.len(), kind)?;
    for value in values {
        output.push(parse_named_vector3(value)?);
    }
    Ok(output)
}

fn parse_vec4_array(values: &[Value], limits: Limits, kind: &'static str) -> Result<Vec<[f32; 4]>> {
    check_limit(kind, values.len(), limits.max_array_len)?;
    let mut output = reserve_vec(values.len(), kind)?;
    for value in values {
        output.push(parse_named_vector4(value)?);
    }
    Ok(output)
}

fn parse_legacy_uv(
    values: &[Value],
    limits: Limits,
    kind: &'static str,
) -> Result<VertexAttribute> {
    check_limit(kind, values.len(), limits.max_array_len)?;
    let mut output = reserve_vec(values.len(), kind)?;
    for value in values {
        let [x, y] = parse_named_vector2(value)?;
        output.push([x, y, 0.0, 0.0]);
    }
    Ok(VertexAttribute {
        dimension: 2,
        values: output,
    })
}

fn parse_named_vector2(value: &Value) -> Result<[f32; 2]> {
    if let Some(values) = value.as_array() {
        return Ok([
            number_at(values, 0, "vector x")?,
            number_at(values, 1, "vector y")?,
        ]);
    }
    Ok([
        required_number(value, "x", "vector x")?,
        required_number(value, "y", "vector y")?,
    ])
}

fn parse_named_vector3(value: &Value) -> Result<[f32; 3]> {
    if let Some(values) = value.as_array() {
        return Ok([
            number_at(values, 0, "vector x")?,
            number_at(values, 1, "vector y")?,
            number_at(values, 2, "vector z")?,
        ]);
    }
    Ok([
        required_number(value, "x", "vector x")?,
        required_number(value, "y", "vector y")?,
        required_number(value, "z", "vector z")?,
    ])
}

fn parse_named_vector4(value: &Value) -> Result<[f32; 4]> {
    if let Some(values) = value.as_array() {
        return Ok([
            number_at(values, 0, "vector x")?,
            number_at(values, 1, "vector y")?,
            number_at(values, 2, "vector z")?,
            number_at(values, 3, "vector w")?,
        ]);
    }
    Ok([
        required_number(value, "x", "vector x")?,
        required_number(value, "y", "vector y")?,
        required_number(value, "z", "vector z")?,
        required_number(value, "w", "vector w")?,
    ])
}

fn color_component(value: &Value, field: &str) -> Result<f32> {
    let component = required_number(value, field, "color component")?;
    Ok(component / 255.0)
}

fn packed_from_field<'a>(
    value: &'a Value,
    field: &str,
    limits: Limits,
) -> Result<PackedBitVectorView<'a>> {
    let Some(value) = value.get(field) else {
        return Ok(empty_packed_vector());
    };
    if matches!(value, Value::Null) {
        return Ok(empty_packed_vector());
    }
    let packed = PackedBitVectorView::from_value(value)?;
    check_limit(
        "PackedBitVector item count",
        packed.num_items,
        limits.max_array_len,
    )?;
    check_limit(
        "PackedBitVector data size",
        packed.data_len(),
        limits.max_input_size,
    )?;
    Ok(packed)
}

fn empty_packed_vector() -> PackedBitVectorView<'static> {
    PackedBitVectorView::empty()
}

fn next_packed<T>(
    values: &mut impl Iterator<Item = Result<T>>,
    truncated: &'static str,
) -> Result<T> {
    values
        .next()
        .transpose()?
        .ok_or_else(|| Error::parse(truncated))
}

fn unpack_float_vec3(
    packed: &PackedBitVectorView<'_>,
    count: usize,
    kind: &'static str,
    limits: &Limits,
) -> Result<Vec<[f32; 3]>> {
    let item_count = count
        .checked_mul(3)
        .ok_or(Error::Overflow("packed vec3 item count"))?;
    let mut values = packed.iter_floats_range(0, item_count, limits)?;
    let mut output = reserve_vec(count, kind)?;
    for _ in 0..count {
        let x = next_packed(&mut values, "packed vec3 row is truncated")?;
        let y = next_packed(&mut values, "packed vec3 row is truncated")?;
        let z = next_packed(&mut values, "packed vec3 row is truncated")?;
        output.push([x, y, z]);
    }
    Ok(output)
}

fn unpack_float_vec4(
    packed: &PackedBitVectorView<'_>,
    count: usize,
    kind: &'static str,
    limits: &Limits,
) -> Result<Vec<[f32; 4]>> {
    let item_count = count
        .checked_mul(4)
        .ok_or(Error::Overflow("packed vec4 item count"))?;
    let mut values = packed.iter_floats_range(0, item_count, limits)?;
    let mut output = reserve_vec(count, kind)?;
    for _ in 0..count {
        let x = next_packed(&mut values, "packed vec4 row is truncated")?;
        let y = next_packed(&mut values, "packed vec4 row is truncated")?;
        let z = next_packed(&mut values, "packed vec4 row is truncated")?;
        let w = next_packed(&mut values, "packed vec4 row is truncated")?;
        output.push([x, y, z, w]);
    }
    Ok(output)
}

fn unpack_float_attribute(
    packed: &PackedBitVectorView<'_>,
    start: usize,
    dimension: usize,
    count: usize,
    kind: &'static str,
    limits: &Limits,
) -> Result<VertexAttribute> {
    if !(1..=4).contains(&dimension) {
        return Err(Error::parse(format!(
            "{kind} dimension {dimension} is invalid"
        )));
    }
    let expected = count
        .checked_mul(dimension)
        .ok_or(Error::Overflow("vertex attribute item count"))?;
    let mut values = packed.iter_floats_range(start, expected, limits)?;
    let mut rows = reserve_vec(count, kind)?;
    for _ in 0..count {
        let mut row = [0.0; 4];
        for component in row
            .get_mut(..dimension)
            .ok_or_else(|| Error::parse("invalid vertex attribute dimension"))?
        {
            *component = next_packed(&mut values, "compressed vertex attribute is truncated")?;
        }
        rows.push(row);
    }
    Ok(VertexAttribute {
        dimension,
        values: rows,
    })
}

fn normalize3(x: f32, y: f32, z: f32) -> (f32, f32, f32) {
    let length = (x * x + y * y + z * z).sqrt();
    if length > 0.00001 {
        let inverse = 1.0 / length;
        (x * inverse, y * inverse, z * inverse)
    } else {
        (0.0, 0.0, 0.0)
    }
}

fn triangle_capacity(topology: MeshTopology, index_count: usize) -> Result<usize> {
    match topology {
        MeshTopology::TRIANGLES => {
            if !index_count.is_multiple_of(3) {
                return Err(Error::parse(format!(
                    "triangle submesh has {index_count} indices, which is not divisible by 3"
                )));
            }
            Ok(index_count / 3)
        }
        MeshTopology::TRIANGLE_STRIP => Ok(index_count.saturating_sub(2)),
        MeshTopology::QUADS => {
            if !index_count.is_multiple_of(4) {
                return Err(Error::parse(format!(
                    "quad submesh has {index_count} indices, which is not divisible by 4"
                )));
            }
            Ok(index_count / 2)
        }
        topology => Err(Error::unsupported(format!(
            "triangle expansion for mesh topology {topology}"
        ))),
    }
}

fn push_obj_index(output: &mut String, buffer: &mut String, index: u32) {
    buffer.clear();
    write!(buffer, "{index}").expect("writing to a String cannot fail");
    output.push_str(buffer);
    output.push('/');
    output.push_str(buffer);
    output.push('/');
    output.push_str(buffer);
}

fn push_obj_float(output: &mut String, buffer: &mut String, value: f32) {
    if !value.is_finite() {
        output.push('0');
        return;
    }
    if value == 0.0 {
        if value.is_sign_negative() {
            output.push_str("-0");
        } else {
            output.push('0');
        }
        return;
    }

    let value = f64::from(value);
    buffer.clear();
    write!(buffer, "{value:.8E}").expect("writing to a String cannot fail");
    let Some((mantissa, exponent_text)) = buffer.split_once('E') else {
        output.push_str(buffer);
        return;
    };
    let Ok(exponent) = exponent_text.parse::<i32>() else {
        output.push_str(buffer);
        return;
    };
    if !(-4..9).contains(&exponent) {
        output.push_str(mantissa.trim_end_matches('0').trim_end_matches('.'));
        output.push('E');
        write!(output, "{exponent:+03}").expect("writing to a String cannot fail");
    } else {
        let decimal_places = usize::try_from(8 - exponent).unwrap_or(0);
        buffer.clear();
        write!(buffer, "{value:.decimal_places$}").expect("writing to a String cannot fail");
        if buffer.contains('.') {
            output.push_str(buffer.trim_end_matches('0').trim_end_matches('.'));
        } else {
            output.push_str(buffer);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{Field, UnityString};

    fn object(fields: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
        Value::Struct(
            fields
                .into_iter()
                .map(|(name, value)| Field::new(name, value))
                .collect(),
        )
    }

    fn uint(value: u64) -> Value {
        Value::UInt(value)
    }

    fn float(value: f32) -> Value {
        Value::Float32(value)
    }

    fn matrix4x4(rows: [[f32; 4]; 4]) -> Value {
        const FIELDS: [&str; 16] = [
            "e00", "e01", "e02", "e03", "e10", "e11", "e12", "e13", "e20", "e21", "e22", "e23",
            "e30", "e31", "e32", "e33",
        ];
        object(
            FIELDS
                .into_iter()
                .zip(rows.into_iter().flatten())
                .map(|(field, value)| (field, float(value))),
        )
    }

    fn version(text: &str) -> UnityVersion {
        UnityVersion::parse(text).unwrap()
    }

    fn submesh(topology: MeshTopology, index_count: u64) -> Value {
        object([
            ("firstByte", uint(0)),
            ("indexCount", uint(index_count)),
            ("topology", Value::Int(i64::from(topology.value()))),
            ("baseVertex", uint(0)),
            ("firstVertex", uint(0)),
            ("vertexCount", uint(3)),
        ])
    }

    fn empty_mesh_fields(name: &str, index_buffer: Vec<u8>, submeshes: Vec<Value>) -> Vec<Field> {
        vec![
            Field::new("m_Name", Value::String(UnityString::from(name))),
            Field::new("m_SubMeshes", Value::Array(submeshes)),
            Field::new("m_IndexBuffer", Value::Bytes(index_buffer)),
            Field::new("m_MeshCompression", uint(0)),
            Field::new("m_IndexFormat", uint(0)),
        ]
    }

    fn packed_value(values: &[u64], bit_size: u8, range: Option<f32>, start: Option<f32>) -> Value {
        let bit_count = values.len() * usize::from(bit_size);
        let mut data = vec![0_u8; bit_count.div_ceil(8)];
        for (item, value) in values.iter().copied().enumerate() {
            for bit in 0..usize::from(bit_size) {
                if value & (1_u64 << bit) != 0 {
                    let absolute_bit = item * usize::from(bit_size) + bit;
                    data[absolute_bit / 8] |= 1_u8 << (absolute_bit % 8);
                }
            }
        }
        let mut fields = vec![
            ("m_NumItems", uint(values.len() as u64)),
            ("m_BitSize", uint(u64::from(bit_size))),
            ("m_Data", Value::Bytes(data)),
        ];
        if let Some(range) = range {
            fields.push(("m_Range", float(range)));
        }
        if let Some(start) = start {
            fields.push(("m_Start", float(start)));
        }
        object(fields)
    }

    #[test]
    fn packed_vectors_cross_byte_boundaries_and_scale_floats() {
        let packed = PackedBitVector {
            num_items: 3,
            range: Some(1.0),
            start: Some(-1.0),
            data: vec![0b1110_0001, 0b0000_0101],
            bit_size: 5,
        };
        assert_eq!(packed.unpack_ints().unwrap(), vec![1, 15, 1]);
        let floats = packed
            .unpack_floats_range(1, 1, &Limits::default())
            .unwrap();
        assert!((floats[0] - (-1.0 + 15.0 / 31.0)).abs() < 1e-6);

        let constant = PackedBitVector {
            num_items: 2,
            range: Some(0.0),
            start: Some(3.5),
            data: Vec::new(),
            bit_size: 0,
        };
        assert_eq!(constant.unpack_floats().unwrap(), vec![3.5, 3.5]);
    }

    #[test]
    fn decodes_modern_interleaved_vertex_data() {
        let mut vertex_bytes = Vec::new();
        for (position, uv) in [
            ([1.0_f32, 2.0, 3.0], [0.0_f32, 0.0]),
            ([4.0, 5.0, 6.0], [1.0, 0.0]),
            ([7.0, 8.0, 9.0], [0.0, 1.0]),
        ] {
            for value in position.into_iter().chain(uv) {
                vertex_bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        let channels = vec![
            object([
                ("stream", uint(0)),
                ("offset", uint(0)),
                ("format", uint(0)),
                ("dimension", uint(3)),
            ]),
            object([
                ("stream", uint(0)),
                ("offset", uint(12)),
                ("format", uint(0)),
                ("dimension", uint(0)),
            ]),
            object([
                ("stream", uint(0)),
                ("offset", uint(0)),
                ("format", uint(0)),
                ("dimension", uint(0)),
            ]),
            object([
                ("stream", uint(0)),
                ("offset", uint(0)),
                ("format", uint(0)),
                ("dimension", uint(0)),
            ]),
            object([
                ("stream", uint(0)),
                ("offset", uint(12)),
                ("format", uint(0)),
                ("dimension", uint(2)),
            ]),
        ];
        let vertex_data = object([
            ("m_VertexCount", uint(3)),
            ("m_Channels", Value::Array(channels)),
            ("m_DataSize", Value::Bytes(vertex_bytes)),
        ]);
        let mut fields = empty_mesh_fields(
            "Modern",
            vec![0, 0, 1, 0, 2, 0],
            vec![submesh(MeshTopology::TRIANGLES, 3)],
        );
        fields.push(Field::new("m_VertexData", vertex_data));
        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("2020.3.0f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();
        assert_eq!(
            mesh.vertices,
            vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]]
        );
        let uv = mesh.uv_channels[0].as_ref().unwrap();
        assert_eq!(uv.dimension, 2);
        assert_eq!(uv.values[2][..2], [0.0, 1.0]);
        assert_eq!(mesh.triangles().unwrap(), vec![vec![[0, 1, 2]]]);
    }

    #[test]
    fn modern_bone_channels_zero_pad_short_serialized_dimensions() {
        let mut vertex_bytes = Vec::new();
        for (weights, bone_index) in [([0.75_f32, 0.25], 7_u32), ([1.0, 0.0], 42)] {
            for weight in weights {
                vertex_bytes.extend_from_slice(&weight.to_le_bytes());
            }
            vertex_bytes.extend_from_slice(&bone_index.to_le_bytes());
        }

        let mut channels = (0..14)
            .map(|_| {
                object([
                    ("stream", uint(0)),
                    ("offset", uint(0)),
                    ("format", uint(0)),
                    ("dimension", uint(0)),
                ])
            })
            .collect::<Vec<_>>();
        channels[12] = object([
            ("stream", uint(0)),
            ("offset", uint(0)),
            ("format", uint(0)),
            ("dimension", uint(2)),
        ]);
        channels[13] = object([
            ("stream", uint(0)),
            ("offset", uint(8)),
            ("format", uint(10)),
            ("dimension", uint(1)),
        ]);
        let vertex_data = object([
            ("m_VertexCount", uint(2)),
            ("m_Channels", Value::Array(channels)),
            ("m_DataSize", Value::Bytes(vertex_bytes)),
        ]);
        let mut fields = empty_mesh_fields("ShortBones", Vec::new(), Vec::new());
        fields.push(Field::new("m_VertexData", vertex_data));

        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("2022.3.62f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();

        assert_eq!(
            mesh.bone_weights,
            vec![[0.75, 0.25, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]]
        );
        assert_eq!(mesh.bone_indices, vec![[7, 0, 0, 0], [42, 0, 0, 0]]);
    }

    #[test]
    fn modern_two_influence_bone_channels_preserve_both_slots_and_zero_pad() {
        let mut vertex_bytes = Vec::new();
        for (weights, bone_indices) in [([0.75_f32, 0.25], [7_u32, 8]), ([0.6, 0.4], [42, 43])] {
            for weight in weights {
                vertex_bytes.extend_from_slice(&weight.to_le_bytes());
            }
            for bone_index in bone_indices {
                vertex_bytes.extend_from_slice(&bone_index.to_le_bytes());
            }
        }

        let mut channels = (0..14)
            .map(|_| {
                object([
                    ("stream", uint(0)),
                    ("offset", uint(0)),
                    ("format", uint(0)),
                    ("dimension", uint(0)),
                ])
            })
            .collect::<Vec<_>>();
        channels[12] = object([
            ("stream", uint(0)),
            ("offset", uint(0)),
            ("format", uint(0)),
            ("dimension", uint(2)),
        ]);
        channels[13] = object([
            ("stream", uint(0)),
            ("offset", uint(8)),
            ("format", uint(10)),
            ("dimension", uint(2)),
        ]);
        let vertex_data = object([
            ("m_VertexCount", uint(2)),
            ("m_Channels", Value::Array(channels)),
            ("m_DataSize", Value::Bytes(vertex_bytes)),
        ]);
        let mut fields = empty_mesh_fields("TwoInfluenceSkin", Vec::new(), Vec::new());
        fields.push(Field::new("m_VertexData", vertex_data));

        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("6000.0.68f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();

        assert_eq!(
            mesh.bone_weights,
            vec![[0.75, 0.25, 0.0, 0.0], [0.6, 0.4, 0.0, 0.0]]
        );
        assert_eq!(mesh.bone_indices, vec![[7, 8, 0, 0], [42, 43, 0, 0]]);
    }

    #[test]
    fn modern_root_bind_poses_are_decoded_as_four_by_four_matrices() {
        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let transformed = [
            [1.0, 2.0, 3.0, 4.0],
            [5.0, 6.0, 7.0, 8.0],
            [9.0, 10.0, 11.0, 12.0],
            [13.0, 14.0, 15.0, 16.0],
        ];
        let mut fields = empty_mesh_fields("BindPoses", Vec::new(), Vec::new());
        fields.push(Field::new(
            "m_BindPose",
            Value::Array(vec![matrix4x4(identity), matrix4x4(transformed)]),
        ));

        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("2022.3.62f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();

        assert_eq!(mesh.bind_poses, vec![identity, transformed]);
    }

    #[test]
    fn modern_bone_indices_without_weights_get_an_implicit_unit_weight() {
        let mut channels = (0..14)
            .map(|_| {
                object([
                    ("stream", uint(0)),
                    ("offset", uint(0)),
                    ("format", uint(0)),
                    ("dimension", uint(0)),
                ])
            })
            .collect::<Vec<_>>();
        channels[13] = object([
            ("stream", uint(2)),
            ("offset", uint(0)),
            ("format", uint(10)),
            ("dimension", uint(1)),
        ]);
        let vertex_data = object([
            ("m_VertexCount", uint(2)),
            ("m_Channels", Value::Array(channels)),
            (
                "m_DataSize",
                Value::Bytes([7_u32, 42].into_iter().flat_map(u32::to_le_bytes).collect()),
            ),
        ]);
        let mut fields = empty_mesh_fields("RigidSkin", Vec::new(), Vec::new());
        fields.push(Field::new("m_VertexData", vertex_data));

        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("2022.3.62f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();

        assert_eq!(mesh.bone_indices, vec![[7, 0, 0, 0], [42, 0, 0, 0]]);
        assert_eq!(
            mesh.bone_weights,
            vec![[1.0, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]]
        );
    }

    #[test]
    fn multi_component_bone_indices_without_weights_are_rejected() {
        let mut channels = (0..14)
            .map(|_| {
                object([
                    ("stream", uint(0)),
                    ("offset", uint(0)),
                    ("format", uint(0)),
                    ("dimension", uint(0)),
                ])
            })
            .collect::<Vec<_>>();
        channels[13] = object([
            ("stream", uint(2)),
            ("offset", uint(0)),
            ("format", uint(10)),
            ("dimension", uint(2)),
        ]);
        let vertex_data = object([
            ("m_VertexCount", uint(1)),
            ("m_Channels", Value::Array(channels)),
            (
                "m_DataSize",
                Value::Bytes([7_u32, 42].into_iter().flat_map(u32::to_le_bytes).collect()),
            ),
        ]);
        let mut fields = empty_mesh_fields("AmbiguousSkin", Vec::new(), Vec::new());
        fields.push(Field::new("m_VertexData", vertex_data));

        let error = Mesh::from_value(
            &Value::Struct(fields),
            &version("2022.3.62f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap_err();

        assert!(error.to_string().contains("dimension is 2 instead of 1"));
    }

    #[test]
    fn padded_bone_channels_accept_only_dimensions_one_through_four() {
        for dimension in 1..=4 {
            let float_data = [1.0_f32, 2.0, 3.0, 4.0]
                .into_iter()
                .take(dimension)
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>();
            let floats = DecodedChannel {
                dimension,
                data: &float_data,
                vertex_count: 1,
                stream_offset: 0,
                stream_stride: float_data.len(),
                channel_offset: 0,
                channel_size: float_data.len(),
                kind: ComponentKind::Float32,
                byte_order: ByteOrder::Little,
            };
            let integer_data = [10_u32, 20, 30, 40]
                .into_iter()
                .take(dimension)
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>();
            let integers = DecodedChannel {
                dimension,
                data: &integer_data,
                vertex_count: 1,
                stream_offset: 0,
                stream_stride: integer_data.len(),
                channel_offset: 0,
                channel_size: integer_data.len(),
                kind: ComponentKind::Unsigned32,
                byte_order: ByteOrder::Little,
            };

            let mut expected_floats = [0.0; 4];
            expected_floats[..dimension].copy_from_slice(&[1.0, 2.0, 3.0, 4.0][..dimension]);
            let mut expected_integers = [0; 4];
            expected_integers[..dimension].copy_from_slice(&[10, 20, 30, 40][..dimension]);
            assert_eq!(
                floats.to_padded_vec4("bone weights").unwrap(),
                vec![expected_floats]
            );
            assert_eq!(
                integers.to_padded_u32_vec4("bone indices").unwrap(),
                vec![expected_integers]
            );
        }

        for dimension in [0, 5] {
            let channel = DecodedChannel {
                dimension,
                data: &[],
                vertex_count: 0,
                stream_offset: 0,
                stream_stride: 0,
                channel_offset: 0,
                channel_size: 0,
                kind: ComponentKind::Float32,
                byte_order: ByteOrder::Little,
            };
            assert!(channel.to_padded_vec4("bone weights").is_err());
            assert!(channel.to_padded_u32_vec4("bone indices").is_err());
        }
    }

    #[test]
    fn version_four_streams_respect_big_endian_components() {
        let mut data = Vec::new();
        for value in [1.0_f32, 2.0, 3.0] {
            data.extend_from_slice(&value.to_be_bytes());
        }
        let channel = object([
            ("stream", uint(0)),
            ("offset", uint(0)),
            ("format", uint(0)),
            ("dimension", uint(3)),
        ]);
        let stream = object([
            ("channelMask", uint(1)),
            ("offset", uint(0)),
            ("stride", uint(12)),
        ]);
        let vertex_data = object([
            ("m_VertexCount", uint(1)),
            ("m_Channels", Value::Array(vec![channel])),
            ("m_Streams", Value::Array(vec![stream])),
            ("m_DataSize", Value::Bytes(data)),
        ]);
        let mut fields = empty_mesh_fields("Big", Vec::new(), Vec::new());
        fields.push(Field::new("m_VertexData", vertex_data));
        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("4.7.0f1"),
            ByteOrder::Big,
            None,
        )
        .unwrap();
        assert_eq!(mesh.vertices, vec![[1.0, 2.0, 3.0]]);
    }

    #[test]
    fn pre_four_vertex_streams_are_derived_from_channel_masks() {
        let mut data = Vec::new();
        for value in [1.0_f32, 2.0, 3.0] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        let active_stream = object([
            ("channelMask", uint(1)),
            ("offset", uint(0)),
            ("stride", uint(12)),
        ]);
        let empty_stream = || {
            object([
                ("channelMask", uint(0)),
                ("offset", uint(16)),
                ("stride", uint(0)),
            ])
        };
        let vertex_data = object([
            ("m_VertexCount", uint(1)),
            ("m_Streams_0_", active_stream),
            ("m_Streams_1_", empty_stream()),
            ("m_Streams_2_", empty_stream()),
            ("m_Streams_3_", empty_stream()),
            ("m_DataSize", Value::Bytes(data)),
        ]);
        let mut fields = empty_mesh_fields("Pre4", Vec::new(), Vec::new());
        fields.push(Field::new("m_VertexData", vertex_data));
        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("3.5.0f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();
        assert_eq!(mesh.vertices, vec![[1.0, 2.0, 3.0]]);
        assert_eq!(mesh.channels.len(), 6);
        assert_eq!(mesh.streams.len(), 4);
    }

    #[test]
    fn resolved_streamed_vertex_bytes_replace_empty_inline_data() {
        let mut streamed = Vec::new();
        for value in [4.0_f32, 5.0, 6.0] {
            streamed.extend_from_slice(&value.to_le_bytes());
        }
        let channel = object([
            ("stream", uint(0)),
            ("offset", uint(0)),
            ("format", uint(0)),
            ("dimension", uint(3)),
        ]);
        let vertex_data = object([
            ("m_VertexCount", uint(1)),
            ("m_Channels", Value::Array(vec![channel])),
            ("m_DataSize", Value::Bytes(Vec::new())),
        ]);
        let stream_data = object([
            (
                "path",
                Value::String(UnityString::from("archive:/mesh.resS")),
            ),
            ("offset", uint(128)),
            ("size", uint(streamed.len() as u64)),
        ]);
        let mut fields = empty_mesh_fields("Streamed", Vec::new(), Vec::new());
        fields.push(Field::new("m_VertexData", vertex_data));
        fields.push(Field::new("m_StreamData", stream_data));
        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("2020.3.0f1"),
            ByteOrder::Little,
            Some(&streamed),
        )
        .unwrap();
        assert_eq!(mesh.vertices, vec![[4.0, 5.0, 6.0]]);
    }

    #[test]
    fn compressed_mesh_overrides_vertices_and_indices() {
        let compressed = object([
            (
                "m_Vertices",
                packed_value(&[0, 0, 0, 255, 0, 0, 0, 255, 0], 8, Some(1.0), Some(0.0)),
            ),
            ("m_Triangles", packed_value(&[0, 1, 2], 2, None, None)),
        ]);
        let mut fields = empty_mesh_fields(
            "Compressed",
            Vec::new(),
            vec![submesh(MeshTopology::TRIANGLES, 3)],
        );
        fields.push(Field::new("m_CompressedMesh", compressed));
        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("2020.3.0f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();
        assert_eq!(
            mesh.vertices,
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
        );
        assert_eq!(mesh.index_buffer, vec![0, 1, 2]);
        assert_eq!(mesh.triangles().unwrap(), vec![vec![[0, 1, 2]]]);
    }

    #[test]
    fn compressed_mesh_streams_attributes_signs_and_skin_directly() {
        let compressed = object([
            (
                "m_Vertices",
                packed_value(&[0, 0, 0, 31, 0, 0], 5, Some(1.0), Some(0.0)),
            ),
            (
                "m_UV",
                packed_value(&[0, 0, 1, 0, 0, 1, 1, 1], 1, Some(1.0), Some(0.0)),
            ),
            ("m_Normals", packed_value(&[0; 4], 0, Some(0.0), Some(0.0))),
            ("m_NormalSigns", packed_value(&[1, 0], 1, None, None)),
            ("m_Tangents", packed_value(&[0; 4], 0, Some(0.0), Some(0.0))),
            ("m_TangentSigns", packed_value(&[1, 1, 0, 0], 1, None, None)),
            (
                "m_FloatColors",
                packed_value(&[0; 8], 0, Some(0.0), Some(0.25)),
            ),
            ("m_Weights", packed_value(&[31, 15, 16], 5, None, None)),
            ("m_BoneIndices", packed_value(&[7, 8, 9], 4, None, None)),
            ("m_Triangles", packed_value(&[0, 1, 0], 1, None, None)),
        ]);
        let mut fields = empty_mesh_fields(
            "CompressedAttributes",
            Vec::new(),
            vec![submesh(MeshTopology::TRIANGLES, 3)],
        );
        fields.push(Field::new("m_CompressedMesh", compressed));

        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("2020.3.0f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();

        assert_eq!(mesh.vertices, vec![[0.0; 3], [1.0, 0.0, 0.0]]);
        assert_eq!(
            mesh.uv_channels[0].as_ref().unwrap().values,
            vec![[0.0, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0],]
        );
        assert_eq!(
            mesh.uv_channels[1].as_ref().unwrap().values,
            vec![[0.0, 1.0, 0.0, 0.0], [1.0, 1.0, 0.0, 0.0],]
        );
        assert_eq!(mesh.normals, vec![[0.0, 0.0, 1.0], [0.0, 0.0, -1.0]]);
        assert_eq!(
            mesh.tangents,
            vec![[0.0, 0.0, 1.0, 1.0], [0.0, 0.0, -1.0, -1.0]]
        );
        assert_eq!(mesh.colors, vec![[0.25; 4]; 2]);
        assert_eq!(mesh.bone_indices, vec![[7, 0, 0, 0], [8, 9, 0, 0]]);
        assert_eq!(
            mesh.bone_weights,
            vec![[1.0, 0.0, 0.0, 0.0], [15.0 / 31.0, 16.0 / 31.0, 0.0, 0.0]]
        );
        assert_eq!(mesh.index_buffer, vec![0, 1, 0]);
    }

    #[test]
    fn pre_five_compressed_bind_poses_stream_into_matrices() {
        let compressed = object([
            ("m_Vertices", packed_value(&[0; 3], 0, Some(0.0), Some(0.0))),
            (
                "m_BindPoses",
                packed_value(&[0; 16], 0, Some(0.0), Some(2.5)),
            ),
        ]);
        let mut fields = empty_mesh_fields("CompressedBindPose", Vec::new(), Vec::new());
        fields.push(Field::new("m_CompressedMesh", compressed));

        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("4.7.2f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();

        assert_eq!(mesh.bind_poses, vec![[[2.5; 4]; 4]]);
    }

    #[test]
    fn expands_strips_quads_and_base_vertices() {
        let mesh = Mesh {
            name: "Topology".into(),
            vertex_count: 8,
            vertices: vec![[0.0; 3]; 8],
            normals: Vec::new(),
            colors: Vec::new(),
            uv_channels: array::from_fn(|_| None),
            tangents: Vec::new(),
            bone_indices: Vec::new(),
            bone_weights: Vec::new(),
            bind_poses: Vec::new(),
            index_buffer: vec![0, 1, 2, 2, 3, 0, 0, 1, 2, 3],
            use_16_bit_indices: true,
            submeshes: vec![
                SubMesh {
                    first_byte: 0,
                    index_count: 6,
                    topology: MeshTopology::TRIANGLE_STRIP,
                    base_vertex: 1,
                    first_vertex: 0,
                    vertex_count: 4,
                },
                SubMesh {
                    first_byte: 12,
                    index_count: 4,
                    topology: MeshTopology::QUADS,
                    base_vertex: 0,
                    first_vertex: 0,
                    vertex_count: 4,
                },
            ],
            channels: Vec::new(),
            streams: Vec::new(),
            version: version("2020.3.0f1"),
            limits: Limits::default(),
        };
        assert_eq!(
            mesh.triangles().unwrap(),
            vec![vec![[1, 2, 3], [4, 3, 1]], vec![[0, 1, 2], [0, 2, 3]]]
        );
    }

    fn mesh_without_indices(submeshes: Vec<Value>) -> Mesh {
        let mut fields = empty_mesh_fields("Placeholder", Vec::new(), submeshes);
        fields.push(Field::new(
            "m_Vertices",
            Value::Array(vec![Value::Array(vec![float(1.0), float(2.0), float(3.0)])]),
        ));
        Mesh::from_value(
            &Value::Struct(fields),
            &version("2020.3.0f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap()
    }

    #[test]
    fn vertices_without_submeshes_or_indices_export_without_faces() {
        let mesh = mesh_without_indices(Vec::new());
        assert!(mesh.triangles().unwrap().is_empty());
        let obj = mesh.export_obj(None).unwrap();
        assert!(obj.contains("\nv -1 2 3\n"));
        assert!(!obj.contains("\nf "));
    }

    #[test]
    fn missing_index_buffer_accepts_empty_submeshes_with_unused_offsets() {
        let mut empty = submesh(MeshTopology::TRIANGLES, 0);
        empty.set("firstByte", uint(123));
        let mesh = mesh_without_indices(vec![empty, submesh(MeshTopology::LINES, 0)]);
        assert_eq!(mesh.triangles().unwrap(), vec![Vec::<[u32; 3]>::new(); 2]);
        let obj = mesh.export_obj(None).unwrap();
        assert!(obj.contains("\nv -1 2 3\n"));
        assert!(!obj.contains("\nf "));
    }

    #[test]
    fn missing_index_buffer_rejects_submeshes_that_declare_indices() {
        let mesh = mesh_without_indices(vec![submesh(MeshTopology::TRIANGLES, 3)]);
        assert!(mesh.triangles().is_err());
        assert!(mesh.export_obj(None).is_err());
    }

    #[test]
    fn exports_obj_with_negated_x_axis_and_reversed_winding() {
        let mesh = Mesh {
            name: "Tri".into(),
            vertex_count: 3,
            vertices: vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            normals: Vec::new(),
            colors: Vec::new(),
            uv_channels: array::from_fn(|_| None),
            tangents: Vec::new(),
            bone_indices: Vec::new(),
            bone_weights: Vec::new(),
            bind_poses: Vec::new(),
            index_buffer: vec![0, 1, 2],
            use_16_bit_indices: true,
            submeshes: vec![SubMesh {
                first_byte: 0,
                index_count: 3,
                topology: MeshTopology::TRIANGLES,
                base_vertex: 0,
                first_vertex: 0,
                vertex_count: 3,
            }],
            channels: Vec::new(),
            streams: Vec::new(),
            version: version("2020.3.0f1"),
            limits: Limits::default(),
        };
        let obj = mesh.export_obj(None).unwrap();
        assert!(obj.contains("v -1 0 0\n"));
        assert!(obj.contains("f 3/3/3 2/2/2 1/1/1\n"));
    }

    #[test]
    fn obj_floats_match_python_general_formatting() {
        let mut output = String::new();
        let mut buffer = String::new();
        for value in [
            0.00048828125_f32,
            0.001_024_603_8_f32,
            0.689_549_2_f32,
            -0.0_f32,
            12_345_679.0_f32,
        ] {
            push_obj_float(&mut output, &mut buffer, value);
            output.push('|');
        }
        assert_eq!(
            output,
            "0.00048828125|0.00102460384|0.689549208|-0|12345679|"
        );
    }

    #[test]
    fn malformed_channel_ranges_return_errors() {
        let channel = object([
            ("stream", uint(0)),
            ("offset", uint(0)),
            ("format", uint(0)),
            ("dimension", uint(3)),
        ]);
        let vertex_data = object([
            ("m_VertexCount", uint(3)),
            ("m_Channels", Value::Array(vec![channel])),
            ("m_DataSize", Value::Bytes(vec![0; 8])),
        ]);
        let mut fields = empty_mesh_fields("Bad", Vec::new(), Vec::new());
        fields.push(Field::new("m_VertexData", vertex_data));
        assert!(
            Mesh::from_value(
                &Value::Struct(fields),
                &version("2020.3.0f1"),
                ByteOrder::Little,
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn packed_value_parser_rejects_truncated_bits() {
        let value = object([
            ("m_NumItems", uint(16)),
            ("m_BitSize", uint(8)),
            ("m_Data", Value::Bytes(vec![0; 4])),
        ]);
        assert!(PackedBitVector::from_value(&value).is_err());
    }

    #[test]
    fn legacy_vectors_are_available_without_vertex_data() {
        let vertices = Value::Array(vec![
            object([("x", float(0.0)), ("y", float(0.0)), ("z", float(0.0))]),
            object([("x", float(1.0)), ("y", float(0.0)), ("z", float(0.0))]),
            object([("x", float(0.0)), ("y", float(1.0)), ("z", float(0.0))]),
        ]);
        let mut fields = empty_mesh_fields(
            "Legacy",
            vec![0, 0, 1, 0, 2, 0],
            vec![submesh(MeshTopology::TRIANGLES, 3)],
        );
        fields.push(Field::new("m_Vertices", vertices));
        let mesh = Mesh::from_value(
            &Value::Struct(fields),
            &version("3.4.0f1"),
            ByteOrder::Little,
            None,
        )
        .unwrap();
        assert_eq!(mesh.vertex_count, 3);
        assert_eq!(mesh.triangles().unwrap(), vec![vec![[0, 1, 2]]]);
    }
}
