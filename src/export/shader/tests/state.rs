use super::*;

#[test]
fn serialized_shader_state_preserves_property_bindings() {
    let state = minimal_state(vec![
        (
            "rtBlend0",
            blend_state(
                bound_shader_float(5.0, "_BlendSrc"),
                bound_shader_float(1.0, "_BlendDst"),
                shader_float(1.0),
                shader_float(0.0),
                shader_float(0.0),
                shader_float(0.0),
                shader_float(15.0),
            ),
        ),
        ("rtSeparateBlend", Value::Bool(false)),
        ("alphaToMask", bound_shader_float(0.0, "_AlphaToMask")),
        ("zClip", bound_shader_float(1.0, "_ZClip")),
        ("zTest", bound_shader_float(0.0, "_ZTestMode")),
        ("zWrite", bound_shader_float(1.0, "_ZWrite")),
        ("culling", bound_shader_float(2.0, "_CullMode")),
        ("offsetFactor", bound_shader_float(0.0, "_OffsetFactor")),
    ]);
    let mut output = ShaderText::new(4096);
    render_shader_state(&state, &Limits::default(), &mut output).unwrap();
    let output = output.finish();
    assert!(output.contains(" Blend [_BlendSrc] [_BlendDst]\n"));
    assert!(output.contains(" AlphaToMask [_AlphaToMask]\n"));
    assert!(output.contains(" ZClip [_ZClip]\n"));
    assert!(output.contains(" ZTest [_ZTestMode]\n"));
    assert!(output.contains(" ZWrite [_ZWrite]\n"));
    assert!(output.contains(" Cull [_CullMode]\n"));
    assert!(
        output.contains(" Offset [_OffsetFactor], 0.0\n"),
        "{output:?}"
    );
}

#[test]
fn serialized_shader_state_preserves_common_stencil_property_bindings() {
    let state = minimal_state(vec![
        (
            "stencilOp",
            stencil_state(
                bound_shader_float(0.0, "_StencilOp"),
                shader_float(0.0),
                shader_float(0.0),
                bound_shader_float(8.0, "_StencilFunc"),
            ),
        ),
        (
            "stencilOpFront",
            stencil_state(
                shader_float(0.0),
                shader_float(0.0),
                shader_float(0.0),
                shader_float(8.0),
            ),
        ),
        (
            "stencilOpBack",
            stencil_state(
                shader_float(0.0),
                shader_float(0.0),
                shader_float(0.0),
                shader_float(8.0),
            ),
        ),
        ("stencilReadMask", shader_float(255.0)),
        ("stencilWriteMask", shader_float(255.0)),
        ("stencilRef", bound_shader_float(0.0, "_StencilRef")),
    ]);
    let mut output = ShaderText::new(4096);
    render_shader_state(&state, &Limits::default(), &mut output).unwrap();
    let output = output.finish();
    assert!(
        output.contains(
            " Stencil {\n  Ref [_StencilRef]\n  Comp [_StencilFunc]\n  Pass [_StencilOp]\n }\n"
        ),
        "{output:?}"
    );
    assert!(!output.contains("ReadMask"));
    assert!(!output.contains("WriteMask"));
    assert!(!output.contains("Front"));
    assert!(!output.contains("Back"));
}

#[test]
fn serialized_shader_state_renders_two_sided_stencil_state_and_masks() {
    let state = minimal_state(vec![
        (
            "stencilOp",
            stencil_state(
                shader_float(0.0),
                shader_float(0.0),
                shader_float(0.0),
                shader_float(8.0),
            ),
        ),
        (
            "stencilOpFront",
            stencil_state(
                shader_float(2.0),
                shader_float(0.0),
                shader_float(0.0),
                shader_float(3.0),
            ),
        ),
        (
            "stencilOpBack",
            stencil_state(
                shader_float(0.0),
                shader_float(1.0),
                shader_float(7.0),
                shader_float(6.0),
            ),
        ),
        ("stencilReadMask", shader_float(15.0)),
        (
            "stencilWriteMask",
            bound_shader_float(255.0, "_StencilWriteMask"),
        ),
        ("stencilRef", shader_float(2.0)),
    ]);
    let mut output = ShaderText::new(4096);
    render_shader_state(&state, &Limits::default(), &mut output).unwrap();
    let output = output.finish();
    for directive in [
        "  Ref 2.0\n",
        "  ReadMask 15.0\n",
        "  WriteMask [_StencilWriteMask]\n",
        "  CompFront Equal\n",
        "  PassFront Replace\n",
        "  CompBack NotEqual\n",
        "  FailBack Zero\n",
        "  ZFailBack DecrWrap\n",
    ] {
        assert!(
            output.contains(directive),
            "missing {directive:?}: {output:?}"
        );
    }
}

#[test]
fn serialized_shader_state_renders_separate_blend_operations_and_mask() {
    let state = minimal_state(vec![
        (
            "rtBlend0",
            blend_state(
                shader_float(5.0),
                shader_float(1.0),
                shader_float(1.0),
                shader_float(0.0),
                shader_float(2.0),
                shader_float(1.0),
                shader_float(3.0),
            ),
        ),
        ("rtSeparateBlend", Value::Bool(true)),
    ]);
    let mut output = ShaderText::new(4096);
    render_shader_state(&state, &Limits::default(), &mut output).unwrap();
    let output = output.finish();
    assert!(output.contains(" Blend SrcAlpha One, One Zero\n"));
    assert!(output.contains(" BlendOp RevSub, Sub\n"));
    assert!(output.contains(" ColorMask BA\n"));
}

#[test]
fn serialized_shader_state_omits_defaults_and_keeps_unknown_values() {
    let defaults = minimal_state(vec![
        (
            "rtBlend0",
            blend_state(
                shader_float(1.0),
                shader_float(0.0),
                shader_float(1.0),
                shader_float(0.0),
                shader_float(0.0),
                shader_float(0.0),
                shader_float(15.0),
            ),
        ),
        ("rtSeparateBlend", Value::Bool(false)),
        ("zClip", bound_shader_float(1.0, "<noninit>")),
    ]);
    let mut output = ShaderText::new(4096);
    render_shader_state(&defaults, &Limits::default(), &mut output).unwrap();
    let output = output.finish();
    assert!(!output.contains(" Blend"));
    assert!(!output.contains("ZClip"));
    assert!(!output.contains("ZTest"));
    assert!(!output.contains("ZWrite"));
    assert!(!output.contains("Cull"));

    let unknown = minimal_state(vec![
        (
            "rtBlend0",
            blend_state(
                shader_float(99.0),
                shader_float(0.0),
                shader_float(1.0),
                shader_float(0.0),
                shader_float(99.0),
                shader_float(0.0),
                shader_float(15.0),
            ),
        ),
        ("rtSeparateBlend", Value::Bool(false)),
        ("zTest", Value::Float32(99.0)),
        ("culling", shader_float(99.0)),
    ]);
    let mut output = ShaderText::new(4096);
    render_shader_state(&unknown, &Limits::default(), &mut output).unwrap();
    let output = output.finish();
    assert!(output.contains(" Blend 99.0 Zero\n"), "{output:?}");
    assert!(output.contains(" BlendOp 99.0\n"));
    assert!(output.contains(" ZTest 99.0\n"));
    assert!(output.contains(" Cull 99.0\n"));
}
