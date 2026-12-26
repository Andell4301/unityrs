use super::*;
use crate::bundle::BundleEntry;
use crate::enums::ClassIDType;
use crate::typetree::{Node, TypeTree};
use crate::value::Field;

const STREAM: &str = "archive:/CAB-test/CAB-test.resS";
const PIXELS: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

fn texture_file(inline: &[u8], stream_size: u64) -> Result<SerializedFile> {
    let mut file = scene::scene_file("2022.3.62f2", &[ClassIDType::TEXTURE2_D])?;
    let mut stream = Node::new("StreamingInfo", "m_StreamData");
    stream.children = vec![
        Node::new("UInt64", "offset"),
        Node::new("UInt32", "size"),
        Node::new("string", "path"),
    ];
    let mut texture = Node::new("Texture2D", "Base");
    texture.children = vec![
        Node::new("string", "m_Name"),
        Node::new("int", "m_Width"),
        Node::new("int", "m_Height"),
        Node::new("int", "m_TextureFormat"),
        Node::new("int", "m_ImageCount"),
        Node::new("TypelessData", "image data"),
        stream,
    ];
    file.types[0].tree = Some(TypeTree {
        nodes: vec![texture],
    });
    let stream = Value::Struct(vec![
        Field::new("offset", Value::UInt(2)),
        Field::new("size", Value::UInt(stream_size)),
        Field::new("path", Value::String(STREAM.into())),
    ]);
    file.write_object_value(
        1,
        &Value::Struct(vec![
            Field::new("m_Name", Value::String("sheet".into())),
            Field::new("m_Width", Value::Int(1)),
            Field::new("m_Height", Value::Int(2)),
            Field::new(
                "m_TextureFormat",
                Value::Int(TextureFormat::RGBA32.value().into()),
            ),
            Field::new("m_ImageCount", Value::Int(2)),
            Field::new("image data", Value::Bytes(inline.to_vec())),
            Field::new("m_StreamData", stream),
        ]),
    )?;
    Ok(file)
}

#[test]
fn inline_texture_includes_metadata_and_ignores_an_unavailable_stream() -> Result<()> {
    let file = texture_file(&PIXELS, 8)?;
    let object = file.object_ref(1).unwrap();
    let decoded = object.decode_texture2d_with_info(None, true)?;
    assert_eq!(decoded.name, "sheet");
    assert_eq!(decoded.format, TextureFormat::RGBA32.value());
    assert_eq!(decoded.image_count, 2);
    let image = decoded.image.unwrap();
    assert_eq!(image.get_pixel(0, 0).0, [5, 6, 7, 8]);
    assert_eq!(image, object.decode_texture2d(None, true)?);
    Ok(())
}

#[test]
fn streamed_texture_borrows_checked_bundle_ranges_and_can_fall_back_to_a_store() -> Result<()> {
    let file = texture_file(&[], 8)?;
    let mut bundle = UnityBundle::new_unityfs(7, "5.x.x", "2022.3.62f2");
    let mut data = vec![0; 2];
    data.extend(PIXELS);
    bundle.push_entry(BundleEntry::new("CAB-test.resS", 0, data));
    let bytes = bundle.resolve_stream_slice(STREAM, 2, 8)?;
    assert_eq!(bytes.as_ptr(), bundle.entries[0].data()[2..].as_ptr());
    assert_eq!(bundle.resolve_stream(STREAM, 2, 8)?, bytes);
    assert!(matches!(
        bundle.resolve_stream_slice(STREAM, usize::MAX, 1),
        Err(Error::Overflow(_))
    ));

    let mut resources = ResourceStore::default();
    resources.insert("CAB-test.resS", vec![99; 10])?;
    let object = ObjectRef::new(file.object(1).unwrap(), &file, Some(&bundle));
    let decoded = object.decode_texture2d_with_info(Some(&resources), false)?;
    assert_eq!(decoded.image.unwrap().as_raw(), &PIXELS);

    bundle.entries[0].set_data(vec![0; 9]);
    let object = ObjectRef::new(file.object(1).unwrap(), &file, Some(&bundle));
    assert!(matches!(
        object.decode_texture2d_with_info(None, false),
        Err(Error::Stream(_))
    ));
    let fallback = object.decode_texture2d_with_info(Some(&resources), false)?;
    assert_eq!(fallback.image.unwrap().as_raw(), &[99; 8]);
    Ok(())
}

#[test]
fn empty_payload_is_distinct_from_a_missing_stream_or_a_truncated_image() -> Result<()> {
    let empty = texture_file(&[], 0)?;
    let object = empty.object_ref(1).unwrap();
    let decoded = object.decode_texture2d_with_info(None, false)?;
    assert_eq!(decoded.name, "sheet");
    assert!(decoded.image.is_none());
    assert!(object.decode_texture2d(None, false).is_err());

    let missing = texture_file(&[], 8)?;
    let object = missing.object_ref(1).unwrap();
    assert!(matches!(
        object.decode_texture2d_with_info(None, false),
        Err(Error::Stream(_))
    ));
    assert!(matches!(
        object.decode_texture2d(None, false),
        Err(Error::Parse(_))
    ));
    let truncated = texture_file(&PIXELS[..4], 0)?;
    assert!(
        truncated
            .object_ref(1)
            .unwrap()
            .decode_texture2d_with_info(None, false)
            .is_err()
    );
    Ok(())
}
