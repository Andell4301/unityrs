use super::*;

#[test]
fn expands_strips_quads_and_base_vertices() {
    let mesh = Mesh {
        name: "Topology".into(),
        vertex_count: 8,
        vertices: vec![[0.0; 3]; 8],
        normals: Vec::new(),
        colors: Vec::new(),
        uv_channels: array::from_fn(|_| None),
        tangents: Vec::new(),
        bone_indices: Vec::new(),
        bone_weights: Vec::new(),
        bind_poses: Vec::new(),
        index_buffer: vec![0, 1, 2, 2, 3, 0, 0, 1, 2, 3],
        use_16_bit_indices: true,
        submeshes: vec![
            SubMesh {
                first_byte: 0,
                index_count: 6,
                topology: MeshTopology::TRIANGLE_STRIP,
                base_vertex: 1,
                first_vertex: 0,
                vertex_count: 4,
            },
            SubMesh {
                first_byte: 12,
                index_count: 4,
                topology: MeshTopology::QUADS,
                base_vertex: 0,
                first_vertex: 0,
                vertex_count: 4,
            },
        ],
        channels: Vec::new(),
        streams: Vec::new(),
        version: version("2020.3.0f1"),
        limits: Limits::default(),
    };
    assert_eq!(
        mesh.triangles().unwrap(),
        vec![vec![[1, 2, 3], [4, 3, 1]], vec![[0, 1, 2], [0, 2, 3]]]
    );
}

#[test]
fn vertices_without_submeshes_or_indices_export_without_faces() {
    let mesh = mesh_without_indices(Vec::new());
    assert!(mesh.triangles().unwrap().is_empty());
    let obj = mesh.export_obj(None).unwrap();
    assert!(obj.contains("\nv -1 2 3\n"));
    assert!(!obj.contains("\nf "));
}

#[test]
fn missing_index_buffer_accepts_empty_submeshes_with_unused_offsets() {
    let mut empty = submesh(MeshTopology::TRIANGLES, 0);
    empty.set("firstByte", uint(123));
    let mesh = mesh_without_indices(vec![empty, submesh(MeshTopology::LINES, 0)]);
    assert_eq!(mesh.triangles().unwrap(), vec![Vec::<[u32; 3]>::new(); 2]);
    let obj = mesh.export_obj(None).unwrap();
    assert!(obj.contains("\nv -1 2 3\n"));
    assert!(!obj.contains("\nf "));
}

#[test]
fn missing_index_buffer_rejects_submeshes_that_declare_indices() {
    let mesh = mesh_without_indices(vec![submesh(MeshTopology::TRIANGLES, 3)]);
    assert!(mesh.triangles().is_err());
    assert!(mesh.export_obj(None).is_err());
}
