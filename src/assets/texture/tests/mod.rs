use super::*;
use image::Rgba;

const NO_VERSION: TextureVersion = (0, 0, 0, 0);

struct TestEncoder;

impl TextureEncoder for TestEncoder {
    fn encode(
        &self,
        image: &RgbaImage,
        target_texture_format: TextureFormat,
        _limits: Limits,
    ) -> Result<Vec<u8>> {
        assert_eq!(image.dimensions(), (4, 4));
        assert_eq!(target_texture_format, TextureFormat::DXT1);
        Ok(vec![0x5a; 8])
    }
}

struct PanickingEncoder;

impl TextureEncoder for PanickingEncoder {
    fn encode(
        &self,
        _image: &RgbaImage,
        _target_texture_format: TextureFormat,
        _limits: Limits,
    ) -> Result<Vec<u8>> {
        panic!("backend failure")
    }
}

struct PreprocessingEncoder;

impl TextureEncoder for PreprocessingEncoder {
    fn encode(
        &self,
        image: &RgbaImage,
        target_texture_format: TextureFormat,
        _limits: Limits,
    ) -> Result<Vec<u8>> {
        assert_eq!(image.dimensions(), (4, 4));
        assert_eq!(image.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(image.get_pixel(0, 1).0, [255, 0, 0, 255]);
        assert_eq!(image.get_pixel(3, 3).0, [255, 0, 0, 255]);
        assert_eq!(target_texture_format, TextureFormat::DXT1);
        Ok(vec![0; 8])
    }
}

fn decode_raw_test(data: &[u8], width: u32, height: u32, format: TextureFormat) -> RgbaImage {
    parse_image_data(
        data,
        width,
        height,
        format,
        NO_VERSION,
        BuildTarget::UNKNOWN_PLATFORM,
        None,
        false,
    )
    .unwrap()
}

fn decode_compressed_with_whole_image_buffer(
    data: &[u8],
    width: u32,
    height: u32,
    texture_format: TextureFormat,
) -> Result<RgbaImage> {
    let width_usize = usize::try_from(width).unwrap();
    let height_usize = usize::try_from(height).unwrap();
    let mut decoded = allocate_words(pixel_count(width, height)?, "decoded texture")?;
    run_decoder(texture_format, || match texture_format {
        TextureFormat::DXT1 => {
            texture2ddecoder::decode_bc1(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::DXT3 => {
            texture2ddecoder::decode_bc2(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::DXT5 => {
            texture2ddecoder::decode_bc3(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::BC4 => {
            texture2ddecoder::decode_bc4(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::BC5 => {
            texture2ddecoder::decode_bc5(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::BC6_H => {
            texture2ddecoder::decode_bc6_unsigned(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::BC7 => {
            texture2ddecoder::decode_bc7(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::ETC_RGB4 | TextureFormat::ETC_RGB4_3_DS | TextureFormat::ETC_RGBA8_3_DS => {
            texture2ddecoder::decode_etc1(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::ATC_RGB4 => {
            texture2ddecoder::decode_atc_rgb4(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::ATC_RGBA8 => {
            texture2ddecoder::decode_atc_rgba8(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::EAC_R => {
            texture2ddecoder::decode_eacr(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::EAC_R_SIGNED => {
            texture2ddecoder::decode_eacr_signed(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::EAC_RG => {
            texture2ddecoder::decode_eacrg(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::EAC_RG_SIGNED => {
            texture2ddecoder::decode_eacrg_signed(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::ETC2_RGB => {
            texture2ddecoder::decode_etc2_rgb(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::ETC2_RGBA1 => {
            texture2ddecoder::decode_etc2_rgba1(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::ETC2_RGBA8 => {
            texture2ddecoder::decode_etc2_rgba8(data, width_usize, height_usize, &mut decoded)
        }
        format if astc_block_size(format).is_some() => {
            let (block_width, block_height) = astc_block_size(format).unwrap();
            texture2ddecoder::decode_astc(
                data,
                width_usize,
                height_usize,
                block_width,
                block_height,
                &mut decoded,
            )
        }
        _ => Err("unsupported texture decoder"),
    })?;
    words_to_rgba(width, height, &decoded)
}

fn deterministic_compressed_bytes(length: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

fn reference_raw_pixel(texture_format: TextureFormat, source: &[u8]) -> [u8; 4] {
    let read_u16 =
        |offset| u16::from_le_bytes(source[offset..offset + 2].try_into().expect("u16 pixel"));
    let read_i16 = |offset| read_u16(offset) as i16;
    let read_u32 =
        |offset| u32::from_le_bytes(source[offset..offset + 4].try_into().expect("u32 pixel"));
    let read_f32 = |offset| f32::from_bits(read_u32(offset));
    let read_f16 = |offset| f16::from_bits(read_u16(offset)).to_f32();

    match texture_format {
        TextureFormat::ALPHA8 => [0, 0, 0, source[0]],
        TextureFormat::ARGB4444 => {
            let value = read_u16(0);
            [
                expand_four((value >> 8) as u8),
                expand_four((value >> 4) as u8),
                expand_four(value as u8),
                expand_four((value >> 12) as u8),
            ]
        }
        TextureFormat::RGB24 => [source[0], source[1], source[2], 255],
        TextureFormat::RGBA32 => [source[0], source[1], source[2], source[3]],
        TextureFormat::ARGB32 => [source[1], source[2], source[3], source[0]],
        TextureFormat::ARGB_FLOAT => [
            unit_f32_to_u8(read_f32(8)),
            unit_f32_to_u8(read_f32(4)),
            unit_f32_to_u8(read_f32(0)),
            unit_f32_to_u8(read_f32(12)),
        ],
        TextureFormat::RGB565 => {
            let value = read_u16(0);
            [
                expand_five((value >> 11) as u8),
                expand_six((value >> 5) as u8),
                expand_five(value as u8),
                255,
            ]
        }
        TextureFormat::BGR24 => [source[2], source[1], source[0], 255],
        TextureFormat::R16 => [u16_to_u8(read_u16(0)), 0, 0, 255],
        TextureFormat::RGBA4444 => {
            let value = read_u16(0);
            [
                expand_four((value >> 12) as u8),
                expand_four((value >> 8) as u8),
                expand_four((value >> 4) as u8),
                expand_four(value as u8),
            ]
        }
        TextureFormat::BGRA32 => [source[2], source[1], source[0], source[3]],
        TextureFormat::R_HALF => [unit_f32_to_u8(read_f16(0)), 0, 0, 255],
        TextureFormat::RG_HALF => [
            unit_f32_to_u8(read_f16(0)),
            unit_f32_to_u8(read_f16(2)),
            0,
            255,
        ],
        TextureFormat::RGBA_HALF => [
            unit_f32_to_u8(read_f16(0)),
            unit_f32_to_u8(read_f16(2)),
            unit_f32_to_u8(read_f16(4)),
            unit_f32_to_u8(read_f16(6)),
        ],
        TextureFormat::R_FLOAT => [unit_f32_to_u8(read_f32(0)), 0, 0, 255],
        TextureFormat::RG_FLOAT => [
            unit_f32_to_u8(read_f32(0)),
            unit_f32_to_u8(read_f32(4)),
            0,
            255,
        ],
        TextureFormat::RGBA_FLOAT => [
            unit_f32_to_u8(read_f32(0)),
            unit_f32_to_u8(read_f32(4)),
            unit_f32_to_u8(read_f32(8)),
            unit_f32_to_u8(read_f32(12)),
        ],
        TextureFormat::RGB_FLOAT => [
            unit_f32_to_u8(read_f32(0)),
            unit_f32_to_u8(read_f32(4)),
            unit_f32_to_u8(read_f32(8)),
            255,
        ],
        TextureFormat::RGB9E5_FLOAT => decode_rgb9e5(read_u32(0)),
        TextureFormat::RG16 => [source[0], source[1], 0, 255],
        TextureFormat::R8 => [source[0], 0, 0, 255],
        TextureFormat::RG32 => [u16_to_u8(read_u16(0)), u16_to_u8(read_u16(2)), 0, 255],
        TextureFormat::RGB48 => [
            u16_to_u8(read_u16(0)),
            u16_to_u8(read_u16(2)),
            u16_to_u8(read_u16(4)),
            255,
        ],
        TextureFormat::RGBA64 => [
            u16_to_u8(read_u16(0)),
            u16_to_u8(read_u16(2)),
            u16_to_u8(read_u16(4)),
            u16_to_u8(read_u16(6)),
        ],
        TextureFormat::R8_SIGNED => [signed_i8_to_u8(source[0] as i8), 0, 0, 255],
        TextureFormat::RG16_SIGNED => [
            signed_i8_to_u8(source[0] as i8),
            signed_i8_to_u8(source[1] as i8),
            0,
            255,
        ],
        TextureFormat::RGB24_SIGNED => [
            signed_i8_to_u8(source[0] as i8),
            signed_i8_to_u8(source[1] as i8),
            signed_i8_to_u8(source[2] as i8),
            255,
        ],
        TextureFormat::RGBA32_SIGNED => [
            signed_i8_to_u8(source[0] as i8),
            signed_i8_to_u8(source[1] as i8),
            signed_i8_to_u8(source[2] as i8),
            signed_i8_to_u8(source[3] as i8),
        ],
        TextureFormat::R16_SIGNED => [signed_i16_to_u8(read_i16(0)), 0, 0, 255],
        TextureFormat::RG32_SIGNED => [
            signed_i16_to_u8(read_i16(0)),
            signed_i16_to_u8(read_i16(2)),
            0,
            255,
        ],
        TextureFormat::RGB48_SIGNED => [
            signed_i16_to_u8(read_i16(0)),
            signed_i16_to_u8(read_i16(2)),
            signed_i16_to_u8(read_i16(4)),
            255,
        ],
        TextureFormat::RGBA64_SIGNED => [
            signed_i16_to_u8(read_i16(0)),
            signed_i16_to_u8(read_i16(2)),
            signed_i16_to_u8(read_i16(4)),
            signed_i16_to_u8(read_i16(6)),
        ],
        _ => panic!("not a raw format: {texture_format}"),
    }
}

fn raw_formats() -> [TextureFormat; 32] {
    [
        TextureFormat::ALPHA8,
        TextureFormat::ARGB4444,
        TextureFormat::RGB24,
        TextureFormat::RGBA32,
        TextureFormat::ARGB32,
        TextureFormat::ARGB_FLOAT,
        TextureFormat::RGB565,
        TextureFormat::BGR24,
        TextureFormat::R16,
        TextureFormat::RGBA4444,
        TextureFormat::BGRA32,
        TextureFormat::R_HALF,
        TextureFormat::RG_HALF,
        TextureFormat::RGBA_HALF,
        TextureFormat::R_FLOAT,
        TextureFormat::RG_FLOAT,
        TextureFormat::RGBA_FLOAT,
        TextureFormat::RGB_FLOAT,
        TextureFormat::RGB9E5_FLOAT,
        TextureFormat::RG16,
        TextureFormat::R8,
        TextureFormat::RG32,
        TextureFormat::RGB48,
        TextureFormat::RGBA64,
        TextureFormat::R8_SIGNED,
        TextureFormat::RG16_SIGNED,
        TextureFormat::RGB24_SIGNED,
        TextureFormat::RGBA32_SIGNED,
        TextureFormat::R16_SIGNED,
        TextureFormat::RG32_SIGNED,
        TextureFormat::RGB48_SIGNED,
        TextureFormat::RGBA64_SIGNED,
    ]
}

fn reference_encode_raw_pixel(
    texture_format: TextureFormat,
    pixel: &[u8; 4],
    output: &mut Vec<u8>,
) -> Result<()> {
    let [red, green, blue, alpha] = *pixel;
    match texture_format {
        TextureFormat::ALPHA8 => output.push(alpha),
        TextureFormat::ARGB4444 => {
            let value = ((u16::from(alpha) >> 4) << 12)
                | ((u16::from(red) >> 4) << 8)
                | ((u16::from(green) >> 4) << 4)
                | (u16::from(blue) >> 4);
            output.extend_from_slice(&value.to_le_bytes());
        }
        TextureFormat::RGB24 => output.extend_from_slice(&[red, green, blue]),
        TextureFormat::RGBA32 => output.extend_from_slice(pixel),
        TextureFormat::ARGB32 => output.extend_from_slice(&[alpha, red, green, blue]),
        TextureFormat::ARGB_FLOAT => {
            append_f32(output, unit_u8_to_f32(blue));
            append_f32(output, unit_u8_to_f32(green));
            append_f32(output, unit_u8_to_f32(red));
            append_f32(output, unit_u8_to_f32(alpha));
        }
        TextureFormat::RGB565 => {
            let value = ((u16::from(red) >> 3) << 11)
                | ((u16::from(green) >> 2) << 5)
                | (u16::from(blue) >> 3);
            output.extend_from_slice(&value.to_le_bytes());
        }
        TextureFormat::BGR24 => output.extend_from_slice(&[blue, green, red]),
        TextureFormat::R16 => append_u16(output, u16::from(red) * 257),
        TextureFormat::RGBA4444 => {
            let value = ((u16::from(red) >> 4) << 12)
                | ((u16::from(green) >> 4) << 8)
                | ((u16::from(blue) >> 4) << 4)
                | (u16::from(alpha) >> 4);
            output.extend_from_slice(&value.to_le_bytes());
        }
        TextureFormat::BGRA32 => output.extend_from_slice(&[blue, green, red, alpha]),
        TextureFormat::R_HALF => append_f16(output, unit_u8_to_f32(red)),
        TextureFormat::RG_HALF => {
            append_f16(output, unit_u8_to_f32(red));
            append_f16(output, unit_u8_to_f32(green));
        }
        TextureFormat::RGBA_HALF => {
            append_f16(output, unit_u8_to_f32(red));
            append_f16(output, unit_u8_to_f32(green));
            append_f16(output, unit_u8_to_f32(blue));
            append_f16(output, unit_u8_to_f32(alpha));
        }
        TextureFormat::R_FLOAT => append_f32(output, unit_u8_to_f32(red)),
        TextureFormat::RG_FLOAT => {
            append_f32(output, unit_u8_to_f32(red));
            append_f32(output, unit_u8_to_f32(green));
        }
        TextureFormat::RGB_FLOAT => {
            append_f32(output, unit_u8_to_f32(red));
            append_f32(output, unit_u8_to_f32(green));
            append_f32(output, unit_u8_to_f32(blue));
        }
        TextureFormat::RGBA_FLOAT => {
            append_f32(output, unit_u8_to_f32(red));
            append_f32(output, unit_u8_to_f32(green));
            append_f32(output, unit_u8_to_f32(blue));
            append_f32(output, unit_u8_to_f32(alpha));
        }
        TextureFormat::RG16 => output.extend_from_slice(&[red, green]),
        TextureFormat::R8 => output.push(red),
        TextureFormat::RG32 => {
            append_u16(output, u16::from(red) * 257);
            append_u16(output, u16::from(green) * 257);
        }
        TextureFormat::RGB48 => {
            append_u16(output, u16::from(red) * 257);
            append_u16(output, u16::from(green) * 257);
            append_u16(output, u16::from(blue) * 257);
        }
        TextureFormat::RGBA64 => {
            append_u16(output, u16::from(red) * 257);
            append_u16(output, u16::from(green) * 257);
            append_u16(output, u16::from(blue) * 257);
            append_u16(output, u16::from(alpha) * 257);
        }
        TextureFormat::R8_SIGNED => output.push(display_u8_to_i8(red) as u8),
        TextureFormat::RG16_SIGNED => {
            output.extend_from_slice(&[display_u8_to_i8(red) as u8, display_u8_to_i8(green) as u8])
        }
        TextureFormat::RGB24_SIGNED => output.extend_from_slice(&[
            display_u8_to_i8(red) as u8,
            display_u8_to_i8(green) as u8,
            display_u8_to_i8(blue) as u8,
        ]),
        TextureFormat::RGBA32_SIGNED => output.extend_from_slice(&[
            display_u8_to_i8(red) as u8,
            display_u8_to_i8(green) as u8,
            display_u8_to_i8(blue) as u8,
            display_u8_to_i8(alpha) as u8,
        ]),
        TextureFormat::R16_SIGNED => append_i16(output, display_u8_to_i16(red)),
        TextureFormat::RG32_SIGNED => {
            append_i16(output, display_u8_to_i16(red));
            append_i16(output, display_u8_to_i16(green));
        }
        TextureFormat::RGB48_SIGNED => {
            append_i16(output, display_u8_to_i16(red));
            append_i16(output, display_u8_to_i16(green));
            append_i16(output, display_u8_to_i16(blue));
        }
        TextureFormat::RGBA64_SIGNED => {
            append_i16(output, display_u8_to_i16(red));
            append_i16(output, display_u8_to_i16(green));
            append_i16(output, display_u8_to_i16(blue));
            append_i16(output, display_u8_to_i16(alpha));
        }
        _ => {
            return Err(Error::unsupported(format!(
                "raw encoder for texture format {texture_format}"
            )));
        }
    }
    Ok(())
}

fn reference_switch_layout(
    data: &[u8],
    width: u32,
    height: u32,
    block_width: usize,
    block_height: usize,
    gobs_per_block: usize,
    swizzle: bool,
) -> Result<Vec<u8>> {
    validate_swizzle_parameters(block_width, block_height, gobs_per_block)?;
    let expected = switch_data_size(width, height, block_width, block_height, gobs_per_block)?;
    if data.len() != expected {
        return Err(Error::parse(format!(
            "Switch texture has {} bytes, expected exactly {expected}",
            data.len()
        )));
    }

    let width = usize::try_from(width).map_err(|_| Error::Overflow("Switch texture width"))?;
    let height = usize::try_from(height).map_err(|_| Error::Overflow("Switch texture height"))?;
    let block_count_x = ceil_div(width, block_width)?;
    let block_count_y = ceil_div(height, block_height)?;
    let gob_count_x = block_count_x / GOB_X_TEXEL_COUNT;
    let gob_count_y = block_count_y / GOB_Y_TEXEL_COUNT;

    let mut output = allocate_bytes(expected, "Switch texture")?;
    let mut sequential_unit = 0usize;
    for block_y in 0..(gob_count_y / gobs_per_block) {
        for gob_x_index in 0..gob_count_x {
            let base_x = gob_x_index
                .checked_mul(GOB_X_TEXEL_COUNT)
                .ok_or(Error::Overflow("Switch GOB x coordinate"))?;
            for gob_index in 0..gobs_per_block {
                let base_y = block_y
                    .checked_mul(gobs_per_block)
                    .and_then(|value| value.checked_add(gob_index))
                    .and_then(|value| value.checked_mul(GOB_Y_TEXEL_COUNT))
                    .ok_or(Error::Overflow("Switch GOB y coordinate"))?;
                for value in 0..(GOB_X_TEXEL_COUNT * GOB_Y_TEXEL_COUNT) {
                    let gob_x = ((value >> 3) & 0b10) | ((value >> 1) & 0b1);
                    let gob_y = ((value >> 1) & 0b110) | (value & 0b1);
                    let linear_unit = base_y
                        .checked_add(gob_y)
                        .and_then(|y| y.checked_mul(block_count_x))
                        .and_then(|row| base_x.checked_add(gob_x).and_then(|x| row.checked_add(x)))
                        .ok_or(Error::Overflow("Switch linear texel offset"))?;
                    let linear_offset = linear_unit
                        .checked_mul(TEXEL_BYTE_SIZE)
                        .ok_or(Error::Overflow("Switch linear byte offset"))?;
                    let sequential_offset = sequential_unit
                        .checked_mul(TEXEL_BYTE_SIZE)
                        .ok_or(Error::Overflow("Switch swizzled byte offset"))?;
                    let (source_offset, destination_offset) = if swizzle {
                        (linear_offset, sequential_offset)
                    } else {
                        (sequential_offset, linear_offset)
                    };
                    let source = data
                        .get(source_offset..source_offset + TEXEL_BYTE_SIZE)
                        .ok_or_else(|| Error::parse("invalid Switch source texel range"))?;
                    let destination = output
                        .get_mut(destination_offset..destination_offset + TEXEL_BYTE_SIZE)
                        .ok_or_else(|| Error::parse("invalid Switch destination texel range"))?;
                    destination.copy_from_slice(source);
                    sequential_unit = sequential_unit
                        .checked_add(1)
                        .ok_or(Error::Overflow("Switch texel count"))?;
                }
            }
        }
    }
    if sequential_unit
        .checked_mul(TEXEL_BYTE_SIZE)
        .ok_or(Error::Overflow("Switch transformed size"))?
        != expected
    {
        return Err(Error::parse(
            "Switch transform did not cover the full texture",
        ));
    }
    Ok(output)
}

mod decoding;

mod encoding;

mod layout;
