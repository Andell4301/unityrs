use super::*;
use crate::UnityFile;

#[test]
fn unity_file_streams_the_outer_bundle_without_parsing_its_children() {
    // A recursive load would fail on this truncated nested bundle.
    let mut bytes = bundle_bytes(vec![BundleEntry::new(
        "broken.bundle",
        0,
        b"UnityFS\0".to_vec(),
    )]);
    bytes.resize(bytes.len() + 64 * 1024, 0);
    let mut reader = Cursor::new(&bytes);
    reader.set_position(12);
    let streamed = UnityFile::from_named_reader("data.unity3d", &mut reader).unwrap();
    assert!(reader.position() < bytes.len() as u64);
    assert!(
        matches!(&streamed, UnityFile::Bundle(bundle) if bundle.extract("broken.bundle") == Some(&b"UnityFS\0"[..]))
    );
    let buffered = UnityFile::from_bytes(bytes).unwrap();
    assert_eq!(streamed.save().unwrap(), buffered.save().unwrap());
}

#[test]
fn unity_file_reader_fallback_preserves_detection_and_resources() {
    let serialized = minimal_v22();
    for (name, bytes, kind) in [
        ("main.assets", serialized.clone(), FileKind::Serialized),
        ("main.resS", serialized.clone(), FileKind::Resource),
        ("raw", b"abc".to_vec(), FileKind::Resource),
        (
            "web",
            web_bytes("main.assets", serialized.clone(), WebCompression::Gzip),
            FileKind::Web,
        ),
        (
            "other.gz",
            b"\x1f\x8bnot a web container".to_vec(),
            FileKind::Resource,
        ),
        (
            "archive.zip",
            zip_bytes(&[("main.assets", &serialized)]),
            FileKind::Zip,
        ),
    ] {
        let mut reader = Cursor::new(&bytes);
        reader.seek(SeekFrom::End(0)).unwrap();
        let streamed = UnityFile::from_named_reader(name, reader).unwrap();
        assert_eq!(streamed.kind(), kind);
        let buffered = UnityFile::from_named_bytes(name, bytes).unwrap();
        assert_eq!(streamed.save().unwrap(), buffered.save().unwrap());
    }

    let malformed = b"UnityFS\0\0\0\0\x08truncated";
    let expected = UnityFile::from_bytes(malformed.to_vec()).unwrap_err();
    let actual = UnityFile::from_reader(Cursor::new(malformed)).unwrap_err();
    assert_eq!(actual.to_string(), expected.to_string());
}

#[test]
fn unity_file_reader_applies_limits_to_both_streamed_and_buffered_files() {
    let limits = Limits {
        max_input_size: 32,
        ..Limits::default()
    };
    assert!(matches!(
        UnityFile::from_reader_with_limits(Cursor::new([0; 33]), limits),
        Err(Error::LimitExceeded { .. })
    ));
    let name_limits = Limits {
        max_string_size: 4,
        ..Limits::default()
    };
    assert!(matches!(
        UnityFile::from_named_reader_with_limits("long.name", Cursor::new([]), name_limits),
        Err(Error::LimitExceeded { .. })
    ));
    let limits = Limits {
        max_bundle_entries: 0,
        max_archive_entries: 0,
        ..Limits::default()
    };
    let bundle = bundle_bytes(vec![BundleEntry::new("payload", 0, vec![1])]);
    let zip = zip_bytes(&[("main.assets", &minimal_v22())]);
    for bytes in [bundle, zip] {
        assert!(matches!(
            UnityFile::from_reader_with_limits(Cursor::new(bytes), limits),
            Err(Error::LimitExceeded { .. })
        ));
    }
}

#[test]
fn named_reader_streams_unityfs_without_buffering_the_trailing_data() {
    let mut bytes = bundle_bytes(vec![BundleEntry::new("CAB-main", 4, scalar_object(1))]);
    // The bundle declares its own end. Additional bytes need not be fetched.
    bytes.resize(bytes.len() + 64 * 1024, 0);
    let mut reader = Cursor::new(&bytes);
    reader.set_position(12);
    let streamed = Environment::from_named_reader("test.bundle", &mut reader).unwrap();
    assert!(reader.position() < bytes.len() as u64);
    let buffered = Environment::from_named_bytes("test.bundle", bytes).unwrap();
    assert_eq!(streamed.entries[0].name, "test.bundle");
    assert_eq!(streamed.loaded_nodes(), buffered.loaded_nodes());
    assert_eq!(streamed.loaded_bytes(), buffered.loaded_bytes());
    assert_eq!(streamed.save().unwrap(), buffered.save().unwrap());
}

#[test]
fn reader_fallback_rewinds_before_loading_other_formats() {
    let root = minimal_v22();
    let mut archive = Cursor::new(zip_bytes(&[("main.assets", &root)]));
    archive.seek(SeekFrom::End(0)).unwrap();
    let mut environment = Environment::from_reader(archive).unwrap();
    assert!(environment.find_serialized("main.assets").is_some());
    environment
        .add_reader("main.resS", Cursor::new(b"abc"))
        .unwrap();
    assert_eq!(
        environment.resource_slice("main.resS", 1, 2).unwrap(),
        b"bc"
    );

    let mut keyed = Environment::with_key(Limits::default(), [0; 16].into());
    keyed.add_reader("main.assets", Cursor::new(root)).unwrap();
    assert!(keyed.find_serialized("main.assets").is_some());
}

#[test]
fn reader_limits_and_failed_fallback_preserve_the_previous_budget() {
    let limits = Limits {
        max_input_size: 32,
        ..Limits::default()
    };
    assert!(matches!(
        Environment::from_reader_with_limits(Cursor::new([0; 33]), limits),
        Err(Error::LimitExceeded { .. })
    ));
    let mut environment = Environment::with_limits(limits);
    environment
        .add_reader("first.resS", Cursor::new([0; 32]))
        .unwrap();
    assert!(
        environment
            .add_reader("bad", Cursor::new(b"UnityFS\0"))
            .is_err()
    );
    assert_eq!(environment.loaded_bytes(), 32);
    assert_eq!(environment.loaded_nodes(), 1);
    assert_eq!(environment.entries.len(), 1);
}

#[test]
fn fallback_limits_the_actual_bytes_even_if_the_stream_grows() {
    // Simulate content appearing after the size check and before the read.
    struct GrowingReader(Cursor<Vec<u8>>);

    impl Seek for GrowingReader {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            let offset = self.0.seek(position)?;
            if position == SeekFrom::End(0) {
                self.0.get_mut().resize(128, 1);
            }
            Ok(offset)
        }
    }

    impl Read for GrowingReader {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buffer)
        }
    }

    let mut reader = GrowingReader(Cursor::new(Vec::new()));
    let limits = Limits {
        max_input_size: 16,
        ..Limits::default()
    };
    assert!(matches!(
        Environment::from_reader_with_limits(&mut reader, limits),
        Err(Error::LimitExceeded { .. })
    ));
    assert_eq!(reader.0.position(), 17);
}

#[test]
fn direct_host_unityfs_load_preserves_lzma_bundle_children() {
    let directory = TestDirectory::new("seekable-lzma");
    let path = directory.path().join("streamed.bundle");
    let resource = (0..256 * 1024)
        .map(|index| ((index / 19) & 0xff) as u8)
        .collect::<Vec<_>>();
    let mut bundle = UnityBundle::new_unityfs(8, "5.x.x", "6000.0.68f1");
    bundle.entries = vec![
        BundleEntry::new("CAB-streamed", 4, minimal_v22()),
        BundleEntry::new("CAB-streamed.resS", 0, resource.clone()),
    ];
    bundle
        .reconfigure_packer(crate::bundle::BundlePacker::Lzma)
        .unwrap();
    let encoded = bundle.save().unwrap();
    let buffered = Environment::from_named_bytes("streamed.bundle", encoded.clone()).unwrap();
    std::fs::write(&path, encoded).unwrap();

    let environment = Environment::load(&path).unwrap();

    assert_eq!(environment.loaded_bytes(), buffered.loaded_bytes());
    assert_eq!(environment.loaded_nodes(), buffered.loaded_nodes());
    assert_eq!(environment.entries[0].name, "streamed.bundle");
    assert!(environment.find_serialized("CAB-streamed").is_some());
    assert_eq!(
        environment
            .find_resource("CAB-streamed.resS")
            .unwrap()
            .data(),
        resource
    );
}

#[test]
fn direct_host_streaming_keeps_nested_bundles_on_buffered_child_path() {
    let directory = TestDirectory::new("seekable-nested");
    let path = directory.path().join("outer.bundle");
    let inner = bundle_bytes(vec![BundleEntry::new(
        "nested.resource",
        0,
        b"nested payload".to_vec(),
    )]);
    let mut outer = UnityBundle::new_unityfs(7, "2022.3.62f2", "2022.3.62f2");
    outer.entries = vec![BundleEntry::new("inner.bundle", 0, inner)];
    std::fs::write(&path, outer.save().unwrap()).unwrap();

    let environment = Environment::load(&path).unwrap();

    assert_eq!(
        environment.find_resource("nested.resource").unwrap().data(),
        b"nested payload"
    );
    let EnvironmentFile::Bundle { entries, .. } = &environment.entries[0].file else {
        panic!("expected streamed outer bundle")
    };
    assert!(matches!(entries[0].file, EnvironmentFile::Bundle { .. }));
}

#[test]
fn direct_host_streaming_retries_malformed_unityfs_for_error_parity() {
    let directory = TestDirectory::new("seekable-malformed");
    let path = directory.path().join("truncated.bundle");
    let truncated = b"UnityFS\0\0\0\0\x08truncated".to_vec();
    std::fs::write(&path, &truncated).unwrap();

    let mut buffered = Environment::new();
    let expected = buffered
        .add_bytes("truncated.bundle", truncated)
        .unwrap_err();
    let actual = Environment::load(&path).unwrap_err();

    assert_eq!(
        std::mem::discriminant(&actual),
        std::mem::discriminant(&expected)
    );
    assert_eq!(actual.to_string(), expected.to_string());
}

#[test]
fn direct_host_streaming_preserves_filename_limit_errors() {
    let directory = TestDirectory::new("seekable-name-limit");
    let path = directory.path().join("long.bundle");
    let encoded = bundle_bytes(vec![BundleEntry::new(
        "payload.resource",
        0,
        b"payload".to_vec(),
    )]);
    std::fs::write(&path, &encoded).unwrap();
    let limits = Limits {
        max_string_size: 4,
        ..Limits::default()
    };

    let expected =
        Environment::from_named_bytes_with_limits("long.bundle", encoded, limits).unwrap_err();
    let actual = Environment::load_with_limits(&path, limits).unwrap_err();

    assert_eq!(
        std::mem::discriminant(&actual),
        std::mem::discriminant(&expected)
    );
    assert_eq!(actual.to_string(), expected.to_string());
}

#[test]
fn direct_host_streaming_honors_the_existing_environment_budget() {
    let directory = TestDirectory::new("seekable-budget");
    let path = directory.path().join("limited.bundle");
    let encoded = bundle_bytes(vec![BundleEntry::new(
        "payload.resource",
        0,
        vec![0x41; 64],
    )]);
    std::fs::write(&path, &encoded).unwrap();
    let limits = Limits {
        max_decompressed_size: encoded.len().saturating_add(31),
        ..Limits::default()
    };
    let mut environment = Environment::with_limits(limits);
    environment.add_bytes("seed.resource", vec![0; 32]).unwrap();
    let loaded_bytes = environment.loaded_bytes();
    let loaded_nodes = environment.loaded_nodes();

    let error = environment.load_path(&path).unwrap_err();

    assert!(matches!(
        error,
        Error::LimitExceeded {
            kind: "environment expanded byte count",
            ..
        }
    ));
    assert_eq!(environment.entries.len(), 1);
    assert_eq!(environment.loaded_bytes(), loaded_bytes);
    assert_eq!(environment.loaded_nodes(), loaded_nodes);
}
