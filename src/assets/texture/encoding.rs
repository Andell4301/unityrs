//! Raw and backend-assisted texture encoding with image preparation.

use super::*;

/// Encodes an RGBA8 image to an exact uncompressed Unity texture format.
pub fn encode_raw_image(
    image: &RgbaImage,
    texture_format: TextureFormat,
    flip: bool,
) -> Result<Vec<u8>> {
    encode_raw_image_with_limits(image, texture_format, flip, Limits::default())
}

/// Encodes an RGBA8 image to an exact uncompressed format with allocation limits.
pub fn encode_raw_image_with_limits(
    image: &RgbaImage,
    texture_format: TextureFormat,
    flip: bool,
    limits: Limits,
) -> Result<Vec<u8>> {
    validate_nonempty_image(image)?;
    validate_image_allocation(image.width(), image.height(), limits)?;
    encode_raw_pixels_with_flip(image, texture_format, flip)
}

/// Converts an image to Texture2D data, returning the encoded bytes and
/// the `TextureFormat` to record in the Texture2D.
///
/// That format is frequently not the requested one. A compressed target the
/// built-in encoders cover is kept as-is, but `DXT1_CRUNCHED` encodes as
/// `DXT1`, `DXT5_CRUNCHED` as `DXT5`, `ETC2_RGBA1` and `ETC2_RGBA8_CRUNCHED` as
/// `ETC2_RGBA8`, and each `ASTC_HDR_*` as the matching `ASTC_RGBA_*`; anything
/// uncovered falls back to `uncompressed_edit_format`. Note `ETC_RGB4_CRUNCHED`
/// is returned unchanged. On Switch the bytes are swizzled and an uncompressed
/// target may be stored in a wider layout than the reported format names.
pub fn image_to_texture2d(
    image: &RgbaImage,
    target_texture_format: TextureFormat,
    platform: BuildTarget,
    platform_blob: Option<&[u8]>,
    flip: bool,
) -> Result<(Vec<u8>, TextureFormat)> {
    image_to_texture2d_with_limits(
        image,
        target_texture_format,
        platform,
        platform_blob,
        flip,
        Limits::default(),
    )
}

/// Converts an image to Texture2D data with allocation limits, returning the encoded bytes and
/// the `TextureFormat` to record in the Texture2D.
///
/// That format is frequently not the requested one. A compressed target the
/// built-in encoders cover is kept as-is, but `DXT1_CRUNCHED` encodes as
/// `DXT1`, `DXT5_CRUNCHED` as `DXT5`, `ETC2_RGBA1` and `ETC2_RGBA8_CRUNCHED` as
/// `ETC2_RGBA8`, and each `ASTC_HDR_*` as the matching `ASTC_RGBA_*`; anything
/// uncovered falls back to `uncompressed_edit_format`. Note `ETC_RGB4_CRUNCHED`
/// is returned unchanged. On Switch the bytes are swizzled and an uncompressed
/// target may be stored in a wider layout than the reported format names.
pub fn image_to_texture2d_with_limits(
    image: &RgbaImage,
    target_texture_format: TextureFormat,
    platform: BuildTarget,
    platform_blob: Option<&[u8]>,
    flip: bool,
    limits: Limits,
) -> Result<(Vec<u8>, TextureFormat)> {
    image_to_texture2d_with_limits_and_encoder(
        image,
        target_texture_format,
        platform,
        platform_blob,
        flip,
        limits,
        None,
    )
}

/// Converts an image and uses a caller-supplied encoder instead of the built-in
/// compressed texture backend.
pub fn image_to_texture2d_with_encoder(
    image: &RgbaImage,
    target_texture_format: TextureFormat,
    platform: BuildTarget,
    platform_blob: Option<&[u8]>,
    flip: bool,
    encoder: &dyn TextureEncoder,
) -> Result<(Vec<u8>, TextureFormat)> {
    image_to_texture2d_with_limits_and_encoder(
        image,
        target_texture_format,
        platform,
        platform_blob,
        flip,
        Limits::default(),
        Some(encoder),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn image_to_texture2d_with_limits_and_encoder(
    image: &RgbaImage,
    target_texture_format: TextureFormat,
    platform: BuildTarget,
    platform_blob: Option<&[u8]>,
    flip: bool,
    limits: Limits,
    encoder: Option<&dyn TextureEncoder>,
) -> Result<(Vec<u8>, TextureFormat)> {
    validate_nonempty_image(image)?;
    validate_image_allocation(image.width(), image.height(), limits)?;

    if target_texture_format.name().is_none() {
        return Err(Error::unsupported(format!(
            "encoder for texture format {target_texture_format}"
        )));
    }

    if let Some(output_format) = compressed_edit_format(target_texture_format) {
        let built_in_encoder = BuiltinTextureEncoder;
        let encoder = encoder.unwrap_or(&built_in_encoder);
        let mut encoded_width = image.width();
        let mut encoded_height = image.height();
        let switch_info = if TextureSwizzler::is_switch_swizzled(platform, platform_blob)? {
            let blob = platform_blob.ok_or_else(|| Error::parse("missing Switch platform blob"))?;
            let gobs_per_block = TextureSwizzler::get_switch_gobs_per_block(blob)?;
            let (block_width, block_height) = TextureSwizzler::block_size(output_format)?;
            (encoded_width, encoded_height) = TextureSwizzler::get_padded_texture_size(
                encoded_width,
                encoded_height,
                block_width,
                block_height,
                gobs_per_block,
            )?;
            Some((block_width, block_height, gobs_per_block))
        } else {
            None
        };
        (encoded_width, encoded_height) =
            get_compressed_image_size(encoded_width, encoded_height, output_format)?;
        validate_image_allocation(encoded_width, encoded_height, limits)?;
        let working = prepare_image_for_encoding(image, encoded_width, encoded_height, flip)?;
        let mut data = catch_unwind(AssertUnwindSafe(|| {
            encoder.encode(working.as_ref(), output_format, limits)
        }))
        .map_err(|_| Error::stream("texture encoder panicked"))??;
        if data.len() > limits.max_decompressed_size {
            return Err(Error::limit(
                "encoded texture size",
                data.len(),
                limits.max_decompressed_size,
            ));
        }
        if data.is_empty() {
            return Err(Error::parse("compressed texture encoder returned no data"));
        }
        if let Some(expected) =
            expected_level_data_size(encoded_width, encoded_height, output_format)?
            && data.len() != expected
        {
            return Err(Error::parse(format!(
                "compressed texture encoder returned {} bytes, expected {expected}",
                data.len()
            )));
        }
        if let Some((block_width, block_height, gobs_per_block)) = switch_info {
            data = TextureSwizzler::swizzle(
                &data,
                encoded_width,
                encoded_height,
                block_width,
                block_height,
                gobs_per_block,
            )?;
        }
        return Ok((data, output_format));
    }

    let output_format = uncompressed_edit_format(target_texture_format);

    if TextureSwizzler::is_switch_swizzled(platform, platform_blob)? {
        let storage_format = switch_storage_format(output_format);
        let blob = platform_blob.ok_or_else(|| Error::parse("missing Switch platform blob"))?;
        let gobs_per_block = TextureSwizzler::get_switch_gobs_per_block(blob)?;
        let (block_width, block_height) = TextureSwizzler::block_size(storage_format)?;
        let (padded_width, padded_height) = TextureSwizzler::get_padded_texture_size(
            image.width(),
            image.height(),
            block_width,
            block_height,
            gobs_per_block,
        )?;
        validate_image_allocation(padded_width, padded_height, limits)?;
        let working = prepare_image_for_encoding(image, padded_width, padded_height, flip)?;
        let linear = encode_raw_pixels(working.as_ref(), storage_format)?;
        let swizzled = TextureSwizzler::swizzle(
            &linear,
            padded_width,
            padded_height,
            block_width,
            block_height,
            gobs_per_block,
        )?;
        Ok((swizzled, output_format))
    } else {
        Ok((
            encode_raw_pixels_with_flip(image, output_format, flip)?,
            output_format,
        ))
    }
}
fn encode_raw_pixels(image: &RgbaImage, texture_format: TextureFormat) -> Result<Vec<u8>> {
    encode_raw_pixels_with_flip(image, texture_format, false)
}

fn encode_raw_pixels_with_flip(
    image: &RgbaImage,
    texture_format: TextureFormat,
    flip: bool,
) -> Result<Vec<u8>> {
    let bytes_per_pixel = raw_bytes_per_pixel(texture_format).ok_or_else(|| {
        Error::unsupported(format!("raw encoder for texture format {texture_format}"))
    })?;
    if texture_format == TextureFormat::RGB9E5_FLOAT {
        return Err(Error::unsupported("RGB9e5Float encoder"));
    }
    let pixel_count = pixel_count(image.width(), image.height())?;
    let output_len = pixel_count
        .checked_mul(bytes_per_pixel)
        .ok_or(Error::Overflow("encoded texture size"))?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(output_len)
        .map_err(|_| Error::Allocation {
            kind: "encoded texture",
            requested: output_len,
        })?;
    let source_row_bytes = usize::try_from(image.width())
        .map_err(|_| Error::Overflow("texture row width"))?
        .checked_mul(4)
        .ok_or(Error::Overflow("texture row size"))?;
    macro_rules! encode_pixels {
        ($encoder:expr) => {
            encode_raw_pixels_into(image, source_row_bytes, flip, &mut output, $encoder)
        };
    }
    match texture_format {
        TextureFormat::ALPHA8 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.push(pixel[3]);
        }),
        TextureFormat::ARGB4444 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            let value = ((u16::from(pixel[3]) >> 4) << 12)
                | ((u16::from(pixel[0]) >> 4) << 8)
                | ((u16::from(pixel[1]) >> 4) << 4)
                | (u16::from(pixel[2]) >> 4);
            output.extend_from_slice(&value.to_le_bytes());
        }),
        TextureFormat::RGB24 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.extend_from_slice(&pixel[..3]);
        }),
        TextureFormat::RGBA32 => {
            if flip && source_row_bytes != 0 {
                for row in image.as_raw().rchunks_exact(source_row_bytes) {
                    output.extend_from_slice(row);
                }
            } else {
                output.extend_from_slice(image.as_raw());
            }
        }
        TextureFormat::ARGB32 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.extend_from_slice(&[pixel[3], pixel[0], pixel[1], pixel[2]]);
        }),
        TextureFormat::ARGB_FLOAT => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_f32(output, unit_u8_to_f32(pixel[2]));
            append_f32(output, unit_u8_to_f32(pixel[1]));
            append_f32(output, unit_u8_to_f32(pixel[0]));
            append_f32(output, unit_u8_to_f32(pixel[3]));
        }),
        TextureFormat::RGB565 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            let value = ((u16::from(pixel[0]) >> 3) << 11)
                | ((u16::from(pixel[1]) >> 2) << 5)
                | (u16::from(pixel[2]) >> 3);
            output.extend_from_slice(&value.to_le_bytes());
        }),
        TextureFormat::BGR24 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }),
        TextureFormat::R16 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_u16(output, u16::from(pixel[0]) * 257);
        }),
        TextureFormat::RGBA4444 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            let value = ((u16::from(pixel[0]) >> 4) << 12)
                | ((u16::from(pixel[1]) >> 4) << 8)
                | ((u16::from(pixel[2]) >> 4) << 4)
                | (u16::from(pixel[3]) >> 4);
            output.extend_from_slice(&value.to_le_bytes());
        }),
        TextureFormat::BGRA32 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }),
        TextureFormat::R_HALF => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_f16(output, unit_u8_to_f32(pixel[0]));
        }),
        TextureFormat::RG_HALF => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_f16(output, unit_u8_to_f32(pixel[0]));
            append_f16(output, unit_u8_to_f32(pixel[1]));
        }),
        TextureFormat::RGBA_HALF => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_f16(output, unit_u8_to_f32(pixel[0]));
            append_f16(output, unit_u8_to_f32(pixel[1]));
            append_f16(output, unit_u8_to_f32(pixel[2]));
            append_f16(output, unit_u8_to_f32(pixel[3]));
        }),
        TextureFormat::R_FLOAT => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_f32(output, unit_u8_to_f32(pixel[0]));
        }),
        TextureFormat::RG_FLOAT => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_f32(output, unit_u8_to_f32(pixel[0]));
            append_f32(output, unit_u8_to_f32(pixel[1]));
        }),
        TextureFormat::RGB_FLOAT => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_f32(output, unit_u8_to_f32(pixel[0]));
            append_f32(output, unit_u8_to_f32(pixel[1]));
            append_f32(output, unit_u8_to_f32(pixel[2]));
        }),
        TextureFormat::RGBA_FLOAT => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_f32(output, unit_u8_to_f32(pixel[0]));
            append_f32(output, unit_u8_to_f32(pixel[1]));
            append_f32(output, unit_u8_to_f32(pixel[2]));
            append_f32(output, unit_u8_to_f32(pixel[3]));
        }),
        TextureFormat::RG16 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.extend_from_slice(&pixel[..2]);
        }),
        TextureFormat::R8 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.push(pixel[0]);
        }),
        TextureFormat::RG32 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_u16(output, u16::from(pixel[0]) * 257);
            append_u16(output, u16::from(pixel[1]) * 257);
        }),
        TextureFormat::RGB48 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_u16(output, u16::from(pixel[0]) * 257);
            append_u16(output, u16::from(pixel[1]) * 257);
            append_u16(output, u16::from(pixel[2]) * 257);
        }),
        TextureFormat::RGBA64 => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_u16(output, u16::from(pixel[0]) * 257);
            append_u16(output, u16::from(pixel[1]) * 257);
            append_u16(output, u16::from(pixel[2]) * 257);
            append_u16(output, u16::from(pixel[3]) * 257);
        }),
        TextureFormat::R8_SIGNED => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.push(display_u8_to_i8(pixel[0]) as u8);
        }),
        TextureFormat::RG16_SIGNED => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.extend_from_slice(&[
                display_u8_to_i8(pixel[0]) as u8,
                display_u8_to_i8(pixel[1]) as u8,
            ]);
        }),
        TextureFormat::RGB24_SIGNED => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.extend_from_slice(&[
                display_u8_to_i8(pixel[0]) as u8,
                display_u8_to_i8(pixel[1]) as u8,
                display_u8_to_i8(pixel[2]) as u8,
            ]);
        }),
        TextureFormat::RGBA32_SIGNED => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            output.extend_from_slice(&[
                display_u8_to_i8(pixel[0]) as u8,
                display_u8_to_i8(pixel[1]) as u8,
                display_u8_to_i8(pixel[2]) as u8,
                display_u8_to_i8(pixel[3]) as u8,
            ]);
        }),
        TextureFormat::R16_SIGNED => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_i16(output, display_u8_to_i16(pixel[0]));
        }),
        TextureFormat::RG32_SIGNED => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_i16(output, display_u8_to_i16(pixel[0]));
            append_i16(output, display_u8_to_i16(pixel[1]));
        }),
        TextureFormat::RGB48_SIGNED => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_i16(output, display_u8_to_i16(pixel[0]));
            append_i16(output, display_u8_to_i16(pixel[1]));
            append_i16(output, display_u8_to_i16(pixel[2]));
        }),
        TextureFormat::RGBA64_SIGNED => encode_pixels!(|pixel, output: &mut Vec<u8>| {
            append_i16(output, display_u8_to_i16(pixel[0]));
            append_i16(output, display_u8_to_i16(pixel[1]));
            append_i16(output, display_u8_to_i16(pixel[2]));
            append_i16(output, display_u8_to_i16(pixel[3]));
        }),
        _ => {
            return Err(Error::unsupported(format!(
                "raw encoder for texture format {texture_format}"
            )));
        }
    }
    if output.len() != output_len {
        return Err(Error::parse(format!(
            "raw encoder produced {} bytes, expected {output_len}",
            output.len()
        )));
    }
    Ok(output)
}

#[inline]
fn encode_raw_pixels_into(
    image: &RgbaImage,
    source_row_bytes: usize,
    flip: bool,
    output: &mut Vec<u8>,
    mut encode: impl FnMut(&[u8; 4], &mut Vec<u8>),
) {
    let mut encode_row = |row: &[u8]| {
        let (pixels, remainder) = row.as_chunks::<4>();
        debug_assert!(remainder.is_empty());
        for pixel in pixels {
            encode(pixel, output);
        }
    };
    if flip && source_row_bytes != 0 {
        for row in image.as_raw().rchunks_exact(source_row_bytes) {
            encode_row(row);
        }
    } else {
        encode_row(image.as_raw());
    }
}
fn prepare_image_for_encoding<'a>(
    image: &'a RgbaImage,
    width: u32,
    height: u32,
    flip_vertical: bool,
) -> Result<Cow<'a, RgbaImage>> {
    if width != image.width() || height != image.height() || flip_vertical {
        return pad_image_edges(image, width, height, flip_vertical).map(Cow::Owned);
    }
    Ok(Cow::Borrowed(image))
}

fn pad_image_edges(
    image: &RgbaImage,
    width: u32,
    height: u32,
    flip_vertical: bool,
) -> Result<RgbaImage> {
    validate_nonempty_image(image)?;
    if width < image.width() || height < image.height() {
        return Err(Error::parse(format!(
            "padded dimensions {width}x{height} are smaller than {}x{}",
            image.width(),
            image.height()
        )));
    }
    if width == image.width() && height == image.height() && !flip_vertical {
        return Ok(image.clone());
    }
    let output_len = pixel_count(width, height)?
        .checked_mul(4)
        .ok_or(Error::Overflow("padded image size"))?;
    let mut output = allocate_bytes(output_len, "padded image")?;
    let source_width =
        usize::try_from(image.width()).map_err(|_| Error::Overflow("image width"))?;
    let source_height =
        usize::try_from(image.height()).map_err(|_| Error::Overflow("image height"))?;
    let output_width = usize::try_from(width).map_err(|_| Error::Overflow("padded image width"))?;
    let output_height =
        usize::try_from(height).map_err(|_| Error::Overflow("padded image height"))?;
    let source = image.as_raw();
    let source_row_bytes = source_width
        .checked_mul(4)
        .ok_or(Error::Overflow("padded image source row size"))?;
    let output_row_bytes = output_width
        .checked_mul(4)
        .ok_or(Error::Overflow("padded image row size"))?;
    for y in 0..output_height {
        let source_y = y.min(source_height - 1);
        let source_y = if flip_vertical {
            source_height
                .checked_sub(source_y)
                .and_then(|row| row.checked_sub(1))
                .ok_or(Error::Overflow("padded image flipped row"))?
        } else {
            source_y
        };
        let source_start = source_y
            .checked_mul(source_row_bytes)
            .ok_or(Error::Overflow("padded image source offset"))?;
        let source_end = source_start
            .checked_add(source_row_bytes)
            .ok_or(Error::Overflow("padded image source range"))?;
        let source_row = source
            .get(source_start..source_end)
            .ok_or_else(|| Error::parse("invalid padding source row"))?;
        let output_start = y
            .checked_mul(output_row_bytes)
            .ok_or(Error::Overflow("padded image destination offset"))?;
        let output_end = output_start
            .checked_add(output_row_bytes)
            .ok_or(Error::Overflow("padded image destination range"))?;
        let output_row = output
            .get_mut(output_start..output_end)
            .ok_or_else(|| Error::parse("invalid padding destination row"))?;
        if source_row_bytes > output_row.len() {
            return Err(Error::parse("invalid padding row width"));
        }
        let (copied, padding) = output_row.split_at_mut(source_row_bytes);
        copied.copy_from_slice(source_row);
        let last_pixel_start = source_row_bytes
            .checked_sub(4)
            .ok_or(Error::Overflow("padded image source pixel"))?;
        let last_pixel = source_row
            .get(last_pixel_start..source_row_bytes)
            .ok_or_else(|| Error::parse("invalid padding edge pixel"))?;
        for pixel in padding.chunks_exact_mut(4) {
            pixel.copy_from_slice(last_pixel);
        }
    }
    image_from_rgba(width, height, output)
}
