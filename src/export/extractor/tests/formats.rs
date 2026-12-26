use image::codecs::png::PngEncoder;
use image::{ImageEncoder, ImageFormat, Rgba, RgbaImage};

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
fn default_output_is_byte_identical_to_standard_png_encoding() {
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

    let (path, encoded) = encode_image("picture".into(), image, Limits::default()).unwrap();
    assert_eq!(path, Path::new("picture.png"));
    assert_eq!(encoded, expected);
}

#[test]
fn image_outputs_match_their_extensions() {
    let image = RgbaImage::from_fn(9, 5, |x, y| Rgba([x as u8, y as u8, 200, 255]));
    for (extension, format) in [
        ("PNG", ImageFormat::Png),
        ("tga", ImageFormat::Tga),
        ("bmp", ImageFormat::Bmp),
        ("gIf", ImageFormat::Gif),
        ("jpeg", ImageFormat::Jpeg),
        ("jpg", ImageFormat::Jpeg),
        ("webp", ImageFormat::WebP),
        ("tif", ImageFormat::Tiff),
        ("tiff", ImageFormat::Tiff),
        ("qoi", ImageFormat::Qoi),
    ] {
        let requested = PathBuf::from(format!("Assets/sub/texture.{extension}"));
        let (path, bytes) =
            encode_image(requested.clone(), image.clone(), Limits::default()).unwrap();
        assert_eq!(path, requested);
        let decoded = image::load_from_memory_with_format(&bytes, format)
            .unwrap()
            .to_rgba8();
        if format == ImageFormat::Jpeg {
            assert_eq!(decoded.dimensions(), image.dimensions());
            assert!(decoded.get_pixel(0, 0)[2].abs_diff(200) < 10);
        } else {
            assert_eq!(decoded, image, "{extension}");
        }
    }
}

#[test]
fn unknown_image_extensions_are_replaced_with_png() {
    let image = RgbaImage::from_pixel(1, 1, Rgba([13, 37, 90, 121]));
    for name in ["icon.dds", "icon.asset", "icon.", "icon.ktx"] {
        let (path, bytes) = encode_image(name.into(), image.clone(), Limits::default()).unwrap();
        assert_eq!(path, Path::new("icon.png"));
        assert_eq!(image::guess_format(&bytes).unwrap(), ImageFormat::Png);
        assert_eq!(image::load_from_memory(&bytes).unwrap().to_rgba8(), image);
    }
}

#[test]
fn image_export_enforces_input_and_encoded_size_including_trailers() {
    let image = RgbaImage::from_pixel(1, 1, Rgba([100, 110, 120, 255]));
    let mut limits = Limits {
        max_decompressed_size: 3,
        ..Limits::default()
    };
    assert!(matches!(
        encode_image("x.png".into(), image.clone(), limits),
        Err(Error::LimitExceeded {
            actual: 4,
            limit: 3,
            ..
        })
    ));
    for name in [
        "x.png", "x.gif", "x.tga", "x.bmp", "x.jpg", "x.tiff", "x.webp", "x.qoi",
    ] {
        let (_, bytes) = encode_image(name.into(), image.clone(), Limits::default()).unwrap();
        limits.max_decompressed_size = bytes.len();
        assert_eq!(
            encode_image(name.into(), image.clone(), limits).unwrap().1,
            bytes
        );
        limits.max_decompressed_size -= 1;
        assert!(
            matches!(
                encode_image(name.into(), image.clone(), limits),
                Err(Error::LimitExceeded { .. })
            ),
            "{name}"
        );
    }
}

#[test]
fn zero_width_texture_is_a_successful_empty_export() {
    let empty = Value::Struct(vec![Field::new("m_Width", Value::Int(0))]);
    let populated = Value::Struct(vec![Field::new("m_Width", Value::Int(1))]);

    assert!(texture2d_has_zero_width(&empty));
    assert!(!texture2d_has_zero_width(&populated));
}
