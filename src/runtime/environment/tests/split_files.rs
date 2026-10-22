use super::*;

#[test]
fn joins_split_files_from_any_part_name() {
    let bytes = bundle_bytes(vec![BundleEntry::new(
        "payload.resource",
        0,
        b"split payload".to_vec(),
    )]);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "unityrs-environment-split-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&directory).unwrap();
    let base = directory.join("archive.bundle");
    let midpoint = bytes.len() / 2;
    std::fs::write(split_part_path(&base, 0), &bytes[..midpoint]).unwrap();
    let second = split_part_path(&base, 1);
    std::fs::write(&second, &bytes[midpoint..]).unwrap();

    let loaded = Environment::load(&second);
    std::fs::remove_file(split_part_path(&base, 0)).unwrap();
    std::fs::remove_file(&second).unwrap();
    std::fs::remove_dir(&directory).unwrap();

    let environment = loaded.unwrap();
    assert_eq!(environment.entries[0].name, "archive.bundle");
    assert_eq!(
        environment
            .find_resource("payload.resource")
            .unwrap()
            .data(),
        b"split payload"
    );
}

#[test]
fn dependency_loading_joins_split_parts_from_any_requested_suffix() {
    let directory = TestDirectory::new("split");
    let parts_directory = directory.path().join("Parts");
    std::fs::create_dir_all(&parts_directory).unwrap();
    let child = minimal_v22();
    let midpoint = child.len() / 2;
    let base = parts_directory.join("child.assets");
    std::fs::write(&base, b"ordinary unsplit file").unwrap();
    std::fs::write(split_part_path(&base, 0), &child[..midpoint]).unwrap();
    std::fs::write(split_part_path(&base, 1), &child[midpoint..]).unwrap();

    let root = minimal_v22_with_externals(&["parts/CHILD.assets.split7"]);
    let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
    let report = environment
        .load_dependencies_from(directory.path())
        .unwrap();

    assert!(report.is_complete());
    assert_eq!(report.loaded.len(), 1);
    assert_eq!(
        report.loaded[0].relative_path,
        PathBuf::from("Parts/child.assets")
    );
    assert!(environment.find_serialized("child.assets").is_some());
}

#[test]
fn malformed_split_and_missing_files_are_reported_without_partial_entries() {
    let directory = TestDirectory::new("unresolved");
    let child = minimal_v22();
    let midpoint = child.len() / 2;
    let base = directory.path().join("broken.assets");
    std::fs::write(split_part_path(&base, 0), &child[..midpoint]).unwrap();
    std::fs::write(split_part_path(&base, 2), &child[midpoint..]).unwrap();

    let root = minimal_v22_with_externals(&["broken.assets", "missing.assets"]);
    let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
    let loaded_bytes = environment.loaded_bytes();
    let loaded_nodes = environment.loaded_nodes();
    let report = environment
        .load_dependencies_from(directory.path())
        .unwrap();

    assert_eq!(report.loaded.len(), 0);
    assert_eq!(report.unresolved.len(), 2);
    assert!(report.unresolved[0].reason.contains("split1"));
    assert!(report.unresolved[1].reason.contains("not found"));
    assert_eq!(environment.entries.len(), 1);
    assert_eq!(environment.loaded_bytes(), loaded_bytes);
    assert_eq!(environment.loaded_nodes(), loaded_nodes);
}
