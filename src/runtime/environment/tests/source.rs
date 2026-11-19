use super::*;

#[test]
fn retained_memory_source_loads_references_on_demand_and_refreshes_after_mutation() {
    let child = scalar_object_with_externals(42, &["GRAND.assets"]);
    let midpoint = child.len() / 2;
    let root = streamed_root(
        &["deps\\CHILD.assets.split7"],
        "archive:/payloads/Main.resS",
    );
    let filesystem = MemoryFileSystem::new([
        ("Catalog/Data/Main.assets", root),
        (
            "Catalog/Deps/child.AsSeTs.split0",
            child[..midpoint].to_vec(),
        ),
        (
            "Catalog/Deps/child.AsSeTs.split1",
            child[midpoint..].to_vec(),
        ),
        ("Catalog/Streams/Main.resource", b"stream payload".to_vec()),
        (
            "Catalog/Streams/Later.assets.resS",
            b"later stream payload".to_vec(),
        ),
        ("Catalog/Elsewhere/grand.AsSeTs", scalar_object(77)),
        ("Catalog/Late.assets", scalar_object(99)),
        ("Catalog/unreferenced.bin", b"must stay unread".to_vec()),
    ])
    .unwrap();
    let counting = CountingMemoryFileSystem::new(filesystem);
    let reads = counting.clone();
    let mut environment = Environment::from_filesystem_at_root(
        Arc::new(counting),
        "Catalog",
        "Catalog/Data/Main.assets",
    )
    .unwrap();

    assert_eq!(environment.source_root(), Some("Catalog"));
    assert_eq!(environment.source_path(), Some("Catalog/Data/Main.assets"));
    assert_eq!(environment.entries.len(), 1);
    assert_eq!(reads.reads(), vec!["Catalog/Data/Main.assets"]);

    let report = environment.refresh_source().unwrap();
    assert!(report.is_complete());
    assert_eq!(report.dependencies.loaded.len(), 2);
    assert_eq!(report.loaded_resources, 1);
    assert_eq!(environment.serialized_files().count(), 3);
    assert_eq!(environment.assets().count(), 1);
    assert_eq!(environment.objects().count(), 1);
    assert_eq!(environment.object_refs().count(), 1);
    assert!(
        !environment
            .find_serialized("Main.assets")
            .unwrap()
            .is_dependency
    );
    assert!(
        environment
            .find_serialized("child.assets")
            .unwrap()
            .is_dependency
    );
    assert!(
        environment
            .find_serialized("grand.assets")
            .unwrap()
            .is_dependency
    );
    assert_eq!(
        environment.find_resource("main.resource").unwrap().data(),
        b"stream payload"
    );
    let after_first_refresh = reads.reads();
    assert!(after_first_refresh.contains(&"Catalog/Deps/child.AsSeTs.split0".to_owned()));
    assert!(after_first_refresh.contains(&"Catalog/Deps/child.AsSeTs.split1".to_owned()));
    assert!(after_first_refresh.contains(&"Catalog/Streams/Main.resource".to_owned()));
    assert!(after_first_refresh.contains(&"Catalog/Elsewhere/grand.AsSeTs".to_owned()));
    assert!(!after_first_refresh.contains(&"Catalog/Late.assets".to_owned()));
    assert!(!after_first_refresh.contains(&"Catalog/Streams/Later.assets.resS".to_owned()));
    assert!(!after_first_refresh.contains(&"Catalog/unreferenced.bin".to_owned()));

    let source = environment.find_serialized("Main.assets").unwrap();
    let resolved = PPtr::new(1, 42).resolve(source, &environment).unwrap();
    assert_eq!(resolved.info.path_id, 42);

    environment
        .find_serialized_mut("Main.assets")
        .unwrap()
        .externals
        .push(FileIdentifier {
            temp_empty: Some("".into()),
            guid: Some([0; 16]),
            kind: Some(0),
            path: "LATE.ASSETS".into(),
        });
    environment
        .find_serialized_mut("Main.assets")
        .unwrap()
        .write_object_value(
            1,
            &Value::Struct(vec![Field::new(
                "m_Resource",
                Value::Struct(vec![Field::new(
                    "m_Source",
                    Value::String("archive:/payloads/Later.bin".into()),
                )]),
            )]),
        )
        .unwrap();
    let second = environment.load_missing_from_source().unwrap();
    assert!(second.is_complete());
    assert_eq!(second.dependencies.loaded.len(), 1);
    assert_eq!(second.loaded_resources, 1);
    assert!(environment.find_serialized("late.assets").is_some());
    assert!(
        environment
            .find_serialized("late.assets")
            .unwrap()
            .is_dependency
    );
    assert_eq!(environment.assets().count(), 1);
    assert_eq!(environment.objects().count(), 1);
    assert_eq!(
        environment
            .find_resource("Later.assets.resS")
            .unwrap()
            .data(),
        b"later stream payload"
    );
    assert!(reads.reads().contains(&"Catalog/Late.assets".to_owned()));

    let saved = environment.save().unwrap();
    let saved = SerializedFile::from_bytes(saved).unwrap();
    assert_eq!(saved.objects.len(), 1);
    assert_eq!(saved.externals.len(), 2);
}

#[test]
fn retained_memory_source_opens_primary_split_group_from_any_part() {
    let root = streamed_root(&[], "");
    let midpoint = root.len() / 2;
    let filesystem = MemoryFileSystem::new([
        ("game/root.assets.split0", root[..midpoint].to_vec()),
        ("game/root.assets.split1", root[midpoint..].to_vec()),
    ])
    .unwrap();
    let environment =
        Environment::from_filesystem(Arc::new(filesystem), "game/root.assets.split1").unwrap();

    assert_eq!(environment.source_path(), Some("game/root.assets"));
    assert_eq!(environment.entries[0].name, "root.assets");
    assert_eq!(environment.serialized_files().count(), 1);
    assert!(SerializedFile::from_bytes(environment.save().unwrap()).is_ok());
}

#[test]
fn retained_memory_source_loads_one_based_primary_and_dependency_splits() {
    let root = minimal_v22_with_externals(&["child.assets"]);
    let child = minimal_v22();
    let root_midpoint = root.len() / 2;
    let child_midpoint = child.len() / 2;
    let filesystem = Arc::new(
        MemoryFileSystem::new([
            ("game/root.assets.split1", root[..root_midpoint].to_vec()),
            ("game/root.assets.split2", root[root_midpoint..].to_vec()),
            ("game/child.assets.split1", child[..child_midpoint].to_vec()),
            ("game/child.assets.split2", child[child_midpoint..].to_vec()),
        ])
        .unwrap(),
    );
    for path in ["game/root.assets", "game/root.assets.split2"] {
        let mut environment = Environment::from_filesystem(filesystem.clone(), path).unwrap();
        assert_eq!(environment.source_path(), Some("game/root.assets"));
        let report = environment.refresh_source().unwrap();
        assert!(report.dependencies.is_complete(), "{report:?}");
        assert_eq!(report.dependencies.loaded.len(), 1);
        assert!(environment.find_serialized("child.assets").is_some());
    }
    let limits = Limits {
        max_archive_entries: 1,
        ..Limits::default()
    };
    assert!(matches!(
        Environment::from_filesystem_with_limits(filesystem.clone(), "game/root.assets", limits),
        Err(Error::LimitExceeded {
            kind: "asset source split-file part count",
            ..
        })
    ));
    let limits = Limits {
        max_archive_entries: 2,
        ..Limits::default()
    };
    assert!(
        Environment::from_filesystem_with_limits(filesystem, "game/root.assets", limits).is_ok()
    );
}

#[test]
fn retained_memory_source_enforces_catalog_limits() {
    let filesystem = MemoryFileSystem::new([
        ("catalog/root.assets", minimal_v22()),
        ("catalog/a.bin", vec![1]),
        ("catalog/b.bin", vec![2]),
    ])
    .unwrap();
    let limits = Limits {
        max_archive_entries: 2,
        ..Limits::default()
    };
    let mut environment = Environment::from_filesystem_with_limits(
        Arc::new(filesystem),
        "catalog/root.assets",
        limits,
    )
    .unwrap();
    assert!(matches!(
        environment.refresh_source(),
        Err(Error::LimitExceeded { .. })
    ));
}
