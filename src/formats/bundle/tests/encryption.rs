use super::*;

#[test]
fn china_encrypted_bundles_require_the_key_and_strip_encryption_when_saved() {
    let cases = [
        (
            "2019.4.40f1",
            ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING,
            true,
            false,
        ),
        ("2022.3.1f1", ARCHIVE_ENCRYPTION_LEGACY_CHINA, true, false),
        ("2022.3.1f1", ARCHIVE_ENCRYPTION_CHINA, false, true),
    ];
    for (engine, encryption_flag, info_at_end, block_info_padding) in cases {
        let encrypted =
            synthetic_encrypted_bundle(engine, encryption_flag, info_at_end, block_info_padding);
        let mut seekable = Cursor::new(encrypted.clone());
        assert!(matches!(
            parse_seekable_unityfs(
                &mut seekable,
                Limits::default(),
                &CompressionCodecRegistry::default(),
            )
            .unwrap(),
            SeekableBundleParse::BufferedFallback
        ));

        let missing = UnityBundle::from_bytes(encrypted.clone()).unwrap_err();
        let Error::Unsupported(message) = missing else {
            panic!("expected a missing-key error, got {missing}");
        };
        assert!(message.contains("explicit 16-byte key"));
        assert!(message.contains("key signature vector="));

        let invalid = UnityBundle::from_bytes_with_key(encrypted.clone(), [0; 16]).unwrap_err();
        let Error::Parse(message) = invalid else {
            panic!("expected an invalid-key error, got {invalid}");
        };
        assert!(message.contains("invalid Unity China AssetBundle key"));

        let parsed = UnityBundle::from_bytes_with_key(encrypted, TEST_CHINA_KEY).unwrap();
        assert_eq!(parsed.archive_flags & encryption_flag, encryption_flag);
        assert!(
            parsed
                .blocks
                .iter()
                .all(|block| block.flags & BLOCK_ENCRYPTED != 0)
        );
        assert_eq!(
            parsed.extract("CAB-encrypted").unwrap(),
            (0..333usize)
                .map(|index| (index.wrapping_mul(29) & 0xff) as u8)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            parsed.extract("CAB-encrypted.resS").unwrap(),
            (0..367usize)
                .map(|index| ((index / 7).wrapping_mul(11) & 0xff) as u8)
                .collect::<Vec<_>>()
        );

        let saved = parsed.save().unwrap();
        let reparsed = UnityBundle::from_bytes(saved).unwrap();
        let encryption_mask = if uses_old_archive_flags(engine) {
            ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
        } else {
            ARCHIVE_ENCRYPTION_LEGACY_CHINA | ARCHIVE_ENCRYPTION_CHINA
        };
        assert_eq!(reparsed.archive_flags & encryption_mask, 0);
        assert_eq!(
            reparsed.archive_flags & ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING != 0,
            block_info_padding
        );
        assert!(
            reparsed
                .blocks
                .iter()
                .all(|block| block.flags & BLOCK_ENCRYPTED == 0)
        );
        assert_eq!(
            reparsed.extract("CAB-encrypted").unwrap(),
            parsed.extract("CAB-encrypted").unwrap()
        );
        assert_eq!(
            reparsed.extract("CAB-encrypted.resS").unwrap(),
            parsed.extract("CAB-encrypted.resS").unwrap()
        );
    }
}
