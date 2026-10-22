//! Legacy and modern sprite geometry decoding.

use super::*;

pub(super) fn decode_sprite_mesh(
    render_data: &Value,
    version: &UnityVersion,
    byte_order: ByteOrder,
    limits: Limits,
) -> Result<SpriteMesh> {
    ensure_object(render_data, "Sprite m_RD")?;
    let parsed = Mesh::from_value_with_limits(render_data, version, byte_order, None, limits)?;
    let legacy = parse_legacy_sprite_vertices(render_data, limits)?;
    let triangle_groups = if parsed.index_buffer.is_empty() {
        if let Some(indices) = render_data.get("indices") {
            let indices = parse_index_values(indices, limits)?;
            let vertex_count = if parsed.vertices.is_empty() {
                legacy.positions.len()
            } else {
                parsed.vertices.len()
            };
            expand_legacy_triangles(render_data, &indices, vertex_count, version, limits)?
        } else {
            parsed.triangles()?
        }
    } else {
        parsed.triangles()?
    };

    let mut uv0 = if let Some(attribute) = parsed.uv_channels[0].as_ref() {
        if attribute.dimension < 2 {
            return Err(Error::parse(
                "Sprite mesh UV0 has fewer than two components",
            ));
        }
        let mut values = reserve_vec(attribute.values.len(), "Sprite mesh UV0")?;
        for value in &attribute.values {
            values.push([value[0], value[1]]);
        }
        Some(values)
    } else {
        None
    };
    let mut positions = parsed.vertices;
    if positions.is_empty() {
        positions = legacy.positions;
    }
    if uv0.as_ref().is_none_or(Vec::is_empty) {
        uv0 = legacy.uv0;
    }

    let mesh = SpriteMesh {
        positions,
        uv0,
        triangle_groups,
    };
    mesh.validate(limits)?;
    Ok(mesh)
}

struct LegacySpriteVertices {
    positions: Vec<[f32; 3]>,
    uv0: Option<Vec<[f32; 2]>>,
}

fn parse_legacy_sprite_vertices(
    render_data: &Value,
    limits: Limits,
) -> Result<LegacySpriteVertices> {
    let Some(values) = render_data.get("vertices") else {
        return Ok(LegacySpriteVertices {
            positions: Vec::new(),
            uv0: None,
        });
    };
    let values = value_array(values, "Sprite legacy vertices", limits.max_array_len)?;
    let mut positions = reserve_vec(values.len(), "Sprite legacy vertices")?;
    let first_has_uv = values
        .first()
        .and_then(|vertex| vertex.get("uv"))
        .is_some_and(|value| !matches!(value, Value::Null));
    let mut uv0 = first_has_uv
        .then(|| reserve_vec(values.len(), "Sprite legacy UV0"))
        .transpose()?;
    for vertex in values {
        positions.push(parse_vector3(required_field(vertex, "pos")?)?);
        if let Some(uv) = &mut uv0 {
            let value = vertex.get("uv").ok_or_else(|| {
                Error::parse("Sprite legacy vertex is missing UV while the first vertex has one")
            })?;
            uv.push(parse_vector2(value)?);
        }
    }
    Ok(LegacySpriteVertices { positions, uv0 })
}

fn parse_index_values(value: &Value, limits: Limits) -> Result<Vec<u32>> {
    let values = value_array(value, "Sprite legacy indices", limits.max_array_len)?;
    let mut indices = reserve_vec(values.len(), "Sprite legacy indices")?;
    for value in values {
        indices.push(
            value
                .as_u32()
                .ok_or_else(|| Error::parse("Sprite legacy index is not a u32"))?,
        );
    }
    Ok(indices)
}

fn expand_legacy_triangles(
    render_data: &Value,
    indices: &[u32],
    vertex_count: usize,
    version: &UnityVersion,
    limits: Limits,
) -> Result<Vec<Vec<[u32; 3]>>> {
    let index_size = if render_data.get_i32("m_IndexFormat").unwrap_or(0) == 0 {
        2usize
    } else {
        4usize
    };
    let submeshes = render_data
        .get("m_SubMeshes")
        .ok_or_else(|| Error::parse("SpriteRenderData is missing m_SubMeshes"))?;
    let submeshes = value_array(
        submeshes,
        "Sprite mesh submeshes",
        limits.max_collection_len,
    )?;
    let mut groups = reserve_vec(submeshes.len(), "Sprite mesh triangle groups")?;
    let mut total_triangles = 0usize;
    for submesh in submeshes {
        let first_byte = required_usize(submesh, "firstByte")?;
        if first_byte % index_size != 0 {
            return Err(Error::parse(format!(
                "Sprite submesh first byte {first_byte} is not aligned to {index_size}-byte indices"
            )));
        }
        let first = first_byte / index_size;
        let count = required_usize(submesh, "indexCount")?;
        let end = first
            .checked_add(count)
            .ok_or(Error::Overflow("Sprite submesh index range"))?;
        let values = indices.get(first..end).ok_or_else(|| {
            Error::parse(format!(
                "Sprite submesh index range {first}..{end} exceeds {} indices",
                indices.len()
            ))
        })?;
        let topology = submesh
            .get_i32("topology")
            .map(MeshTopology)
            .unwrap_or_else(|| {
                if version.major < 4 {
                    MeshTopology::TRIANGLE_STRIP
                } else {
                    MeshTopology::TRIANGLES
                }
            });
        let base_vertex = submesh.get_u32("baseVertex").unwrap_or(0);
        let triangles = expand_triangle_indices(values, topology, base_vertex, vertex_count)?;
        total_triangles = total_triangles
            .checked_add(triangles.len())
            .ok_or(Error::Overflow("Sprite triangle count"))?;
        check_limit(
            "Sprite mesh triangles",
            total_triangles,
            limits.max_array_len,
        )?;
        groups.push(triangles);
    }
    Ok(groups)
}

fn expand_triangle_indices(
    indices: &[u32],
    topology: MeshTopology,
    base_vertex: u32,
    vertex_count: usize,
) -> Result<Vec<[u32; 3]>> {
    let mut triangles = if topology == MeshTopology::TRIANGLES {
        if !indices.len().is_multiple_of(3) {
            return Err(Error::parse(format!(
                "Sprite triangle submesh has {} indices",
                indices.len()
            )));
        }
        reserve_vec(indices.len() / 3, "Sprite triangles")?
    } else if topology == MeshTopology::TRIANGLE_STRIP {
        reserve_vec(indices.len().saturating_sub(2), "Sprite strip triangles")?
    } else if topology == MeshTopology::QUADS {
        if !indices.len().is_multiple_of(4) {
            return Err(Error::parse(format!(
                "Sprite quad submesh has {} indices",
                indices.len()
            )));
        }
        reserve_vec(indices.len() / 2, "Sprite quad triangles")?
    } else {
        return Err(Error::unsupported(format!(
            "Sprite mesh topology {topology}"
        )));
    };

    if topology == MeshTopology::TRIANGLES {
        for values in indices.chunks_exact(3) {
            let [a, b, c] = slice_array::<3>(values, "Sprite triangle indices")?;
            triangles.push(checked_triangle(a, b, c, base_vertex, vertex_count)?);
        }
    } else if topology == MeshTopology::TRIANGLE_STRIP {
        for (index, values) in indices.windows(3).enumerate() {
            let [a, b, c] = slice_array::<3>(values, "Sprite strip indices")?;
            if a == b || a == c || b == c {
                continue;
            }
            let (a, b) = if index & 1 == 1 { (b, a) } else { (a, b) };
            triangles.push(checked_triangle(a, b, c, base_vertex, vertex_count)?);
        }
    } else {
        for values in indices.chunks_exact(4) {
            let [a, b, c, d] = slice_array::<4>(values, "Sprite quad indices")?;
            triangles.push(checked_triangle(a, b, c, base_vertex, vertex_count)?);
            triangles.push(checked_triangle(a, c, d, base_vertex, vertex_count)?);
        }
    }
    Ok(triangles)
}

fn checked_triangle(a: u32, b: u32, c: u32, base: u32, vertex_count: usize) -> Result<[u32; 3]> {
    let add_base = |value: u32| {
        value
            .checked_add(base)
            .ok_or(Error::Overflow("Sprite submesh base vertex"))
    };
    let triangle = [add_base(a)?, add_base(b)?, add_base(c)?];
    for index in triangle {
        let index = usize::try_from(index).map_err(|_| Error::Overflow("Sprite vertex index"))?;
        if index >= vertex_count {
            return Err(Error::parse(format!(
                "Sprite mesh index {index} exceeds {vertex_count} vertices"
            )));
        }
    }
    Ok(triangle)
}

fn slice_array<const N: usize>(values: &[u32], kind: &'static str) -> Result<[u32; N]> {
    values
        .try_into()
        .map_err(|_| Error::parse(format!("{kind} has {} values, expected {N}", values.len())))
}
pub(super) fn triangle_positions<'a>(
    triangle: &[u32; 3],
    positions: &'a [[f32; 3]],
) -> Result<[&'a [f32; 3]; 3]> {
    Ok([
        indexed(positions, triangle[0], "Sprite triangle position")?,
        indexed(positions, triangle[1], "Sprite triangle position")?,
        indexed(positions, triangle[2], "Sprite triangle position")?,
    ])
}

pub(super) fn triangle_points(triangle: &[u32; 3], points: &[Point]) -> Result<[Point; 3]> {
    Ok([
        *indexed(points, triangle[0], "Sprite triangle point")?,
        *indexed(points, triangle[1], "Sprite triangle point")?,
        *indexed(points, triangle[2], "Sprite triangle point")?,
    ])
}

fn indexed<'a, T>(values: &'a [T], raw_index: u32, kind: &'static str) -> Result<&'a T> {
    let index = usize::try_from(raw_index).map_err(|_| Error::Overflow(kind))?;
    values.get(index).ok_or_else(|| {
        Error::parse(format!(
            "{kind} index {index} exceeds count {}",
            values.len()
        ))
    })
}

pub(super) fn axis_is_constant(positions: &[[f32; 3]], axis: usize) -> bool {
    let Some(first) = positions.first().and_then(|value| value.get(axis)) else {
        return false;
    };
    positions
        .iter()
        .all(|position| position.get(axis) == Some(first))
}

pub(super) fn coordinate_extent(positions: &[[f32; 3]], axis: usize) -> Result<(f64, f64)> {
    let mut values = positions.iter().map(|position| {
        position
            .get(axis)
            .copied()
            .map(f64::from)
            .ok_or_else(|| Error::parse("Sprite position axis is missing"))
    });
    let first = values
        .next()
        .transpose()?
        .ok_or_else(|| Error::parse("Sprite mesh has no positions"))?;
    values.try_fold((first, first), |(minimum, maximum), value| {
        let value = value?;
        Ok((minimum.min(value), maximum.max(value)))
    })
}

pub(super) fn round_dimension(value: f64, kind: &'static str) -> Result<u32> {
    if !value.is_finite() || value < 0.0 {
        return Err(Error::parse(format!(
            "{kind} must be finite and non-negative, got {value}"
        )));
    }
    let rounded = value.round_ties_even();
    if rounded > f64::from(u32::MAX) {
        return Err(Error::Overflow(kind));
    }
    Ok(rounded as u32)
}

pub(super) fn round_signed(value: f64, kind: &'static str) -> Result<i32> {
    if !value.is_finite() {
        return Err(Error::parse(format!("{kind} is non-finite")));
    }
    let rounded = value.round_ties_even();
    if rounded < f64::from(i32::MIN) || rounded > f64::from(i32::MAX) {
        return Err(Error::Overflow(kind));
    }
    Ok(rounded as i32)
}
