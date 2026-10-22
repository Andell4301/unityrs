use super::*;

#[test]
fn rgba_row_flip_matches_generic_image_flip() {
    for width in 0..=17 {
        for height in 0..=17 {
            let length = width * height * 4;
            let bytes =
                deterministic_compressed_bytes(length, ((width as u64) << 32) | height as u64);
            let image = RgbaImage::from_raw(width as u32, height as u32, bytes).unwrap();
            let mut expected = image.clone();
            image::imageops::flip_vertical_in_place(&mut expected);
            let mut actual = image;
            flip_vertical_rgba_in_place(&mut actual);
            assert_eq!(actual, expected, "{width}x{height}");
        }
    }
}

#[test]
fn crop_compacts_owned_rows_without_overwriting_later_source_rows() {
    let source = RgbaImage::from_raw(4, 3, (0_u8..48).collect()).unwrap();
    let source_pointer = source.as_raw().as_ptr();
    let cropped = crop_rgba(source, 2, 3).unwrap();

    assert_eq!(cropped.dimensions(), (2, 3));
    assert_eq!(cropped.as_raw().as_ptr(), source_pointer);
    assert_eq!(
        cropped.as_raw(),
        &[
            0, 1, 2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20, 21, 22, 23, 32, 33, 34, 35, 36, 37, 38, 39,
        ]
    );
}

#[test]
fn switch_swizzle_round_trips_exactly() {
    let width = 16;
    let height = 16;
    let data: Vec<u8> = (0..1024).map(|index| (index % 251) as u8).collect();
    let swizzled = TextureSwizzler::swizzle(&data, width, height, 4, 1, 2).unwrap();
    assert_ne!(swizzled, data);
    let restored = TextureSwizzler::deswizzle(&swizzled, width, height, 4, 1, 2).unwrap();
    assert_eq!(restored, data);
}

#[test]
fn switch_layout_matches_reference_across_parameters() {
    for block_width in [1, 2, 3, 4, 8, 16] {
        for block_height in [1, 2, 4, 5, 12] {
            for gobs_per_block in [1, 2, 4, 8, 16, 32] {
                for (gobs_x, block_groups_y) in [(1, 1), (2, 1), (1, 2)] {
                    let width = u32::try_from(block_width * GOB_X_TEXEL_COUNT * gobs_x).unwrap();
                    let height = u32::try_from(
                        block_height * GOB_Y_TEXEL_COUNT * gobs_per_block * block_groups_y,
                    )
                    .unwrap();
                    let length =
                        switch_data_size(width, height, block_width, block_height, gobs_per_block)
                            .unwrap();
                    let data = deterministic_compressed_bytes(
                        length,
                        u64::try_from(length).unwrap()
                            ^ u64::try_from(block_width).unwrap().rotate_left(11)
                            ^ u64::try_from(block_height).unwrap().rotate_left(23)
                            ^ u64::try_from(gobs_per_block).unwrap().rotate_left(37),
                    );

                    let expected_swizzled = reference_switch_layout(
                        &data,
                        width,
                        height,
                        block_width,
                        block_height,
                        gobs_per_block,
                        true,
                    )
                    .unwrap();
                    let actual_swizzled = TextureSwizzler::swizzle(
                        &data,
                        width,
                        height,
                        block_width,
                        block_height,
                        gobs_per_block,
                    )
                    .unwrap();
                    assert_eq!(actual_swizzled, expected_swizzled);

                    let expected_linear = reference_switch_layout(
                        &actual_swizzled,
                        width,
                        height,
                        block_width,
                        block_height,
                        gobs_per_block,
                        false,
                    )
                    .unwrap();
                    let actual_linear = TextureSwizzler::deswizzle(
                        &actual_swizzled,
                        width,
                        height,
                        block_width,
                        block_height,
                        gobs_per_block,
                    )
                    .unwrap();
                    assert_eq!(actual_linear, expected_linear);
                    assert_eq!(actual_linear, data);
                }
            }
        }
    }

    for (width, height, block_width, block_height, gobs_per_block) in
        [(0, 0, 1, 1, 1), (0, 8, 1, 1, 1), (4, 0, 1, 1, 1)]
    {
        assert_eq!(
            TextureSwizzler::swizzle(
                &[],
                width,
                height,
                block_width,
                block_height,
                gobs_per_block,
            )
            .unwrap(),
            reference_switch_layout(
                &[],
                width,
                height,
                block_width,
                block_height,
                gobs_per_block,
                true,
            )
            .unwrap()
        );
    }
}

#[test]
fn switch_layout_malformed_errors_match_reference() {
    type SwitchLayoutCase<'a> = (&'a [u8], u32, u32, usize, usize, usize);
    let cases: &[SwitchLayoutCase<'_>] = &[
        (&[], 4, 8, 1, 1, 1),
        (&[0; 513], 4, 8, 1, 1, 1),
        (&[], 4, 8, 0, 1, 1),
        (&[], 4, 8, 1, 0, 1),
        (&[], 4, 8, 1, 1, 0),
        (&[], 4, 8, 1, 1, 3),
        (&[], 4, 8, 1, 1, 64),
        (&[], 3, 8, 1, 1, 1),
        (&[], 4, 7, 1, 1, 1),
        (&[], u32::MAX, u32::MAX, 1, 1, 32),
    ];
    for &(data, width, height, block_width, block_height, gobs_per_block) in cases {
        for swizzle in [false, true] {
            let expected = reference_switch_layout(
                data,
                width,
                height,
                block_width,
                block_height,
                gobs_per_block,
                swizzle,
            )
            .unwrap_err()
            .to_string();
            let actual = transform_switch_layout(
                data,
                width,
                height,
                block_width,
                block_height,
                gobs_per_block,
                swizzle,
            )
            .unwrap_err()
            .to_string();
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn switch_encode_pads_edges_and_decode_crops() {
    let mut image = RgbaImage::new(2, 2);
    image.put_pixel(0, 0, Rgba([1, 2, 3, 4]));
    image.put_pixel(1, 0, Rgba([5, 6, 7, 8]));
    image.put_pixel(0, 1, Rgba([9, 10, 11, 12]));
    image.put_pixel(1, 1, Rgba([13, 14, 15, 16]));
    let mut blob = vec![0; 12];
    blob[8..12].copy_from_slice(&1_u32.to_le_bytes());

    let (encoded, format) = image_to_texture2d(
        &image,
        TextureFormat::RGBA32,
        BuildTarget::SWITCH,
        Some(&blob),
        false,
    )
    .unwrap();
    assert_eq!(format, TextureFormat::RGBA32);
    assert_eq!(encoded.len(), 16 * 16 * 4);
    let decoded = parse_image_data(
        &encoded,
        2,
        2,
        format,
        NO_VERSION,
        BuildTarget::SWITCH,
        Some(&blob),
        false,
    )
    .unwrap();
    assert_eq!(decoded, image);
}

#[test]
fn rejects_truncated_or_invalid_layouts() {
    assert!(
        parse_image_data(
            &[0; 7],
            4,
            4,
            TextureFormat::DXT1,
            NO_VERSION,
            BuildTarget::UNKNOWN_PLATFORM,
            None,
            false,
        )
        .is_err()
    );
    assert!(TextureSwizzler::deswizzle(&[0; 16], 4, 1, 4, 1, 2).is_err());
}
