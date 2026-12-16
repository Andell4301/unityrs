use super::*;

#[test]
fn packed_vectors_cross_byte_boundaries_and_scale_floats() {
    let packed = PackedBitVector {
        num_items: 3,
        range: Some(1.0),
        start: Some(-1.0),
        data: vec![0b1110_0001, 0b0000_0101],
        bit_size: 5,
    };
    assert_eq!(packed.unpack_ints().unwrap(), vec![1, 15, 1]);
    let floats = packed
        .unpack_floats_range(1, 1, &Limits::default())
        .unwrap();
    assert!((floats[0] - (-1.0 + 15.0 / 31.0)).abs() < 1e-6);

    let constant = PackedBitVector {
        num_items: 2,
        range: Some(0.0),
        start: Some(3.5),
        data: Vec::new(),
        bit_size: 0,
    };
    assert_eq!(constant.unpack_floats().unwrap(), vec![3.5, 3.5]);
}

#[test]
fn compressed_mesh_overrides_vertices_and_indices() {
    let compressed = object([
        (
            "m_Vertices",
            packed_value(&[0, 0, 0, 255, 0, 0, 0, 255, 0], 8, Some(1.0), Some(0.0)),
        ),
        ("m_Triangles", packed_value(&[0, 1, 2], 2, None, None)),
    ]);
    let mut fields = empty_mesh_fields(
        "Compressed",
        Vec::new(),
        vec![submesh(MeshTopology::TRIANGLES, 3)],
    );
    fields.push(Field::new("m_CompressedMesh", compressed));
    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("2020.3.0f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();
    assert_eq!(
        mesh.vertices,
        vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
    );
    assert_eq!(mesh.index_buffer, vec![0, 1, 2]);
    assert_eq!(mesh.triangles().unwrap(), vec![vec![[0, 1, 2]]]);
}

#[test]
fn compressed_mesh_streams_attributes_signs_and_skin_directly() {
    let compressed = object([
        (
            "m_Vertices",
            packed_value(&[0, 0, 0, 31, 0, 0], 5, Some(1.0), Some(0.0)),
        ),
        (
            "m_UV",
            packed_value(&[0, 0, 1, 0, 0, 1, 1, 1], 1, Some(1.0), Some(0.0)),
        ),
        ("m_Normals", packed_value(&[0; 4], 0, Some(0.0), Some(0.0))),
        ("m_NormalSigns", packed_value(&[1, 0], 1, None, None)),
        ("m_Tangents", packed_value(&[0; 4], 0, Some(0.0), Some(0.0))),
        ("m_TangentSigns", packed_value(&[1, 1, 0, 0], 1, None, None)),
        (
            "m_FloatColors",
            packed_value(&[0; 8], 0, Some(0.0), Some(0.25)),
        ),
        ("m_Weights", packed_value(&[31, 15, 16], 5, None, None)),
        ("m_BoneIndices", packed_value(&[7, 8, 9], 4, None, None)),
        ("m_Triangles", packed_value(&[0, 1, 0], 1, None, None)),
    ]);
    let mut fields = empty_mesh_fields(
        "CompressedAttributes",
        Vec::new(),
        vec![submesh(MeshTopology::TRIANGLES, 3)],
    );
    fields.push(Field::new("m_CompressedMesh", compressed));

    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("2020.3.0f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();

    assert_eq!(mesh.vertices, vec![[0.0; 3], [1.0, 0.0, 0.0]]);
    assert_eq!(
        mesh.uv_channels[0].as_ref().unwrap().values,
        vec![[0.0, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0],]
    );
    assert_eq!(
        mesh.uv_channels[1].as_ref().unwrap().values,
        vec![[0.0, 1.0, 0.0, 0.0], [1.0, 1.0, 0.0, 0.0],]
    );
    assert_eq!(mesh.normals, vec![[0.0, 0.0, 1.0], [0.0, 0.0, -1.0]]);
    assert_eq!(
        mesh.tangents,
        vec![[0.0, 0.0, 1.0, 1.0], [0.0, 0.0, -1.0, -1.0]]
    );
    assert_eq!(mesh.colors, vec![[0.25; 4]; 2]);
    assert_eq!(mesh.bone_indices, vec![[7, 0, 0, 0], [8, 9, 0, 0]]);
    assert_eq!(
        mesh.bone_weights,
        vec![[1.0, 0.0, 0.0, 0.0], [15.0 / 31.0, 16.0 / 31.0, 0.0, 0.0]]
    );
    assert_eq!(mesh.index_buffer, vec![0, 1, 0]);
}

#[test]
fn third_compressed_uv_set_starts_after_both_previous_sets() {
    let mut mesh = mesh_without_indices(Vec::new());
    let compressed = object([
        ("m_UVInfo", uint(0x565)), // UV0, UV1 and UV2 have 2, 3 and 2 components.
        (
            "m_UV",
            packed_value(&[0, 1, 2, 3, 4, 5, 6], 3, Some(7.0), Some(0.0)),
        ),
    ]);
    mesh.decompress_compressed_mesh(&compressed).unwrap();
    let uv2 = mesh.uv_channels[2].as_ref().unwrap();
    assert_eq!(uv2.values[0][..2], [5.0, 6.0]);
}

#[test]
fn compressed_skin_infers_the_fourth_weight_from_the_remaining_units() {
    let mut mesh = mesh_without_indices(Vec::new());
    let compressed = object([
        ("m_Weights", packed_value(&[10, 9, 7], 5, None, None)),
        ("m_BoneIndices", packed_value(&[1, 2, 3, 4], 3, None, None)),
    ]);
    mesh.decompress_compressed_mesh(&compressed).unwrap();
    assert_eq!(mesh.bone_weights[0][3], 5.0 / 31.0);
    assert_eq!(mesh.bone_indices[0][3], 4);
}

#[test]
fn pre_five_compressed_bind_poses_stream_into_matrices() {
    let compressed = object([
        ("m_Vertices", packed_value(&[0; 3], 0, Some(0.0), Some(0.0))),
        (
            "m_BindPoses",
            packed_value(&[0; 16], 0, Some(0.0), Some(2.5)),
        ),
    ]);
    let mut fields = empty_mesh_fields("CompressedBindPose", Vec::new(), Vec::new());
    fields.push(Field::new("m_CompressedMesh", compressed));

    let mesh = Mesh::from_value(
        &Value::Struct(fields),
        &version("4.7.2f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap();

    assert_eq!(mesh.bind_poses, vec![[[2.5; 4]; 4]]);
}

#[test]
fn packed_value_parser_rejects_truncated_bits() {
    let value = object([
        ("m_NumItems", uint(16)),
        ("m_BitSize", uint(8)),
        ("m_Data", Value::Bytes(vec![0; 4])),
    ]);
    assert!(PackedBitVector::from_value(&value).is_err());
}
