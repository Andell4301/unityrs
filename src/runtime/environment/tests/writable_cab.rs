use super::*;

#[test]
fn writable_cab_in_bundle_copies_flags_registers_external_and_round_trips() {
    let bundle = bundle_bytes(vec![
        BundleEntry::new("CAB-main", 1, minimal_v22()),
        BundleEntry::new("template.resS", 0x27, b"template".to_vec()),
    ]);
    let mut environment = Environment::from_named_bytes("game.bundle", bundle).unwrap();

    {
        let cab = environment
            .get_writable_cab_named("CAB-main", "CAB-edited.resS")
            .unwrap();
        assert_eq!(
            cab.archive_path.as_bytes(),
            b"archive:/CAB-main/CAB-edited.resS"
        );
        assert_eq!(cab.external_index, 0);
        assert_eq!(cab.file_id, 1);
        cab.resource.set_data(b"new streamed data".to_vec());
    }

    let serialized = environment.find_serialized("CAB-main").unwrap();
    assert_eq!(serialized.externals.len(), 1);
    assert_eq!(
        serialized.externals[0].path.as_bytes(),
        b"archive:/CAB-main/CAB-edited.resS"
    );
    let EnvironmentFile::Bundle { bundle, entries } = &environment.entries[0].file else {
        panic!("expected Bundle root")
    };
    assert_eq!(entries.len(), 3);
    assert_eq!(bundle.entries.len(), 3);
    assert_eq!(bundle.entries[2].flags, 0x27);

    let rebuilt = environment.save().unwrap();
    let reparsed = Environment::from_named_bytes("game.bundle", rebuilt).unwrap();
    assert_eq!(
        reparsed.find_resource("CAB-edited.resS").unwrap().data(),
        b"new streamed data"
    );
    let serialized = reparsed.find_serialized("CAB-main").unwrap();
    assert_eq!(serialized.externals.len(), 1);
    assert_eq!(
        serialized.externals[0].path.as_bytes(),
        b"archive:/CAB-main/CAB-edited.resS"
    );
    let EnvironmentFile::Bundle { bundle, .. } = &reparsed.entries[0].file else {
        panic!("expected reparsed Bundle root")
    };
    assert_eq!(bundle.entries[2].flags, 0x27);
}

#[test]
fn writable_cab_in_webfile_uses_default_name_and_round_trips() {
    let web = WebFile::new(vec![WebFileEntry::new("CAB-web", minimal_v22())]);
    let bytes = web.repack(WebCompression::Gzip).unwrap();
    let mut environment = Environment::from_named_bytes("build.data", bytes).unwrap();

    {
        let cab = environment.get_writable_cab("cab-WEB").unwrap();
        assert_eq!(
            cab.archive_path.as_bytes(),
            b"archive:/CAB-web/CAB-EditedStream.resS"
        );
        cab.resource.set_data(b"web streamed data".to_vec());
    }

    let rebuilt = environment.save().unwrap();
    let reparsed = Environment::from_named_bytes("build.data", rebuilt).unwrap();
    assert_eq!(
        reparsed
            .find_resource(DEFAULT_WRITABLE_CAB_NAME)
            .unwrap()
            .data(),
        b"web streamed data"
    );
    let serialized = reparsed.find_serialized("CAB-web").unwrap();
    assert_eq!(serialized.externals.len(), 1);
    assert_eq!(
        serialized.externals[0].path.as_bytes(),
        b"archive:/CAB-web/CAB-EditedStream.resS"
    );
    let EnvironmentFile::Web { web, entries } = &reparsed.entries[0].file else {
        panic!("expected reparsed WebFile root")
    };
    assert_eq!(web.compression, WebCompression::Gzip);
    assert_eq!(web.entries.len(), 2);
    assert_eq!(entries.len(), 2);
}

#[test]
fn writable_cab_reuses_resource_and_external_without_duplicates() {
    let bundle = bundle_bytes(vec![BundleEntry::new("CAB-main", 0, minimal_v22())]);
    let mut environment = Environment::from_named_bytes("game.bundle", bundle).unwrap();
    let loaded_nodes = environment.loaded_nodes();

    {
        let cab = environment
            .get_writable_cab_named("CAB-main", "shared.resS")
            .unwrap();
        cab.resource.set_data(b"first".to_vec());
    }
    let nodes_after_create = environment.loaded_nodes();
    assert_eq!(nodes_after_create, loaded_nodes + 1);

    {
        let cab = environment
            .get_writable_cab_named("cab-MAIN", "SHARED.resS")
            .unwrap();
        assert_eq!(cab.external_index, 0);
        assert_eq!(cab.file_id, 1);
        assert_eq!(cab.resource.data(), b"first");
        cab.resource.set_data(b"second".to_vec());
    }

    assert_eq!(environment.loaded_nodes(), nodes_after_create);
    let serialized = environment.find_serialized("CAB-main").unwrap();
    assert_eq!(serialized.externals.len(), 1);
    let EnvironmentFile::Bundle { bundle, entries } = &environment.entries[0].file else {
        panic!("expected Bundle root")
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(bundle.entries.len(), 2);
    assert_eq!(
        environment.find_resource("shared.resS").unwrap().data(),
        b"second"
    );

    let rebuilt = environment.save().unwrap();
    let reparsed = Environment::from_named_bytes("game.bundle", rebuilt).unwrap();
    assert_eq!(
        reparsed
            .find_serialized("CAB-main")
            .unwrap()
            .externals
            .len(),
        1
    );
    assert_eq!(
        reparsed.find_resource("shared.resS").unwrap().data(),
        b"second"
    );
}

#[test]
fn writable_cab_limit_and_path_failures_are_transactional() {
    let bundle = bundle_bytes(vec![BundleEntry::new("CAB-main", 0, minimal_v22())]);
    let limits = Limits {
        max_bundle_entries: 1,
        ..Limits::default()
    };
    let mut environment =
        Environment::from_named_bytes_with_limits("game.bundle", bundle, limits).unwrap();
    let loaded_nodes = environment.loaded_nodes();

    assert!(matches!(
        environment.get_writable_cab_named("CAB-main", "new.resS"),
        Err(Error::LimitExceeded {
            kind: "writable CAB Bundle entry count",
            ..
        })
    ));
    assert!(matches!(
        environment.get_writable_cab_named("CAB-main", "../escape.resS"),
        Err(Error::InvalidPath(_))
    ));

    assert_eq!(environment.loaded_nodes(), loaded_nodes);
    assert!(environment.find_resource("new.resS").is_none());
    assert!(
        environment
            .find_serialized("CAB-main")
            .unwrap()
            .externals
            .is_empty()
    );
    let EnvironmentFile::Bundle { bundle, entries } = &environment.entries[0].file else {
        panic!("expected Bundle root")
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(bundle.entries.len(), 1);
}
