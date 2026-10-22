use super::*;

#[test]
fn saved_properties_override_material_defaults() {
    let root = structure(vec![
        ("m_Name", Value::String("Paint".into())),
        (
            "m_SavedProperties",
            structure(vec![
                (
                    "m_Colors",
                    Value::Map(vec![(
                        Value::String("_Color".into()),
                        color(0.1, 0.2, 0.3, 0.4),
                    )]),
                ),
                (
                    "m_Floats",
                    Value::Map(vec![(
                        Value::String("_Shininess".into()),
                        Value::Float32(32.0),
                    )]),
                ),
                ("m_TexEnvs", Value::Map(Vec::new())),
            ]),
        ),
    ]);
    let material = MaterialData::from_value(&root).unwrap();
    assert_eq!(material.diffuse, [0.1, 0.2, 0.3, 0.4]);
    assert_eq!(material.ambient, [0.2, 0.2, 0.2, 1.0]);
    assert_eq!(material.specular, [0.2, 0.2, 0.2, 1.0]);
    assert_eq!(material.shininess, 32.0);
    assert_eq!(material.transparency, 0.0);
}

#[test]
fn mesh_renderer_resolves_filter_material_and_texture() {
    let mut provider = MockProvider::default();
    provider.insert(
        0,
        PPtr::new(0, 10),
        ClassIDType::GAME_OBJECT,
        structure(vec![(
            "m_Component",
            Value::Array(vec![structure(vec![("component", pointer(20))])]),
        )]),
    );
    provider.insert(
        0,
        PPtr::new(0, 20),
        ClassIDType::MESH_FILTER,
        structure(vec![("m_Mesh", pointer(40))]),
    );
    provider.insert(
        0,
        PPtr::new(0, 40),
        ClassIDType::MESH,
        triangle_mesh("../Hero\nMesh"),
    );
    provider.insert(
        0,
        PPtr::new(0, 30),
        ClassIDType::MATERIAL,
        structure(vec![
            ("m_Name", Value::String("Body Material".into())),
            (
                "m_SavedProperties",
                structure(vec![
                    ("m_Colors", Value::Map(Vec::new())),
                    ("m_Floats", Value::Map(Vec::new())),
                    (
                        "m_TexEnvs",
                        Value::Map(vec![(
                            Value::String("_MainTex".into()),
                            structure(vec![("m_Texture", pointer(50))]),
                        )]),
                    ),
                ]),
            ),
        ]),
    );
    provider.insert(
        0,
        PPtr::new(0, 50),
        ClassIDType::TEXTURE2_D,
        structure(vec![
            ("m_Name", Value::String("../../albedo".into())),
            ("__png", Value::Bytes(vec![137, 80, 78, 71])),
        ]),
    );
    let renderer = DynamicObject {
        path_id: 1,
        class_id: ClassIDType::MESH_RENDERER.value(),
        type_name: UnityString::from("MeshRenderer"),
        value: structure(vec![
            ("m_GameObject", pointer(10)),
            ("m_Materials", Value::Array(vec![pointer(30)])),
        ]),
    };

    let export = export_with_provider(&renderer, 0, &provider, Limits::conservative()).unwrap();
    assert_eq!(export.obj_path, PathBuf::from("Hero_Mesh.obj"));
    assert_eq!(export.mtl_path, PathBuf::from("Hero_Mesh.mtl"));
    assert!(export.obj.contains("mtllib Hero_Mesh.mtl\n"));
    assert!(export.obj.contains("usemtl Body_Material\n"));
    assert!(export.mtl.contains("newmtl Body_Material\n"));
    assert!(export.mtl.contains("map_Kd albedo.png"));
    assert_eq!(export.textures.len(), 1);
    assert_eq!(
        export.textures[0].relative_path,
        PathBuf::from("albedo.png")
    );
    assert_eq!(export.textures[0].png_data, vec![137, 80, 78, 71]);
}

#[test]
fn skinned_static_batch_offsets_submesh_materials() {
    let mut provider = MockProvider::default();
    provider.insert(
        0,
        PPtr::new(0, 40),
        ClassIDType::MESH,
        two_submesh_mesh("Skinned"),
    );
    provider.insert(
        0,
        PPtr::new(0, 30),
        ClassIDType::MATERIAL,
        empty_material("Skin"),
    );
    let renderer = DynamicObject {
        path_id: 1,
        class_id: ClassIDType::SKINNED_MESH_RENDERER.value(),
        type_name: UnityString::from("SkinnedMeshRenderer"),
        value: structure(vec![
            ("m_Mesh", pointer(40)),
            ("m_Materials", Value::Array(vec![pointer(30)])),
            (
                "m_StaticBatchInfo",
                structure(vec![
                    ("firstSubMesh", Value::UInt(1)),
                    ("subMeshCount", Value::UInt(1)),
                ]),
            ),
        ]),
    };
    let export = export_with_provider(&renderer, 0, &provider, Limits::conservative()).unwrap();
    assert_eq!(export.obj.matches("usemtl Skin\n").count(), 1);
    let second_group = export.obj.find("g Skinned_1\n").unwrap();
    let material = export.obj.find("usemtl Skin\n").unwrap();
    assert!(material > second_group);
}

#[test]
fn missing_material_reference_is_reported() {
    let mut provider = MockProvider::default();
    provider.insert(
        0,
        PPtr::new(0, 40),
        ClassIDType::MESH,
        triangle_mesh("Mesh"),
    );
    let renderer = DynamicObject {
        path_id: 1,
        class_id: ClassIDType::SKINNED_MESH_RENDERER.value(),
        type_name: UnityString::from("SkinnedMeshRenderer"),
        value: structure(vec![
            ("m_Mesh", pointer(40)),
            ("m_Materials", Value::Array(vec![pointer(99)])),
        ]),
    };
    let error = export_with_provider(&renderer, 0, &provider, Limits::conservative()).unwrap_err();
    assert!(matches!(error, Error::Stream(_)));
    assert!(error.to_string().contains("material"));
}
