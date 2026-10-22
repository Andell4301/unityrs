//! Submesh index validation and topology expansion.

use super::*;

impl Mesh {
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
    pub(super) fn submesh_indices<'a>(&'a self, submesh: &SubMesh) -> Result<&'a [u32]> {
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

    pub(super) fn visit_submesh_triangles<F>(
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
