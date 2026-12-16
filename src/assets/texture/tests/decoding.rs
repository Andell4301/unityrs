use super::*;

#[test]
fn decodes_raw_channel_layouts() {
    let rgba = decode_raw_test(&[1, 2, 3, 4], 1, 1, TextureFormat::ARGB32);
    assert_eq!(rgba.get_pixel(0, 0).0, [2, 3, 4, 1]);

    let argb4444 = decode_raw_test(&0x3412_u16.to_le_bytes(), 1, 1, TextureFormat::ARGB4444);
    assert_eq!(argb4444.get_pixel(0, 0).0, [0x44, 0x11, 0x22, 0x33]);

    let rgb565 = decode_raw_test(&0xf800_u16.to_le_bytes(), 1, 1, TextureFormat::RGB565);
    assert_eq!(rgb565.get_pixel(0, 0).0, [255, 0, 0, 255]);
}

#[test]
fn decodes_unsigned_16_bit_channels_as_little_endian() {
    let r16 = decode_raw_test(
        &[0x00, 0x00, 0x00, 0x80, 0xff, 0xff],
        3,
        1,
        TextureFormat::R16,
    );
    assert_eq!(
        r16.as_raw(),
        &[0, 0, 0, 255, 128, 0, 0, 255, 255, 0, 0, 255]
    );

    let rgb48 = decode_raw_test(
        &[0x00, 0xff, 0x00, 0x80, 0x00, 0x40],
        1,
        1,
        TextureFormat::RGB48,
    );
    assert_eq!(rgb48.get_pixel(0, 0).0, [254, 128, 64, 255]);

    let rgba64 = decode_raw_test(
        &[0x00, 0xff, 0x00, 0x80, 0x00, 0x40, 0x00, 0x20],
        1,
        1,
        TextureFormat::RGBA64,
    );
    assert_eq!(rgba64.get_pixel(0, 0).0, [254, 128, 64, 32]);
}

#[test]
fn specialized_raw_decoders_match_reference_for_every_format() {
    const WIDTH: u32 = 257;
    for (format_index, texture_format) in raw_formats().into_iter().enumerate() {
        let bytes_per_pixel = raw_bytes_per_pixel(texture_format).unwrap();
        let length = usize::try_from(WIDTH).unwrap() * bytes_per_pixel;
        let patterns = [
            vec![0; length],
            vec![u8::MAX; length],
            (0..length).map(|index| index as u8).collect(),
            deterministic_compressed_bytes(length, format_index as u64 + 1),
        ];
        for (pattern_index, data) in patterns.into_iter().enumerate() {
            let actual = decode_raw(&data, WIDTH, 1, texture_format).unwrap();
            let expected: Vec<u8> = data
                .chunks_exact(bytes_per_pixel)
                .flat_map(|pixel| reference_raw_pixel(texture_format, pixel))
                .collect();
            assert_eq!(
                actual.as_raw(),
                &expected,
                "{texture_format}, pattern {pattern_index}"
            );
        }
    }
}

#[test]
fn specialized_raw_decoders_preserve_length_and_error_behavior() {
    for texture_format in raw_formats() {
        let bytes_per_pixel = raw_bytes_per_pixel(texture_format).unwrap();
        let expected = bytes_per_pixel * 3;
        let short = vec![0x5a; expected - 1];
        assert_eq!(
            decode_raw(&short, 3, 1, texture_format)
                .unwrap_err()
                .to_string(),
            format!(
                "invalid data: raw texture has {} bytes, needs at least {expected}",
                short.len()
            ),
            "{texture_format}"
        );

        let mut oversized = deterministic_compressed_bytes(expected, bytes_per_pixel as u64);
        let exact = decode_raw(&oversized, 3, 1, texture_format).unwrap();
        oversized.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        let with_trailing = decode_raw(&oversized, 3, 1, texture_format).unwrap();
        assert_eq!(with_trailing, exact, "{texture_format}");
    }

    assert_eq!(
        decode_raw(&[], 1, 1, TextureFormat::DXT1)
            .unwrap_err()
            .to_string(),
        "Unsupported format: raw texture format DXT1"
    );
    assert_eq!(
        decode_raw(&[], u32::MAX, u32::MAX, TextureFormat::RGBA_FLOAT,)
            .unwrap_err()
            .to_string(),
        "integer conversion or arithmetic overflow while processing raw texture size"
    );
    assert!(
        decode_raw(&[], 0, 0, TextureFormat::RGBA32)
            .unwrap()
            .as_raw()
            .is_empty()
    );
}

#[test]
fn bounded_block_decode_matches_whole_image_decoder() {
    let formats = [
        TextureFormat::DXT1,
        TextureFormat::DXT3,
        TextureFormat::DXT5,
        TextureFormat::BC4,
        TextureFormat::BC5,
        TextureFormat::BC6_H,
        TextureFormat::BC7,
        TextureFormat::ETC_RGB4,
        TextureFormat::ETC_RGB4_3_DS,
        TextureFormat::ETC_RGBA8_3_DS,
        TextureFormat::ATC_RGB4,
        TextureFormat::ATC_RGBA8,
        TextureFormat::EAC_R,
        TextureFormat::EAC_R_SIGNED,
        TextureFormat::EAC_RG,
        TextureFormat::EAC_RG_SIGNED,
        TextureFormat::ETC2_RGB,
        TextureFormat::ETC2_RGBA1,
        TextureFormat::ETC2_RGBA8,
        TextureFormat::ASTC_RGB_4X4,
        TextureFormat::ASTC_RGBA_4X4,
        TextureFormat::ASTC_RGB_5X5,
        TextureFormat::ASTC_RGBA_5X5,
        TextureFormat::ASTC_RGB_6X6,
        TextureFormat::ASTC_RGBA_6X6,
        TextureFormat::ASTC_RGB_8X8,
        TextureFormat::ASTC_RGBA_8X8,
        TextureFormat::ASTC_RGB_10X10,
        TextureFormat::ASTC_RGBA_10X10,
        TextureFormat::ASTC_RGB_12X12,
        TextureFormat::ASTC_RGBA_12X12,
    ];

    for (format_index, texture_format) in formats.into_iter().enumerate() {
        let layout = compressed_layout(texture_format).unwrap();
        let width = u32::try_from(layout.width + 1).unwrap();
        let height = u32::try_from(layout.height * 2 - 1).unwrap();
        let data_len = expected_level_data_size(width, height, texture_format)
            .unwrap()
            .unwrap();
        for pattern in 0..3u64 {
            let seed = ((format_index as u64 + 1) << 32) | (pattern + 1);
            let mut data = deterministic_compressed_bytes(data_len, seed);
            if astc_block_size(texture_format).is_some() {
                for (block_index, block) in data.chunks_exact_mut(16).enumerate() {
                    block.fill(0);
                    block[0] = 0xfc;
                    block[1] = 1;
                    block[9] = seed.wrapping_add(block_index as u64) as u8;
                    block[11] = seed.rotate_left(8).wrapping_add(block_index as u64) as u8;
                    block[13] = seed.rotate_left(16).wrapping_add(block_index as u64) as u8;
                    block[15] = seed.rotate_left(24).wrapping_add(block_index as u64) as u8;
                }
            }
            let expected =
                decode_compressed_with_whole_image_buffer(&data, width, height, texture_format);
            let actual = decode_compressed(&data, width, height, texture_format, NO_VERSION);
            match (actual, expected) {
                (Ok(actual), Ok(expected)) => assert_eq!(
                    actual.as_raw(),
                    expected.as_raw(),
                    "{texture_format}, pattern {pattern}"
                ),
                (Err(actual), Err(expected)) => assert_eq!(
                    actual.to_string(),
                    expected.to_string(),
                    "{texture_format}, pattern {pattern}"
                ),
                (actual, expected) => panic!(
                    "decoder result differs for {texture_format}, pattern {pattern}: actual={actual:?}, expected={expected:?}"
                ),
            }
        }
    }
}

#[test]
fn decodes_half_float_and_signed_channels() {
    let mut half_pixels = Vec::new();
    for value in [0.0_f32, 0.5, 1.0, 0.25, -1.0, f32::NAN, 2.0, 0.75] {
        append_f16(&mut half_pixels, value);
    }
    let half = decode_raw_test(&half_pixels, 2, 1, TextureFormat::RGBA_HALF);
    assert_eq!(half.get_pixel(0, 0).0, [0, 128, 255, 64]);
    assert_eq!(half.get_pixel(1, 0).0, [0, 0, 255, 191]);

    let signed = decode_raw_test(&[0x80, 0x00, 0x7f], 3, 1, TextureFormat::R8_SIGNED);
    assert_eq!(
        signed.as_raw(),
        &[0, 0, 0, 255, 128, 0, 0, 255, 255, 0, 0, 255]
    );
}

#[test]
fn rgb9e5_rounds_and_clamps_channels_with_a_shared_exponent() {
    // Exponents 15 and 16 scale the mantissas by 1/512 and 1/256 respectively.
    let pixels = [
        (15_u32 << 27) | (384 << 18) | (256 << 9) | 1,
        (16_u32 << 27) | (511 << 18) | (128 << 9) | 64,
    ];
    let data = pixels.map(u32::to_le_bytes);
    let image = decode_raw_test(data.as_flattened(), 2, 1, TextureFormat::RGB9E5_FLOAT);
    assert_eq!(image.get_pixel(0, 0).0, [0, 128, 191, 255]);
    assert_eq!(image.get_pixel(1, 0).0, [64, 128, 255, 255]);
}

#[test]
fn decodes_astc_and_crops_block_padding() {
    let mut block = [0_u8; 16];
    block[0] = 0xfc;
    block[1] = 1;
    block[9] = 10;
    block[11] = 20;
    block[13] = 30;
    block[15] = 40;
    let image = parse_image_data(
        &block,
        3,
        2,
        TextureFormat::ASTC_RGBA_4X4,
        NO_VERSION,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        false,
    )
    .unwrap();
    assert_eq!(image.dimensions(), (3, 2));
    assert!(image.pixels().all(|pixel| pixel.0 == [10, 20, 30, 40]));
}

#[test]
fn astc_hdr_constant_blocks_decode_float_colors_and_clamp() {
    if !BuiltinTextureEncoder::is_available() {
        return;
    }
    let mut block = [0xff_u8; 16];
    block[0] = 0xfc;
    for (bytes, channel) in block[8..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip([2.0, 0.5, 0.1, 1.0])
    {
        bytes.copy_from_slice(&f16::from_f32(channel).to_le_bytes());
    }
    for format in [
        TextureFormat::ASTC_HDR_4X4,
        TextureFormat::ASTC_HDR_5X5,
        TextureFormat::ASTC_HDR_6X6,
        TextureFormat::ASTC_HDR_8X8,
        TextureFormat::ASTC_HDR_10X10,
        TextureFormat::ASTC_HDR_12X12,
    ] {
        let (width, height) = astc_block_size(format).unwrap();
        let image = decode_raw_test(&block, width as u32 - 1, height as u32 - 1, format);
        assert!(
            image.pixels().all(|pixel| pixel.0 == [255, 128, 25, 255]),
            "{format}"
        );
    }
}

#[test]
fn astc_hdr_endpoint_blocks_decode_gradients_and_clamp() {
    if !BuiltinTextureEncoder::is_available() {
        return;
    }
    // astcenc HDR profile, quality 100, F32 input: R = 2*(x+1)/width,
    // G = R/2, B = 0.1, A = 1. These exercise HDR endpoint modes,
    // separately from the floating-point constant-color block above.
    // The single-block gradient incurs up to 18 levels of quantization.
    for (format, block) in [
        (
            TextureFormat::ASTC_HDR_4X4,
            [143, 99, 1, 192, 33, 138, 0, 66, 0, 0, 0, 0, 0, 23, 160, 5],
        ),
        (
            TextureFormat::ASTC_HDR_5X5,
            [
                33, 98, 1, 202, 32, 138, 0, 184, 0, 0, 0, 108, 130, 122, 108, 89,
            ],
        ),
        (
            TextureFormat::ASTC_HDR_6X6,
            [
                131, 98, 1, 212, 32, 138, 0, 174, 0, 0, 32, 222, 6, 16, 111, 3,
            ],
        ),
        (
            TextureFormat::ASTC_HDR_8X8,
            [
                131, 99, 1, 112, 16, 98, 0, 52, 152, 248, 62, 3, 24, 155, 62, 3,
            ],
        ),
        (
            TextureFormat::ASTC_HDR_10X10,
            [6, 98, 1, 244, 16, 98, 0, 19, 127, 59, 21, 6, 127, 59, 21, 6],
        ),
        (
            TextureFormat::ASTC_HDR_12X12,
            [
                6, 98, 1, 248, 16, 98, 0, 18, 127, 59, 29, 6, 127, 59, 21, 14,
            ],
        ),
    ] {
        let (width, height) = astc_block_size(format).unwrap();
        let image = decode_raw_test(&block, width as u32, height as u32, format);
        for (x, _, pixel) in image.enumerate_pixels() {
            let red = 2.0 * (x + 1) as f32 / width as f32;
            let expected = [red, red / 2.0, 0.1, 1.0].map(unit_f32_to_u8);
            for (got, expected) in pixel.0.into_iter().zip(expected) {
                assert!(got.abs_diff(expected) <= 18, "{format} x={x}: {pixel:?}");
            }
        }
        assert_eq!(image.get_pixel(width as u32 - 1, 0).0[0], 255);
        // A cached context must reset before decoding another image.
        assert_eq!(
            decode_raw_test(&block, width as u32, height as u32, format),
            image
        );
    }
}

#[cfg(not(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
)))]
#[test]
fn unavailable_astc_hdr_decoder_is_typed_unsupported() {
    let error = parse_image_data(
        &[0; 16],
        4,
        4,
        TextureFormat::ASTC_HDR_4X4,
        NO_VERSION,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        false,
    )
    .unwrap_err();
    assert!(matches!(error, Error::Unsupported(_)));
}
