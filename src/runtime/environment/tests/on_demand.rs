use super::*;

#[test]
fn a_qualified_dependency_skips_cached_and_indexed_siblings_in_other_directories() {
    let filesystem = CountingMemoryFileSystem::new(
        MemoryFileSystem::new([
            (
                "main.assets",
                minimal_v22_with_externals(&["b/child.assets"]),
            ),
            ("a/voice.resS", b"wrong".to_vec()),
            ("b/voice.resource", b"right".to_vec()),
            ("b/child.assets", scalar_object(42)),
        ])
        .unwrap(),
    );
    let mut env =
        Environment::from_filesystem(Arc::new(filesystem.clone()), "main.assets").unwrap();
    env.add_bytes("a/child.assets", scalar_object(7)).unwrap();
    env.resolve_pptr_from_source("main.assets", PPtr::new(1, 42))
        .unwrap();
    assert_eq!(
        env.resource_slice_from_source("b/voice.resS", 0, 5)
            .unwrap(),
        b"right"
    );
    assert_eq!(
        filesystem.reads(),
        ["main.assets", "b/child.assets", "b/voice.resource"]
    );
}

#[test]
fn a_long_resource_alias_never_loses_its_requested_directory() {
    let directory = TestDirectory::new("on-demand-scoped-limit");
    fs::write(directory.path().join("v.resource"), b"other").unwrap();
    let mut env = Environment::with_limits(Limits {
        max_string_size: 10,
        ..Limits::default()
    });
    assert!(
        env.resource_slice_from("b/v.resS", 0, 5, directory.path())
            .is_err()
    );
    assert!(env.entries.is_empty());
}

#[test]
fn same_named_siblings_resolve_by_relative_path() {
    let directory = TestDirectory::new("on-demand-siblings");
    let root = directory.path();
    fs::create_dir(root.join("b")).unwrap();
    fs::write(root.join("b/same.assets"), scalar_object(7)).unwrap();
    fs::write(root.join("b/same.resS"), b"second").unwrap();
    let mut env = Environment::from_named_bytes(
        "a/same.assets",
        scalar_object_with_externals(1, &["b/same.assets"]),
    )
    .unwrap();
    env.add_bytes("a/same.resS", b"first".to_vec()).unwrap();
    for _ in 0..2 {
        env.resolve_pptr_from("a/same.assets", PPtr::new(1, 7), root)
            .unwrap();
        assert_eq!(
            env.resource_slice_from("b/same.resS", 0, 6, root).unwrap(),
            b"second"
        );
        assert_eq!(
            env.resource_slice_from("A/SAME.ress", 0, 5, root).unwrap(),
            b"first"
        );
    }
    assert_eq!(env.entries.len(), 4);
    assert!(
        env.resolve_pptr_from("same.assets", PPtr::new(0, 1), root)
            .is_err()
    );
}

#[test]
fn exact_resource_with_container_magic_fits_even_if_an_alias_is_too_long() {
    let directory = TestDirectory::new("on-demand-raw");
    fs::write(directory.path().join("voice.resS"), b"UnityFS\0").unwrap();
    let mut env = Environment::with_limits(Limits {
        max_string_size: 10,
        ..Limits::default()
    });
    assert_eq!(
        env.resource_slice_from("voice.resS", 0, 8, directory.path())
            .unwrap(),
        b"UnityFS\0"
    );
    assert_eq!(env.loaded_bytes(), 8);
    assert_eq!(env.loaded_nodes(), 1);
}

#[test]
fn split_resource_uses_the_joined_name_for_raw_payloads() {
    let source = MemoryFileSystem::new([
        ("main.assets", minimal_v22()),
        ("audio.resS.split0", b"PK".to_vec()),
        ("audio.resS.split1", vec![3, 4]),
    ])
    .unwrap();
    let mut env = Environment::from_filesystem(Arc::new(source), "main.assets").unwrap();
    assert_eq!(
        env.resource_slice_from_source("audio.resS.split1", 0, 4)
            .unwrap(),
        b"PK\x03\x04"
    );
    assert_eq!(
        env.resource_slice_from_source("audio.resS", 0, 4).unwrap(),
        b"PK\x03\x04"
    );
    assert_eq!(env.entries.len(), 2);
}

#[test]
fn retained_source_fetches_and_caches_only_the_requested_files() {
    let filesystem = CountingMemoryFileSystem::new(
        MemoryFileSystem::new([
            (
                "data/main.assets",
                streamed_root(&["CHILD.assets", "other.assets"], "audio.resS"),
            ),
            (
                "data/child.assets",
                scalar_object_with_externals(42, &["other.assets"]),
            ),
            ("data/audio.resource", b"payload".to_vec()),
            ("data/other.assets", scalar_object(77)),
        ])
        .unwrap(),
    );
    let mut environment =
        Environment::from_filesystem(Arc::new(filesystem.clone()), "data/main.assets").unwrap();
    let source = environment.find_serialized("main.assets").unwrap();
    let pointer = PPtr::new(1, 42);
    assert!(pointer.resolve(source, &environment).is_err());
    assert_eq!(
        environment
            .resolve_pptr_from_source("main.assets", PPtr::new(0, 1))
            .unwrap()
            .info
            .path_id,
        1
    );
    assert_eq!(filesystem.reads(), ["data/main.assets"]);

    for _ in 0..2 {
        let resolved = environment
            .resolve_pptr_from_source("Main.assets", pointer)
            .unwrap();
        assert_eq!(resolved.info.path_id, 42);
        assert!(resolved.file.is_dependency);
    }
    assert_eq!(
        filesystem.reads(),
        ["data/main.assets", "data/child.assets"]
    );
    for _ in 0..2 {
        assert_eq!(
            environment
                .resource_slice_from_source("archive:/CAB/audio.resS", 1, 2)
                .unwrap(),
            b"ay"
        );
    }
    assert_eq!(
        filesystem.reads(),
        [
            "data/main.assets",
            "data/child.assets",
            "data/audio.resource"
        ]
    );
    assert_eq!(environment.assets().count(), 1);
    let report = environment.refresh_source().unwrap();
    assert_eq!(report.dependencies.loaded.len(), 1);
    assert_eq!(report.loaded_resources, 0);
    assert_eq!(filesystem.reads().len(), 4);
}

#[test]
fn bad_pointer_and_resource_ranges_do_not_commit_failed_lookups() {
    let filesystem = MemoryFileSystem::new([
        ("main.assets", minimal_v22_with_externals(&["child.assets"])),
        ("child.assets", scalar_object(7)),
        ("stream.resS", vec![1, 2, 3]),
    ])
    .unwrap();
    let mut env = Environment::from_filesystem(Arc::new(filesystem), "main.assets").unwrap();
    let before = env.loaded_bytes();
    assert!(
        env.resolve_pptr_from_source("main.assets", PPtr::new(1, 99))
            .is_err()
    );
    assert!(env.resource_slice_from_source("stream.resS", 3, 1).is_err());
    assert_eq!(env.loaded_bytes(), before);
    assert_eq!(env.loaded_nodes(), 1);
    assert_eq!(env.entries.len(), 1);
    env.resolve_pptr_from_source("main.assets", PPtr::new(1, 7))
        .unwrap();
    assert_eq!(
        env.resource_slice_from_source("stream.resS", 0, 1).unwrap(),
        &[1]
    );
}

#[test]
fn explicit_host_root_finds_bundle_aliases_and_split_resources() {
    let directory = TestDirectory::new("on-demand");
    let root = directory.path();
    let dependency = bundle_bytes(vec![BundleEntry::new("CAB-child", 4, scalar_object(42))]);
    fs::write(root.join("123"), dependency).unwrap();
    fs::write(root.join("audio.resS.split1"), b"one").unwrap();
    fs::write(root.join("audio.resS.split2"), b"two").unwrap();
    let mut env = Environment::from_named_bytes(
        "main.assets",
        minimal_v22_with_externals(&["archive:/CAB-child/CAB-child"]),
    )
    .unwrap();
    let pointer = PPtr::new(1, 42);
    assert!(
        env.resolve_pptr_from_source("main.assets", pointer)
            .is_err()
    );
    let object = env.resolve_pptr_from("main.assets", pointer, root).unwrap();
    assert_eq!(object.info.path_id, 42);
    assert_eq!(env.entries.len(), 2);
    assert_eq!(
        env.resource_slice_from("audio.resS", 1, 4, root).unwrap(),
        b"netw"
    );
    // Cached reads do not touch the filesystem at all.
    env.resolve_pptr_from("main.assets", pointer, root.join("missing"))
        .unwrap();
    assert_eq!(
        env.resource_slice_from("audio.resS", 1, 4, root.join("missing"))
            .unwrap(),
        b"netw"
    );
}

#[test]
fn on_demand_lookups_cannot_leave_the_selected_root() {
    let directory = TestDirectory::new("on-demand-root");
    let root = directory.path().join("allowed");
    fs::create_dir(&root).unwrap();
    fs::write(directory.path().join("outside.assets"), scalar_object(42)).unwrap();
    fs::write(directory.path().join("outside.resS"), b"outside").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("../outside.resS", root.join("outside.resS")).unwrap();
    let mut env = Environment::from_named_bytes(
        "main.assets",
        minimal_v22_with_externals(&["../outside.assets"]),
    )
    .unwrap();
    assert!(
        env.resolve_pptr_from("main.assets", PPtr::new(1, 42), &root)
            .is_err()
    );
    assert!(
        env.resource_slice_from("../outside.resS", 0, 1, &root)
            .is_err()
    );
    assert_eq!(env.entries.len(), 1);
}
