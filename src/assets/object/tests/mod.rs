use super::*;

mod scene;
mod texture;

fn rgba32_two_mip_texture(image_data: Vec<u8>) -> Texture2DData {
    Texture2DData {
        name: "mips".to_owned(),
        width: 2,
        height: 2,
        format: TextureFormat::RGBA32.value(),
        image_count: 1,
        mip_map: Some(true),
        mip_count: Some(2),
        complete_image_size: Some(20),
        color_space: Some(1),
        platform_blob: Vec::new(),
        image_data,
        stream_path: String::new(),
        stream_offset: 0,
        stream_size: 0,
    }
}

#[test]
fn borrowed_typed_conversion_still_rejects_non_object_roots() {
    assert!(ensure_object_root(&Value::Struct(Vec::new())).is_ok());
    assert!(ensure_object_root(&Value::Object(IndexMap::new())).is_ok());
    assert!(ensure_object_root(&Value::Array(Vec::new())).is_err());
}

#[test]
fn texture_byte_values_are_borrowed_while_numeric_arrays_are_converted() {
    let bytes = Value::Bytes(vec![1, 2, 3]);
    let borrowed = borrow_optional_bytes(Some(&bytes)).unwrap();
    assert!(matches!(&borrowed, Cow::Borrowed(_)));
    assert_eq!(borrowed.as_ptr(), bytes.as_bytes().unwrap().as_ptr());

    let array = Value::Array(vec![Value::UInt(4), Value::UInt(5)]);
    let converted = borrow_optional_bytes(Some(&array)).unwrap();
    assert!(matches!(&converted, Cow::Owned(_)));
    assert_eq!(converted.as_ref(), [4, 5]);
}

#[test]
fn empty_texture_stream_path_skips_resource_resolution() {
    let mut texture = rgba32_two_mip_texture(Vec::new());
    texture.stream_offset = u64::MAX;
    texture.stream_size = 20;
    let mut resources = ResourceStore::default();
    resources.insert(".resS", vec![255; 20]).unwrap();

    texture.resolve_stream(&resources).unwrap();
    assert!(!texture.is_streamed());
    assert!(texture.image_data.is_empty());
}

#[test]
fn decodes_each_sequential_rgba32_mip_level() {
    let mut bytes = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    bytes.extend_from_slice(&[17, 34, 51, 68]);
    let images = rgba32_two_mip_texture(bytes)
        .decode_mipmaps((6000, 0, 68, 1), BuildTarget::ANDROID, false)
        .unwrap();
    assert_eq!(images.len(), 2);
    assert_eq!(images[0].dimensions(), (2, 2));
    assert_eq!(images[0].get_pixel(1, 0).0, [0, 255, 0, 255]);
    assert_eq!(images[1].dimensions(), (1, 1));
    assert_eq!(images[1].get_pixel(0, 0).0, [17, 34, 51, 68]);
}

#[test]
fn complete_mip_decode_rejects_a_truncated_chain() {
    let error = rgba32_two_mip_texture(vec![0; 19])
        .decode_mipmaps((6000, 0, 68, 1), BuildTarget::ANDROID, false)
        .unwrap_err();
    assert!(error.to_string().contains("mip 1"));
}

#[test]
fn mip_suffix_starts_at_the_requested_image_and_checks_the_whole_payload() {
    let decode = |texture: &Texture2DData, first| {
        texture.decode_mipmaps_from((6000, 0, 68, 1), BuildTarget::ANDROID, false, first)
    };
    let bytes = (0..20).collect();
    let mut texture = rgba32_two_mip_texture(bytes);
    let images = decode(&texture, 1).unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].dimensions(), (1, 1));
    assert_eq!(images[0].as_raw(), &[16, 17, 18, 19]);
    assert!(decode(&texture, 2).is_err());

    texture.complete_image_size = Some(19);
    assert!(
        decode(&texture, 1)
            .unwrap_err()
            .to_string()
            .contains("m_CompleteImageSize")
    );
    texture.image_data.truncate(15);
    assert!(
        decode(&texture, 1)
            .unwrap_err()
            .to_string()
            .contains("mip 0 needs byte range")
    );
}
