use super::*;

#[test]
fn legacy_raw_and_web_round_trip() {
    for signature in ["UnityRaw", "UnityWeb"] {
        let mut bundle = UnityBundle::new_legacy(signature, 3, "5.x.x", "5.6.7f1").unwrap();
        bundle.entries = vec![
            entry("one.assets", 0, 0x33, 47),
            entry("one.resS", 0, 0x44, 91),
        ];
        let saved = bundle.save().unwrap();
        let parsed = UnityBundle::from_bytes(saved).unwrap();
        assert_eq!(parsed.signature, signature);
        assert_eq!(parsed.unity_version, "5.x.x");
        assert_eq!(parsed.unity_revision, "5.6.7f1");
        assert!(matches!(parsed.format, BundleFormat::Legacy(_)));
        assert_eq!(parsed.extract("one.assets").unwrap(), vec![0x33; 47]);
        assert_eq!(parsed.extract("one.resS").unwrap(), vec![0x44; 91]);
    }

    let mut version_four = UnityBundle::new_legacy("UnityRaw", 4, "5.x.x", "5.6.7f1").unwrap();
    if let BundleFormat::Legacy(header) = &mut version_four.format {
        header.hash = Some([0x6d; 16]);
        header.crc = Some(0x1234_5678);
        header.levels.insert(
            0,
            LegacyLevel {
                compressed_size: 7,
                uncompressed_size: 9,
            },
        );
    }
    version_four.entries.push(entry("v4", 0, 0x55, 23));
    let parsed = UnityBundle::from_bytes(version_four.save().unwrap()).unwrap();
    let BundleFormat::Legacy(header) = parsed.format else {
        panic!("expected legacy layout");
    };
    assert_eq!(header.hash, Some([0x6d; 16]));
    assert_eq!(header.crc, Some(0x1234_5678));
    assert_eq!(header.levels.len(), 2);
    assert_eq!(
        header.levels[0],
        LegacyLevel {
            compressed_size: 7,
            uncompressed_size: 9,
        }
    );
}

#[test]
fn legacy_invalid_utf8_headers_and_entry_names_round_trip_and_track_edits() {
    let mut bundle = UnityBundle::new_legacy("UnityRaw", 3, "player-x", "engine-y").unwrap();
    bundle.entries.push(entry("entry-z", 0, 0x42, 17));
    let mut encoded = bundle.save().unwrap();
    replace_unique(&mut encoded, b"player-x", b"player-\xff");
    replace_unique(&mut encoded, b"engine-y", b"engine-\xfe");
    replace_unique(&mut encoded, b"entry-z", b"entry-\x80");

    let parsed = UnityBundle::from_bytes(encoded.clone()).unwrap();
    assert_eq!(parsed.version_player_bytes(), b"player-\xff");
    assert_eq!(parsed.version_engine_bytes(), b"engine-\xfe");
    assert_eq!(parsed.entries[0].name_bytes(), b"entry-\x80");
    assert_eq!(
        parsed.entry_by_name_bytes(b"entry-\x80").unwrap().data(),
        &[0x42; 17]
    );
    assert_eq!(parsed.save().unwrap(), encoded);

    let mut edited = parsed.clone();
    edited.unity_version.push_str("-edited");
    edited.entries[0].name.push_str(".assets");
    let reparsed = UnityBundle::from_bytes(edited.save().unwrap()).unwrap();
    assert_eq!(
        reparsed.version_player_bytes(),
        edited.unity_version.as_bytes()
    );
    assert_eq!(reparsed.version_engine_bytes(), b"engine-\xfe");
    assert_eq!(
        reparsed.entries[0].name_bytes(),
        edited.entries[0].name.as_bytes()
    );

    let mut explicitly_replaced = parsed;
    let display_name = explicitly_replaced.entries[0].name.clone();
    explicitly_replaced.entries[0].set_name(display_name.clone());
    assert_eq!(
        explicitly_replaced.entries[0].name_bytes(),
        display_name.as_bytes()
    );
}

#[test]
fn version_six_web_routes_through_file_system_layout() {
    let mut bundle = UnityBundle::new_unityfs(6, "5.x.x", "2018.4.0f1");
    bundle.signature = "UnityWeb".to_owned();
    bundle.format = BundleFormat::FileSystem {
        uses_block_alignment: false,
        header_byte: Some(0x7f),
    };
    bundle.entries.push(entry("CAB-v6", 4, 0xaa, 64));

    let parsed = UnityBundle::from_bytes(bundle.save().unwrap()).unwrap();
    assert_eq!(parsed.signature, "UnityWeb");
    assert!(matches!(
        parsed.format,
        BundleFormat::FileSystem {
            header_byte: Some(0x7f),
            ..
        }
    ));
    assert_eq!(parsed.extract("CAB-v6").unwrap(), vec![0xaa; 64]);

    let mut aligned = UnityBundle::new_unityfs(6, "5.x.x", "2019.4.15f1");
    aligned.signature = "UnityRaw".to_owned();
    if let BundleFormat::FileSystem { header_byte, .. } = &mut aligned.format {
        *header_byte = Some(0);
    }
    aligned.entries.push(entry("CAB-aligned-v6", 4, 0xbb, 31));
    let parsed = UnityBundle::from_bytes(aligned.save().unwrap()).unwrap();
    assert!(matches!(
        parsed.format,
        BundleFormat::FileSystem {
            uses_block_alignment: true,
            ..
        }
    ));
    assert_eq!(parsed.extract("CAB-aligned-v6").unwrap(), vec![0xbb; 31]);
}

#[test]
fn unity_archive_signature_remains_unsupported() {
    let archive = b"UnityArchive\0\0\0\0\x01player\0engine\0".to_vec();
    assert!(matches!(
        UnityBundle::from_bytes(archive),
        Err(Error::Unsupported(_))
    ));
}
