use super::*;
use crate::compression::{BundleCompressionCodec, compress_block};
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};

const TEST_CHINA_KEY: [u8; 16] = *b"unityrs-test-key";

struct CountingCursor {
    inner: Cursor<Vec<u8>>,
    bytes_read: usize,
    largest_request: usize,
}

impl CountingCursor {
    fn new(data: Vec<u8>) -> Self {
        Self {
            inner: Cursor::new(data),
            bytes_read: 0,
            largest_request: 0,
        }
    }
}

impl Read for CountingCursor {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.largest_request = self.largest_request.max(buffer.len());
        let read = self.inner.read(buffer)?;
        self.bytes_read += read;
        Ok(read)
    }
}

impl Seek for CountingCursor {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(position)
    }
}

fn assert_seekable_bundle_parity(encoded: Vec<u8>) -> UnityBundle {
    let encoded_len = encoded.len();
    let buffered = UnityBundle::from_bytes(encoded.clone()).unwrap();
    let mut source = CountingCursor::new(encoded);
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
    assert_eq!(physical_size, encoded_len);

    assert_eq!(streamed.signature, buffered.signature);
    assert_eq!(streamed.bundle_version, buffered.bundle_version);
    assert_eq!(streamed.unity_version, buffered.unity_version);
    assert_eq!(streamed.unity_revision, buffered.unity_revision);
    assert_eq!(streamed.archive_flags, buffered.archive_flags);
    assert_eq!(streamed.block_info_hash, buffered.block_info_hash);
    assert_eq!(streamed.blocks, buffered.blocks);
    assert_eq!(streamed.format, buffered.format);
    assert_eq!(
        streamed.original_signature_bytes,
        buffered.original_signature_bytes
    );
    assert_eq!(
        streamed.original_unity_version_bytes,
        buffered.original_unity_version_bytes
    );
    assert_eq!(
        streamed.original_unity_revision_bytes,
        buffered.original_unity_revision_bytes
    );
    assert_eq!(streamed.entries.len(), buffered.entries.len());
    for (streamed_entry, buffered_entry) in streamed.entries.iter().zip(&buffered.entries) {
        assert_eq!(streamed_entry.name, buffered_entry.name);
        assert_eq!(streamed_entry.name_bytes(), buffered_entry.name_bytes());
        assert_eq!(streamed_entry.flags, buffered_entry.flags);
        assert_eq!(streamed_entry.source_offset, buffered_entry.source_offset);
        assert_eq!(streamed_entry.data(), buffered_entry.data());
    }
    streamed
}

// Construct the record table independently of the bundle writer. Logical
// order differs from physical order, and the middle block has no output.
fn version_nine_offset_fixture(info_at_end: bool, first_offset: u64) -> Vec<u8> {
    let mut info = Writer::new(ByteOrder::Big);
    info.write_bytes(&[0; 16]).unwrap();
    info.write_i32(3).unwrap();
    for (uncompressed, compressed, flags, offset) in [
        (3, 3, Compression::None as u16, first_offset),
        (0, 1, Compression::Lzma as u16 | BLOCK_ENCRYPTED, 16),
        (2, 2, Compression::None as u16, 0),
    ] {
        info.write_u32(uncompressed).unwrap();
        info.write_u32(compressed).unwrap();
        info.write_u16(flags).unwrap();
        info.write_u64(offset).unwrap();
    }
    info.write_i32(1).unwrap();
    info.write_i64(0).unwrap();
    info.write_i64(5).unwrap();
    info.write_u32(0).unwrap();
    info.write_cstring("payload.resource").unwrap();
    let info = info.into_inner();

    let mut header = Writer::new(ByteOrder::Big);
    header.write_cstring("UnityFS").unwrap();
    header.write_u32(9).unwrap();
    header.write_cstring("6000.3.0f1").unwrap();
    header.write_cstring("6000.3.0f1").unwrap();
    let size_offset = header.position();
    header.write_i64(0).unwrap();
    header.write_u32(info.len() as u32).unwrap();
    header.write_u32(info.len() as u32).unwrap();
    header
        .write_u32(
            ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
                | ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
                | if info_at_end {
                    ARCHIVE_BLOCKS_INFO_AT_END
                } else {
                    0
                },
        )
        .unwrap();
    header.align(16).unwrap();
    if !info_at_end {
        header.write_bytes(&info).unwrap();
        header.align(16).unwrap();
    }
    let mut data = [0x55; 64];
    data[..2].copy_from_slice(b"de");
    data[32..35].copy_from_slice(b"abc");
    header.write_bytes(&data).unwrap();
    if info_at_end {
        header.write_bytes(&info).unwrap();
    }
    let mut encoded = header.into_inner();
    let size = encoded.len() as i64;
    encoded[size_offset..size_offset + 8].copy_from_slice(&size.to_be_bytes());
    encoded
}

#[derive(Clone)]
struct TestCodec {
    chunk_size: usize,
    compress_calls: Option<Arc<AtomicUsize>>,
    decompress_calls: Option<Arc<AtomicUsize>>,
}

impl TestCodec {
    fn new(chunk_size: usize) -> Self {
        Self {
            chunk_size,
            compress_calls: None,
            decompress_calls: None,
        }
    }
}

impl BundleCompressionCodec for TestCodec {
    fn decompress(
        &self,
        data: &[u8],
        _expected_size: usize,
        _max_output_size: usize,
    ) -> Result<Vec<u8>> {
        if let Some(calls) = &self.decompress_calls {
            calls.fetch_add(1, Ordering::Relaxed);
        }
        Ok(data.iter().map(|byte| byte ^ 0x6d).collect())
    }

    fn compress(&self, data: &[u8], _max_output_size: usize) -> Result<Vec<u8>> {
        if let Some(calls) = &self.compress_calls {
            calls.fetch_add(1, Ordering::Relaxed);
        }
        Ok(data.iter().map(|byte| byte ^ 0x6d).collect())
    }

    fn chunk_size(&self) -> usize {
        self.chunk_size
    }
}

struct WrongSizeCodec;

impl BundleCompressionCodec for WrongSizeCodec {
    fn decompress(
        &self,
        _data: &[u8],
        expected_size: usize,
        _max_output_size: usize,
    ) -> Result<Vec<u8>> {
        Ok(vec![0; expected_size.saturating_add(1)])
    }

    fn compress(&self, _data: &[u8], max_output_size: usize) -> Result<Vec<u8>> {
        Ok(vec![0; max_output_size.saturating_add(1)])
    }

    fn chunk_size(&self) -> usize {
        16
    }
}

fn custom_codecs(codec_id: u8, chunk_size: usize) -> CompressionCodecRegistry {
    let mut codecs = CompressionCodecRegistry::new();
    codecs
        .register(codec_id, TestCodec::new(chunk_size))
        .unwrap();
    codecs
}

fn entry(name: &str, flags: u32, byte: u8, len: usize) -> BundleEntry {
    BundleEntry::new(name, flags, vec![byte; len])
}

fn replace_unique(bytes: &mut [u8], old: &[u8], new: &[u8]) {
    assert_eq!(old.len(), new.len());
    let matches = bytes
        .windows(old.len())
        .enumerate()
        .filter_map(|(offset, candidate)| (candidate == old).then_some(offset))
        .collect::<Vec<_>>();
    assert_eq!(matches.len(), 1, "expected one occurrence of {old:?}");
    let offset = matches[0];
    bytes[offset..offset + new.len()].copy_from_slice(new);
}

fn test_archive_storage_header(
    key: AssetBundleKey,
) -> (ArchiveStorageHeader, ArchiveStorageDecryptor) {
    let index = [3, 14, 1, 12, 7, 9, 0, 15, 5, 10, 4, 13, 2, 8, 11, 6];
    let substitute = [1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15, 4, 8, 12, 0];
    let mut nibbles = [0u8; 32];
    nibbles[..16].copy_from_slice(&index);
    for column in 0..4usize {
        for row in 0..4usize {
            nibbles[16 + row * 4 + column] = substitute[column * 4 + row];
        }
    }
    let mut table_data = [0u8; 16];
    for index in 0..16usize {
        table_data[index] = (nibbles[index * 2] << 4) | nibbles[index * 2 + 1];
    }

    let key_vector = [0x31; 16];
    let encrypted_key_vector =
        crate::encryption::derive_aes_xor_vector(&key_vector, &[0; 16], key).unwrap();
    let mut data_vector = [0u8; 16];
    for index in 0..16usize {
        data_vector[index] = encrypted_key_vector[index] ^ table_data[index];
    }

    let signature_key_vector = [0xa7; 16];
    let encrypted_signature =
        crate::encryption::derive_aes_xor_vector(&signature_key_vector, &[0; 16], key).unwrap();
    let mut signature_data_vector = [0u8; 16];
    for index in 0..16usize {
        signature_data_vector[index] =
            encrypted_signature[index] ^ crate::encryption::UNITY_CHINA_SIGNATURE[index];
    }

    let header = ArchiveStorageHeader {
        unknown: 0x1020_3040,
        data_vector,
        key_vector,
        data_vector_marker: 0,
        signature_data_vector,
        signature_key_vector,
        signature_vector_marker: 0,
    };
    let decryptor = ArchiveStorageDecryptor::new(header.clone(), key).unwrap();
    assert_eq!(decryptor.index_table(), &index);
    assert_eq!(decryptor.substitute_table(), &substitute);
    (header, decryptor)
}

fn write_archive_storage_header(writer: &mut Writer, header: &ArchiveStorageHeader) -> Result<()> {
    writer.write_u32(header.unknown)?;
    writer.write_bytes(&header.data_vector)?;
    writer.write_bytes(&header.key_vector)?;
    writer.write_u8(header.data_vector_marker)?;
    writer.write_bytes(&header.signature_data_vector)?;
    writer.write_bytes(&header.signature_key_vector)?;
    writer.write_u8(header.signature_vector_marker)
}

fn encrypt_block_for_test(
    decryptor: &ArchiveStorageDecryptor,
    plain: &[u8],
    block_index: u64,
) -> Vec<u8> {
    let mut inverse = [0u8; 16];
    for (input, &output) in decryptor.index_table().iter().enumerate() {
        inverse[usize::from(output)] = input as u8;
    }
    let mut encrypted = plain.to_vec();
    let mut offset = 0usize;
    let mut sequence_index = block_index;
    while offset < plain.len() {
        let start = offset;
        let mut byte_index = sequence_index;
        let token = encrypt_byte_for_test(
            decryptor,
            &inverse,
            plain,
            &mut encrypted,
            &mut offset,
            &mut byte_index,
        );
        let mut literal_length = usize::from(token >> 4);
        if literal_length == 0x0f {
            loop {
                let extension = encrypt_byte_for_test(
                    decryptor,
                    &inverse,
                    plain,
                    &mut encrypted,
                    &mut offset,
                    &mut byte_index,
                );
                literal_length += usize::from(extension);
                if extension != 0xff {
                    break;
                }
            }
        }
        offset += literal_length;
        assert!(offset <= plain.len());
        if offset < plain.len() {
            encrypt_byte_for_test(
                decryptor,
                &inverse,
                plain,
                &mut encrypted,
                &mut offset,
                &mut byte_index,
            );
            encrypt_byte_for_test(
                decryptor,
                &inverse,
                plain,
                &mut encrypted,
                &mut offset,
                &mut byte_index,
            );
            if token & 0x0f == 0x0f {
                loop {
                    let extension = encrypt_byte_for_test(
                        decryptor,
                        &inverse,
                        plain,
                        &mut encrypted,
                        &mut offset,
                        &mut byte_index,
                    );
                    if extension != 0xff {
                        break;
                    }
                }
            }
        }
        assert!(offset > start);
        sequence_index += 1;
    }
    assert_eq!(
        decryptor.decrypt_block(&encrypted, block_index).unwrap(),
        plain
    );
    encrypted
}

fn encrypt_byte_for_test(
    decryptor: &ArchiveStorageDecryptor,
    inverse: &[u8; 16],
    plain: &[u8],
    encrypted: &mut [u8],
    offset: &mut usize,
    index: &mut u64,
) -> u8 {
    let byte = plain[*offset];
    let substitute = decryptor.substitute_table();
    let adjustment = u16::from(substitute[(((*index >> 2) & 3) + 4) as usize])
        + u16::from(substitute[(*index & 3) as usize])
        + u16::from(substitute[(((*index >> 4) & 3) + 8) as usize])
        + u16::from(substitute[usize::from((*index as u8) >> 6) + 12]);
    let adjustment = (adjustment & 0x0f) as u8;
    let low = inverse[usize::from((byte & 0x0f).wrapping_add(adjustment) & 0x0f)];
    let high = inverse[usize::from((byte >> 4).wrapping_add(adjustment) & 0x0f)];
    encrypted[*offset] = (high << 4) | low;
    *offset += 1;
    *index += 1;
    byte
}

fn synthetic_encrypted_bundle(
    engine_version: &str,
    encryption_flag: u32,
    info_at_end: bool,
    block_info_padding: bool,
) -> Vec<u8> {
    let key = AssetBundleKey::new(TEST_CHINA_KEY);
    let (encryption_header, decryptor) = test_archive_storage_header(key);
    let mut bundle = UnityBundle::new_unityfs(7, engine_version, engine_version);
    bundle.archive_flags = ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED
        | Compression::Lz4 as u32
        | if info_at_end {
            ARCHIVE_BLOCKS_INFO_AT_END
        } else {
            0
        }
        | if block_info_padding {
            ARCHIVE_ENCRYPTION_OLD_OR_BLOCK_INFO_PADDING
        } else {
            0
        };
    let first = (0..333usize)
        .map(|index| (index.wrapping_mul(29) & 0xff) as u8)
        .collect::<Vec<_>>();
    let second = (0..367usize)
        .map(|index| ((index / 7).wrapping_mul(11) & 0xff) as u8)
        .collect::<Vec<_>>();
    bundle.entries = vec![
        BundleEntry::new("CAB-encrypted", 4, first),
        BundleEntry::new("CAB-encrypted.resS", 0, second),
    ];
    bundle.blocks = vec![
        BlockInfo {
            uncompressed_size: 333,
            compressed_size: 0,
            flags: Compression::Lz4 as u16,
            offset: None,
        },
        BlockInfo {
            uncompressed_size: 367,
            compressed_size: 0,
            flags: Compression::Lz4 as u16,
            offset: None,
        },
    ];
    let plain = bundle.save().unwrap();

    let mut reader = Reader::new(&plain, ByteOrder::Big);
    let signature = reader.read_cstring().unwrap();
    let bundle_version = reader.read_u32().unwrap();
    let version_player = reader.read_cstring().unwrap();
    let version_engine = reader.read_cstring().unwrap();
    reader.read_i64().unwrap();
    let compressed_info_size = reader.read_u32().unwrap() as usize;
    let uncompressed_info_size = reader.read_u32().unwrap() as usize;
    let plain_archive_flags = reader.read_u32().unwrap();
    reader.align16().unwrap();
    let plain_header_end = reader.pos() as usize;
    let plain_info_start = if info_at_end {
        plain.len() - compressed_info_size
    } else {
        plain_header_end
    };
    let plain_info_end = plain_info_start + compressed_info_size;
    let compressed_info = &plain[plain_info_start..plain_info_end];
    let info_compression =
        Compression::try_from(plain_archive_flags & ARCHIVE_COMPRESSION_MASK).unwrap();
    let mut info = decompress_block(
        compressed_info,
        uncompressed_info_size,
        info_compression,
        Limits::default().max_decompressed_size,
    )
    .unwrap();

    let block_records = {
        let mut info_reader = Reader::new(&info, ByteOrder::Big);
        info_reader.skip(16).unwrap();
        let block_count = info_reader.read_count("test blocks", 16).unwrap();
        let mut block_records = Vec::new();
        for _ in 0..block_count {
            let uncompressed_size = info_reader.read_u32().unwrap();
            let compressed_size = info_reader.read_u32().unwrap();
            let flags_offset = info_reader.pos() as usize;
            let flags = info_reader.read_u16().unwrap();
            block_records.push((uncompressed_size, compressed_size, flags_offset, flags));
        }
        block_records
    };
    for &(_, _, flags_offset, flags) in &block_records {
        info[flags_offset..flags_offset + 2]
            .copy_from_slice(&(flags | BLOCK_ENCRYPTED).to_be_bytes());
    }

    let compressed_info = compress_block(&info, info_compression).unwrap();
    let encrypted_info = encrypt_block_for_test(&decryptor, &compressed_info, 0);
    let plain_data_start = if info_at_end {
        if block_info_padding {
            (plain_header_end + 15) & !15
        } else {
            plain_header_end
        }
    } else if block_info_padding {
        (plain_info_end + 15) & !15
    } else {
        plain_info_end
    };
    let mut compressed_offset = plain_data_start;
    let mut encrypted_blocks = Vec::new();
    for (index, &(_, compressed_size, _, _)) in block_records.iter().enumerate() {
        let end = compressed_offset + compressed_size as usize;
        let compressed = &plain[compressed_offset..end];
        encrypted_blocks.extend_from_slice(&encrypt_block_for_test(
            &decryptor,
            compressed,
            index as u64,
        ));
        compressed_offset = end;
    }

    let encrypted_archive_flags =
        plain_archive_flags | encryption_flag | u32::from(BLOCK_ENCRYPTED);
    let mut header = Writer::new(ByteOrder::Big);
    header.write_cstring(&signature).unwrap();
    header.write_u32(bundle_version).unwrap();
    header.write_cstring(&version_player).unwrap();
    header.write_cstring(&version_engine).unwrap();
    let size_offset = header.position();
    header.write_i64(0).unwrap();
    header.write_u32(encrypted_info.len() as u32).unwrap();
    header.write_u32(info.len() as u32).unwrap();
    header.write_u32(encrypted_archive_flags).unwrap();
    write_archive_storage_header(&mut header, &encryption_header).unwrap();
    header.align(16).unwrap();
    let mut output = header.into_inner();
    if info_at_end {
        if block_info_padding {
            let aligned = (output.len() + 15) & !15;
            output.resize(aligned, 0);
        }
        output.extend_from_slice(&encrypted_blocks);
        output.extend_from_slice(&encrypted_info);
    } else {
        output.extend_from_slice(&encrypted_info);
        if block_info_padding {
            let aligned = (output.len() + 15) & !15;
            output.resize(aligned, 0);
        }
        output.extend_from_slice(&encrypted_blocks);
    }
    let output_size = output.len() as i64;
    output[size_offset..size_offset + 8].copy_from_slice(&output_size.to_be_bytes());
    output
}

mod assets;

mod streaming;

mod codecs;

mod packing;

mod legacy;

mod encryption;

mod unityfs;
