//! Packed compressed-mesh attributes, skinning, and bind poses.

use super::*;

impl Mesh {
    pub(super) fn decompress_compressed_mesh(&mut self, value: &Value) -> Result<()> {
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
