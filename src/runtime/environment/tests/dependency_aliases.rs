use super::*;

#[test]
fn dependency_loading_resolves_numeric_bundle_by_internal_cab_name() {
    let directory = TestDirectory::new("internal-cab");
    let dependency = bundle_bytes(vec![BundleEntry::new("CAB-target", 4, scalar_object(42))]);
    std::fs::write(directory.path().join("123456"), dependency).unwrap();

    let root = scalar_object_with_externals(1, &["archive:/CAB-target/CAB-target"]);
    let mut environment = Environment::from_named_bytes("CAB-root", root).unwrap();
    let report = environment
        .load_dependencies_from(directory.path())
        .unwrap();

    assert!(report.is_complete());
    assert_eq!(report.loaded.len(), 1);
    assert_eq!(report.loaded[0].relative_path, PathBuf::from("123456"));
    let source = environment.find_serialized("CAB-root").unwrap();
    let resolved = PPtr::new(1, 42).resolve(source, &environment).unwrap();
    assert_eq!(resolved.info.path_id, 42);
    assert!(std::ptr::eq(
        resolved.file,
        environment.find_serialized("CAB-target").unwrap()
    ));
}

#[test]
fn internal_cab_probe_reads_split_bundle_metadata_without_joining_payloads() {
    for first in [0, 1] {
        let directory = TestDirectory::new("split-internal-cab");
        let dependency = bundle_bytes(vec![BundleEntry::new(
            "CAB-split-target",
            4,
            scalar_object(42),
        )]);
        let midpoint = dependency.len() / 2;
        let base = directory.path().join("654321");
        std::fs::write(split_part_path(&base, first), &dependency[..midpoint]).unwrap();
        std::fs::write(split_part_path(&base, first + 1), &dependency[midpoint..]).unwrap();

        let root = scalar_object_with_externals(1, &["archive:/CAB-split-target/CAB-split-target"]);
        let mut environment = Environment::from_named_bytes("CAB-root", root).unwrap();
        let report = environment
            .load_dependencies_from(directory.path())
            .unwrap();

        assert!(report.is_complete());
        assert_eq!(report.loaded.len(), 1);
        assert_eq!(report.loaded[0].relative_path, PathBuf::from("654321"));
        let source = environment.find_serialized("CAB-root").unwrap();
        assert_eq!(
            PPtr::new(1, 42)
                .resolve(source, &environment)
                .unwrap()
                .info
                .path_id,
            42
        );
    }
}

#[test]
fn ambiguous_internal_cab_names_remain_unresolved() {
    let directory = TestDirectory::new("ambiguous-internal-cab");
    for (filename, path_id) in [("100", 42), ("200", 77)] {
        let dependency = bundle_bytes(vec![BundleEntry::new(
            "CAB-shared",
            4,
            scalar_object(path_id),
        )]);
        std::fs::write(directory.path().join(filename), dependency).unwrap();
    }

    let root = scalar_object_with_externals(1, &["archive:/CAB-shared/CAB-shared"]);
    let mut environment = Environment::from_named_bytes("CAB-root", root).unwrap();
    let report = environment
        .load_dependencies_from(directory.path())
        .unwrap();

    assert!(report.loaded.is_empty());
    assert_eq!(report.unresolved.len(), 1);
    assert!(
        report.unresolved[0]
            .reason
            .contains("multiple bundle directories")
    );
    assert_eq!(environment.serialized_files().count(), 1);
}

#[test]
fn direct_dependency_filename_precedes_an_internal_cab_alias() {
    let directory = TestDirectory::new("direct-before-internal-cab");
    let aliased = bundle_bytes(vec![BundleEntry::new("CAB-direct", 4, scalar_object(77))]);
    std::fs::write(directory.path().join("000000"), aliased).unwrap();
    std::fs::write(directory.path().join("CAB-direct"), scalar_object(42)).unwrap();

    let root = scalar_object_with_externals(1, &["archive:/CAB-direct/CAB-direct"]);
    let mut environment = Environment::from_named_bytes("CAB-root", root).unwrap();
    let report = environment
        .load_dependencies_from(directory.path())
        .unwrap();

    assert!(report.is_complete());
    assert_eq!(report.loaded.len(), 1);
    assert_eq!(report.loaded[0].relative_path, PathBuf::from("CAB-direct"));
    let source = environment.find_serialized("CAB-root").unwrap();
    assert_eq!(
        PPtr::new(1, 42)
            .resolve(source, &environment)
            .unwrap()
            .info
            .path_id,
        42
    );
}
