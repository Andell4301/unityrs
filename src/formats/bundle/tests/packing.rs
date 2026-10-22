use super::*;

#[test]
fn packer_presets_emit_their_documented_flag_pairs() {
    let payload = vec![0x5a; 300_000];
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.entries = vec![BundleEntry::new("CAB-packer", 4, payload.clone())];

    for (packer, archive_flags, block_flags, block_count) in [
        (
            BundlePacker::None,
            ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED,
            ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED as u16,
            1,
        ),
        (
            BundlePacker::Lz4,
            ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
                | ARCHIVE_BLOCKS_INFO_AT_END
                | Compression::Lz4 as u32,
            Compression::Lz4 as u16,
            3,
        ),
        (
            BundlePacker::Lz4Hc,
            ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
                | ARCHIVE_BLOCKS_INFO_AT_END
                | Compression::Lz4Hc as u32,
            Compression::Lz4Hc as u16,
            3,
        ),
        (
            BundlePacker::Lzma,
            ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED | Compression::Lzma as u32,
            Compression::Lzma as u16,
            1,
        ),
    ] {
        let saved = bundle.save_with_packer(packer).unwrap();
        let parsed = UnityBundle::from_bytes(saved).unwrap();
        assert_eq!(parsed.archive_flags, archive_flags);
        assert_eq!(parsed.blocks.len(), block_count);
        assert!(parsed.blocks.iter().all(|block| block.flags == block_flags));
        assert_eq!(parsed.extract("CAB-packer"), Some(payload.as_slice()));
    }
    assert_eq!(BundlePacker::default(), BundlePacker::None);
}

#[test]
fn original_packer_rechunks_with_the_first_original_block_flags() {
    let payload = vec![0x33; 300_000];
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
        | ARCHIVE_BLOCKS_INFO_AT_END
        | ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
        | Compression::Lz4 as u32;
    bundle.blocks = vec![
        BlockInfo {
            uncompressed_size: 100,
            compressed_size: 0,
            flags: 0x40 | Compression::Lz4 as u16,
            offset: None,
        },
        BlockInfo {
            uncompressed_size: 200,
            compressed_size: 0,
            flags: Compression::None as u16,
            offset: None,
        },
    ];
    bundle.entries = vec![BundleEntry::new("CAB-original", 0, payload.clone())];
    let original_format = bundle.format.clone();

    let configured = bundle.clone().with_packer(BundlePacker::Original).unwrap();
    assert_eq!(configured.format, original_format);
    assert_eq!(configured.archive_flags, bundle.archive_flags);
    assert_eq!(configured.blocks.len(), 1);
    assert_eq!(configured.blocks[0].uncompressed_size, 0);
    assert_eq!(configured.blocks[0].flags, 0x42);

    let saved = configured.save().unwrap();
    let parsed = UnityBundle::from_bytes(saved).unwrap();
    assert_eq!(parsed.archive_flags, bundle.archive_flags);
    assert_eq!(parsed.blocks.len(), 3);
    assert!(parsed.blocks.iter().all(|block| block.flags == 0x42));
    assert_eq!(parsed.extract("CAB-original"), Some(payload.as_slice()));
}

#[test]
fn packer_rejects_unrepresentable_raw_flags_transactionally() {
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    let original_flags = bundle.archive_flags;
    let original_blocks = bundle.blocks.clone();
    let error = bundle
        .reconfigure_packer(BundlePacker::Raw(BundlePackerFlags::new(0, 0)))
        .unwrap_err();
    assert!(matches!(error, Error::Unsupported(_)));
    assert_eq!(bundle.archive_flags, original_flags);
    assert_eq!(bundle.blocks, original_blocks);

    bundle.blocks.clear();
    assert!(matches!(
        bundle.reconfigure_packer(BundlePacker::Original),
        Err(Error::Parse(_))
    ));
}

#[test]
fn legacy_and_web_signatures_ignore_packer_presets() {
    let mut legacy = UnityBundle::new_legacy("UnityRaw", 3, "5.x.x", "5.6.7f1").unwrap();
    legacy.entries = vec![BundleEntry::new("legacy", 0, vec![1, 2, 3])];
    assert_eq!(
        legacy.save_with_packer(BundlePacker::Lz4).unwrap(),
        legacy.save().unwrap()
    );

    let mut web_v6 = UnityBundle::new_unityfs(6, "5.x.x", "5.6.7f1");
    web_v6.set_signature("UnityWeb");
    web_v6.entries = vec![BundleEntry::new("CAB-web", 0, vec![4; 128])];
    let saved = web_v6.save_with_packer(BundlePacker::Lz4).unwrap();
    let parsed = UnityBundle::from_bytes(saved).unwrap();
    assert_eq!(parsed.archive_flags, ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED);
    assert!(
        parsed
            .blocks
            .iter()
            .all(|block| { block.flags == ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED as u16 })
    );
}
