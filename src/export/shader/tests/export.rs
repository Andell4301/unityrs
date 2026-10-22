use super::*;

#[test]
fn raw_legacy_script_is_exported_safely() {
    let shader = object(vec![(
        "m_Script",
        Value::Bytes(vec![b'S', b'h', 0x80, b'd']),
    )]);
    let output = export_shader(&shader, &version(5, 2), &Limits::default()).unwrap();
    assert!(output.starts_with(SHADER_EXPORT_HEADER));
    assert!(output.contains("Sh\u{fffd}d"));

    let array_shader = object(vec![(
        "m_Script",
        array(vec![Value::UInt(b'A'.into()), Value::UInt(0xff)]),
    )]);
    let output = export_shader(&array_shader, &version(5, 2), &Limits::default()).unwrap();
    assert!(output.ends_with("A\u{fffd}"));
}

#[test]
fn serialized_property_default_component_names_render() {
    let property = object(vec![
        ("m_Attributes", array(Vec::new())),
        ("m_Name", string("_Tint")),
        ("m_Description", string("Tint")),
        (
            "m_Type",
            Value::Int(SerializedPropertyType::K_COLOR.value().into()),
        ),
        ("m_DefValue[0]", Value::Float32(1.0)),
        ("m_DefValue[1]", Value::Float32(0.5)),
        ("m_DefValue[2]", Value::Float32(0.25)),
        ("m_DefValue[3]", Value::Float32(1.0)),
    ]);
    let mut output = ShaderText::new(1024);
    render_property(&property, &Limits::default(), &mut output).unwrap();
    assert_eq!(
        output.finish(),
        "_Tint (\"Tint\", Color) = (1,0.5,0.25,1)\n"
    );
}
