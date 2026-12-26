use super::*;

#[test]
fn detects_supported_file_families() {
    let serialized = minimal_v22();
    assert_eq!(
        detect_file_kind(&serialized, Some("CAB-main")),
        FileKind::Serialized
    );
    assert_eq!(
        detect_file_kind(&serialized, Some("CAB-main.resS")),
        FileKind::Resource
    );
    assert_eq!(detect_file_kind(b"UnityFS\0", None), FileKind::Bundle);
    assert_eq!(detect_file_kind(b"UnityWebData1.0\0", None), FileKind::Web);
    assert_eq!(
        detect_file_kind(b"TuanjieWebData1.0\0", None),
        FileKind::Web
    );
    assert_eq!(detect_file_kind(&zip_bytes(&[]), None), FileKind::Zip);
    assert_eq!(
        detect_file_kind(b"ordinary bytes", None),
        FileKind::Resource
    );
}

#[test]
fn recursively_loads_web_bundle_assets_and_resources() {
    let bundle = bundle_bytes(vec![
        BundleEntry::new("CAB-main", 0, minimal_v22()),
        BundleEntry::new("CAB-main.resS", 0, b"resource bytes".to_vec()),
    ]);
    let web = web_bytes("game.bundle", bundle, WebCompression::Gzip);
    let environment = Environment::from_named_bytes("build.data", web).unwrap();

    assert_eq!(environment.entries[0].kind(), FileKind::Web);
    assert_eq!(environment.files().count(), 4);
    assert_eq!(environment.assets().count(), 1);
    assert_eq!(environment.objects().count(), 0);
    assert_eq!(
        environment.find_resource("cab-MAIN.ress").unwrap().data(),
        b"resource bytes"
    );
    assert_eq!(
        environment.resource_slice("CAB-main.resS", 2, 6).unwrap(),
        b"source"
    );
    assert_eq!(environment.find_serialized("cab-MAIN").unwrap().version, 22);

    let EnvironmentFile::Web {
        entries: web_entries,
        ..
    } = &environment.entries[0].file
    else {
        unreachable!();
    };
    let EnvironmentFile::Bundle {
        bundle,
        entries: bundle_entries,
    } = &web_entries[0].file
    else {
        unreachable!();
    };
    let resource = bundle_entries[1].file.as_resource().unwrap();
    let source_pointer = bundle.entries[1].data().as_ptr();
    assert_eq!(resource.data().as_ptr(), source_pointer);
    let serialized = bundle_entries[0].file.as_serialized().unwrap();
    assert_eq!(
        serialized.raw_bytes().as_ptr(),
        bundle.entries[0].data().as_ptr()
    );
    let store = environment.resource_store().unwrap();
    assert_eq!(
        store.find(b"CAB-main.resS").unwrap().data().as_ptr(),
        source_pointer
    );
}

#[test]
fn bundle_engine_version_is_used_when_asset_metadata_omits_it() {
    let bundle = bundle_bytes(vec![BundleEntry::new(
        "CAB-versionless",
        0,
        minimal_v22_with_version(""),
    )]);
    let environment = Environment::from_named_bytes("version.bundle", bundle).unwrap();
    let file = environment.find_serialized("CAB-versionless").unwrap();
    assert!(file.unity_version.is_empty());
    let version = file.effective_unity_version().unwrap();
    assert_eq!((version.major, version.minor, version.build), (2022, 3, 62));
}

#[test]
fn recursive_save_propagates_nested_resource_edits_and_names() {
    let bundle = bundle_bytes(vec![BundleEntry::new(
        "CAB-main.resS",
        7,
        b"old bytes".to_vec(),
    )]);
    let web = web_bytes("game.bundle", bundle, WebCompression::Gzip);
    let mut environment = Environment::from_named_bytes("build.data", web).unwrap();

    let EnvironmentFile::Web { entries, .. } = &mut environment.entries[0].file else {
        panic!("expected WebFile root")
    };
    let EnvironmentFile::Bundle { entries, .. } = &mut entries[0].file else {
        panic!("expected nested bundle")
    };
    entries[0].name = "renamed.resS".to_owned();
    entries[0]
        .file
        .as_resource_mut()
        .unwrap()
        .set_data(b"replacement resource".to_vec());

    let rebuilt = environment.save().unwrap();
    let reparsed = Environment::from_named_bytes("build.data", rebuilt).unwrap();
    assert_eq!(
        reparsed.find_resource("renamed.resS").unwrap().data(),
        b"replacement resource"
    );
    let EnvironmentFile::Web { web, entries } = &reparsed.entries[0].file else {
        panic!("expected rebuilt WebFile")
    };
    assert_eq!(web.compression, WebCompression::Gzip);
    let EnvironmentFile::Bundle { bundle, .. } = &entries[0].file else {
        panic!("expected rebuilt bundle")
    };
    assert_eq!(bundle.entries[0].flags, 7);
}

#[test]
fn recursive_save_rebuilds_zip_members() {
    let archive = zip_bytes(&[("nested/payload.resource", b"before")]);
    let mut environment = Environment::from_named_bytes("files.zip", archive).unwrap();
    let EnvironmentFile::Zip { entries } = &mut environment.entries[0].file else {
        panic!("expected ZIP root")
    };
    entries[0]
        .file
        .as_resource_mut()
        .unwrap()
        .set_data(b"after".to_vec());

    let rebuilt = environment.save().unwrap();
    let reparsed = Environment::from_named_bytes("files.zip", rebuilt).unwrap();
    assert_eq!(
        reparsed.find_resource("payload.resource").unwrap().data(),
        b"after"
    );
}

#[test]
fn single_file_save_rejects_ambiguous_roots() {
    let mut environment = Environment::new();
    environment
        .add_bytes("one.resource", b"one".to_vec())
        .unwrap();
    environment
        .add_bytes("two.resource", b"two".to_vec())
        .unwrap();
    assert!(matches!(environment.save(), Err(Error::Parse(_))));
    assert_eq!(environment.save_all().unwrap().len(), 2);
}

#[test]
fn detects_markerless_brotli_webdata_during_loading() {
    let compressed = web_bytes(
        "payload.resource",
        b"brotli resource".to_vec(),
        WebCompression::Brotli,
    );
    assert_eq!(
        detect_file_kind(&compressed, Some("build.data")),
        FileKind::Resource
    );

    let environment = Environment::from_named_bytes("build.data", compressed).unwrap();
    assert_eq!(environment.entries[0].kind(), FileKind::Web);
    assert_eq!(
        environment
            .find_resource("payload.resource")
            .unwrap()
            .data(),
        b"brotli resource"
    );
}

#[test]
fn treats_non_web_gzip_as_a_resource() {
    let compressed = crate::compression::compress_gzip(b"not a web archive").unwrap();
    assert_eq!(detect_file_kind(&compressed, None), FileKind::Web);
    let environment = Environment::from_bytes(compressed.clone()).unwrap();
    let (_, resource) = environment.resources().next().unwrap();
    assert_eq!(resource.data(), compressed);
}

#[test]
fn loads_zip_members_recursively() {
    let serialized = minimal_v22();
    let archive = zip_bytes(&[
        ("assets/CAB-main", serialized.as_slice()),
        ("data/main.resource", b"zip resource"),
    ]);
    let environment = Environment::from_named_bytes("application.apk", archive).unwrap();

    assert_eq!(environment.entries[0].kind(), FileKind::Zip);
    assert_eq!(environment.assets().count(), 1);
    assert_eq!(
        environment.find_resource("MAIN.resource").unwrap().data(),
        b"zip resource"
    );
}

#[test]
fn joins_zip_split_members_in_numeric_order_with_either_start_index() {
    let serialized = scalar_object(7);
    let midpoint = serialized.len() / 2;
    for first in [0, 1] {
        let archive = zip_bytes(&[
            (
                &format!("assets/CAB-main.split{}", first + 1),
                &serialized[midpoint..],
            ),
            ("other.resource", b"other"),
            (
                &format!("assets/CAB-main.split{first}"),
                &serialized[..midpoint],
            ),
        ]);
        let mut environment = Environment::from_named_bytes("application.apk", archive).unwrap();
        assert_eq!(environment.assets().count(), 1);
        let EnvironmentFile::Zip { entries } = &mut environment.entries[0].file else {
            panic!("expected ZIP");
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "assets/CAB-main");
        let file = entries[0].file.as_serialized_mut().unwrap();
        let mut value = file.read_object_value(7).unwrap();
        value.set("m_Value", Value::Int(42));
        file.write_object_value(7, &value).unwrap();
        let saved = environment.save().unwrap();
        let reparsed = Environment::from_named_bytes("application.apk", saved).unwrap();
        assert_eq!(
            reparsed
                .find_serialized("CAB-main")
                .unwrap()
                .read_object_value(7)
                .unwrap()
                .get("m_Value")
                .unwrap()
                .as_i64(),
            Some(42)
        );
        assert_eq!(
            reparsed.find_resource("other.resource").unwrap().data(),
            b"other"
        );
    }
}

#[test]
fn rejects_zip_split_gaps_and_combined_payloads_above_limits() {
    for first in [0, 1, 2] {
        let archive = zip_bytes(&[
            (&format!("payload.resource.split{first}"), b"first"),
            (&format!("payload.resource.split{}", first + 2), b"later"),
        ]);
        assert!(
            matches!(Environment::from_named_bytes("gap.zip", archive), Err(Error::Parse(message)) if message.contains("missing .split"))
        );
    }
    let part = vec![1; 2048];
    let archive = zip_bytes(&[
        ("payload.resource.split1", &part),
        ("payload.resource.split2", &part),
    ]);
    assert!(archive.len() < 3000);
    let limits = Limits {
        max_input_size: 3000,
        ..Limits::default()
    };
    assert!(matches!(
        Environment::from_named_bytes_with_limits("large.zip", archive.clone(), limits),
        Err(Error::LimitExceeded {
            kind: "ZIP member size",
            ..
        })
    ));
    let limits = Limits {
        max_decompressed_size: archive.len() + part.len() * 2 - 1,
        ..Limits::default()
    };
    assert!(matches!(
        Environment::from_named_bytes_with_limits("large.zip", archive, limits),
        Err(Error::LimitExceeded {
            kind: "environment expanded byte count",
            ..
        })
    ));
}

#[test]
fn joins_zip_splits_through_part_999_under_the_logical_child_limit() {
    let parts: Vec<_> = (0..1000)
        .rev()
        .map(|index| {
            (
                format!("payload.resource.split{index}"),
                vec![(index % 256) as u8],
            )
        })
        .collect();
    let entries: Vec<_> = parts
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();
    let archive = zip_bytes(&entries);
    let limits = Limits {
        max_collection_len: 2,
        ..Limits::default()
    };
    let environment =
        Environment::from_named_bytes_with_limits("parts.zip", archive, limits).unwrap();
    assert_eq!(environment.files().count(), 2);
    assert_eq!(
        environment
            .find_resource("payload.resource")
            .unwrap()
            .data(),
        (0..1000)
            .map(|index| (index % 256) as u8)
            .collect::<Vec<_>>()
    );
}

#[test]
fn rejects_unsafe_zip_paths() {
    for name in [
        "../outside",
        "/absolute",
        "C:\\outside",
        "safe/../../outside",
    ] {
        let archive = zip_bytes(&[(name, b"payload")]);
        assert!(matches!(
            Environment::from_named_bytes("unsafe.zip", archive),
            Err(Error::InvalidPath(_))
        ));
    }
}

// Produced with Python's zipfile.ZIP_LZMA (method 14). The Rust zip
// writer does not support this method.
const LZMA_ZIP: &[u8] = b"\
        \x50\x4b\x03\x04\x3f\x00\x02\x00\x0e\x00\x00\x00\x21\x00\x4c\x2e\
        \x6e\x94\x25\x00\x00\x00\xf0\x00\x00\x00\x06\x00\x00\x00\x61\x2e\
        \x72\x65\x73\x53\x09\x04\x05\x00\x5d\x00\x00\x80\x00\x00\x2a\x9b\
        \x89\x27\x78\x60\x5d\xcc\x8e\x37\x01\x09\xd3\xd8\x51\x35\x3c\x56\
        \x7b\x58\xc5\x23\xff\xfe\x60\xa8\x00\x50\x4b\x01\x02\x3f\x03\x3f\
        \x00\x02\x00\x0e\x00\x00\x00\x21\x00\x4c\x2e\x6e\x94\x25\x00\x00\
        \x00\xf0\x00\x00\x00\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\
        \x00\x80\x01\x00\x00\x00\x00\x61\x2e\x72\x65\x73\x53\x50\x4b\x05\
        \x06\x00\x00\x00\x00\x01\x00\x01\x00\x34\x00\x00\x00\x49\x00\x00\
        \x00\x00\x00";

#[test]
fn zip_lzma_members_can_be_read_and_repacked() {
    let env = Environment::from_bytes(LZMA_ZIP.to_vec()).unwrap();
    for parsed in [&env, &Environment::from_bytes(env.save().unwrap()).unwrap()] {
        assert_eq!(
            parsed.find_resource("a.resS").unwrap().data(),
            b"Unity resource ".repeat(16)
        );
    }
}

#[test]
fn zip_lzma_checks_the_dictionary_before_decoding() {
    let mut data = LZMA_ZIP.to_vec();
    // Local header, filename, LZMA version, properties length and first property.
    let offset = 30 + b"a.resS".len() + 5;
    data[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        Environment::from_bytes(data),
        Err(Error::LimitExceeded {
            kind: "LZMA dictionary size",
            ..
        })
    ));
}
