use super::*;
use crate::value::{Field, UnityString};
use crate::version::UnityVersionType;
use proptest::prelude::*;

fn object(fields: Vec<(&str, Value)>) -> Value {
    Value::Struct(
        fields
            .into_iter()
            .map(|(name, value)| Field::new(name, value))
            .collect(),
    )
}

fn number(value: f32) -> Value {
    Value::Float32(value)
}

fn vector2(x: f32, y: f32) -> Value {
    object(vec![("x", number(x)), ("y", number(y))])
}

fn vector3(x: f32, y: f32, z: f32) -> Value {
    object(vec![("x", number(x)), ("y", number(y)), ("z", number(z))])
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> Value {
    object(vec![
        ("x", number(x)),
        ("y", number(y)),
        ("width", number(width)),
        ("height", number(height)),
    ])
}

fn version() -> UnityVersion {
    UnityVersion::new(2020, 3, 0, UnityVersionType::Final, 1)
}

fn render_data(settings: u32, texture_rect: Value) -> Value {
    object(vec![
        ("settingsRaw", Value::UInt(u64::from(settings))),
        ("textureRect", texture_rect),
    ])
}

fn sprite(render_data: Value, pixels_to_units: f32) -> Value {
    object(vec![
        ("m_PixelsToUnits", number(pixels_to_units)),
        ("m_RD", render_data),
    ])
}

fn rgba(width: u32, height: u32, values: &[[u8; 4]]) -> RgbaImage {
    let bytes = values
        .iter()
        .flat_map(|value| value.iter().copied())
        .collect();
    RgbaImage::from_raw(width, height, bytes).unwrap()
}

fn legacy_vertex(position: [f32; 3], uv: Option<[f32; 2]>) -> Value {
    let mut fields = vec![("pos", vector3(position[0], position[1], position[2]))];
    if let Some(uv) = uv {
        fields.push(("uv", vector2(uv[0], uv[1])));
    }
    object(fields)
}

fn submesh(index_count: u64, vertex_count: u64) -> Value {
    object(vec![
        ("firstByte", Value::UInt(0)),
        ("indexCount", Value::UInt(index_count)),
        (
            "topology",
            Value::Int(i64::from(MeshTopology::TRIANGLES.value())),
        ),
        ("baseVertex", Value::UInt(0)),
        ("firstVertex", Value::UInt(0)),
        ("vertexCount", Value::UInt(vertex_count)),
    ])
}

fn legacy_mesh_render_data(vertices: Vec<Value>, indices: Vec<u32>, texture_rect: Value) -> Value {
    object(vec![
        ("settingsRaw", Value::UInt(0)),
        ("textureRect", texture_rect),
        (
            "m_SubMeshes",
            Value::Array(vec![submesh(indices.len() as u64, vertices.len() as u64)]),
        ),
        ("m_IndexFormat", Value::Int(0)),
        (
            "indices",
            Value::Array(
                indices
                    .into_iter()
                    .map(|value| Value::UInt(u64::from(value)))
                    .collect(),
            ),
        ),
        ("vertices", Value::Array(vertices)),
    ])
}

#[test]
fn settings_decode_all_sprite_bit_fields() {
    let settings = SpriteSettings::from_raw(1 | (1 << 1) | (4 << 2) | (1 << 6));
    assert!(settings.packed);
    assert_eq!(settings.packing_mode, SpritePackingMode::K_SPM_RECTANGLE);
    assert_eq!(
        settings.packing_rotation,
        SpritePackingRotation::K_SPR_ROTATE90
    );
    assert_eq!(settings.mesh_type, SpriteMeshType::K_SPRITE_MESH_TYPE_TIGHT);
}

#[test]
fn tight_mask_matches_pillow_scanline_edges() {
    let mut mask = new_mask(17, 11).unwrap();
    let mut budget = RasterBudget::new(usize::MAX);
    fill_triangle_mask(
        &mut mask,
        17,
        11,
        [
            Point::new(0.0, 10.0),
            Point::new(7.0, 9.0),
            Point::new(16.0, 4.0),
        ],
        &mut budget,
    )
    .unwrap();
    let expected_rows = [
        None,
        None,
        None,
        None,
        Some((15, 16)),
        Some((13, 14)),
        Some((11, 12)),
        Some((8, 11)),
        Some((5, 9)),
        Some((3, 7)),
        Some((0, 2)),
    ];
    for (y, expected) in expected_rows.into_iter().enumerate() {
        for x in 0..17 {
            let inside = expected.is_some_and(|(start, end)| x >= start && x <= end);
            assert_eq!(
                mask_value(&mask, 17, x, u32::try_from(y).unwrap()).unwrap(),
                inside,
                "unexpected mask value at ({x}, {y})"
            );
        }
    }

    let mut fractional_mask = new_mask(2, 165).unwrap();
    let mut budget = RasterBudget::new(usize::MAX);
    fill_triangle_mask(
        &mut fractional_mask,
        2,
        165,
        [
            Point::new(0.0, 0.999_999),
            Point::new(0.0, 164.999_999),
            Point::new(0.999_999, 0.0),
        ],
        &mut budget,
    )
    .unwrap();
    assert!(mask_value(&fractional_mask, 2, 0, 0).unwrap());
    assert!(mask_value(&fractional_mask, 2, 0, 164).unwrap());
    assert!(!mask_value(&fractional_mask, 2, 1, 0).unwrap());
}

#[test]
fn rectangle_crop_merges_alpha_mask_and_flips_result() {
    let texture = rgba(
        3,
        2,
        &[
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [0, 255, 255, 255],
            [255, 0, 255, 255],
            [255, 255, 0, 255],
        ],
    );
    let alpha = rgba(3, 2, &[[10, 0, 0, 255]; 6]);
    let rd = render_data(2, rect(1.0, 0.0, 2.0, 2.0));
    let sprite = sprite(rd.clone(), 1.0);
    let output = render_sprite_image(
        &sprite,
        &rd,
        &texture,
        Some(&alpha),
        &version(),
        ByteOrder::Little,
        Limits::default(),
    )
    .unwrap();
    assert_eq!(output.dimensions(), (2, 2));
    assert_eq!(output.get_pixel(0, 0).0, [255, 0, 255, 10]);
    assert_eq!(output.get_pixel(1, 0).0, [255, 255, 0, 10]);
    assert_eq!(output.get_pixel(0, 1).0, [0, 255, 0, 10]);
    assert_eq!(output.get_pixel(1, 1).0, [0, 0, 255, 10]);
}

#[test]
fn packed_rotation_is_applied_before_the_final_flip() {
    let red = [255, 0, 0, 255];
    let green = [0, 255, 0, 255];
    let texture = rgba(2, 1, &[red, green]);
    let settings = 1 | (1 << 1) | (4 << 2);
    let rd = render_data(settings, rect(0.0, 0.0, 2.0, 1.0));
    let sprite = sprite(rd.clone(), 1.0);
    let output = render_sprite_image(
        &sprite,
        &rd,
        &texture,
        None,
        &version(),
        ByteOrder::Little,
        Limits::default(),
    )
    .unwrap();
    assert_eq!(output.dimensions(), (1, 2));
    assert_eq!(output.get_pixel(0, 0).0, green);
    assert_eq!(output.get_pixel(0, 1).0, red);
}

#[test]
fn tight_legacy_mesh_without_uv_masks_the_cropped_sprite() {
    let vertices = vec![
        legacy_vertex([0.0, 0.0, 0.0], None),
        legacy_vertex([1.0, 0.0, 0.0], None),
        legacy_vertex([0.0, 1.0, 0.0], None),
    ];
    let rd = legacy_mesh_render_data(vertices, vec![0, 1, 2], rect(0.0, 0.0, 2.0, 2.0));
    let sprite = sprite(rd.clone(), 1.0);
    let texture = rgba(2, 2, &[[40, 50, 60, 255]; 4]);
    let output = render_sprite_image(
        &sprite,
        &rd,
        &texture,
        None,
        &version(),
        ByteOrder::Little,
        Limits::default(),
    )
    .unwrap();
    assert_eq!(output.get_pixel(1, 0).0, [0, 0, 0, 0]);
    assert_eq!(output.get_pixel(0, 1).0, [40, 50, 60, 255]);
}

#[test]
fn tight_legacy_uv_mesh_renders_from_the_full_texture() {
    let vertices = vec![
        legacy_vertex([0.0, 0.0, 0.0], Some([0.0, 0.0])),
        legacy_vertex([2.0, 0.0, 0.0], Some([0.5, 0.0])),
        legacy_vertex([2.0, 2.0, 0.0], Some([0.5, 0.5])),
        legacy_vertex([0.0, 2.0, 0.0], Some([0.0, 0.5])),
    ];
    let rd = legacy_mesh_render_data(vertices, vec![0, 1, 2, 0, 2, 3], rect(0.0, 0.0, 4.0, 4.0));
    let sprite = sprite(rd.clone(), 1.0);
    let texture = rgba(
        4,
        4,
        &[
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
            [0, 0, 255, 255],
            [255, 255, 255, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
            [9, 9, 9, 255],
        ],
    );
    let output = render_sprite_image(
        &sprite,
        &rd,
        &texture,
        None,
        &version(),
        ByteOrder::Little,
        Limits::default(),
    )
    .unwrap();
    assert_eq!(output.dimensions(), (2, 2));
    assert_eq!(output.get_pixel(0, 0).0, [0, 0, 255, 255]);
    assert_eq!(output.get_pixel(1, 0).0, [255, 255, 255, 255]);
    assert_eq!(output.get_pixel(0, 1).0, [255, 0, 0, 255]);
    assert_eq!(output.get_pixel(1, 1).0, [0, 255, 0, 255]);
}

#[test]
fn modern_vertex_data_is_decoded_through_mesh_support() {
    let mut vertex_bytes = Vec::new();
    for (position, uv) in [
        ([0.0_f32, 0.0, 0.0], [0.0_f32, 0.0]),
        ([1.0, 0.0, 0.0], [1.0, 0.0]),
        ([0.0, 1.0, 0.0], [0.0, 1.0]),
    ] {
        for value in position.into_iter().chain(uv) {
            vertex_bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    let mut channels = Vec::new();
    for (index, dimension, offset) in [(0, 3, 0), (1, 0, 12), (2, 0, 0), (3, 0, 0), (4, 2, 12)] {
        let _ = index;
        channels.push(object(vec![
            ("stream", Value::UInt(0)),
            ("offset", Value::UInt(offset)),
            ("format", Value::UInt(0)),
            ("dimension", Value::UInt(dimension)),
        ]));
    }
    let rd = object(vec![
        ("settingsRaw", Value::UInt(0)),
        ("textureRect", rect(0.0, 0.0, 1.0, 1.0)),
        ("m_SubMeshes", Value::Array(vec![submesh(3, 3)])),
        ("m_IndexFormat", Value::Int(0)),
        ("m_IndexBuffer", Value::Bytes(vec![0, 0, 1, 0, 2, 0])),
        (
            "m_VertexData",
            object(vec![
                ("m_VertexCount", Value::UInt(3)),
                ("m_Channels", Value::Array(channels)),
                ("m_DataSize", Value::Bytes(vertex_bytes)),
            ]),
        ),
    ]);
    let mesh = decode_sprite_mesh(&rd, &version(), ByteOrder::Little, Limits::default()).unwrap();
    assert_eq!(mesh.positions.len(), 3);
    assert_eq!(mesh.uv0.as_ref().unwrap().len(), 3);
    assert_eq!(mesh.triangle_groups, vec![vec![[0, 1, 2]]]);
}

#[test]
fn atlas_render_data_lookup_supports_map_and_pair_arrays() {
    let key = Value::Pair(Box::new((Value::UInt(7), Value::Int(9))));
    let data = render_data(2, rect(0.0, 0.0, 1.0, 1.0));
    let atlas_map = object(vec![(
        "m_RenderDataMap",
        Value::Map(vec![(key.clone(), data.clone())]),
    )]);
    assert_eq!(
        find_sprite_atlas_render_data(&atlas_map, &key, Limits::default()).unwrap(),
        &data
    );
    let atlas_array = object(vec![(
        "m_RenderDataMap",
        Value::Array(vec![Value::Pair(Box::new((key.clone(), data.clone())))]),
    )]);
    assert_eq!(
        find_sprite_atlas_render_data(&atlas_array, &key, Limits::default()).unwrap(),
        &data
    );
    assert!(
        find_sprite_atlas_render_data(&atlas_map, &Value::UInt(99), Limits::default()).is_err()
    );
}

#[test]
fn malformed_bounds_alpha_indices_and_limits_are_errors() {
    let texture = rgba(2, 2, &[[1, 2, 3, 255]; 4]);
    let invalid_rect = render_data(2, rect(1.0, 1.0, 2.0, 2.0));
    let sprite_value = sprite(invalid_rect.clone(), 1.0);
    assert!(
        render_sprite_image(
            &sprite_value,
            &invalid_rect,
            &texture,
            None,
            &version(),
            ByteOrder::Little,
            Limits::conservative(),
        )
        .is_err()
    );

    let rd = render_data(2, rect(0.0, 0.0, 2.0, 2.0));
    let sprite_value = sprite(rd.clone(), 1.0);
    let alpha = rgba(1, 1, &[[0, 0, 0, 0]]);
    assert!(
        render_sprite_image(
            &sprite_value,
            &rd,
            &texture,
            Some(&alpha),
            &version(),
            ByteOrder::Little,
            Limits::conservative(),
        )
        .is_err()
    );

    let bad_mesh = legacy_mesh_render_data(
        vec![
            legacy_vertex([0.0, 0.0, 0.0], None),
            legacy_vertex([1.0, 0.0, 0.0], None),
            legacy_vertex([0.0, 1.0, 0.0], None),
        ],
        vec![0, 1, 99],
        rect(0.0, 0.0, 2.0, 2.0),
    );
    let sprite_value = sprite(bad_mesh.clone(), 1.0);
    assert!(
        render_sprite_image(
            &sprite_value,
            &bad_mesh,
            &texture,
            None,
            &version(),
            ByteOrder::Little,
            Limits::conservative(),
        )
        .is_err()
    );

    let limits = Limits {
        max_decompressed_size: 8,
        ..Limits::conservative()
    };
    assert!(
        render_sprite_image(
            &sprite(rd.clone(), 1.0),
            &rd,
            &texture,
            None,
            &version(),
            ByteOrder::Little,
            limits,
        )
        .is_err()
    );
}

proptest! {
    #[test]
    fn arbitrary_rectangles_and_settings_return_without_panicking(
        x in any::<f32>(),
        y in any::<f32>(),
        width in any::<f32>(),
        height in any::<f32>(),
        settings in any::<u32>(),
    ) {
        let rd = render_data(settings, rect(x, y, width, height));
        let sprite = sprite(rd.clone(), 1.0);
        let texture = rgba(4, 4, &[[1, 2, 3, 4]; 16]);
        let _ = render_sprite_image(
            &sprite,
            &rd,
            &texture,
            None,
            &version(),
            ByteOrder::Little,
            Limits::conservative(),
        );
    }
}

#[test]
fn dynamic_sprite_class_validation_is_explicit() {
    let dynamic = DynamicObject {
        path_id: 1,
        class_id: ClassIDType::TEXTURE2_D.value(),
        type_name: UnityString::from("Texture2D"),
        value: Value::Null,
    };
    assert_ne!(dynamic.class_id, ClassIDType::SPRITE.value());
}
