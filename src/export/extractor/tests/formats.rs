use image::ImageEncoder;

use super::*;

#[test]
fn sprite_dependencies_include_main_and_alpha_textures() {
    let texture = PPtr::new(0, 17);
    let alpha = PPtr::new(2, 23);
    let sprite = DynamicObject {
        path_id: 5,
        class_id: ClassIDType::SPRITE.value(),
        type_name: UnityString::from("Sprite"),
        value: Value::Struct(vec![Field::new(
            "m_RD",
            Value::Struct(vec![
                Field::new("texture", texture.to_value()),
                Field::new("alphaTexture", alpha.to_value()),
            ]),
        )]),
    };

    assert_eq!(
        sprite_dependency_pointers(&sprite),
        [Some(texture), Some(alpha)]
    );
}

#[test]
fn mono_behaviour_parse_failure_falls_back_to_raw_bin() {
    let output =
        mono_behaviour_output(None, PathBuf::from("script.json"), b"raw payload", true).unwrap();

    assert!(output.included);
    assert_eq!(
        output.outputs,
        vec![(PathBuf::from("script.bin"), b"raw payload".to_vec())]
    );
}

#[test]
fn monobehaviour_with_typeless_data_falls_back_to_raw_bin() {
    let tree = crate::typetree::TypeTree {
        nodes: vec![crate::typetree::Node {
            type_name: "MonoBehaviour".to_owned(),
            name: "Base".to_owned(),
            children: vec![crate::typetree::Node {
                type_name: "TypelessData".to_owned(),
                name: "payload".to_owned(),
                ..crate::typetree::Node::default()
            }],
            ..crate::typetree::Node::default()
        }],
    };
    assert!(type_tree_contains_typeless_data(&tree));

    let dynamic = DynamicObject {
        path_id: 7,
        class_id: ClassIDType::MONO_BEHAVIOUR.value(),
        type_name: UnityString::from("MonoBehaviour"),
        value: Value::Struct(vec![Field::new("payload", Value::Bytes(vec![1, 2, 3]))]),
    };
    let output = mono_behaviour_output(
        Some(&dynamic),
        PathBuf::from("script.asset"),
        b"raw payload",
        false,
    )
    .unwrap();
    assert_eq!(
        output.outputs,
        vec![(PathBuf::from("script.bin"), b"raw payload".to_vec())]
    );
}

#[test]
fn monobehaviour_json_uses_four_space_indentation() {
    let dynamic = DynamicObject {
        path_id: 8,
        class_id: ClassIDType::MONO_BEHAVIOUR.value(),
        type_name: UnityString::from("MonoBehaviour"),
        value: Value::Struct(vec![
            Field::new("z_first", Value::Int(42)),
            Field::new("a_second", Value::Bool(true)),
        ]),
    };
    let output = mono_behaviour_output(
        Some(&dynamic),
        PathBuf::from("script.asset"),
        b"raw payload",
        true,
    )
    .unwrap();
    assert_eq!(
        output.outputs,
        vec![(
            PathBuf::from("script.json"),
            b"{\n    \"z_first\": 42,\n    \"a_second\": true\n}".to_vec(),
        )]
    );
}

#[test]
fn borrowed_json_matches_materialized_unity_value_conversion() {
    let mut object = IndexMap::new();
    object.insert("nested".to_owned(), Value::UInt(u64::MAX));
    let value = Value::Struct(vec![
        Field::new("duplicate", Value::Int(1)),
        Field::new("bytes", Value::Bytes(vec![0, 127, 255])),
        Field::new(
            "map",
            Value::Map(vec![(
                Value::String(UnityString::from("key")),
                Value::Pair(Box::new((Value::Bool(true), Value::Float(1.25)))),
            )]),
        ),
        Field::new(UnityString::new(vec![b'n', 0x80]), Value::Object(object)),
        Field::new("non_finite", Value::Float32(f32::NAN)),
        Field::new("duplicate", Value::Int(2)),
    ]);

    let materialized = value.to_json();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut expected = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut expected, formatter);
    serde::Serialize::serialize(&materialized, &mut serializer).unwrap();

    assert_eq!(encode_pretty_json(&value).unwrap(), expected);
}

#[test]
fn exact_capacity_png_output_is_byte_identical_to_standard_encoding() {
    let image = image::RgbaImage::from_fn(257, 129, |x, y| {
        image::Rgba([
            x.wrapping_mul(17) as u8,
            y.wrapping_mul(29) as u8,
            x.wrapping_add(y) as u8,
            x.wrapping_mul(y).wrapping_add(1) as u8,
        ])
    });
    let mut expected = Vec::new();
    PngEncoder::new(&mut expected)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();

    assert_eq!(encode_png(&image, Limits::default()).unwrap(), expected);
}

#[test]
fn zero_width_texture_is_a_successful_empty_export() {
    let empty = Value::Struct(vec![Field::new("m_Width", Value::Int(0))]);
    let populated = Value::Struct(vec![Field::new("m_Width", Value::Int(1))]);

    assert!(texture2d_has_zero_width(&empty));
    assert!(!texture2d_has_zero_width(&populated));
}
