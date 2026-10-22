//! Uncompressed channel decoding and numeric pixel conversions.

use super::*;

pub(super) fn decode_raw(
    data: &[u8],
    width: u32,
    height: u32,
    texture_format: TextureFormat,
) -> Result<RgbaImage> {
    let bytes_per_pixel = raw_bytes_per_pixel(texture_format)
        .ok_or_else(|| Error::unsupported(format!("raw texture format {texture_format}")))?;
    let pixel_count = pixel_count(width, height)?;
    let expected = pixel_count
        .checked_mul(bytes_per_pixel)
        .ok_or(Error::Overflow("raw texture size"))?;
    require_data_len(data, expected, "raw texture")?;

    let mut rgba = allocate_bytes(
        pixel_count
            .checked_mul(4)
            .ok_or(Error::Overflow("decoded texture size"))?,
        "decoded texture",
    )?;
    let source = data
        .get(..expected)
        .ok_or_else(|| Error::parse("invalid raw texture range"))?;
    match texture_format {
        TextureFormat::ALPHA8 => {
            decode_raw_pixels::<1>(source, &mut rgba, |pixel| [0, 0, 0, pixel[0]])
        }
        TextureFormat::ARGB4444 => decode_raw_pixels::<2>(source, &mut rgba, |pixel| {
            let value = raw_u16(pixel, 0);
            [
                expand_four((value >> 8) as u8),
                expand_four((value >> 4) as u8),
                expand_four(value as u8),
                expand_four((value >> 12) as u8),
            ]
        }),
        TextureFormat::RGB24 => decode_raw_pixels::<3>(source, &mut rgba, |pixel| {
            [pixel[0], pixel[1], pixel[2], 255]
        }),
        TextureFormat::RGBA32 => rgba.copy_from_slice(source),
        TextureFormat::ARGB32 => decode_raw_pixels::<4>(source, &mut rgba, |pixel| {
            [pixel[1], pixel[2], pixel[3], pixel[0]]
        }),
        TextureFormat::ARGB_FLOAT => decode_raw_pixels::<16>(source, &mut rgba, |pixel| {
            [
                unit_f32_to_u8(raw_f32(pixel, 8)),
                unit_f32_to_u8(raw_f32(pixel, 4)),
                unit_f32_to_u8(raw_f32(pixel, 0)),
                unit_f32_to_u8(raw_f32(pixel, 12)),
            ]
        }),
        TextureFormat::RGB565 => decode_raw_pixels::<2>(source, &mut rgba, |pixel| {
            let value = raw_u16(pixel, 0);
            [
                expand_five((value >> 11) as u8),
                expand_six((value >> 5) as u8),
                expand_five(value as u8),
                255,
            ]
        }),
        TextureFormat::BGR24 => decode_raw_pixels::<3>(source, &mut rgba, |pixel| {
            [pixel[2], pixel[1], pixel[0], 255]
        }),
        TextureFormat::R16 => decode_raw_pixels::<2>(source, &mut rgba, |pixel| {
            [u16_to_u8(raw_u16(pixel, 0)), 0, 0, 255]
        }),
        TextureFormat::RGBA4444 => decode_raw_pixels::<2>(source, &mut rgba, |pixel| {
            let value = raw_u16(pixel, 0);
            [
                expand_four((value >> 12) as u8),
                expand_four((value >> 8) as u8),
                expand_four((value >> 4) as u8),
                expand_four(value as u8),
            ]
        }),
        TextureFormat::BGRA32 => decode_raw_pixels::<4>(source, &mut rgba, |pixel| {
            [pixel[2], pixel[1], pixel[0], pixel[3]]
        }),
        TextureFormat::R_HALF => decode_raw_pixels::<2>(source, &mut rgba, |pixel| {
            [unit_f32_to_u8(raw_f16(pixel, 0)), 0, 0, 255]
        }),
        TextureFormat::RG_HALF => decode_raw_pixels::<4>(source, &mut rgba, |pixel| {
            [
                unit_f32_to_u8(raw_f16(pixel, 0)),
                unit_f32_to_u8(raw_f16(pixel, 2)),
                0,
                255,
            ]
        }),
        TextureFormat::RGBA_HALF => decode_raw_pixels::<8>(source, &mut rgba, |pixel| {
            [
                unit_f32_to_u8(raw_f16(pixel, 0)),
                unit_f32_to_u8(raw_f16(pixel, 2)),
                unit_f32_to_u8(raw_f16(pixel, 4)),
                unit_f32_to_u8(raw_f16(pixel, 6)),
            ]
        }),
        TextureFormat::R_FLOAT => decode_raw_pixels::<4>(source, &mut rgba, |pixel| {
            [unit_f32_to_u8(raw_f32(pixel, 0)), 0, 0, 255]
        }),
        TextureFormat::RG_FLOAT => decode_raw_pixels::<8>(source, &mut rgba, |pixel| {
            [
                unit_f32_to_u8(raw_f32(pixel, 0)),
                unit_f32_to_u8(raw_f32(pixel, 4)),
                0,
                255,
            ]
        }),
        TextureFormat::RGBA_FLOAT => decode_raw_pixels::<16>(source, &mut rgba, |pixel| {
            [
                unit_f32_to_u8(raw_f32(pixel, 0)),
                unit_f32_to_u8(raw_f32(pixel, 4)),
                unit_f32_to_u8(raw_f32(pixel, 8)),
                unit_f32_to_u8(raw_f32(pixel, 12)),
            ]
        }),
        TextureFormat::RGB_FLOAT => decode_raw_pixels::<12>(source, &mut rgba, |pixel| {
            [
                unit_f32_to_u8(raw_f32(pixel, 0)),
                unit_f32_to_u8(raw_f32(pixel, 4)),
                unit_f32_to_u8(raw_f32(pixel, 8)),
                255,
            ]
        }),
        TextureFormat::RGB9E5_FLOAT => {
            decode_raw_pixels::<4>(source, &mut rgba, |pixel| decode_rgb9e5(raw_u32(pixel, 0)))
        }
        TextureFormat::RG16 => {
            decode_raw_pixels::<2>(source, &mut rgba, |pixel| [pixel[0], pixel[1], 0, 255])
        }
        TextureFormat::R8 => {
            decode_raw_pixels::<1>(source, &mut rgba, |pixel| [pixel[0], 0, 0, 255])
        }
        TextureFormat::RG32 => decode_raw_pixels::<4>(source, &mut rgba, |pixel| {
            [
                u16_to_u8(raw_u16(pixel, 0)),
                u16_to_u8(raw_u16(pixel, 2)),
                0,
                255,
            ]
        }),
        TextureFormat::RGB48 => decode_raw_pixels::<6>(source, &mut rgba, |pixel| {
            [
                u16_to_u8(raw_u16(pixel, 0)),
                u16_to_u8(raw_u16(pixel, 2)),
                u16_to_u8(raw_u16(pixel, 4)),
                255,
            ]
        }),
        TextureFormat::RGBA64 => decode_raw_pixels::<8>(source, &mut rgba, |pixel| {
            [
                u16_to_u8(raw_u16(pixel, 0)),
                u16_to_u8(raw_u16(pixel, 2)),
                u16_to_u8(raw_u16(pixel, 4)),
                u16_to_u8(raw_u16(pixel, 6)),
            ]
        }),
        TextureFormat::R8_SIGNED => decode_raw_pixels::<1>(source, &mut rgba, |pixel| {
            [signed_i8_to_u8(pixel[0] as i8), 0, 0, 255]
        }),
        TextureFormat::RG16_SIGNED => decode_raw_pixels::<2>(source, &mut rgba, |pixel| {
            [
                signed_i8_to_u8(pixel[0] as i8),
                signed_i8_to_u8(pixel[1] as i8),
                0,
                255,
            ]
        }),
        TextureFormat::RGB24_SIGNED => decode_raw_pixels::<3>(source, &mut rgba, |pixel| {
            [
                signed_i8_to_u8(pixel[0] as i8),
                signed_i8_to_u8(pixel[1] as i8),
                signed_i8_to_u8(pixel[2] as i8),
                255,
            ]
        }),
        TextureFormat::RGBA32_SIGNED => decode_raw_pixels::<4>(source, &mut rgba, |pixel| {
            [
                signed_i8_to_u8(pixel[0] as i8),
                signed_i8_to_u8(pixel[1] as i8),
                signed_i8_to_u8(pixel[2] as i8),
                signed_i8_to_u8(pixel[3] as i8),
            ]
        }),
        TextureFormat::R16_SIGNED => decode_raw_pixels::<2>(source, &mut rgba, |pixel| {
            [signed_i16_to_u8(raw_i16(pixel, 0)), 0, 0, 255]
        }),
        TextureFormat::RG32_SIGNED => decode_raw_pixels::<4>(source, &mut rgba, |pixel| {
            [
                signed_i16_to_u8(raw_i16(pixel, 0)),
                signed_i16_to_u8(raw_i16(pixel, 2)),
                0,
                255,
            ]
        }),
        TextureFormat::RGB48_SIGNED => decode_raw_pixels::<6>(source, &mut rgba, |pixel| {
            [
                signed_i16_to_u8(raw_i16(pixel, 0)),
                signed_i16_to_u8(raw_i16(pixel, 2)),
                signed_i16_to_u8(raw_i16(pixel, 4)),
                255,
            ]
        }),
        TextureFormat::RGBA64_SIGNED => decode_raw_pixels::<8>(source, &mut rgba, |pixel| {
            [
                signed_i16_to_u8(raw_i16(pixel, 0)),
                signed_i16_to_u8(raw_i16(pixel, 2)),
                signed_i16_to_u8(raw_i16(pixel, 4)),
                signed_i16_to_u8(raw_i16(pixel, 6)),
            ]
        }),
        _ => {
            return Err(Error::unsupported(format!(
                "raw texture format {texture_format}"
            )));
        }
    }
    image_from_rgba(width, height, rgba)
}

#[inline]
fn decode_raw_pixels<const N: usize>(
    source: &[u8],
    rgba: &mut [u8],
    mut decode: impl FnMut(&[u8; N]) -> [u8; 4],
) {
    let (source_pixels, source_remainder) = source.as_chunks::<N>();
    let (output_pixels, output_remainder) = rgba.as_chunks_mut::<4>();
    debug_assert!(source_remainder.is_empty());
    debug_assert!(output_remainder.is_empty());
    debug_assert_eq!(source_pixels.len(), output_pixels.len());
    for (source_pixel, output_pixel) in source_pixels.iter().zip(output_pixels) {
        *output_pixel = decode(source_pixel);
    }
}

#[inline(always)]
fn raw_u16<const N: usize>(source: &[u8; N], offset: usize) -> u16 {
    u16::from_le_bytes([source[offset], source[offset + 1]])
}

#[inline(always)]
fn raw_i16<const N: usize>(source: &[u8; N], offset: usize) -> i16 {
    raw_u16(source, offset) as i16
}

#[inline(always)]
fn raw_u32<const N: usize>(source: &[u8; N], offset: usize) -> u32 {
    u32::from_le_bytes([
        source[offset],
        source[offset + 1],
        source[offset + 2],
        source[offset + 3],
    ])
}

#[inline(always)]
fn raw_f32<const N: usize>(source: &[u8; N], offset: usize) -> f32 {
    f32::from_bits(raw_u32(source, offset))
}

#[inline(always)]
fn raw_f16<const N: usize>(source: &[u8; N], offset: usize) -> f32 {
    f16::from_bits(raw_u16(source, offset)).to_f32()
}
pub(super) fn append_u16(output: &mut Vec<u8>, value: u16) {
    output.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn append_i16(output: &mut Vec<u8>, value: i16) {
    output.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn append_f16(output: &mut Vec<u8>, value: f32) {
    output.extend_from_slice(&f16::from_f32(value).to_bits().to_le_bytes());
}

pub(super) fn append_f32(output: &mut Vec<u8>, value: f32) {
    output.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn expand_four(value: u8) -> u8 {
    let value = value & 0x0f;
    (value << 4) | value
}

pub(super) fn expand_five(value: u8) -> u8 {
    let value = value & 0x1f;
    (value << 3) | (value >> 2)
}

pub(super) fn expand_six(value: u8) -> u8 {
    let value = value & 0x3f;
    (value << 2) | (value >> 4)
}

pub(super) fn u16_to_u8(value: u16) -> u8 {
    ((u32::from(value) + 128) / 257) as u8
}

pub(super) fn unit_f32_to_u8(value: f32) -> u8 {
    if value.is_nan() {
        return 0;
    }
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

pub(super) fn unit_u8_to_f32(value: u8) -> f32 {
    f32::from(value) / 255.0
}

pub(super) fn signed_i8_to_u8(value: i8) -> u8 {
    (i16::from(value) + 128) as u8
}

pub(super) fn signed_i16_to_u8(value: i16) -> u8 {
    let normalized = i32::from(value) + 32_768;
    ((normalized * 255 + 32_767) / 65_535) as u8
}

pub(super) fn display_u8_to_i8(value: u8) -> i8 {
    (i16::from(value) - 128) as i8
}

pub(super) fn display_u8_to_i16(value: u8) -> i16 {
    (i32::from(value) * 257 - 32_768) as i16
}

pub(super) fn decode_rgb9e5(value: u32) -> [u8; 4] {
    let exponent = ((value >> 27) & 0x1f) as i32;
    let scale = 2.0_f32.powi(exponent - 24);
    let red = unit_f32_to_u8((value & 0x1ff) as f32 * scale);
    let green = unit_f32_to_u8(((value >> 9) & 0x1ff) as f32 * scale);
    let blue = unit_f32_to_u8(((value >> 18) & 0x1ff) as f32 * scale);
    [red, green, blue, 255]
}
