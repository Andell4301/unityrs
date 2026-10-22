//! Wavefront OBJ output and Unity-to-OBJ coordinate conversion.

use super::*;

impl Mesh {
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

pub(super) fn push_obj_float(output: &mut String, buffer: &mut String, value: f32) {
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
