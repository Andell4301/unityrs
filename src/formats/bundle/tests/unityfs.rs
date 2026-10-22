use super::*;

#[test]
fn unityfs_v9_follows_offsets_and_skips_zero_output_blocks() {
    for info_at_end in [false, true] {
        let encoded = version_nine_offset_fixture(info_at_end, 32);
        let mut parsed = assert_seekable_bundle_parity(encoded.clone());
        assert_eq!(parsed.extract("payload.resource"), Some(&b"abcde"[..]));
        assert_eq!(
            parsed
                .blocks
                .iter()
                .map(|block| block.offset)
                .collect::<Vec<_>>(),
            [Some(32), Some(16), Some(0)]
        );
        let names = probe_file_system_entry_names(
            &mut Cursor::new(encoded),
            Limits::default(),
            None,
            &CompressionCodecRegistry::default(),
        )
        .unwrap();
        assert_eq!(names, ["payload.resource"]);

        parsed
            .entry_mut("payload.resource")
            .unwrap()
            .set_data(b"changed payload".to_vec());
        let saved = parsed.save().unwrap();
        let rebuilt = assert_seekable_bundle_parity(saved);
        assert_eq!(rebuilt.bundle_version, 9);
        assert_eq!(
            rebuilt.extract("payload.resource"),
            Some(&b"changed payload"[..])
        );
        assert!(
            rebuilt
                .blocks
                .iter()
                .all(|block| block.offset.unwrap() % 16 == 0)
        );
    }
}

#[test]
fn unityfs_v9_rejects_offsets_outside_its_block_data() {
    for info_at_end in [false, true] {
        for offset in [64, u64::MAX] {
            let encoded = version_nine_offset_fixture(info_at_end, offset);
            assert!(UnityBundle::from_bytes(encoded.clone()).is_err());
            assert!(
                parse_seekable_unityfs(
                    &mut Cursor::new(encoded.clone()),
                    Limits::default(),
                    &CompressionCodecRegistry::default(),
                )
                .is_err()
            );
            assert!(
                probe_file_system_entry_names(
                    &mut Cursor::new(encoded),
                    Limits::default(),
                    None,
                    &CompressionCodecRegistry::default(),
                )
                .is_err()
            );
        }
    }
}

#[test]
fn unityfs_lz4_chunk_boundaries_and_fallback_use_each_chunks_size() {
    const CHUNK: usize = 0x20_000;
    for version in [7, 9] {
        for packer in [BundlePacker::Lz4, BundlePacker::Lz4Hc] {
            // Incompressible leading data makes encoded offsets exceed a
            // chunk; a compressible trailing chunk must still use LZ4.
            let mut state = 0x1234_5678u32;
            let mut payload = Vec::with_capacity(CHUNK * 3);
            for _ in 0..CHUNK * 2 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                payload.push(state as u8);
            }
            payload.resize(CHUNK * 3, 7);
            let mut bundle = UnityBundle::new_unityfs(version, "6000.3.0f1", "6000.3.0f1");
            bundle.entries = vec![BundleEntry::new("chunks.resource", 0, payload.clone())];
            let parsed = assert_seekable_bundle_parity(bundle.save_with_packer(packer).unwrap());
            assert_eq!(parsed.extract("chunks.resource"), Some(payload.as_slice()));
            assert_eq!(parsed.blocks.len(), 3);
            assert!(
                parsed
                    .blocks
                    .iter()
                    .all(|block| block.uncompressed_size as usize == CHUNK)
            );
            assert_eq!(parsed.blocks[0].flags & 0x3f, 0);
            assert_eq!(parsed.blocks[1].flags & 0x3f, 0);
            let compressed_id = if packer == BundlePacker::Lz4 { 2 } else { 3 };
            assert_eq!(parsed.blocks[2].flags & 0x3f, compressed_id);
            if version >= 9 {
                assert_eq!(parsed.blocks[0].offset, Some(0));
                assert_eq!(parsed.blocks[1].offset, Some(CHUNK as u64));
                assert_eq!(parsed.blocks[2].offset, Some((CHUNK * 2) as u64));
            } else {
                assert!(parsed.blocks.iter().all(|block| block.offset.is_none()));
            }
        }
    }
}

#[test]
fn unityfs_round_trip_preserves_headers_flags_blocks_and_entries() {
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.archive_flags |= ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING;
    bundle.block_info_hash = [0x5a; 16];
    bundle.entries = vec![
        entry("CAB-main", 4, 0x11, 700),
        entry("CAB-main.resS", 0x80, 0x22, 350),
    ];
    bundle.blocks = vec![
        BlockInfo {
            uncompressed_size: 500,
            compressed_size: 0,
            flags: Compression::Lz4 as u16,
            offset: None,
        },
        BlockInfo {
            uncompressed_size: 550,
            compressed_size: 0,
            flags: Compression::None as u16,
            offset: None,
        },
    ];

    let saved = bundle.save().unwrap();
    let parsed = UnityBundle::from_bytes(saved).unwrap();
    assert_eq!(parsed.signature, "UnityFS");
    assert_eq!(parsed.bundle_version, 7);
    assert_eq!(parsed.version_player(), "2022.3.1f1");
    assert_eq!(parsed.version_engine(), "2022.3.1f1");
    assert_eq!(parsed.archive_flags, bundle.archive_flags);
    assert_eq!(parsed.block_info_hash, [0x5a; 16]);
    assert_eq!(
        parsed
            .blocks
            .iter()
            .map(|block| block.flags)
            .collect::<Vec<_>>(),
        vec![Compression::Lz4 as u16, Compression::None as u16]
    );
    assert_eq!(parsed.entry("CAB-main").unwrap().flags, 4);
    assert_eq!(parsed.entry("CAB-main").unwrap().data(), vec![0x11; 700]);
    assert_eq!(parsed.entry("CAB-main.resS").unwrap().flags, 0x80);
    assert_eq!(
        parsed
            .resolve_stream("archive:/CAB-main/CAB-main.resS", 10, 8)
            .unwrap(),
        vec![0x22; 8]
    );

    let (shared_data, _) = collect_entry_data(&parsed, Limits::default()).unwrap();
    assert!(matches!(shared_data, Cow::Borrowed(_)));
    let mut edited = parsed.clone();
    edited.entries[0].set_data(vec![0x33; 700]);
    let (rebuilt_data, _) = collect_entry_data(&edited, Limits::default()).unwrap();
    assert!(matches!(rebuilt_data, Cow::Owned(_)));
}

#[test]
fn mutable_entries_rebuild_offsets_and_beginning_padding() {
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
        | ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
        | Compression::Lz4 as u32;
    bundle.entries = vec![entry("first", 4, 1, 3), entry("second", 7, 2, 5)];
    bundle.entry_mut("first").unwrap().set_data(vec![9; 41]);

    let saved = bundle.save().unwrap();
    let parsed = UnityBundle::from_bytes(saved).unwrap();
    assert_eq!(parsed.extract("first").unwrap(), vec![9; 41]);
    assert_eq!(parsed.extract("second").unwrap(), vec![2; 5]);
    assert_eq!(parsed.entry("second").unwrap().source_offset, 41);
    assert_eq!(parsed.entry("second").unwrap().flags, 7);
    assert_eq!(parsed.archive_flags, bundle.archive_flags);
}

#[test]
fn unityfs_invalid_utf8_entry_name_round_trips() {
    let mut bundle = UnityBundle::new_unityfs(7, "5.x.x", "5.6.7f1");
    bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED;
    bundle.blocks = vec![BlockInfo {
        uncompressed_size: 0,
        compressed_size: 0,
        flags: Compression::None as u16,
        offset: None,
    }];
    bundle.entries.push(entry("CAB-entry-z", 4, 0x35, 31));
    let mut encoded = bundle.save().unwrap();
    replace_unique(&mut encoded, b"CAB-entry-z", b"CAB-entry-\xff");

    let parsed = UnityBundle::from_bytes(encoded.clone()).unwrap();
    assert_eq!(parsed.entries[0].name_bytes(), b"CAB-entry-\xff");
    assert_eq!(parsed.save().unwrap(), encoded);
    let reparsed = UnityBundle::from_bytes(parsed.save().unwrap()).unwrap();
    assert_eq!(reparsed.entries[0].name_bytes(), b"CAB-entry-\xff");
}

#[test]
fn malformed_exact_block_size_and_limits_are_rejected() {
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED;
    bundle.blocks = vec![BlockInfo {
        uncompressed_size: 16,
        compressed_size: 0,
        flags: Compression::None as u16,
        offset: None,
    }];
    bundle.entries.push(entry("file", 4, 1, 16));
    let mut saved = bundle.save().unwrap();

    let mut reader = Reader::new(&saved, ByteOrder::Big);
    reader.read_cstring().unwrap();
    reader.read_u32().unwrap();
    reader.read_cstring().unwrap();
    reader.read_cstring().unwrap();
    reader.skip(8).unwrap();
    let compressed_info_size = reader.read_u32().unwrap() as usize;
    let _uncompressed_info_size = reader.read_u32().unwrap();
    let _flags = reader.read_u32().unwrap();
    reader.align16().unwrap();
    let info_start = reader.pos() as usize;
    assert!(compressed_info_size >= 30);
    let block_size_offset = info_start + 16 + 4;
    saved[block_size_offset..block_size_offset + 4].copy_from_slice(&17u32.to_be_bytes());
    assert!(UnityBundle::from_bytes(saved).is_err());

    let encoded = bundle.save().unwrap();
    let limits = Limits {
        max_input_size: encoded.len() - 1,
        ..Limits::conservative()
    };
    assert!(UnityBundle::from_bytes_with_limits(encoded, limits).is_err());
}
