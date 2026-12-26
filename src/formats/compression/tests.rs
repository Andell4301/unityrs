use super::*;

#[derive(Clone, Copy)]
struct XorCodec {
    chunk_size: usize,
}

impl BundleCompressionCodec for XorCodec {
    fn decompress(
        &self,
        data: &[u8],
        _expected_size: usize,
        _max_output_size: usize,
    ) -> Result<Vec<u8>> {
        Ok(data.iter().map(|byte| byte ^ 0xa5).collect())
    }

    fn compress(&self, data: &[u8], _max_output_size: usize) -> Result<Vec<u8>> {
        Ok(data.iter().map(|byte| byte ^ 0xa5).collect())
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
        32
    }
}

#[test]
fn codecs_round_trip() {
    let data = b"unityrs testing\0".repeat(1024);
    for codec in [
        Compression::None,
        Compression::Lzma,
        Compression::Lz4,
        Compression::Lz4Hc,
    ] {
        let compressed = compress_block(&data, codec).unwrap();
        let decoded = decompress_block(&compressed, data.len(), codec, data.len()).unwrap();
        assert_eq!(decoded, data);
    }
    let gzip = compress_gzip(&data).unwrap();
    assert_eq!(decompress_gzip(&gzip, data.len()).unwrap(), data);
    let brotli = compress_brotli(&data).unwrap();
    assert_eq!(decompress_brotli(&brotli, data.len()).unwrap(), data);
}

#[test]
fn high_compression_uses_level_nine_without_a_size_prefix() {
    let mut data = Vec::new();
    for i in 0..1000 {
        data.extend_from_slice(
            format!("assets/characters/{}/mesh_{}.asset\n", i % 73, i % 7).as_bytes(),
        );
    }
    let expected = lz4::block::compress(
        &data,
        Some(lz4::block::CompressionMode::HIGHCOMPRESSION(9)),
        false,
    )
    .unwrap();
    let high = compress_block(&data, Compression::Lz4Hc).unwrap();
    assert_eq!(high, expected);
    assert!(high.len() < compress_block(&data, Compression::Lz4).unwrap().len());
    assert_eq!(
        decompress_block(&high, data.len(), Compression::Lz4, data.len()).unwrap(),
        data
    );
}

#[test]
fn custom_registry_round_trips_raw_ids_and_overrides_builtins() {
    let mut codecs = CompressionCodecRegistry::new();
    codecs.register(37, XorCodec { chunk_size: 17 }).unwrap();
    codecs
        .register(Compression::None as u8, XorCodec { chunk_size: 23 })
        .unwrap();

    let data = b"game-specific bundle codec";
    for codec_id in [37, Compression::None as u8] {
        let encoded = compress_block_with_codecs(data, codec_id, 1024, &codecs).unwrap();
        assert_ne!(encoded, data);
        let decoded =
            decompress_block_with_codecs(&encoded, data.len(), codec_id, 1024, &codecs).unwrap();
        assert_eq!(decoded, data);
    }
    assert_eq!(compression_chunk_size_with_codecs(37, &codecs).unwrap(), 17);
    assert_eq!(codecs.codec_ids().collect::<Vec<_>>(), vec![0, 37]);
}

#[test]
fn registry_validates_ids_chunk_sizes_and_callback_output() {
    let mut codecs = CompressionCodecRegistry::new();
    assert!(matches!(
        codecs.register(64, XorCodec { chunk_size: 1 }),
        Err(Error::Parse(_))
    ));
    assert!(matches!(
        codecs.register(5, XorCodec { chunk_size: 0 }),
        Err(Error::Parse(_))
    ));
    codecs.register(5, WrongSizeCodec).unwrap();

    let decode_error = decompress_block_with_codecs(b"x", 4, 5, 4, &codecs).unwrap_err();
    assert!(matches!(decode_error, Error::LimitExceeded { .. }));
    let compress_error = compress_block_with_codecs(b"x", 5, 4, &codecs).unwrap_err();
    assert!(matches!(compress_error, Error::LimitExceeded { .. }));

    let missing = decompress_block_with_codecs(b"x", 1, 63, 1, &codecs).unwrap_err();
    assert!(matches!(missing, Error::Unsupported(_)));
}

#[test]
fn output_limit_is_enforced() {
    let data = vec![0; 1024];
    let gzip = compress_gzip(&data).unwrap();
    assert!(decompress_gzip(&gzip, 128).is_err());
}

#[test]
fn uncompressed_blocks_must_match_their_declared_size() {
    let error = decompress_block(b"short", 10, Compression::None, 10)
        .expect_err("mismatched uncompressed block is rejected");
    assert!(matches!(error, Error::Parse(_)));
}

#[test]
fn impossible_lz4_allocation_is_reported() {
    let error = decompress_block(&[], usize::MAX, Compression::Lz4, usize::MAX)
        .expect_err("capacity overflow is reported");
    assert!(matches!(error, Error::Allocation { .. }));
}

#[test]
fn lzma_dictionary_has_an_independent_ceiling() {
    let mut properties = [0u8; 5];
    properties[1..].copy_from_slice(&(65u32 * 1024 * 1024).to_le_bytes());
    let error = decompress_unity_lzma(&properties, 0, usize::MAX)
        .expect_err("oversized dictionary is rejected");
    assert!(matches!(error, Error::LimitExceeded { .. }));
}

#[test]
fn block_decode_can_append_directly_and_rolls_back_on_error() {
    let data = b"direct block output".repeat(128);
    for codec in [
        Compression::None,
        Compression::Lzma,
        Compression::Lz4,
        Compression::Lz4Hc,
    ] {
        let compressed = compress_block(&data, codec).unwrap();
        let mut output = b"prefix".to_vec();
        decompress_block_into(&compressed, data.len(), codec, data.len(), &mut output).unwrap();
        assert_eq!(output.get(..6), Some(b"prefix".as_slice()));
        assert_eq!(output.get(6..), Some(data.as_slice()));
    }

    let mut output = b"unchanged".to_vec();
    assert!(decompress_block_into(b"bad", 4, Compression::None, 4, &mut output).is_err());
    assert_eq!(output, b"unchanged");
}

#[test]
fn slice_lzma_matches_reader_for_valid_and_malformed_streams() {
    fn decode_with_reader(
        data: &[u8],
        expected_size: usize,
        max_output_size: usize,
        prefix: &[u8],
    ) -> (Result<()>, Vec<u8>) {
        let mut output = prefix.to_vec();
        let mut reader = Cursor::new(data);
        let result = decompress_unity_lzma_reader_into_named(
            &mut reader,
            data.len(),
            expected_size,
            max_output_size,
            "LZMA output size",
            "LZMA output",
            &mut output,
        );
        (result, output)
    }

    fn decode_with_slice(
        data: &[u8],
        expected_size: usize,
        max_output_size: usize,
        prefix: &[u8],
    ) -> (Result<()>, Vec<u8>) {
        let mut output = prefix.to_vec();
        let result = decompress_unity_lzma_slice_into_named(
            data,
            expected_size,
            max_output_size,
            "LZMA output size",
            "LZMA output",
            &mut output,
        );
        (result, output)
    }

    fn assert_same(data: &[u8], expected_size: usize, max_output_size: usize, prefix: &[u8]) {
        let (reader_result, reader_output) =
            decode_with_reader(data, expected_size, max_output_size, prefix);
        let (slice_result, slice_output) =
            decode_with_slice(data, expected_size, max_output_size, prefix);
        match (reader_result, slice_result) {
            (Ok(()), Ok(())) => {}
            (Err(reader), Err(slice)) => {
                assert_eq!(
                    std::mem::discriminant(&slice),
                    std::mem::discriminant(&reader)
                );
                assert_eq!(slice.to_string(), reader.to_string());
            }
            (reader, slice) => panic!("reader={reader:?}, slice={slice:?}"),
        }
        assert_eq!(slice_output, reader_output);
    }

    let decoded = b"slice and reader LZMA parity".repeat(32);
    for include_size in [false, true] {
        let compressed = compress_unity_lzma(&decoded, include_size).unwrap();
        assert_same(&compressed, decoded.len(), decoded.len(), b"prefix");
        assert_same(
            &compressed,
            decoded.len(),
            decoded.len().saturating_sub(1),
            b"prefix",
        );
        assert_same(
            &compressed,
            decoded.len().saturating_add(1),
            decoded.len().saturating_add(1),
            b"prefix",
        );
        for length in 0..=compressed.len() {
            assert_same(
                &compressed[..length],
                decoded.len(),
                decoded.len(),
                b"prefix",
            );
        }
    }

    let mut oversized_dictionary = compress_unity_lzma(&decoded, false).unwrap();
    oversized_dictionary[1..5].copy_from_slice(&(64 * 1024 * 1024_u32 + 1).to_le_bytes());
    assert_same(
        &oversized_dictionary,
        decoded.len(),
        decoded.len(),
        b"prefix",
    );
}

#[test]
fn sized_lzma_stream_records_the_actual_input_length() {
    let data = b"known-size LZMA stream".repeat(32);
    let compressed = compress_unity_lzma(&data, true).unwrap();
    let declared = compressed
        .get(5..13)
        .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
        .map(u64::from_le_bytes);
    assert_eq!(declared, u64::try_from(data.len()).ok());
    assert_eq!(
        decompress_unity_lzma(&compressed, data.len(), data.len()).unwrap(),
        data
    );
}
