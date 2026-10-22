use super::*;

#[test]
fn file_system_directory_probe_skips_bundle_data_blocks() {
    let mut state = 0x1234_5678u32;
    let payload = (0..512 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect::<Vec<_>>();
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.62f2", "2022.3.62f2");
    bundle.entries = vec![
        BundleEntry::new("CAB-target", 4, payload),
        BundleEntry::new("CAB-target.resS", 0, vec![1, 2, 3]),
    ];
    let bytes = bundle.save().unwrap();
    let encoded_size = bytes.len();
    let mut source = CountingCursor::new(bytes);

    let names = probe_file_system_entry_names(
        &mut source,
        Limits::default(),
        None,
        &CompressionCodecRegistry::default(),
    )
    .unwrap();

    assert_eq!(names, ["CAB-target", "CAB-target.resS"]);
    assert!(
        source.bytes_read < encoded_size / 8,
        "metadata probe read {} of {encoded_size} bytes",
        source.bytes_read
    );
}

#[test]
fn seekable_parser_streams_lzma_blocks_with_buffered_parser_parity() {
    let mut state = 0x9e37_79b9u32;
    let payload = (0..256 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect::<Vec<_>>();
    let mut bundle = UnityBundle::new_unityfs(8, "5.x.x", "6000.0.68f1");
    bundle.entries = vec![
        BundleEntry::new("CAB-streamed", 4, payload.clone()),
        BundleEntry::new("CAB-streamed.resS", 0, vec![9; 4096]),
    ];
    bundle.reconfigure_packer(BundlePacker::Lzma).unwrap();
    let encoded = bundle.save().unwrap();
    let buffered = UnityBundle::from_bytes(encoded.clone()).unwrap();
    let mut source = CountingCursor::new(encoded.clone());

    let SeekableBundleParse::Parsed {
        bundle: streamed,
        physical_size,
    } = parse_seekable_unityfs(
        &mut source,
        Limits::default(),
        &CompressionCodecRegistry::default(),
    )
    .unwrap()
    else {
        panic!("ordinary built-in UnityFS bundle unexpectedly required fallback")
    };
    assert_eq!(physical_size, encoded.len());

    assert_eq!(streamed.signature, buffered.signature);
    assert_eq!(streamed.bundle_version, buffered.bundle_version);
    assert_eq!(streamed.archive_flags, buffered.archive_flags);
    assert_eq!(streamed.blocks, buffered.blocks);
    assert_eq!(streamed.entries.len(), buffered.entries.len());
    for (streamed, buffered) in streamed.entries.iter().zip(&buffered.entries) {
        assert_eq!(streamed.name_bytes(), buffered.name_bytes());
        assert_eq!(streamed.flags, buffered.flags);
        assert_eq!(streamed.source_offset, buffered.source_offset);
        assert_eq!(streamed.data(), buffered.data());
    }
    assert_eq!(streamed.entries[0].data(), payload);
    assert!(
        source.largest_request < encoded.len() / 4,
        "stream parser requested {} bytes at once for a {}-byte file",
        source.largest_request,
        encoded.len()
    );
}

#[test]
fn seekable_parser_matches_buffered_for_raw_lz4_and_padded_mixed_blocks() {
    let payload = (0..350_000usize)
        .map(|index| (((index / 97) ^ (index / 8192)) & 0xff) as u8)
        .collect::<Vec<_>>();
    let mut base = UnityBundle::new_unityfs(7, "2022.3.62f2", "2022.3.62f2");
    base.entries = vec![BundleEntry::new("CAB-builtins", 4, payload.clone())];

    let mut raw = base.clone();
    raw.reconfigure_packer(BundlePacker::None).unwrap();
    let raw = assert_seekable_bundle_parity(raw.save().unwrap());
    assert!(raw.blocks.iter().all(|block| {
        block.flags & u16::from(crate::compression::COMPRESSION_ID_MASK) == Compression::None as u16
    }));

    let mut lz4 = base.clone();
    lz4.reconfigure_packer(BundlePacker::Lz4).unwrap();
    let lz4 = assert_seekable_bundle_parity(lz4.save().unwrap());
    assert!(lz4.archive_flags & ARCHIVE_BLOCKS_INFO_AT_END != 0);
    assert!(lz4.blocks.len() >= 3);
    assert!(lz4.blocks.iter().all(|block| {
        block.flags & u16::from(crate::compression::COMPRESSION_ID_MASK) == Compression::Lz4 as u16
    }));

    base.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
        | ARCHIVE_BLOCKS_INFO_AT_END
        | ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
        | Compression::Lz4 as u32;
    base.blocks = vec![
        BlockInfo {
            uncompressed_size: 80_000,
            compressed_size: 0,
            flags: ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED as u16 | Compression::Lz4 as u16,
            offset: None,
        },
        BlockInfo {
            uncompressed_size: 90_000,
            compressed_size: 0,
            flags: Compression::None as u16,
            offset: None,
        },
        BlockInfo {
            uncompressed_size: 180_000,
            compressed_size: 0,
            flags: Compression::Lz4Hc as u16,
            offset: None,
        },
    ];
    let mixed = assert_seekable_bundle_parity(base.save().unwrap());
    assert_eq!(mixed.blocks.len(), 3);
    assert_eq!(mixed.blocks[0].flags, 0x42);
    assert_eq!(mixed.blocks[1].flags, Compression::None as u16);
    assert_eq!(mixed.blocks[2].flags, Compression::Lz4Hc as u16);
    assert_eq!(mixed.entries[0].data(), payload);
}

#[test]
fn seekable_lzma_decoder_accepts_unity_streams_with_or_without_size() {
    let payload = (0..64 * 1024)
        .map(|index| ((index / 31) & 0xff) as u8)
        .collect::<Vec<_>>();
    for include_size in [false, true] {
        let compressed = compress_unity_lzma(&payload, include_size).unwrap();
        let mut source = Cursor::new(compressed.clone());
        let mut output = b"prefix".to_vec();
        decompress_unity_lzma_reader_into(
            &mut source,
            compressed.len(),
            payload.len(),
            payload.len(),
            &mut output,
        )
        .unwrap();
        assert_eq!(&output[b"prefix".len()..], payload);
    }
}

#[test]
fn seekable_parser_leaves_custom_codec_registries_on_buffered_path() {
    let mut source = CountingCursor::new(b"UnityFS\0".to_vec());
    let codecs = custom_codecs(37, 64);
    assert!(matches!(
        parse_seekable_unityfs(&mut source, Limits::default(), &codecs).unwrap(),
        SeekableBundleParse::BufferedFallback
    ));
    assert_eq!(source.bytes_read, 0);
}
