use super::*;

#[test]
fn dependency_loading_recurses_matches_case_and_avoids_cycles_and_duplicates() {
    let directory = TestDirectory::new("recursive");
    let child_directory = directory.path().join("DePs/Sub");
    let grand_directory = directory.path().join("Elsewhere");
    std::fs::create_dir_all(&child_directory).unwrap();
    std::fs::create_dir_all(&grand_directory).unwrap();
    std::fs::write(
        child_directory.join("CHILD.Assets"),
        scalar_object_with_externals(42, &["GRAND.assets"]),
    )
    .unwrap();
    std::fs::write(
        grand_directory.join("grand.ASSETS"),
        scalar_object_with_externals(77, &["ROOT.assets"]),
    )
    .unwrap();

    let root =
        scalar_object_with_externals(1, &["deps\\sub\\child.assets", "DEPS/SUB/CHILD.ASSETS"]);
    let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
    let report = environment
        .load_dependencies_from(directory.path())
        .unwrap();

    assert!(report.is_complete());
    assert_eq!(report.loaded.len(), 2);
    assert!(report.unresolved.is_empty());
    assert_eq!(environment.serialized_files().count(), 3);
    assert_eq!(environment.assets().count(), 1);
    assert_eq!(environment.objects().count(), 1);
    assert_eq!(environment.object_refs().count(), 1);

    let root = environment.find_serialized("root.assets").unwrap();
    let child = environment.find_serialized("child.assets").unwrap();
    let grand = environment.find_serialized("GRAND.assets").unwrap();
    assert!(!root.is_dependency);
    assert!(child.is_dependency);
    assert!(grand.is_dependency);
    assert_eq!(
        PPtr::new(1, 42)
            .resolve(root, &environment)
            .unwrap()
            .info
            .path_id,
        42
    );

    let clone = environment.clone();
    assert_eq!(clone.assets().count(), 1);
    assert_eq!(clone.serialized_files().count(), 3);
    assert!(clone.find_serialized("child.assets").unwrap().is_dependency);
}

#[test]
fn dependency_container_children_are_not_primary_but_remain_findable() {
    let directory = TestDirectory::new("dependency-bundle");
    let dependency = bundle_bytes(vec![
        BundleEntry::new("dependency.bundle", 0, scalar_object(42)),
        BundleEntry::new("dependency.resource", 0, b"dependency bytes".to_vec()),
    ]);
    std::fs::write(directory.path().join("dependency.bundle"), dependency).unwrap();

    let root = scalar_object_with_externals(1, &["dependency.bundle"]);
    let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
    let report = environment
        .load_dependencies_from(directory.path())
        .unwrap();

    assert!(report.is_complete());
    assert_eq!(report.loaded.len(), 1);
    assert_eq!(environment.serialized_files().count(), 2);
    assert_eq!(environment.primary_serialized_files().count(), 1);
    assert_eq!(environment.objects().count(), 1);
    assert!(
        environment
            .find_serialized("dependency.bundle")
            .unwrap()
            .is_dependency
    );
    assert_eq!(
        environment
            .find_resource("dependency.resource")
            .unwrap()
            .data(),
        b"dependency bytes"
    );

    environment
        .add_bytes("explicit.assets", scalar_object(99))
        .unwrap();
    assert_eq!(environment.assets().count(), 2);
    assert_eq!(environment.objects().count(), 2);
    assert!(
        !environment
            .find_serialized("explicit.assets")
            .unwrap()
            .is_dependency
    );
}

#[test]
fn failed_dependency_addition_keeps_primary_role_and_counters_transactional() {
    let mut environment = Environment::from_named_bytes("root.assets", scalar_object(1)).unwrap();
    let entry_count = environment.entries.len();
    let loaded_bytes = environment.loaded_bytes();
    let loaded_nodes = environment.loaded_nodes();
    let malformed = b"UnityFS\0".to_vec();

    assert!(
        environment
            .add_dependency_bytes("bad.bundle".to_owned(), malformed)
            .is_err()
    );
    assert_eq!(environment.entries.len(), entry_count);
    assert_eq!(environment.loaded_bytes(), loaded_bytes);
    assert_eq!(environment.loaded_nodes(), loaded_nodes);
    assert_eq!(environment.assets().count(), 1);
    assert!(
        !environment
            .find_serialized("root.assets")
            .unwrap()
            .is_dependency
    );
}

#[cfg(unix)]
#[test]
fn dependency_loading_does_not_follow_symlinks_or_parent_paths() {
    use std::os::unix::fs::symlink;

    let parent = TestDirectory::new("symlink-parent");
    let directory = parent.path().join("allowed");
    std::fs::create_dir(&directory).unwrap();
    let outside = parent.path().join("outside.assets");
    std::fs::write(&outside, minimal_v22()).unwrap();
    symlink(&outside, directory.join("linked.assets")).unwrap();

    let root = minimal_v22_with_externals(&["linked.assets", "../outside.assets"]);
    let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
    let report = environment.load_dependencies_from(&directory).unwrap();

    assert_eq!(report.loaded.len(), 0);
    assert_eq!(report.unresolved.len(), 2);
    assert_eq!(environment.entries.len(), 1);
}

#[test]
fn dependency_and_resource_discovery_skip_indexing_without_references() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let missing = std::env::temp_dir().join(format!(
        "unityrs-unused-discovery-root-{}-{nonce}",
        std::process::id()
    ));
    let mut environment = Environment::from_named_bytes("root.assets", minimal_v22()).unwrap();

    let dependencies = environment.load_dependencies_from(&missing).unwrap();
    assert!(dependencies.loaded.is_empty());
    assert!(dependencies.unresolved.is_empty());
    assert_eq!(
        environment.load_streamed_resources_from(&missing).unwrap(),
        0
    );
}

#[test]
fn dependency_recursion_honors_the_depth_limit() {
    let directory = TestDirectory::new("depth");
    std::fs::write(
        directory.path().join("child.assets"),
        minimal_v22_with_externals(&["grand.assets"]),
    )
    .unwrap();
    std::fs::write(directory.path().join("grand.assets"), minimal_v22()).unwrap();
    let limits = Limits {
        max_type_tree_depth: 2,
        ..Limits::default()
    };
    let root = minimal_v22_with_externals(&["child.assets"]);
    let mut environment =
        Environment::from_named_bytes_with_limits("root.assets", root, limits).unwrap();
    let error = environment
        .load_dependencies_from(directory.path())
        .unwrap_err();
    assert!(matches!(
        error,
        Error::LimitExceeded {
            kind: "dependency recursion depth",
            ..
        }
    ));
}
