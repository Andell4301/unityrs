//! ShaderLab blend, stencil, and scalar render states.

use super::{
    Limits, Result, SerializedShaderFloat, ShaderText, Value, blend_factor_name,
    blend_operation_name, color_mask_name, comparison_name, culling_name, format_python_float,
    optional_bool, optional_field, optional_shader_float, optional_text, render_tag_map,
    required_field, required_i64, shader_float, stencil_operation_name,
};

pub(super) fn render_shader_state(
    state: &Value,
    limits: &Limits,
    output: &mut ShaderText,
) -> Result<()> {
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
