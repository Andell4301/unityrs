use super::*;

#[test]
fn predecoded_object_name_preserves_sanitizing_and_fallbacks() {
    let decoded = DynamicObject {
        path_id: 7,
        class_id: ClassIDType::TEXT_ASSET.value(),
        type_name: UnityString::from("TextAsset"),
        value: Value::Struct(vec![Field::new(
            "m_Name",
            Value::String(UnityString::from("leaf/name")),
        )]),
    };
    assert_eq!(
        object_export_name(ClassIDType::TEXT_ASSET.value(), Some(&decoded)),
        "leaf_name"
    );
    assert_eq!(object_export_name(ClassIDType::FONT.value(), None), "Font");
}

#[test]
fn default_extraction_skips_non_output_classes_before_decoding() {
    let defaults = ExtractOptions::default();
    assert!(is_exportable_class(
        ClassIDType::TEXTURE2_D.value(),
        defaults
    ));
    assert!(is_exportable_class(
        ClassIDType::MONO_BEHAVIOUR.value(),
        defaults
    ));
    assert!(!is_exportable_class(
        ClassIDType::TRANSFORM.value(),
        defaults
    ));
    assert!(!is_exportable_class(
        ClassIDType::GAME_OBJECT.value(),
        ExtractOptions {
            export_unknown_as_typetree: true,
            ..defaults
        }
    ));
    assert!(is_exportable_class(
        ClassIDType::TRANSFORM.value(),
        ExtractOptions {
            export_unknown_as_typetree: true,
            ..defaults
        }
    ));
}

#[test]
fn export_priority_orders_owners_before_owned_assets() {
    let classes = [
        ClassIDType::TEXTURE2_D.value(),
        ClassIDType::MONO_BEHAVIOUR.value(),
        ClassIDType::SPRITE.value(),
        ClassIDType::GAME_OBJECT.value(),
        ClassIDType::AUDIO_CLIP.value(),
    ];
    let mut ordered = classes;
    ordered.sort_by_key(|class_id| export_type_priority(*class_id));
    assert_eq!(
        ordered,
        [
            ClassIDType::GAME_OBJECT.value(),
            ClassIDType::SPRITE.value(),
            ClassIDType::AUDIO_CLIP.value(),
            ClassIDType::MONO_BEHAVIOUR.value(),
            ClassIDType::TEXTURE2_D.value(),
        ]
    );
}

#[test]
fn audio_output_naming_selects_wav_or_sample_extension() {
    let sample = |name: &str, data: u8| crate::audio::AudioSample {
        name: UnityString::from(name),
        data: vec![data],
    };

    let forced_wav = audio_outputs(
        PathBuf::from("voice/source.asset"),
        vec![sample("source.ogg", 1)],
        AudioOutputNaming::AlwaysWav,
    )
    .unwrap();
    assert_eq!(
        forced_wav,
        vec![(PathBuf::from("voice/source.wav"), vec![1])]
    );

    let extension_preserving = audio_outputs(
        PathBuf::from("voice/source.asset"),
        vec![sample("source.ogg", 2)],
        AudioOutputNaming::SampleExtension,
    )
    .unwrap();
    assert_eq!(
        extension_preserving,
        vec![(PathBuf::from("voice/source.ogg"), vec![2])]
    );

    let multiple = audio_outputs(
        PathBuf::from("voice/bank.asset"),
        vec![sample("bank.wav", 3), sample("second", 4)],
        AudioOutputNaming::AlwaysWav,
    )
    .unwrap();
    assert_eq!(
        multiple,
        vec![
            (PathBuf::from("voice/bank/bank.wav.wav"), vec![3]),
            (PathBuf::from("voice/bank/second.wav"), vec![4]),
        ]
    );
}

#[test]
fn graph_children_are_pushed_in_depth_first_visit_order() {
    let mut stack: Vec<(i32, Option<DynamicObject>)> = vec![(99, None)];
    push_depth_first_children(&mut stack, vec![1, 2, 3]).unwrap();

    assert_eq!(stack.pop().unwrap().0, 1);
    assert_eq!(stack.pop().unwrap().0, 2);
    assert_eq!(stack.pop().unwrap().0, 3);
    assert_eq!(stack.pop().unwrap().0, 99);
}

#[test]
fn graph_identity_remains_file_scoped_for_external_references() {
    let first = minimal_serialized_file();
    let second = minimal_serialized_file();

    // Equal path IDs in different SerializedFiles are distinct objects.
    assert_ne!(object_identity(&first, 7), object_identity(&second, 7));
}

#[test]
fn malformed_container_respects_continuation_mode() {
    let mut report = ExtractionReport::default();
    let container = handle_container_result(
        Err(Error::parse("broken container")),
        &mut report,
        "bad.assets",
        42,
        true,
    )
    .unwrap();
    assert!(container.is_none());
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].path_id, 42);
    assert_eq!(
        report.failures[0].class_id,
        ClassIDType::ASSET_BUNDLE.value()
    );

    let strict = handle_container_result(
        Err(Error::parse("broken container")),
        &mut ExtractionReport::default(),
        "bad.assets",
        42,
        false,
    );
    assert!(strict.is_err());
}

#[test]
fn missing_unity_builtin_graph_leaves_are_recognized() {
    let external = |path: &[u8]| FileIdentifier {
        temp_empty: Some(UnityString::default()),
        guid: Some([0; 16]),
        kind: Some(0),
        path: UnityString::from_bytes(path),
    };
    let externals = vec![
        external(b"Resources/unity_builtin_extra"),
        external(b"Library/UNITY DEFAULT RESOURCES"),
        external(b"other.assets"),
    ];

    assert!(points_to_unavailable_builtin(PPtr::new(1, 6), &externals));
    assert!(points_to_unavailable_builtin(PPtr::new(2, 1), &externals));
    assert!(!points_to_unavailable_builtin(PPtr::new(0, 6), &externals));
    assert!(!points_to_unavailable_builtin(PPtr::new(3, 6), &externals));
    assert!(!points_to_unavailable_builtin(PPtr::new(4, 6), &externals));
}
