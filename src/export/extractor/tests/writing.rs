use super::*;

#[test]
fn public_export_paths_check_both_separator_styles_before_removing_directories() {
    assert_eq!(
        checked_export_path(r"Assets\UI/./名前.png", 1).unwrap(),
        Path::new("UI/名前.png")
    );
    for path in [
        "",
        ".",
        "/a/b",
        r"\root",
        r"\\server\share",
        r"C:\dir\file",
        "a/../b",
        r"..\b",
        "a/./..",
        "a\0b",
        "dir/file:stream",
    ] {
        assert!(checked_export_path(path, 0).is_err(), "{path:?}");
    }
    assert!(checked_export_path("a/../b", 2).is_err());
    assert!(checked_export_path("Assets/ui", 2).is_err());
}

#[test]
fn paths_reject_parent_absolute_and_empty_components() {
    assert!(normalize_relative_path(Path::new("safe/file.txt")).is_ok());
    assert!(normalize_relative_path(Path::new("../escape")).is_err());
    assert!(normalize_relative_path(Path::new("/absolute")).is_err());
    assert!(container_path("a/b/c.png", 2).is_ok());
    assert!(container_path("a", 1).is_err());
}

#[test]
fn duplicate_names_gain_stable_path_ids() {
    let mut used = HashSet::new();
    let first = allocate_output_path(
        PathBuf::from("x.png"),
        7,
        false,
        ExtractionCollisionPolicy::PreserveAll,
        &mut used,
    )
    .unwrap();
    let second = allocate_output_path(
        PathBuf::from("x.png"),
        8,
        false,
        ExtractionCollisionPolicy::PreserveAll,
        &mut used,
    )
    .unwrap();
    assert_eq!(first, PathBuf::from("x.png"));
    assert_eq!(second, PathBuf::from("x_8.png"));
}

#[test]
fn overwrite_collision_policy_reuses_the_requested_path() {
    let mut used = HashSet::new();
    let first = allocate_output_path(
        PathBuf::from("x.png"),
        7,
        false,
        ExtractionCollisionPolicy::Overwrite,
        &mut used,
    )
    .unwrap();
    let second = allocate_output_path(
        PathBuf::from("x.png"),
        8,
        false,
        ExtractionCollisionPolicy::Overwrite,
        &mut used,
    )
    .unwrap();
    assert_eq!(first, PathBuf::from("x.png"));
    assert_eq!(second, first);
}

#[test]
fn game_object_directory_appends_path_id_when_requested() {
    assert_eq!(
        game_object_output_directory(PathBuf::from("nested/root.prefab"), 42, false).unwrap(),
        PathBuf::from("nested/root")
    );
    assert_eq!(
        game_object_output_directory(PathBuf::from("nested/root.prefab"), 42, true).unwrap(),
        PathBuf::from("nested/root_42")
    );
}

#[test]
fn reusable_output_paths_preserve_each_exporters_extension_policy() {
    assert_eq!(
        reusable_output_path(
            ClassIDType::TEXTURE2_D.value(),
            PathBuf::from("new/texture"),
            Path::new("old/texture.png"),
        ),
        Some(PathBuf::from("new/texture.png"))
    );
    assert_eq!(
        reusable_output_path(
            ClassIDType::TEXTURE2_D.value(),
            PathBuf::from("new/texture.ktx"),
            Path::new("old/texture.png"),
        ),
        Some(PathBuf::from("new/texture.png"))
    );
    for class in [ClassIDType::TEXTURE2_D, ClassIDType::SPRITE] {
        let suggested = PathBuf::from("new/texture.JPEG");
        assert_eq!(
            reusable_output_path(
                class.value(),
                suggested.clone(),
                Path::new("old/child_1.jpg")
            ),
            Some(suggested.clone())
        );
        assert!(
            reusable_output_path(class.value(), suggested, Path::new("old/child_1.png")).is_none()
        );
    }
    assert_eq!(
        reusable_output_path(
            ClassIDType::MESH.value(),
            PathBuf::from("new/mesh.fbx"),
            Path::new("old/mesh.obj")
        ),
        Some(PathBuf::from("new/mesh.fbx"))
    );
    assert!(
        reusable_output_path(
            ClassIDType::AUDIO_CLIP.value(),
            PathBuf::from("new/audio"),
            Path::new("old/audio.wav")
        )
        .is_none()
    );
    assert!(!object_output_can_be_reused(ClassIDType::SHADER.value()));
}

#[test]
fn directory_writer_preserves_payloads_and_overwrite_rules() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let root = std::env::temp_dir().join(format!(
        "unityrs-extractor-write-{}-{nonce}",
        std::process::id()
    ));
    let assets = [asset("nested/one.bin", b"one"), asset("two.bin", b"two")];
    let written = write_extracted_assets(&root, &assets, false).unwrap();
    assert_eq!(written.len(), 2);
    assert_eq!(fs::read(root.join("nested/one.bin")).unwrap(), b"one");
    assert_eq!(fs::read(root.join("two.bin")).unwrap(), b"two");
    assert!(write_extracted_assets(&root, &assets, false).is_err());

    let replacement = [asset("two.bin", b"replacement")];
    assert_eq!(
        write_extracted_assets(&root, &replacement, true)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(fs::read(root.join("two.bin")).unwrap(), b"replacement");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn directory_writer_reuses_opened_files_and_discards_stale_entries() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let root = std::env::temp_dir().join(format!(
        "unityrs-extractor-reuse-{}-{nonce}",
        std::process::id()
    ));
    let mut writer = AssetDirectoryWriter::new(&root, false, false).unwrap();
    let file = minimal_serialized_file();
    let identity = object_identity(&file, 42);
    let index = writer.write_data(Path::new("one.bin"), b"payload").unwrap();
    writer.remember_reusable_output(identity, index);

    let cached_index = writer.reusable_output(identity).unwrap();
    assert_eq!(cached_index, index);
    let source = writer.open_reusable_output(identity, cached_index).unwrap();
    writer
        .copy_opened(Path::new("nested/two.bin"), source)
        .unwrap();
    assert_eq!(fs::read(root.join("nested/two.bin")).unwrap(), b"payload");

    fs::remove_file(root.join("one.bin")).unwrap();
    assert!(
        writer
            .open_reusable_output(identity, cached_index)
            .is_none()
    );
    assert!(writer.reusable_output(identity).is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn directory_writer_bounds_optional_reuse_metadata() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let root = std::env::temp_dir().join(format!(
        "unityrs-extractor-reuse-bound-{}-{nonce}",
        std::process::id()
    ));
    let mut writer = AssetDirectoryWriter::new(&root, false, false).unwrap();
    let file = minimal_serialized_file();
    let bound = i64::try_from(MAX_REUSABLE_OUTPUTS).unwrap();

    for path_id in 0..bound {
        writer.remember_reusable_output(object_identity(&file, path_id), 0);
    }
    assert_eq!(writer.reusable_outputs.len(), MAX_REUSABLE_OUTPUTS);
    writer.remember_reusable_output(object_identity(&file, bound), 0);
    assert_eq!(writer.reusable_outputs.len(), MAX_REUSABLE_OUTPUTS);
    assert!(
        writer
            .reusable_output(object_identity(&file, bound))
            .is_none()
    );

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn overwrite_writer_never_exposes_a_reusable_source() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let root = std::env::temp_dir().join(format!(
        "unityrs-extractor-overwrite-reuse-{}-{nonce}",
        std::process::id()
    ));
    let mut writer = AssetDirectoryWriter::new(&root, true, false).unwrap();
    let file = minimal_serialized_file();
    let identity = object_identity(&file, 42);
    let index = writer
        .write_data(Path::new("source.bin"), b"payload")
        .unwrap();

    #[cfg(unix)]
    fs::hard_link(root.join("source.bin"), root.join("destination.bin")).unwrap();

    // An overwrite destination may already be a hard link to this file.
    // Refusing to expose the source prevents opening that alias with
    // truncate from emptying both the destination and the source.
    writer.remember_reusable_output(identity, index);
    assert!(writer.reusable_output(identity).is_none());
    assert!(writer.open_reusable_output(identity, index).is_none());
    assert_eq!(fs::read(root.join("source.bin")).unwrap(), b"payload");
    #[cfg(unix)]
    assert_eq!(fs::read(root.join("destination.bin")).unwrap(), b"payload");

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn writer_rejects_unsafe_paths_before_opening_them() {
    let root = std::env::temp_dir().join(format!(
        "unityrs-extractor-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    let bad = asset("../escape.txt", b"bad");
    assert!(write_extracted_assets(&root, &[bad], false).is_err());
}
