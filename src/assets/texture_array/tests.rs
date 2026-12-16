use super::*;
use crate::value::Field;

const NO_VERSION: TextureVersion = (0, 0, 0, 0);

fn field(name: &str, value: Value) -> Field {
    Field::new(name, value)
}

fn array_value(image_data: Option<Value>, depth: i64, data_size: i64) -> Value {
    let mut fields = vec![
        field("m_Name", Value::String("layers".into())),
        field("m_Width", Value::Int(1)),
        field("m_Height", Value::Int(1)),
        field("m_Depth", Value::Int(depth)),
        field("m_DataSize", Value::Int(data_size)),
        field("m_Format", Value::Int(4)),
        field("m_MipCount", Value::Int(1)),
        field("m_ColorSpace", Value::Int(1)),
        field("m_IsReadable", Value::Bool(true)),
    ];
    if let Some(data) = image_data {
        fields.push(field("image data", data));
    }
    Value::Struct(fields)
}

fn pixel(image: &RgbaImage) -> Option<[u8; 4]> {
    image.pixels().next().map(|pixel| pixel.0)
}

#[test]
fn graphics_format_map_covers_every_supported_texture_format() {
    let expected = [
        (1, TextureFormat::R8),
        (5, TextureFormat::R8),
        (10, TextureFormat::RG16_SIGNED),
        (16, TextureFormat::RGBA64),
        (33, TextureFormat::R16_SIGNED),
        (56, TextureFormat::BGR24),
        (59, TextureFormat::BGRA32),
        (96, TextureFormat::DXT1),
        (99, TextureFormat::DXT3),
        (101, TextureFormat::DXT5),
        (102, TextureFormat::BC4),
        (104, TextureFormat::BC5),
        (106, TextureFormat::BC6_H),
        (109, TextureFormat::BC7),
        (111, TextureFormat::PVRTC_RGB2),
        (117, TextureFormat::PVRTC_RGBA4),
        (118, TextureFormat::ETC_RGB4),
        (120, TextureFormat::ETC2_RGB),
        (124, TextureFormat::ETC2_RGBA8),
        (128, TextureFormat::EAC_RG_SIGNED),
        (129, TextureFormat::ASTC_RGBA_4X4),
        (140, TextureFormat::ASTC_RGBA_12X12),
        (141, TextureFormat::YUY2),
    ];
    for (graphics, texture) in expected {
        assert_eq!(graphics_format_to_texture_format(graphics), Some(texture));
    }
    for unsupported in [0, 37, 60, 103, 105, 107, 145, 151, i32::MAX] {
        assert_eq!(graphics_format_to_texture_format(unsupported), None);
    }
}

#[test]
fn decodes_inline_slices() {
    let value = array_value(
        Some(Value::Bytes(vec![255, 0, 0, 255, 0, 255, 0, 128])),
        2,
        8,
    );
    let array = Texture2DArray::from_value(&value).expect("valid array");
    let images = array.images(NO_VERSION, None).expect("decoded images");
    assert_eq!(images.len(), 2);
    assert_eq!(images.first().and_then(pixel), Some([255, 0, 0, 255]));
    assert_eq!(images.get(1).and_then(pixel), Some([0, 255, 0, 128]));
}

#[test]
fn taking_inline_data_reuses_the_buffer_and_checks_its_full_length() {
    let bytes = vec![1, 2, 3, 4, 5];
    let original = bytes.as_ptr();
    let mut value = array_value(Some(Value::Bytes(bytes)), 1, 4);
    let limits = Limits {
        max_input_size: 4,
        ..Limits::default()
    };
    assert!(Texture2DArray::take_from_value(&mut value, limits).is_err());
    let array = Texture2DArray::take_from_value(&mut value, Limits::default()).unwrap();
    assert_eq!(array.payload(None).unwrap().as_ptr(), original);
}

#[test]
fn resolves_streamed_slices() {
    let mut value = array_value(Some(Value::Bytes(Vec::new())), 2, 8);
    let stream = Value::Struct(vec![
        field("path", Value::String("archive:/shared.assets.resS".into())),
        field("offset", Value::UInt(2)),
        field("size", Value::UInt(8)),
    ]);
    assert!(value.set("m_StreamData", stream));
    let array = Texture2DArray::from_value(&value).expect("valid streamed array");
    let mut resources = ResourceStore::default();
    resources
        .insert(
            "shared.assets.resS",
            vec![9, 9, 10, 20, 30, 40, 50, 60, 70, 80],
        )
        .expect("resource insertion");
    let images = array
        .images(NO_VERSION, Some(&resources))
        .expect("decoded images");
    assert_eq!(images.len(), 2);
    assert_eq!(images.first().and_then(pixel), Some([10, 20, 30, 40]));
    assert_eq!(images.get(1).and_then(pixel), Some([50, 60, 70, 80]));
}

#[test]
fn rejects_invalid_depth_and_slice_layout() {
    let zero_depth = array_value(Some(Value::Bytes(vec![0; 8])), 0, 8);
    assert!(Texture2DArray::from_value(&zero_depth).is_err());

    let remainder = array_value(Some(Value::Bytes(vec![0; 7])), 2, 7);
    assert!(Texture2DArray::from_value(&remainder).is_err());

    let short_payload = array_value(Some(Value::Bytes(vec![0; 4])), 2, 8);
    let array = Texture2DArray::from_value(&short_payload).expect("valid metadata");
    assert!(array.images(NO_VERSION, None).is_err());
}

#[test]
fn rejects_slices_smaller_than_the_top_mip() {
    let mut value = array_value(Some(Value::Bytes(vec![0; 8])), 2, 8);
    assert!(value.set("m_Width", Value::Int(2)));
    assert!(value.set("m_Height", Value::Int(2)));
    let array = Texture2DArray::from_value(&value).expect("valid metadata");
    assert!(array.images(NO_VERSION, None).is_err());
}

#[test]
fn applies_depth_and_decoded_size_limits() {
    let value = array_value(Some(Value::Bytes(vec![0; 8])), 2, 8);
    let limits = Limits {
        max_collection_len: 1,
        ..Limits::default()
    };
    assert!(Texture2DArray::from_value_with_limits(&value, limits).is_err());

    let limits = Limits {
        max_decompressed_size: 7,
        ..Limits::default()
    };
    assert!(Texture2DArray::from_value_with_limits(&value, limits).is_err());
}

#[test]
fn unsupported_graphics_format_fails_at_decode_time() {
    let mut value = array_value(Some(Value::Bytes(vec![0; 4])), 1, 4);
    assert!(value.set("m_Format", Value::Int(107)));
    let array = Texture2DArray::from_value(&value).expect("object still parses");
    assert!(matches!(array.texture_format(), Err(Error::Unsupported(_))));
}
