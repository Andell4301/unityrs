use super::*;

#[test]
fn raw_encoding_round_trips_supported_layouts() {
    let image = RgbaImage::from_pixel(1, 1, Rgba([0x44, 0x11, 0x22, 0x33]));
    let encoded = encode_raw_image(&image, TextureFormat::ARGB4444, false).unwrap();
    let decoded = decode_raw_test(&encoded, 1, 1, TextureFormat::ARGB4444);
    assert_eq!(decoded.get_pixel(0, 0).0, [0x44, 0x11, 0x22, 0x33]);

    let encoded = encode_raw_image(&image, TextureFormat::RGBA_HALF, false).unwrap();
    let decoded = decode_raw_test(&encoded, 1, 1, TextureFormat::RGBA_HALF);
    assert_eq!(decoded.get_pixel(0, 0).0, image.get_pixel(0, 0).0);
}

#[test]
fn specialized_raw_encoders_match_per_pixel_reference_for_every_format() {
    let width = 17;
    let height = 13;
    let bytes = deterministic_compressed_bytes(width * height * 4, 0x1846_1928);
    let image = RgbaImage::from_raw(width as u32, height as u32, bytes).unwrap();

    for texture_format in raw_formats() {
        for flip in [false, true] {
            let actual = encode_raw_image(&image, texture_format, flip);
            if texture_format == TextureFormat::RGB9E5_FLOAT {
                assert_eq!(
                    actual.unwrap_err().to_string(),
                    "Unsupported format: RGB9e5Float encoder"
                );
                continue;
            }

            let mut expected = Vec::new();
            let row_bytes = width * 4;
            if flip {
                for row in image.as_raw().rchunks_exact(row_bytes) {
                    let (pixels, remainder) = row.as_chunks::<4>();
                    assert!(remainder.is_empty());
                    for pixel in pixels {
                        reference_encode_raw_pixel(texture_format, pixel, &mut expected).unwrap();
                    }
                }
            } else {
                let (pixels, remainder) = image.as_raw().as_chunks::<4>();
                assert!(remainder.is_empty());
                for pixel in pixels {
                    reference_encode_raw_pixel(texture_format, pixel, &mut expected).unwrap();
                }
            }
            assert_eq!(actual.unwrap(), expected, "{texture_format}, flip={flip}");
        }
    }
}

#[test]
fn raw_encoding_flips_rows_without_changing_pixel_order() {
    let image = RgbaImage::from_raw(
        2,
        2,
        vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
    )
    .unwrap();
    let encoded = encode_raw_image(&image, TextureFormat::RGBA32, true).unwrap();
    assert_eq!(
        encoded,
        vec![9, 10, 11, 12, 13, 14, 15, 16, 1, 2, 3, 4, 5, 6, 7, 8]
    );
    let converted = image_to_texture2d(
        &image,
        TextureFormat::RGBA32,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        true,
    )
    .unwrap();
    assert_eq!(converted.0, encoded);
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
#[test]
fn built_in_compressed_encoders_round_trip() {
    let image = RgbaImage::from_pixel(4, 4, Rgba([230, 20, 10, 187]));
    for format in [
        TextureFormat::DXT1,
        TextureFormat::DXT5,
        TextureFormat::BC4,
        TextureFormat::BC5,
        TextureFormat::BC7,
        TextureFormat::ETC_RGB4,
        TextureFormat::ETC2_RGB,
        TextureFormat::ETC2_RGBA8,
        TextureFormat::ASTC_RGBA_4X4,
    ] {
        let (data, actual_format) =
            image_to_texture2d(&image, format, BuildTarget::UNKNOWN_PLATFORM, None, false)
                .unwrap_or_else(|error| panic!("failed to encode {format}: {error}"));
        assert_eq!(actual_format, format);
        assert_eq!(
            data.len(),
            expected_level_data_size(4, 4, format).unwrap().unwrap()
        );
        let decoded = parse_image_data(
            &data,
            4,
            4,
            format,
            NO_VERSION,
            BuildTarget::UNKNOWN_PLATFORM,
            None,
            false,
        )
        .unwrap_or_else(|error| panic!("failed to decode encoded {format}: {error}"));
        let pixel = decoded.get_pixel(0, 0).0;
        assert!(
            pixel[0] > pixel[2],
            "{format} swapped red and blue: {pixel:?}"
        );
    }

    // Reuse the cached astcenc context and exercise its mandatory reset.
    let (data, format) = image_to_texture2d(
        &image,
        TextureFormat::ASTC_RGBA_4X4,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        false,
    )
    .unwrap();
    assert_eq!(format, TextureFormat::ASTC_RGBA_4X4);
    assert_eq!(data.len(), 16);

    for (requested, expected) in [
        (TextureFormat::DXT1_CRUNCHED, TextureFormat::DXT1),
        (TextureFormat::DXT5_CRUNCHED, TextureFormat::DXT5),
        (
            TextureFormat::ETC_RGB4_CRUNCHED,
            TextureFormat::ETC_RGB4_CRUNCHED,
        ),
        (TextureFormat::ETC2_RGBA1, TextureFormat::ETC2_RGBA8),
        (
            TextureFormat::ETC2_RGBA8_CRUNCHED,
            TextureFormat::ETC2_RGBA8,
        ),
        (TextureFormat::ASTC_HDR_4X4, TextureFormat::ASTC_RGBA_4X4),
    ] {
        let (data, actual) = image_to_texture2d(
            &image,
            requested,
            BuildTarget::UNKNOWN_PLATFORM,
            None,
            false,
        )
        .unwrap_or_else(|error| panic!("failed to encode {requested}: {error}"));
        assert_eq!(actual, expected);
        assert!(!data.is_empty());
    }
}

#[cfg(not(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
)))]
#[test]
fn unavailable_built_in_compressed_encoders_are_typed_unsupported() {
    let image = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
    let error = image_to_texture2d(
        &image,
        TextureFormat::DXT1,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        false,
    )
    .unwrap_err();
    assert!(matches!(error, Error::Unsupported(_)));
}

#[test]
fn compressed_encoding_uses_supplied_backend() {
    let image = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
    let (data, format) = image_to_texture2d_with_encoder(
        &image,
        TextureFormat::DXT1,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        false,
        &TestEncoder,
    )
    .unwrap();
    assert_eq!(data, vec![0x5a; 8]);
    assert_eq!(format, TextureFormat::DXT1);

    let (_, normalized) = image_to_texture2d_with_encoder(
        &image,
        TextureFormat::DXT1_CRUNCHED,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        false,
        &TestEncoder,
    )
    .unwrap();
    assert_eq!(normalized, TextureFormat::DXT1);
}

#[test]
fn compressed_backend_receives_flipped_block_padded_rgba() {
    let image = RgbaImage::from_fn(3, 2, |_x, y| {
        if y == 0 {
            Rgba([255, 0, 0, 255])
        } else {
            Rgba([0, 0, 255, 255])
        }
    });
    let (data, format) = image_to_texture2d_with_encoder(
        &image,
        TextureFormat::DXT1,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        true,
        &PreprocessingEncoder,
    )
    .unwrap();
    assert_eq!(data.len(), 8);
    assert_eq!(format, TextureFormat::DXT1);
}

#[test]
fn edit_format_falls_back_to_the_nearest_uncompressed_format() {
    let image = RgbaImage::from_pixel(4, 4, Rgba([1, 2, 3, 4]));
    for (requested, expected) in [
        (TextureFormat::EAC_R, TextureFormat::R8),
        (TextureFormat::PVRTC_RGB4, TextureFormat::RGB24),
        (TextureFormat::DXT3, TextureFormat::RGBA32),
        (TextureFormat::BC6_H, TextureFormat::RGBA32),
    ] {
        let (_, actual) = image_to_texture2d(
            &image,
            requested,
            BuildTarget::UNKNOWN_PLATFORM,
            None,
            false,
        )
        .unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn compressed_encoder_panics_are_returned_as_errors() {
    let image = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
    let error = image_to_texture2d_with_encoder(
        &image,
        TextureFormat::DXT1,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        false,
        &PanickingEncoder,
    )
    .unwrap_err();
    assert!(matches!(error, Error::Stream(_)));
}
