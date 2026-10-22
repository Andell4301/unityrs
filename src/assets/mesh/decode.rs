//! Mesh metadata, legacy attributes, and index buffers.

use super::*;

impl Mesh {
    pub(super) fn copy_legacy_fields(&mut self, root: &Value) -> Result<()> {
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

    pub(super) fn read_index_buffer(&mut self, root: &Value) -> Result<()> {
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
    pub(super) fn synthesize_implicit_bone_weights(&mut self) -> Result<()> {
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

    pub(super) fn validate_attribute_counts(&self) -> Result<()> {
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
pub(super) fn parse_submeshes(
    root: &Value,
    version: &UnityVersion,
    limits: Limits,
) -> Result<Vec<SubMesh>> {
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

pub(super) fn determine_index_width(root: &Value, version: &UnityVersion) -> Result<bool> {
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

pub(super) fn has_external_vertex_stream(root: &Value) -> bool {
    root.get("m_StreamData").is_some_and(|stream| {
        let path_present = stream
            .get("path")
            .and_then(Value::as_unity_string)
            .is_some_and(|path| !path.is_empty());
        path_present && stream.get_u64("size").unwrap_or(0) > 0
    })
}

pub(super) fn check_streamed_size(root: &Value, data: &[u8]) -> Result<()> {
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
