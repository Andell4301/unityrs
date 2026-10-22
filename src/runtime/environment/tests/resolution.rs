use super::*;

#[test]
fn non_serialized_name_collision_does_not_hide_an_asset_file() {
    let mut environment = Environment::new();
    environment.add_bytes("same.assets", minimal_v22()).unwrap();
    environment
        .add_bytes("same.assets", b"ordinary resource bytes".to_vec())
        .unwrap();

    assert_eq!(
        environment.find_file("same.assets").unwrap().kind(),
        FileKind::Resource
    );
    assert_eq!(
        environment.find_serialized("SAME.ASSETS").unwrap().version,
        22
    );
    assert_eq!(
        environment
            .find_serialized_mut("same.assets")
            .unwrap()
            .version,
        22
    );
}

#[test]
fn external_resolution_stays_with_the_source_bundle() {
    let first = bundle_bytes(vec![
        BundleEntry::new(
            "main-a.assets",
            0,
            minimal_v22_with_externals(&["shared.assets"]),
        ),
        BundleEntry::new("shared.assets", 0, minimal_v22_with_version("2021.3.1f1")),
    ]);
    let second = bundle_bytes(vec![
        BundleEntry::new(
            "main-b.assets",
            0,
            minimal_v22_with_externals(&["SHARED.ASSETS"]),
        ),
        BundleEntry::new("shared.assets", 0, minimal_v22_with_version("2022.3.2f1")),
    ]);
    let missing_local_target = bundle_bytes(vec![BundleEntry::new(
        "main-c.assets",
        0,
        minimal_v22_with_externals(&["shared.assets"]),
    )]);

    let mut environment = Environment::from_named_bytes("first.bundle", first).unwrap();
    environment.add_bytes("second.bundle", second).unwrap();
    environment
        .add_bytes("third.bundle", missing_local_target)
        .unwrap();

    let source_a = environment
        .serialized_files()
        .find(|(entry, _)| entry.name == "main-a.assets")
        .map(|(_, file)| file)
        .unwrap();
    let source_b = environment
        .serialized_files()
        .find(|(entry, _)| entry.name == "main-b.assets")
        .map(|(_, file)| file)
        .unwrap();
    let source_c = environment
        .serialized_files()
        .find(|(entry, _)| entry.name == "main-c.assets")
        .map(|(_, file)| file)
        .unwrap();

    assert_eq!(
        environment
            .resolve_external(source_a, 1)
            .unwrap()
            .unity_version
            .as_str(),
        Some("2021.3.1f1")
    );
    assert_eq!(
        environment
            .resolve_external(source_b, 1)
            .unwrap()
            .unity_version
            .as_str(),
        Some("2022.3.2f1")
    );
    assert!(environment.resolve_external(source_c, 1).is_err());
}

#[test]
fn external_resolution_uses_an_unambiguous_global_fallback() {
    let source_bundle = bundle_bytes(vec![BundleEntry::new(
        "main.assets",
        0,
        minimal_v22_with_externals(&["elsewhere.assets"]),
    )]);
    let target_bundle = bundle_bytes(vec![BundleEntry::new(
        "elsewhere.assets",
        0,
        minimal_v22_with_version("2020.3.9f1"),
    )]);
    let mut environment = Environment::from_named_bytes("source.bundle", source_bundle).unwrap();
    environment
        .add_bytes("target.bundle", target_bundle)
        .unwrap();
    let source = environment.find_serialized("main.assets").unwrap();

    assert_eq!(
        environment
            .resolve_external(source, 1)
            .unwrap()
            .unity_version
            .as_str(),
        Some("2020.3.9f1")
    );
}
