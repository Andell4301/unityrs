use super::*;
use crate::reader::ByteOrder;
use proptest::prelude::*;

fn identity_decryptor() -> ArchiveStorageDecryptor {
    ArchiveStorageDecryptor {
        header: ArchiveStorageHeader {
            unknown: 0,
            data_vector: [0; 16],
            key_vector: [0; 16],
            data_vector_marker: 0,
            signature_data_vector: [0; 16],
            signature_key_vector: [0; 16],
            signature_vector_marker: 0,
        },
        index: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        substitute: [0; 16],
    }
}

#[test]
fn aes_ecb_xor_matches_nist_vector() {
    let key = AssetBundleKey::new([
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f,
    ]);
    let vector = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    assert_eq!(
        derive_aes_xor_vector(&vector, &[0; 16], key).unwrap(),
        [
            0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4,
            0xc5, 0x5a,
        ]
    );
}

#[test]
fn key_length_and_header_bounds_are_checked() {
    assert!(AssetBundleKey::try_from_slice(&[0; 15]).is_err());
    assert!(AssetBundleKey::try_from_slice(&[0; 17]).is_err());
    assert!(AssetBundleKey::try_from_slice(&[0; 16]).is_ok());

    let bytes = vec![0; ARCHIVE_STORAGE_HEADER_SIZE - 1];
    let mut reader = Reader::new(&bytes, ByteOrder::Big);
    assert!(matches!(
        ArchiveStorageHeader::read(&mut reader),
        Err(Error::NotEnoughData {
            need: ARCHIVE_STORAGE_HEADER_SIZE,
            ..
        })
    ));
}

#[test]
fn key_scanner_tests_every_overlapping_word_window() {
    let key = AssetBundleKey::new(*b"unityrstestkey12");
    let signature_key_vector = [0x5a; 16];
    let encrypted = derive_aes_xor_vector(&signature_key_vector, &[0; 16], key).unwrap();
    let mut signature_data_vector = [0u8; 16];
    for ((slot, encrypted), expected) in signature_data_vector
        .iter_mut()
        .zip(encrypted)
        .zip(UNITY_CHINA_SIGNATURE)
    {
        *slot = encrypted ^ expected;
    }
    let header = ArchiveStorageHeader {
        unknown: 0,
        data_vector: [0; 16],
        key_vector: [0; 16],
        data_vector_marker: 0,
        signature_data_vector,
        signature_key_vector,
        signature_vector_marker: 0,
    };

    assert_eq!(
        brute_force_assetbundle_key(b"noise!unityrstestkey12?tail", &header).unwrap(),
        Some(key)
    );
    assert!(matches!(
        brute_force_assetbundle_key_with_limit(b"unityrstestkey12", &header, 0),
        Err(Error::LimitExceeded { .. })
    ));
}

#[test]
fn malformed_structural_runs_return_errors() {
    let decryptor = identity_decryptor();
    assert!(decryptor.decrypt_block(&[0xff], 0).is_err());
    assert!(decryptor.decrypt_block(&[0x00, 0x00], 0).is_err());
}

#[test]
fn nibble_substitution_applies_index_and_substitute_tables() {
    let mut decryptor = identity_decryptor();
    decryptor.index = [3, 14, 1, 12, 7, 9, 0, 15, 5, 10, 4, 13, 2, 8, 11, 6];
    decryptor.substitute = [1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15, 4, 8, 12, 0];
    assert_eq!(
        decryptor
            .decrypt_block(&[0x0c, 0xaa, 0xf4, 0x99, 0xdf, 0xbb, 0xcc], 5)
            .unwrap(),
        [0x10, 0xaa, 0x01, 0x00, 0x20, 0xbb, 0xcc]
    );
}

proptest! {
    #[test]
    fn arbitrary_blocks_return_without_panicking(
        data in proptest::collection::vec(any::<u8>(), 0..512),
        block_index in any::<u16>(),
    ) {
        let _ = identity_decryptor().decrypt_block(&data, u64::from(block_index));
    }
}
