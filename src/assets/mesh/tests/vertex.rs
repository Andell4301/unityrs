use super::*;

#[test]
fn decodes_modern_interleaved_vertex_data() {
    let mut vertex_bytes = Vec::new();
    for (position, uv) in [
        ([1.0_f32, 2.0, 3.0], [0.0_f32, 0.0]),
        ([4.0, 5.0, 6.0], [1.0, 0.0]),
        ([7.0, 8.0, 9.0], [0.0, 1.0]),
    ] {
        for value in position.into_iter().chain(uv) {
            vertex_bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    let channels = vec![
        object([
            ("stream", uint(0)),
            ("offset", uint(0)),
            ("format", uint(0)),
            ("dimension", uint(3)),
        ]),
        object([
            ("stream", uint(0)),
            ("offset", uint(12)),
            ("format", uint(0)),
            ("dimension", uint(0)),
        ]),
        object([
            ("stream", uint(0)),
            ("offset", uint(0)),
            ("format", uint(0)),
            ("dimension", uint(0)),
        ]),
        object([
            ("stream", uint(0)),
            ("offset", uint(0)),
            ("format", uint(0)),
            ("dimension", uint(0)),
        ]),
        object([
            ("stream", uint(0)),
            ("offset", uint(12)),
            ("format", uint(0)),
            ("dimension", uint(2)),
        ]),
    ];
    let vertex_data = object([
        ("m_VertexCount", uint(3)),
        ("m_Channels", Value::Array(channels)),
        ("m_DataSize", Value::Bytes(vertex_bytes)),
    ]);
    let mut fields = empty_mesh_fields(
        "Modern",
        vec![0, 0, 1, 0, 2, 0],
        vec![submesh(MeshTopology::TRIANGLES, 3)],
    );
    fields.push(Field::new("m_VertexData", vertex_data));
    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("2020.3.0f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();
    assert_eq!(
        mesh.vertices,
        vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]]
    );
    let uv = mesh.uv_channels[0].as_ref().unwrap();
    assert_eq!(uv.dimension, 2);
    assert_eq!(uv.values[2][..2], [0.0, 1.0]);
    assert_eq!(mesh.triangles().unwrap(), vec![vec![[0, 1, 2]]]);
}

#[test]
fn modern_bone_channels_zero_pad_short_serialized_dimensions() {
    let mut vertex_bytes = Vec::new();
    for (weights, bone_index) in [([0.75_f32, 0.25], 7_u32), ([1.0, 0.0], 42)] {
        for weight in weights {
            vertex_bytes.extend_from_slice(&weight.to_le_bytes());
        }
        vertex_bytes.extend_from_slice(&bone_index.to_le_bytes());
    }

    let mut channels = (0..14)
        .map(|_| {
            object([
                ("stream", uint(0)),
                ("offset", uint(0)),
                ("format", uint(0)),
                ("dimension", uint(0)),
            ])
        })
        .collect::<Vec<_>>();
    channels[12] = object([
        ("stream", uint(0)),
        ("offset", uint(0)),
        ("format", uint(0)),
        ("dimension", uint(2)),
    ]);
    channels[13] = object([
        ("stream", uint(0)),
        ("offset", uint(8)),
        ("format", uint(10)),
        ("dimension", uint(1)),
    ]);
    let vertex_data = object([
        ("m_VertexCount", uint(2)),
        ("m_Channels", Value::Array(channels)),
        ("m_DataSize", Value::Bytes(vertex_bytes)),
    ]);
    let mut fields = empty_mesh_fields("ShortBones", Vec::new(), Vec::new());
    fields.push(Field::new("m_VertexData", vertex_data));

    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("2022.3.62f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();

    assert_eq!(
        mesh.bone_weights,
        vec![[0.75, 0.25, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]]
    );
    assert_eq!(mesh.bone_indices, vec![[7, 0, 0, 0], [42, 0, 0, 0]]);
}

#[test]
fn modern_two_influence_bone_channels_preserve_both_slots_and_zero_pad() {
    let mut vertex_bytes = Vec::new();
    for (weights, bone_indices) in [([0.75_f32, 0.25], [7_u32, 8]), ([0.6, 0.4], [42, 43])] {
        for weight in weights {
            vertex_bytes.extend_from_slice(&weight.to_le_bytes());
        }
        for bone_index in bone_indices {
            vertex_bytes.extend_from_slice(&bone_index.to_le_bytes());
        }
    }

    let mut channels = (0..14)
        .map(|_| {
            object([
                ("stream", uint(0)),
                ("offset", uint(0)),
                ("format", uint(0)),
                ("dimension", uint(0)),
            ])
        })
        .collect::<Vec<_>>();
    channels[12] = object([
        ("stream", uint(0)),
        ("offset", uint(0)),
        ("format", uint(0)),
        ("dimension", uint(2)),
    ]);
    channels[13] = object([
        ("stream", uint(0)),
        ("offset", uint(8)),
        ("format", uint(10)),
        ("dimension", uint(2)),
    ]);
    let vertex_data = object([
        ("m_VertexCount", uint(2)),
        ("m_Channels", Value::Array(channels)),
        ("m_DataSize", Value::Bytes(vertex_bytes)),
    ]);
    let mut fields = empty_mesh_fields("TwoInfluenceSkin", Vec::new(), Vec::new());
    fields.push(Field::new("m_VertexData", vertex_data));

    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("6000.0.68f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();

    assert_eq!(
        mesh.bone_weights,
        vec![[0.75, 0.25, 0.0, 0.0], [0.6, 0.4, 0.0, 0.0]]
    );
    assert_eq!(mesh.bone_indices, vec![[7, 8, 0, 0], [42, 43, 0, 0]]);
}

#[test]
fn modern_root_bind_poses_are_decoded_as_four_by_four_matrices() {
    let identity = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let transformed = [
        [1.0, 2.0, 3.0, 4.0],
        [5.0, 6.0, 7.0, 8.0],
        [9.0, 10.0, 11.0, 12.0],
        [13.0, 14.0, 15.0, 16.0],
    ];
    let mut fields = empty_mesh_fields("BindPoses", Vec::new(), Vec::new());
    fields.push(Field::new(
        "m_BindPose",
        Value::Array(vec![matrix4x4(identity), matrix4x4(transformed)]),
    ));

    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("2022.3.62f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();

    assert_eq!(mesh.bind_poses, vec![identity, transformed]);
}

#[test]
fn modern_bone_indices_without_weights_get_an_implicit_unit_weight() {
    let mut channels = (0..14)
        .map(|_| {
            object([
                ("stream", uint(0)),
                ("offset", uint(0)),
                ("format", uint(0)),
                ("dimension", uint(0)),
            ])
        })
        .collect::<Vec<_>>();
    channels[13] = object([
        ("stream", uint(2)),
        ("offset", uint(0)),
        ("format", uint(10)),
        ("dimension", uint(1)),
    ]);
    let vertex_data = object([
        ("m_VertexCount", uint(2)),
        ("m_Channels", Value::Array(channels)),
        (
            "m_DataSize",
            Value::Bytes([7_u32, 42].into_iter().flat_map(u32::to_le_bytes).collect()),
        ),
    ]);
    let mut fields = empty_mesh_fields("RigidSkin", Vec::new(), Vec::new());
    fields.push(Field::new("m_VertexData", vertex_data));

    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("2022.3.62f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();

    assert_eq!(mesh.bone_indices, vec![[7, 0, 0, 0], [42, 0, 0, 0]]);
    assert_eq!(
        mesh.bone_weights,
        vec![[1.0, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]]
    );
}

#[test]
fn multi_component_bone_indices_without_weights_are_rejected() {
    let mut channels = (0..14)
        .map(|_| {
            object([
                ("stream", uint(0)),
                ("offset", uint(0)),
                ("format", uint(0)),
                ("dimension", uint(0)),
            ])
        })
        .collect::<Vec<_>>();
    channels[13] = object([
        ("stream", uint(2)),
        ("offset", uint(0)),
        ("format", uint(10)),
        ("dimension", uint(2)),
    ]);
    let vertex_data = object([
        ("m_VertexCount", uint(1)),
        ("m_Channels", Value::Array(channels)),
        (
            "m_DataSize",
            Value::Bytes([7_u32, 42].into_iter().flat_map(u32::to_le_bytes).collect()),
        ),
    ]);
    let mut fields = empty_mesh_fields("AmbiguousSkin", Vec::new(), Vec::new());
    fields.push(Field::new("m_VertexData", vertex_data));

    let error = Mesh::from_value(
        &Value::Struct(fields),
        &version("2022.3.62f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap_err();

    assert!(error.to_string().contains("dimension is 2 instead of 1"));
}

#[test]
fn padded_bone_channels_accept_only_dimensions_one_through_four() {
    for dimension in 1..=4 {
        let float_data = [1.0_f32, 2.0, 3.0, 4.0]
            .into_iter()
            .take(dimension)
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        let floats = DecodedChannel {
            dimension,
            data: &float_data,
            vertex_count: 1,
            stream_offset: 0,
            stream_stride: float_data.len(),
            channel_offset: 0,
            channel_size: float_data.len(),
            kind: ComponentKind::Float32,
            byte_order: ByteOrder::Little,
        };
        let integer_data = [10_u32, 20, 30, 40]
            .into_iter()
            .take(dimension)
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        let integers = DecodedChannel {
            dimension,
            data: &integer_data,
            vertex_count: 1,
            stream_offset: 0,
            stream_stride: integer_data.len(),
            channel_offset: 0,
            channel_size: integer_data.len(),
            kind: ComponentKind::Unsigned32,
            byte_order: ByteOrder::Little,
        };

        let mut expected_floats = [0.0; 4];
        expected_floats[..dimension].copy_from_slice(&[1.0, 2.0, 3.0, 4.0][..dimension]);
        let mut expected_integers = [0; 4];
        expected_integers[..dimension].copy_from_slice(&[10, 20, 30, 40][..dimension]);
        assert_eq!(
            floats.to_padded_vec4("bone weights").unwrap(),
            vec![expected_floats]
        );
        assert_eq!(
            integers.to_padded_u32_vec4("bone indices").unwrap(),
            vec![expected_integers]
        );
    }

    for dimension in [0, 5] {
        let channel = DecodedChannel {
            dimension,
            data: &[],
            vertex_count: 0,
            stream_offset: 0,
            stream_stride: 0,
            channel_offset: 0,
            channel_size: 0,
            kind: ComponentKind::Float32,
            byte_order: ByteOrder::Little,
        };
        assert!(channel.to_padded_vec4("bone weights").is_err());
        assert!(channel.to_padded_u32_vec4("bone indices").is_err());
    }
}

#[test]
fn version_four_streams_respect_big_endian_components() {
    let mut data = Vec::new();
    for value in [1.0_f32, 2.0, 3.0] {
        data.extend_from_slice(&value.to_be_bytes());
    }
    let channel = object([
        ("stream", uint(0)),
        ("offset", uint(0)),
        ("format", uint(0)),
        ("dimension", uint(3)),
    ]);
    let stream = object([
        ("channelMask", uint(1)),
        ("offset", uint(0)),
        ("stride", uint(12)),
    ]);
    let vertex_data = object([
        ("m_VertexCount", uint(1)),
        ("m_Channels", Value::Array(vec![channel])),
        ("m_Streams", Value::Array(vec![stream])),
        ("m_DataSize", Value::Bytes(data)),
    ]);
    let mut fields = empty_mesh_fields("Big", Vec::new(), Vec::new());
    fields.push(Field::new("m_VertexData", vertex_data));
    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("4.7.0f1"),
        ByteOrder::Big,
        None,
    )
    .unwrap();
    assert_eq!(mesh.vertices, vec![[1.0, 2.0, 3.0]]);
}

#[test]
fn pre_four_vertex_streams_are_derived_from_channel_masks() {
    let mut data = Vec::new();
    for value in [1.0_f32, 2.0, 3.0] {
        data.extend_from_slice(&value.to_le_bytes());
    }
    let active_stream = object([
        ("channelMask", uint(1)),
        ("offset", uint(0)),
        ("stride", uint(12)),
    ]);
    let empty_stream = || {
        object([
            ("channelMask", uint(0)),
            ("offset", uint(16)),
            ("stride", uint(0)),
        ])
    };
    let vertex_data = object([
        ("m_VertexCount", uint(1)),
        ("m_Streams_0_", active_stream),
        ("m_Streams_1_", empty_stream()),
        ("m_Streams_2_", empty_stream()),
        ("m_Streams_3_", empty_stream()),
        ("m_DataSize", Value::Bytes(data)),
    ]);
    let mut fields = empty_mesh_fields("Pre4", Vec::new(), Vec::new());
    fields.push(Field::new("m_VertexData", vertex_data));
    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("3.5.0f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();
    assert_eq!(mesh.vertices, vec![[1.0, 2.0, 3.0]]);
    assert_eq!(mesh.channels.len(), 6);
    assert_eq!(mesh.streams.len(), 4);
}

#[test]
fn resolved_streamed_vertex_bytes_replace_empty_inline_data() {
    let mut streamed = Vec::new();
    for value in [4.0_f32, 5.0, 6.0] {
        streamed.extend_from_slice(&value.to_le_bytes());
    }
    let channel = object([
        ("stream", uint(0)),
        ("offset", uint(0)),
        ("format", uint(0)),
        ("dimension", uint(3)),
    ]);
    let vertex_data = object([
        ("m_VertexCount", uint(1)),
        ("m_Channels", Value::Array(vec![channel])),
        ("m_DataSize", Value::Bytes(Vec::new())),
    ]);
    let stream_data = object([
        (
            "path",
            Value::String(UnityString::from("archive:/mesh.resS")),
        ),
        ("offset", uint(128)),
        ("size", uint(streamed.len() as u64)),
    ]);
    let mut fields = empty_mesh_fields("Streamed", Vec::new(), Vec::new());
    fields.push(Field::new("m_VertexData", vertex_data));
    fields.push(Field::new("m_StreamData", stream_data));
    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("2020.3.0f1"),
        ByteOrder::Little,
        Some(&streamed),
    )
    .unwrap();
    assert_eq!(mesh.vertices, vec![[4.0, 5.0, 6.0]]);
}

#[test]
fn malformed_channel_ranges_return_errors() {
    let channel = object([
        ("stream", uint(0)),
        ("offset", uint(0)),
        ("format", uint(0)),
        ("dimension", uint(3)),
    ]);
    let vertex_data = object([
        ("m_VertexCount", uint(3)),
        ("m_Channels", Value::Array(vec![channel])),
        ("m_DataSize", Value::Bytes(vec![0; 8])),
    ]);
    let mut fields = empty_mesh_fields("Bad", Vec::new(), Vec::new());
    fields.push(Field::new("m_VertexData", vertex_data));
    assert!(
        Mesh::from_value(
            &Value::Struct(fields),
            &version("2020.3.0f1"),
            ByteOrder::Little,
            None,
        )
        .is_err()
    );
}

#[test]
fn legacy_vectors_are_available_without_vertex_data() {
    let vertices = Value::Array(vec![
        object([("x", float(0.0)), ("y", float(0.0)), ("z", float(0.0))]),
        object([("x", float(1.0)), ("y", float(0.0)), ("z", float(0.0))]),
        object([("x", float(0.0)), ("y", float(1.0)), ("z", float(0.0))]),
    ]);
    let mut fields = empty_mesh_fields(
        "Legacy",
        vec![0, 0, 1, 0, 2, 0],
        vec![submesh(MeshTopology::TRIANGLES, 3)],
    );
    fields.push(Field::new("m_Vertices", vertices));
    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("3.4.0f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();
    assert_eq!(mesh.vertex_count, 3);
    assert_eq!(mesh.triangles().unwrap(), vec![vec![[0, 1, 2]]]);
}

#[test]
fn normalized_vertex_formats_are_distinct_from_integer_formats() {
    for (unity, formats) in [
        ("2018.4.0f1", [3, 4, 5, 6, 7, 8, 9, 10]),
        ("6000.0.68f1", [2, 3, 4, 5, 6, 7, 8, 9]),
    ] {
        for (format, bytes, expected) in [
            (
                formats[0],
                vec![0, 64, 128, 255],
                [0.0, 64.0 / 255.0, 128.0 / 255.0, 1.0],
            ),
            (formats[1], vec![128, 129, 0, 127], [-1.0, -1.0, 0.0, 1.0]),
            (
                formats[2],
                [0_u16, 16384, 32768, 65535]
                    .into_iter()
                    .flat_map(u16::to_le_bytes)
                    .collect(),
                [0.0, 16384.0 / 65535.0, 32768.0 / 65535.0, 1.0],
            ),
            (
                formats[3],
                [i16::MIN, -32767, 0, 32767]
                    .into_iter()
                    .flat_map(i16::to_le_bytes)
                    .collect(),
                [-1.0, -1.0, 0.0, 1.0],
            ),
            (formats[4], vec![0, 64, 128, 255], [0.0, 64.0, 128.0, 255.0]),
            (
                formats[5],
                vec![128, 129, 0, 127],
                [-128.0, -127.0, 0.0, 127.0],
            ),
            (
                formats[6],
                [0_u16, 16384, 32768, 65535]
                    .into_iter()
                    .flat_map(u16::to_le_bytes)
                    .collect(),
                [0.0, 16384.0, 32768.0, 65535.0],
            ),
            (
                formats[7],
                [i16::MIN, -32767, 0, 32767]
                    .into_iter()
                    .flat_map(i16::to_le_bytes)
                    .collect(),
                [-32768.0, -32767.0, 0.0, 32767.0],
            ),
        ] {
            assert_eq!(
                decode_test_colors(unity, format, bytes),
                vec![expected],
                "{unity} format{format}"
            );
        }
    }
    for unity in ["5.6.0f1", "2018.4.0f1"] {
        assert_eq!(
            decode_test_colors(unity, 2, vec![0, 64, 128, 255]),
            vec![[0.0, 64.0 / 255.0, 128.0 / 255.0, 1.0]]
        );
    }
}

fn decode_test_colors(unity: &str, format: u64, bytes: Vec<u8>) -> Vec<[f32; 4]> {
    let unity = version(unity);
    let color_channel = if unity.major >= 2018 { 3 } else { 2 };
    let mut channels = (0..=color_channel)
        .map(|_| {
            object([
                ("stream", uint(0)),
                ("offset", uint(0)),
                ("format", uint(0)),
                ("dimension", uint(0)),
            ])
        })
        .collect::<Vec<_>>();
    channels[color_channel] = object([
        ("stream", uint(0)),
        ("offset", uint(0)),
        ("format", uint(format)),
        ("dimension", uint(4)),
    ]);
    let vertex_data = object([
        ("m_VertexCount", uint(1)),
        ("m_Channels", Value::Array(channels)),
        ("m_DataSize", Value::Bytes(bytes)),
    ]);
    let mut fields = empty_mesh_fields("Colors", Vec::new(), Vec::new());
    fields.push(Field::new("m_VertexData", vertex_data));
    Mesh::from_value(&Value::Struct(fields), &unity, ByteOrder::Little, None)
        .unwrap()
        .colors
}
