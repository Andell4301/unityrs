use super::*;

#[test]
fn custom_codec_round_trips_unknown_ids_and_is_retained_for_save() {
    const CODEC_ID: u8 = 27;
    let codecs = custom_codecs(CODEC_ID, 16);
    let payload = (0..70u8).collect::<Vec<_>>();
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.archive_flags =
        ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED | ARCHIVE_BLOCKS_INFO_AT_END | u32::from(CODEC_ID);
    bundle.blocks = vec![BlockInfo {
        uncompressed_size: 0,
        compressed_size: 0,
        flags: u16::from(CODEC_ID),
        offset: None,
    }];
    bundle.entries = vec![BundleEntry::new("custom.resource", 0, payload.clone())];

    assert!(matches!(bundle.save(), Err(Error::Unsupported(_))));
    let saved = bundle.save_with_codecs(&codecs).unwrap();
    assert!(matches!(
        UnityBundle::from_bytes(saved.clone()),
        Err(Error::Unsupported(_))
    ));

    let parsed = UnityBundle::from_bytes_with_codecs(saved.clone(), &codecs).unwrap();
    assert_eq!(parsed.extract("custom.resource"), Some(payload.as_slice()));
    assert_eq!(
        parsed.blocks.len(),
        5,
        "custom chunk size controls rebuilding"
    );
    assert!(
        parsed
            .blocks
            .iter()
            .all(|block| block.flags & 0x3f == u16::from(CODEC_ID))
    );
    assert!(parsed.compression_codecs().contains(CODEC_ID));

    let resaved = parsed.save().unwrap();
    let reparsed = UnityBundle::from_bytes_with_codecs(resaved, &codecs).unwrap();
    assert_eq!(
        reparsed.extract("custom.resource"),
        Some(payload.as_slice())
    );

    let crate::UnityFile::Bundle(top_level) =
        crate::UnityFile::from_named_bytes_with_codecs("custom.bundle", saved.clone(), &codecs)
            .unwrap()
    else {
        panic!("UnityFile did not retain the custom bundle parse path");
    };
    assert_eq!(
        top_level.extract("custom.resource"),
        Some(payload.as_slice())
    );

    let environment =
        crate::Environment::from_named_bytes_with_codecs("custom.bundle", saved, codecs.clone())
            .unwrap();
    let crate::environment::EnvironmentFile::Bundle { bundle, entries } =
        &environment.entries[0].file
    else {
        panic!("custom bundle was not parsed by Environment");
    };
    assert!(bundle.compression_codecs().contains(CODEC_ID));
    assert_eq!(entries[0].file.as_resource().unwrap().data(), payload);
    let environment_saved = environment.save().unwrap();
    assert!(UnityBundle::from_bytes_with_codecs(environment_saved, &codecs).is_ok());
}

#[test]
fn registered_codec_overrides_a_builtin_id_for_parse_and_save() {
    let compress_calls = Arc::new(AtomicUsize::new(0));
    let decompress_calls = Arc::new(AtomicUsize::new(0));
    let codec = TestCodec {
        chunk_size: 24,
        compress_calls: Some(Arc::clone(&compress_calls)),
        decompress_calls: Some(Arc::clone(&decompress_calls)),
    };
    let mut codecs = CompressionCodecRegistry::new();
    codecs.register(Compression::Lz4 as u8, codec).unwrap();

    let payload = vec![0x31; 80];
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.entries = vec![BundleEntry::new("override.resource", 0, payload.clone())];
    let saved = bundle.save_with_codecs(&codecs).unwrap();
    assert!(compress_calls.load(Ordering::Relaxed) >= 2);
    assert!(UnityBundle::from_bytes(saved.clone()).is_err());

    let parsed = UnityBundle::from_bytes_with_codecs(saved, &codecs).unwrap();
    assert_eq!(
        parsed.extract("override.resource"),
        Some(payload.as_slice())
    );
    assert!(decompress_calls.load(Ordering::Relaxed) >= 2);
}

#[test]
fn custom_codec_outputs_remain_subject_to_bundle_limits_and_exact_sizes() {
    const CODEC_ID: u8 = 41;
    let good = custom_codecs(CODEC_ID, 16);
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED | u32::from(CODEC_ID);
    bundle.blocks = vec![BlockInfo {
        uncompressed_size: 0,
        compressed_size: 0,
        flags: u16::from(CODEC_ID),
        offset: None,
    }];
    bundle.entries = vec![BundleEntry::new("limited.resource", 0, vec![7; 32])];
    let saved = bundle.save_with_codecs(&good).unwrap();

    let mut wrong = CompressionCodecRegistry::new();
    wrong.register(CODEC_ID, WrongSizeCodec).unwrap();
    assert!(matches!(
        UnityBundle::from_bytes_with_codecs(saved, &wrong),
        Err(Error::Parse(_))
    ));

    let limits = Limits {
        max_input_size: 4096,
        ..Limits::default()
    };
    assert!(matches!(
        bundle.save_with_codecs_and_limits(&wrong, limits),
        Err(Error::LimitExceeded { .. })
    ));
}

#[test]
fn raw_packer_tuple_uses_custom_codec_chunk_sizes() {
    const CODEC_ID: u8 = 27;
    let codecs = custom_codecs(CODEC_ID, 16);
    let payload = (0..70u8).collect::<Vec<_>>();
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.entries = vec![BundleEntry::new("custom.resource", 0, payload.clone())];
    let archive_flags =
        ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED | ARCHIVE_BLOCKS_INFO_AT_END | u32::from(CODEC_ID);
    let block_flags = 0x40 | u16::from(CODEC_ID);

    let saved = bundle
        .save_with_packer_and_codecs((archive_flags, block_flags), &codecs)
        .unwrap();
    let parsed = UnityBundle::from_bytes_with_codecs(saved, &codecs).unwrap();
    assert_eq!(parsed.archive_flags, archive_flags);
    assert_eq!(parsed.blocks.len(), 5);
    assert!(parsed.blocks.iter().all(|block| block.flags == block_flags));
    assert_eq!(parsed.extract("custom.resource"), Some(payload.as_slice()));
}
