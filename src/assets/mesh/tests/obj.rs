use super::*;

#[test]
fn exports_obj_with_negated_x_axis_and_reversed_winding() {
    let mesh = Mesh {
        name: "Tri".into(),
        vertex_count: 3,
        vertices: vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        normals: Vec::new(),
        colors: Vec::new(),
        uv_channels: array::from_fn(|_| None),
        tangents: Vec::new(),
        bone_indices: Vec::new(),
        bone_weights: Vec::new(),
        bind_poses: Vec::new(),
        index_buffer: vec![0, 1, 2],
        use_16_bit_indices: true,
        submeshes: vec![SubMesh {
            first_byte: 0,
            index_count: 3,
            topology: MeshTopology::TRIANGLES,
            base_vertex: 0,
            first_vertex: 0,
            vertex_count: 3,
        }],
        channels: Vec::new(),
        streams: Vec::new(),
        version: version("2020.3.0f1"),
        limits: Limits::default(),
    };
    let obj = mesh.export_obj(None).unwrap();
    assert!(obj.contains("v -1 0 0\n"));
    assert!(obj.contains("f 3/3/3 2/2/2 1/1/1\n"));
}

#[test]
fn obj_floats_match_python_general_formatting() {
    let mut output = String::new();
    let mut buffer = String::new();
    for value in [
        0.00048828125_f32,
        0.001_024_603_8_f32,
        0.689_549_2_f32,
        -0.0_f32,
        12_345_679.0_f32,
    ] {
        push_obj_float(&mut output, &mut buffer, value);
        output.push('|');
    }
    assert_eq!(
        output,
        "0.00048828125|0.00102460384|0.689549208|-0|12345679|"
    );
}
