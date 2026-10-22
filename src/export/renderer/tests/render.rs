use super::*;

#[test]
fn skinned_renderer_null_mesh_is_a_stream_error() {
    let renderer = DynamicObject {
        path_id: 1,
        class_id: ClassIDType::SKINNED_MESH_RENDERER.value(),
        type_name: UnityString::from("SkinnedMeshRenderer"),
        value: structure(vec![("m_Mesh", pointer(0))]),
    };
    let error = export_with_provider(
        &renderer,
        0,
        &MockProvider::default(),
        Limits::conservative(),
    )
    .unwrap_err();
    assert!(matches!(error, Error::Stream(_)));
}
