//! Texture2D decoding, raw encoding, and Nintendo Switch block-linear layout.

use crate::enums::{BuildTarget, TextureFormat};
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use half::f16;
use image::RgbaImage;
use std::borrow::Cow;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub use crate::texture_encoder::BuiltinTextureEncoder;

const GOB_X_TEXEL_COUNT: usize = 4;
const GOB_Y_TEXEL_COUNT: usize = 8;
const TEXEL_BYTE_SIZE: usize = 16;
const MAX_SWITCH_GOBS_PER_BLOCK: usize = 32;

/// The version components used to select Unity's Crunch implementation.
pub type TextureVersion = (u32, u32, u32, u32);

/// Backend for writing DXT/BC, ETC, or ASTC textures.
///
/// Input is RGBA8 in Unity orientation with block padding already applied.
pub trait TextureEncoder: Send + Sync {
    fn encode(
        &self,
        image: &RgbaImage,
        target_texture_format: TextureFormat,
        limits: Limits,
    ) -> Result<Vec<u8>>;
}

/// Nintendo Switch block-linear texture transforms.
#[derive(Debug, Clone, Copy, Default)]
pub struct TextureSwizzler;

impl TextureSwizzler {
    /// Returns whether a Switch platform blob requests block-linear storage.
    pub fn is_switch_swizzled(platform: BuildTarget, platform_blob: Option<&[u8]>) -> Result<bool> {
        if platform != BuildTarget::SWITCH {
            return Ok(false);
        }
        let Some(blob) = platform_blob else {
            return Ok(false);
        };
        if blob.len() < 12 {
            return Ok(false);
        }
        Ok(Self::get_switch_gobs_per_block(blob)? > 1)
    }

    /// Reads the block-height exponent stored at bytes 8..12 of a platform blob.
    pub fn get_switch_gobs_per_block(platform_blob: &[u8]) -> Result<usize> {
        let exponent_bytes = platform_blob.get(8..12).ok_or_else(|| {
            Error::parse(format!(
                "Switch platform blob is {} bytes; at least 12 are required",
                platform_blob.len()
            ))
        })?;
        let exponent = u32::from_le_bytes(
            exponent_bytes
                .try_into()
                .map_err(|_| Error::parse("invalid Switch GOB exponent"))?,
        );
        let gobs = 1usize
            .checked_shl(exponent)
            .ok_or(Error::Overflow("Switch GOB count"))?;
        if gobs > MAX_SWITCH_GOBS_PER_BLOCK {
            return Err(Error::parse(format!(
                "Switch GOB count {gobs} exceeds the supported maximum {MAX_SWITCH_GOBS_PER_BLOCK}"
            )));
        }
        Ok(gobs)
    }

    /// Returns the texel rectangle represented by one 16-byte swizzle unit.
    pub fn block_size(texture_format: TextureFormat) -> Result<(usize, usize)> {
        let size = match texture_format {
            TextureFormat::ALPHA8 | TextureFormat::R8 | TextureFormat::R8_SIGNED => (16, 1),

            TextureFormat::ARGB4444
            | TextureFormat::RGB565
            | TextureFormat::R16
            | TextureFormat::RGBA4444
            | TextureFormat::R_HALF
            | TextureFormat::RG16
            | TextureFormat::RG16_SIGNED
            | TextureFormat::R16_SIGNED => (8, 1),

            TextureFormat::RGBA32
            | TextureFormat::ARGB32
            | TextureFormat::BGRA32
            | TextureFormat::RG_HALF
            | TextureFormat::R_FLOAT
            | TextureFormat::RGB9E5_FLOAT
            | TextureFormat::RG32
            | TextureFormat::RGBA32_SIGNED
            | TextureFormat::RG32_SIGNED => (4, 1),

            TextureFormat::RGBA_HALF
            | TextureFormat::RG_FLOAT
            | TextureFormat::RGBA64
            | TextureFormat::RGBA64_SIGNED => (2, 1),

            TextureFormat::ARGB_FLOAT | TextureFormat::RGBA_FLOAT => (1, 1),

            TextureFormat::DXT1
            | TextureFormat::DXT1_CRUNCHED
            | TextureFormat::BC4
            | TextureFormat::ETC_RGB4
            | TextureFormat::ETC_RGB4_3_DS
            | TextureFormat::ETC_RGBA8_3_DS
            | TextureFormat::ETC_RGB4_CRUNCHED
            | TextureFormat::EAC_R
            | TextureFormat::EAC_R_SIGNED
            | TextureFormat::ETC2_RGB
            | TextureFormat::ETC2_RGBA1
            | TextureFormat::ATC_RGB4 => (8, 4),

            TextureFormat::DXT3
            | TextureFormat::DXT5
            | TextureFormat::DXT5_CRUNCHED
            | TextureFormat::BC5
            | TextureFormat::BC6_H
            | TextureFormat::BC7
            | TextureFormat::ATC_RGBA8
            | TextureFormat::EAC_RG
            | TextureFormat::EAC_RG_SIGNED
            | TextureFormat::ETC2_RGBA8
            | TextureFormat::ETC2_RGBA8_CRUNCHED => (4, 4),

            TextureFormat::PVRTC_RGB2 | TextureFormat::PVRTC_RGBA2 => (8, 8),
            TextureFormat::PVRTC_RGB4 | TextureFormat::PVRTC_RGBA4 => (8, 4),

            TextureFormat::ASTC_RGB_4X4
            | TextureFormat::ASTC_RGBA_4X4
            | TextureFormat::ASTC_HDR_4X4 => (4, 4),
            TextureFormat::ASTC_RGB_5X5
            | TextureFormat::ASTC_RGBA_5X5
            | TextureFormat::ASTC_HDR_5X5 => (5, 5),
            TextureFormat::ASTC_RGB_6X6
            | TextureFormat::ASTC_RGBA_6X6
            | TextureFormat::ASTC_HDR_6X6 => (6, 6),
            TextureFormat::ASTC_RGB_8X8
            | TextureFormat::ASTC_RGBA_8X8
            | TextureFormat::ASTC_HDR_8X8 => (8, 8),
            TextureFormat::ASTC_RGB_10X10
            | TextureFormat::ASTC_RGBA_10X10
            | TextureFormat::ASTC_HDR_10X10 => (10, 10),
            TextureFormat::ASTC_RGB_12X12
            | TextureFormat::ASTC_RGBA_12X12
            | TextureFormat::ASTC_HDR_12X12 => (12, 12),

            _ => {
                return Err(Error::unsupported(format!(
                    "Switch swizzling for texture format {texture_format}"
                )));
            }
        };
        Ok(size)
    }

    /// Pads dimensions to complete GOB groups.
    pub fn get_padded_texture_size(
        width: u32,
        height: u32,
        block_width: usize,
        block_height: usize,
        gobs_per_block: usize,
    ) -> Result<(u32, u32)> {
        validate_swizzle_parameters(block_width, block_height, gobs_per_block)?;
        let width_multiple = block_width
            .checked_mul(GOB_X_TEXEL_COUNT)
            .ok_or(Error::Overflow("Switch padded width alignment"))?;
        let height_multiple = block_height
            .checked_mul(GOB_Y_TEXEL_COUNT)
            .and_then(|value| value.checked_mul(gobs_per_block))
            .ok_or(Error::Overflow("Switch padded height alignment"))?;
        Ok((
            round_up_u32(width, width_multiple, "Switch texture width")?,
            round_up_u32(height, height_multiple, "Switch texture height")?,
        ))
    }

    /// Converts linear 16-byte texture units to Switch block-linear order.
    pub fn swizzle(
        data: &[u8],
        width: u32,
        height: u32,
        block_width: usize,
        block_height: usize,
        gobs_per_block: usize,
    ) -> Result<Vec<u8>> {
        transform_switch_layout(
            data,
            width,
            height,
            block_width,
            block_height,
            gobs_per_block,
            true,
        )
    }

    /// Converts Switch block-linear 16-byte texture units to linear order.
    pub fn deswizzle(
        data: &[u8],
        width: u32,
        height: u32,
        block_width: usize,
        block_height: usize,
        gobs_per_block: usize,
    ) -> Result<Vec<u8>> {
        transform_switch_layout(
            data,
            width,
            height,
            block_width,
            block_height,
            gobs_per_block,
            false,
        )
    }
}

/// Returns block-padded dimensions for compressed formats.
pub fn get_compressed_image_size(
    width: u32,
    height: u32,
    texture_format: TextureFormat,
) -> Result<(u32, u32)> {
    let Some(layout) = compressed_layout(texture_format) else {
        return Ok((width, height));
    };
    Ok((
        round_up_u32(width, layout.width, "compressed texture width")?,
        round_up_u32(height, layout.height, "compressed texture height")?,
    ))
}

/// Returns the bytes required for the top mip level, or `None` for Crunch.
pub fn expected_level_data_size(
    width: u32,
    height: u32,
    texture_format: TextureFormat,
) -> Result<Option<usize>> {
    let width = usize::try_from(width).map_err(|_| Error::Overflow("texture width"))?;
    let height = usize::try_from(height).map_err(|_| Error::Overflow("texture height"))?;

    if is_crunched(texture_format) {
        return Ok(None);
    }
    if let Some(bytes_per_pixel) = raw_bytes_per_pixel(texture_format) {
        return width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
            .map(Some)
            .ok_or(Error::Overflow("raw texture data size"));
    }
    if let Some(layout) = compressed_layout(texture_format) {
        let blocks_x = ceil_div(width, layout.width)?;
        let blocks_y = ceil_div(height, layout.height)?;
        return blocks_x
            .checked_mul(blocks_y)
            .and_then(|blocks| blocks.checked_mul(layout.bytes))
            .map(Some)
            .ok_or(Error::Overflow("compressed texture data size"));
    }
    Err(Error::unsupported(format!(
        "texture format {texture_format}"
    )))
}

/// Decodes the first Texture2D mip level to RGBA8.
#[allow(clippy::too_many_arguments)]
pub fn parse_image_data(
    image_data: &[u8],
    width: u32,
    height: u32,
    texture_format: TextureFormat,
    version: TextureVersion,
    platform: BuildTarget,
    platform_blob: Option<&[u8]>,
    flip: bool,
) -> Result<RgbaImage> {
    parse_image_data_with_limits(
        image_data,
        width,
        height,
        texture_format,
        version,
        platform,
        platform_blob,
        flip,
        Limits::default(),
    )
}

/// Decodes the first Texture2D mip level with caller-provided allocation limits.
#[allow(clippy::too_many_arguments)]
pub fn parse_image_data_with_limits(
    image_data: &[u8],
    width: u32,
    height: u32,
    texture_format: TextureFormat,
    version: TextureVersion,
    platform: BuildTarget,
    platform_blob: Option<&[u8]>,
    flip: bool,
    limits: Limits,
) -> Result<RgbaImage> {
    if width == 0 || height == 0 {
        return image_from_rgba(0, 0, Vec::new());
    }
    if image_data.is_empty() {
        return Err(Error::parse("Texture2D has no image data"));
    }
    validate_image_allocation(width, height, limits)?;

    let xbox_data;
    let mut data = if platform == BuildTarget::XBOX360 && is_xbox_swap_format(texture_format) {
        xbox_data = swap_bytes_for_xbox(image_data)?;
        Cow::Borrowed(xbox_data.as_slice())
    } else {
        Cow::Borrowed(image_data)
    };

    let original_width = width;
    let original_height = height;
    let mut decode_format = texture_format;

    let (decode_width, decode_height) =
        if TextureSwizzler::is_switch_swizzled(platform, platform_blob)? {
            decode_format = switch_storage_format(decode_format);
            let blob = platform_blob.ok_or_else(|| Error::parse("missing Switch platform blob"))?;
            let gobs_per_block = TextureSwizzler::get_switch_gobs_per_block(blob)?;
            let (block_width, block_height) = TextureSwizzler::block_size(decode_format)?;
            let (decode_width, decode_height) = TextureSwizzler::get_padded_texture_size(
                width,
                height,
                block_width,
                block_height,
                gobs_per_block,
            )?;
            validate_image_allocation(decode_width, decode_height, limits)?;
            let swizzled_size = switch_data_size(
                decode_width,
                decode_height,
                block_width,
                block_height,
                gobs_per_block,
            )?;
            require_data_len(data.as_ref(), swizzled_size, "Switch texture")?;
            data = Cow::Owned(TextureSwizzler::deswizzle(
                data.get(..swizzled_size)
                    .ok_or_else(|| Error::parse("invalid Switch texture data range"))?,
                decode_width,
                decode_height,
                block_width,
                block_height,
                gobs_per_block,
            )?);
            (decode_width, decode_height)
        } else {
            let (decode_width, decode_height) =
                get_compressed_image_size(width, height, decode_format)?;
            validate_image_allocation(decode_width, decode_height, limits)?;
            (decode_width, decode_height)
        };

    let mut image = decode_level(
        data.as_ref(),
        decode_width,
        decode_height,
        decode_format,
        version,
    )?;
    if decode_width != original_width || decode_height != original_height {
        image = crop_rgba(image, original_width, original_height)?;
    }
    if flip {
        flip_vertical_rgba_in_place(&mut image);
    }
    Ok(image)
}

/// Swaps complete RGBA rows instead of routing every pixel through the generic
/// image buffer interface.
fn flip_vertical_rgba_in_place(image: &mut RgbaImage) {
    let height = image.height() as usize;
    if height < 2 {
        return;
    }
    let row_bytes = image.as_raw().len() / height;
    let bytes = image.as_mut();
    for top in 0..height / 2 {
        let top_start = top * row_bytes;
        let bottom_start = (height - top - 1) * row_bytes;
        let (head, tail) = bytes.split_at_mut(bottom_start);
        head[top_start..top_start + row_bytes].swap_with_slice(&mut tail[..row_bytes]);
    }
}

/// Swaps each pair of bytes for Xbox 360 texture storage.
pub fn swap_bytes_for_xbox(image_data: &[u8]) -> Result<Vec<u8>> {
    let mut swapped = copy_bytes(image_data, "Xbox texture byte swap")?;
    for pair in swapped.chunks_exact_mut(2) {
        pair.swap(0, 1);
    }
    Ok(swapped)
}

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

#[derive(Debug, Clone, Copy)]
struct CompressedLayout {
    width: usize,
    height: usize,
    bytes: usize,
}

fn compressed_layout(texture_format: TextureFormat) -> Option<CompressedLayout> {
    let (width, height, bytes) = match texture_format {
        TextureFormat::DXT1
        | TextureFormat::DXT1_CRUNCHED
        | TextureFormat::BC4
        | TextureFormat::ETC_RGB4
        | TextureFormat::ETC_RGB4_3_DS
        | TextureFormat::ETC_RGBA8_3_DS
        | TextureFormat::ETC_RGB4_CRUNCHED
        | TextureFormat::ATC_RGB4
        | TextureFormat::EAC_R
        | TextureFormat::EAC_R_SIGNED
        | TextureFormat::ETC2_RGB
        | TextureFormat::ETC2_RGBA1 => (4, 4, 8),

        TextureFormat::DXT3
        | TextureFormat::DXT5
        | TextureFormat::DXT5_CRUNCHED
        | TextureFormat::BC5
        | TextureFormat::BC6_H
        | TextureFormat::BC7
        | TextureFormat::ATC_RGBA8
        | TextureFormat::EAC_RG
        | TextureFormat::EAC_RG_SIGNED
        | TextureFormat::ETC2_RGBA8
        | TextureFormat::ETC2_RGBA8_CRUNCHED => (4, 4, 16),

        TextureFormat::PVRTC_RGB2 | TextureFormat::PVRTC_RGBA2 => (8, 4, 8),
        TextureFormat::PVRTC_RGB4 | TextureFormat::PVRTC_RGBA4 => (4, 4, 8),

        TextureFormat::ASTC_RGB_4X4
        | TextureFormat::ASTC_RGBA_4X4
        | TextureFormat::ASTC_HDR_4X4 => (4, 4, 16),
        TextureFormat::ASTC_RGB_5X5
        | TextureFormat::ASTC_RGBA_5X5
        | TextureFormat::ASTC_HDR_5X5 => (5, 5, 16),
        TextureFormat::ASTC_RGB_6X6
        | TextureFormat::ASTC_RGBA_6X6
        | TextureFormat::ASTC_HDR_6X6 => (6, 6, 16),
        TextureFormat::ASTC_RGB_8X8
        | TextureFormat::ASTC_RGBA_8X8
        | TextureFormat::ASTC_HDR_8X8 => (8, 8, 16),
        TextureFormat::ASTC_RGB_10X10
        | TextureFormat::ASTC_RGBA_10X10
        | TextureFormat::ASTC_HDR_10X10 => (10, 10, 16),
        TextureFormat::ASTC_RGB_12X12
        | TextureFormat::ASTC_RGBA_12X12
        | TextureFormat::ASTC_HDR_12X12 => (12, 12, 16),
        _ => return None,
    };
    Some(CompressedLayout {
        width,
        height,
        bytes,
    })
}

fn raw_bytes_per_pixel(texture_format: TextureFormat) -> Option<usize> {
    match texture_format {
        TextureFormat::ALPHA8 | TextureFormat::R8 | TextureFormat::R8_SIGNED => Some(1),
        TextureFormat::ARGB4444
        | TextureFormat::RGB565
        | TextureFormat::R16
        | TextureFormat::RGBA4444
        | TextureFormat::R_HALF
        | TextureFormat::RG16
        | TextureFormat::RG16_SIGNED
        | TextureFormat::R16_SIGNED => Some(2),
        TextureFormat::RGB24 | TextureFormat::BGR24 | TextureFormat::RGB24_SIGNED => Some(3),
        TextureFormat::RGBA32
        | TextureFormat::ARGB32
        | TextureFormat::BGRA32
        | TextureFormat::RG_HALF
        | TextureFormat::R_FLOAT
        | TextureFormat::RGB9E5_FLOAT
        | TextureFormat::RG32
        | TextureFormat::RGBA32_SIGNED
        | TextureFormat::RG32_SIGNED => Some(4),
        TextureFormat::RGB48 | TextureFormat::RGB48_SIGNED => Some(6),
        TextureFormat::RGBA_HALF
        | TextureFormat::RG_FLOAT
        | TextureFormat::RGBA64
        | TextureFormat::RGBA64_SIGNED => Some(8),
        TextureFormat::RGB_FLOAT => Some(12),
        TextureFormat::ARGB_FLOAT | TextureFormat::RGBA_FLOAT => Some(16),
        _ => None,
    }
}

fn is_crunched(texture_format: TextureFormat) -> bool {
    matches!(
        texture_format,
        TextureFormat::DXT1_CRUNCHED
            | TextureFormat::DXT5_CRUNCHED
            | TextureFormat::ETC_RGB4_CRUNCHED
            | TextureFormat::ETC2_RGBA8_CRUNCHED
    )
}

fn is_xbox_swap_format(texture_format: TextureFormat) -> bool {
    matches!(
        texture_format,
        TextureFormat::RGB565
            | TextureFormat::DXT1
            | TextureFormat::DXT1_CRUNCHED
            | TextureFormat::DXT5
            | TextureFormat::DXT5_CRUNCHED
    )
}

fn switch_storage_format(texture_format: TextureFormat) -> TextureFormat {
    match texture_format {
        TextureFormat::RGB24 => TextureFormat::RGBA32,
        TextureFormat::BGR24 => TextureFormat::BGRA32,
        _ => texture_format,
    }
}

fn uncompressed_edit_format(target: TextureFormat) -> TextureFormat {
    match target {
        TextureFormat::ALPHA8 => TextureFormat::ALPHA8,
        TextureFormat::R8
        | TextureFormat::R16
        | TextureFormat::R_HALF
        | TextureFormat::R_FLOAT
        | TextureFormat::EAC_R
        | TextureFormat::EAC_R_SIGNED => TextureFormat::R8,
        TextureFormat::RGB565
        | TextureFormat::RGB24
        | TextureFormat::BGR24
        | TextureFormat::RGB9E5_FLOAT
        | TextureFormat::PVRTC_RGB2
        | TextureFormat::PVRTC_RGB4
        | TextureFormat::ATC_RGB4 => TextureFormat::RGB24,
        _ => TextureFormat::RGBA32,
    }
}

fn compressed_edit_format(target: TextureFormat) -> Option<TextureFormat> {
    match target {
        TextureFormat::DXT1 | TextureFormat::DXT1_CRUNCHED => Some(TextureFormat::DXT1),
        TextureFormat::DXT5 | TextureFormat::DXT5_CRUNCHED => Some(TextureFormat::DXT5),
        TextureFormat::BC4 | TextureFormat::BC5 | TextureFormat::BC7 => Some(target),
        TextureFormat::ASTC_RGB_4X4
        | TextureFormat::ASTC_RGB_5X5
        | TextureFormat::ASTC_RGB_6X6
        | TextureFormat::ASTC_RGB_8X8
        | TextureFormat::ASTC_RGB_10X10
        | TextureFormat::ASTC_RGB_12X12
        | TextureFormat::ASTC_RGBA_4X4
        | TextureFormat::ASTC_RGBA_5X5
        | TextureFormat::ASTC_RGBA_6X6
        | TextureFormat::ASTC_RGBA_8X8
        | TextureFormat::ASTC_RGBA_10X10
        | TextureFormat::ASTC_RGBA_12X12
        | TextureFormat::ETC_RGB4
        | TextureFormat::ETC_RGB4_3_DS
        | TextureFormat::ETC_RGB4_CRUNCHED
        | TextureFormat::ETC2_RGB => Some(target),
        TextureFormat::ETC2_RGBA1
        | TextureFormat::ETC2_RGBA8
        | TextureFormat::ETC2_RGBA8_CRUNCHED => Some(TextureFormat::ETC2_RGBA8),
        TextureFormat::ASTC_HDR_4X4 => Some(TextureFormat::ASTC_RGBA_4X4),
        TextureFormat::ASTC_HDR_5X5 => Some(TextureFormat::ASTC_RGBA_5X5),
        TextureFormat::ASTC_HDR_6X6 => Some(TextureFormat::ASTC_RGBA_6X6),
        TextureFormat::ASTC_HDR_8X8 => Some(TextureFormat::ASTC_RGBA_8X8),
        TextureFormat::ASTC_HDR_10X10 => Some(TextureFormat::ASTC_RGBA_10X10),
        TextureFormat::ASTC_HDR_12X12 => Some(TextureFormat::ASTC_RGBA_12X12),
        _ => None,
    }
}

fn decode_level(
    data: &[u8],
    width: u32,
    height: u32,
    texture_format: TextureFormat,
    version: TextureVersion,
) -> Result<RgbaImage> {
    if raw_bytes_per_pixel(texture_format).is_some() {
        return decode_raw(data, width, height, texture_format);
    }
    decode_compressed(data, width, height, texture_format, version)
}

fn decode_raw(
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

fn decode_compressed(
    data: &[u8],
    width: u32,
    height: u32,
    texture_format: TextureFormat,
    version: TextureVersion,
) -> Result<RgbaImage> {
    if let Some(expected) = expected_level_data_size(width, height, texture_format)? {
        require_data_len(data, expected, "compressed texture")?;
    } else {
        if data.len() > u32::MAX as usize {
            return Err(Error::limit(
                "Crunch texture size",
                data.len(),
                u32::MAX as usize,
            ));
        }
        if data.is_empty() {
            return Err(Error::parse("Crunch texture has no data"));
        }
    }

    let width_usize = usize::try_from(width).map_err(|_| Error::Overflow("texture width"))?;
    let height_usize = usize::try_from(height).map_err(|_| Error::Overflow("texture height"))?;
    let pixels = pixel_count(width, height)?;

    if is_astc_hdr(texture_format) {
        return decode_astc_hdr(data, width, height, texture_format);
    }

    if is_independent_block_format(texture_format) {
        let rgba_len = pixels
            .checked_mul(4)
            .ok_or(Error::Overflow("decoded RGBA texture size"))?;
        let mut rgba = allocate_bytes(rgba_len, "decoded RGBA texture")?;
        let layout = compressed_layout(texture_format)
            .ok_or_else(|| Error::unsupported(format!("texture format {texture_format}")))?;
        run_decoder(texture_format, || {
            decode_independent_format(
                data,
                width_usize,
                height_usize,
                texture_format,
                layout,
                &mut rgba,
            )
        })?;
        return image_from_rgba(width, height, rgba);
    }

    let mut decoded = allocate_words(pixels, "decoded texture")?;

    run_decoder(texture_format, || match texture_format {
        TextureFormat::PVRTC_RGB2 | TextureFormat::PVRTC_RGBA2 => {
            texture2ddecoder::decode_pvrtc_2bpp(data, width_usize, height_usize, &mut decoded)
        }
        TextureFormat::PVRTC_RGB4 | TextureFormat::PVRTC_RGBA4 => {
            texture2ddecoder::decode_pvrtc_4bpp(data, width_usize, height_usize, &mut decoded)
        }
        format if is_crunched(format) => {
            if use_unity_crunch(format, version) {
                texture2ddecoder::decode_unity_crunch(data, width_usize, height_usize, &mut decoded)
            } else {
                texture2ddecoder::decode_crunch(data, width_usize, height_usize, &mut decoded)
            }
        }
        _ => Err("unsupported texture decoder"),
    })?;

    words_to_rgba(width, height, &decoded)
}

fn is_astc_hdr(format: TextureFormat) -> bool {
    matches!(
        format,
        TextureFormat::ASTC_HDR_4X4
            | TextureFormat::ASTC_HDR_5X5
            | TextureFormat::ASTC_HDR_6X6
            | TextureFormat::ASTC_HDR_8X8
            | TextureFormat::ASTC_HDR_10X10
            | TextureFormat::ASTC_HDR_12X12
    )
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
std::thread_local! {
    static ASTC_HDR_CONTEXTS: std::cell::RefCell<
        std::collections::HashMap<(usize, usize), ctt_astcenc::Context>
    > = std::cell::RefCell::new(std::collections::HashMap::new());
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn decode_astc_hdr(
    data: &[u8],
    width: u32,
    height: u32,
    format: TextureFormat,
) -> Result<RgbaImage> {
    let block_size = astc_block_size(format)
        .ok_or_else(|| Error::unsupported(format!("ASTC HDR block size for {format}")))?;
    let rgba_len = pixel_count(width, height)?
        .checked_mul(4)
        .ok_or(Error::Overflow("ASTC HDR output size"))?;
    let mut rgba = allocate_bytes(rgba_len, "ASTC HDR output")?;
    let mut planes = [rgba.as_mut_ptr().cast::<std::ffi::c_void>()];
    let mut image = ctt_astcenc::astcenc_image {
        dim_x: width,
        dim_y: height,
        dim_z: 1,
        data_type: ctt_astcenc::astcenc_type_ASTCENC_TYPE_U8,
        data: planes.as_mut_ptr(),
    };
    let swizzle = ctt_astcenc::astcenc_swizzle {
        r: ctt_astcenc::astcenc_swz_ASTCENC_SWZ_R,
        g: ctt_astcenc::astcenc_swz_ASTCENC_SWZ_G,
        b: ctt_astcenc::astcenc_swz_ASTCENC_SWZ_B,
        a: ctt_astcenc::astcenc_swz_ASTCENC_SWZ_A,
    };
    ASTC_HDR_CONTEXTS.with(|contexts| {
        let mut contexts = contexts
            .try_borrow_mut()
            .map_err(|_| Error::stream("ASTC HDR decoder context is already borrowed"))?;
        let context = match contexts.entry(block_size) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                // The HDR profile accepts HDR endpoint modes and FP16 constant
                // colors. USE_DECODE_UNORM8 is valid only for LDR profiles.
                let config = ctt_astcenc::config_init(
                    ctt_astcenc::astcenc_profile_ASTCENC_PRF_HDR,
                    block_size.0 as u32,
                    block_size.1 as u32,
                    1,
                    ctt_astcenc::ASTCENC_PRE_EXHAUSTIVE,
                    ctt_astcenc::ASTCENC_FLG_DECOMPRESS_ONLY,
                )
                .map_err(|error| {
                    Error::stream(format!("failed to configure ASTC HDR decoder: {error}"))
                })?;
                let context = ctt_astcenc::Context::new(&config).map_err(|error| {
                    Error::stream(format!("failed to create ASTC HDR decoder: {error}"))
                })?;
                entry.insert(context)
            }
        };
        context
            .decompress_reset()
            .map_err(|error| Error::stream(format!("failed to reset ASTC HDR decoder: {error}")))?;
        context
            .decompress(data, &mut image, &swizzle)
            .map_err(|error| Error::stream(format!("failed to decode ASTC HDR texture: {error}")))
    })?;
    image_from_rgba(width, height, rgba)
}

#[cfg(not(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
)))]
fn decode_astc_hdr(
    _data: &[u8],
    _width: u32,
    _height: u32,
    format: TextureFormat,
) -> Result<RgbaImage> {
    Err(Error::unsupported(format!(
        "ASTC HDR decoder for {format} on this target"
    )))
}

fn is_independent_block_format(texture_format: TextureFormat) -> bool {
    matches!(
        texture_format,
        TextureFormat::DXT1
            | TextureFormat::DXT3
            | TextureFormat::DXT5
            | TextureFormat::BC4
            | TextureFormat::BC5
            | TextureFormat::BC6_H
            | TextureFormat::BC7
            | TextureFormat::ETC_RGB4
            | TextureFormat::ETC_RGB4_3_DS
            | TextureFormat::ETC_RGBA8_3_DS
            | TextureFormat::ATC_RGB4
            | TextureFormat::ATC_RGBA8
            | TextureFormat::EAC_R
            | TextureFormat::EAC_R_SIGNED
            | TextureFormat::EAC_RG
            | TextureFormat::EAC_RG_SIGNED
            | TextureFormat::ETC2_RGB
            | TextureFormat::ETC2_RGBA1
            | TextureFormat::ETC2_RGBA8
    ) || astc_block_size(texture_format).is_some()
}

fn decode_independent_format(
    data: &[u8],
    width: usize,
    height: usize,
    texture_format: TextureFormat,
    layout: CompressedLayout,
    rgba: &mut [u8],
) -> std::result::Result<(), &'static str> {
    match texture_format {
        TextureFormat::DXT1 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_bc1_block,
        ),
        TextureFormat::DXT3 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_bc2_block,
        ),
        TextureFormat::DXT5 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_bc3_block,
        ),
        TextureFormat::BC4 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_bc4_block,
        ),
        TextureFormat::BC5 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_bc5_block,
        ),
        TextureFormat::BC6_H => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_bc6_block_unsigned,
        ),
        TextureFormat::BC7 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_bc7_block,
        ),
        TextureFormat::ETC_RGB4 | TextureFormat::ETC_RGB4_3_DS | TextureFormat::ETC_RGBA8_3_DS => {
            decode_independent_blocks(
                data,
                width,
                height,
                layout,
                0xff00_0000,
                rgba,
                texture2ddecoder::decode_etc1_block,
            )
        }
        TextureFormat::ATC_RGB4 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_atc_rgb4_block,
        ),
        TextureFormat::ATC_RGBA8 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_atc_rgba8_block,
        ),
        TextureFormat::EAC_R => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_eacr_block,
        ),
        TextureFormat::EAC_R_SIGNED => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_eacr_signed_block,
        ),
        TextureFormat::EAC_RG => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_eacrg_block,
        ),
        TextureFormat::EAC_RG_SIGNED => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_eacrg_signed_block,
        ),
        TextureFormat::ETC2_RGB => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_etc2_rgb_block,
        ),
        TextureFormat::ETC2_RGBA1 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_etc2_rgba1_block,
        ),
        TextureFormat::ETC2_RGBA8 => decode_independent_blocks(
            data,
            width,
            height,
            layout,
            0xff00_0000,
            rgba,
            texture2ddecoder::decode_etc2_rgba8_block,
        ),
        format if astc_block_size(format).is_some() => {
            decode_independent_blocks(data, width, height, layout, 0, rgba, |block, output| {
                texture2ddecoder::decode_astc_block(block, layout.width, layout.height, output);
            })
        }
        _ => Err("unsupported texture decoder"),
    }
}

fn decode_independent_blocks<F>(
    data: &[u8],
    width: usize,
    height: usize,
    layout: CompressedLayout,
    initial_word: u32,
    rgba: &mut [u8],
    mut decode: F,
) -> std::result::Result<(), &'static str>
where
    F: FnMut(&[u8], &mut [u32]),
{
    let blocks_x = width.div_ceil(layout.width);
    let blocks_y = height.div_ceil(layout.height);
    let block_count = blocks_x
        .checked_mul(blocks_y)
        .ok_or("Not enough data to decode image!")?;
    let required_data = block_count
        .checked_mul(layout.bytes)
        .ok_or("Not enough data to decode image!")?;
    if data.len() < required_data {
        return Err("Not enough data to decode image!");
    }

    let required_rgba = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or("Image buffer is too small!")?;
    if rgba.len() < required_rgba {
        return Err("Image buffer is too small!");
    }

    let block_pixels = layout
        .width
        .checked_mul(layout.height)
        .ok_or("Block size is too big!")?;
    if block_pixels > 144 {
        return Err("Block size is too big!");
    }
    let mut block = [initial_word; 144];
    let mut data_offset = 0usize;

    for block_y in 0..blocks_y {
        for block_x in 0..blocks_x {
            let block_data = data
                .get(data_offset..)
                .ok_or("Not enough data to decode image!")?;
            decode(block_data, &mut block[..block_pixels]);
            copy_decoded_block_to_rgba(
                block_x,
                block_y,
                width,
                height,
                layout.width,
                layout.height,
                &block[..block_pixels],
                rgba,
            );
            data_offset = data_offset
                .checked_add(layout.bytes)
                .ok_or("Not enough data to decode image!")?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn copy_decoded_block_to_rgba(
    block_x: usize,
    block_y: usize,
    width: usize,
    height: usize,
    block_width: usize,
    block_height: usize,
    block: &[u32],
    rgba: &mut [u8],
) {
    let x = block_width * block_x;
    let copy_width = block_width.min(width - x);
    let y = block_height * block_y;
    let copy_height = block_height.min(height - y);

    for row in 0..copy_height {
        let source_start = row * block_width;
        let target_start = ((y + row) * width + x) * 4;
        let target_end = target_start + copy_width * 4;
        let target = &mut rgba[target_start..target_end];
        for (word, pixel) in block[source_start..source_start + copy_width]
            .iter()
            .zip(target.chunks_exact_mut(4))
        {
            let [blue, green, red, alpha] = word.to_le_bytes();
            pixel.copy_from_slice(&[red, green, blue, alpha]);
        }
    }
}

fn run_decoder<F>(texture_format: TextureFormat, decoder: F) -> Result<()>
where
    F: FnOnce() -> std::result::Result<(), &'static str>,
{
    match catch_unwind(AssertUnwindSafe(decoder)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(message)) => Err(Error::parse(format!(
            "failed to decode {texture_format}: {message}"
        ))),
        Err(_) => Err(Error::parse(format!(
            "failed to decode malformed {texture_format} data"
        ))),
    }
}

fn use_unity_crunch(texture_format: TextureFormat, version: TextureVersion) -> bool {
    version.0 > 2017
        || (version.0 == 2017 && version.1 >= 3)
        || matches!(
            texture_format,
            TextureFormat::ETC_RGB4_CRUNCHED | TextureFormat::ETC2_RGBA8_CRUNCHED
        )
}

fn astc_block_size(texture_format: TextureFormat) -> Option<(usize, usize)> {
    match texture_format {
        TextureFormat::ASTC_RGB_4X4
        | TextureFormat::ASTC_RGBA_4X4
        | TextureFormat::ASTC_HDR_4X4 => Some((4, 4)),
        TextureFormat::ASTC_RGB_5X5
        | TextureFormat::ASTC_RGBA_5X5
        | TextureFormat::ASTC_HDR_5X5 => Some((5, 5)),
        TextureFormat::ASTC_RGB_6X6
        | TextureFormat::ASTC_RGBA_6X6
        | TextureFormat::ASTC_HDR_6X6 => Some((6, 6)),
        TextureFormat::ASTC_RGB_8X8
        | TextureFormat::ASTC_RGBA_8X8
        | TextureFormat::ASTC_HDR_8X8 => Some((8, 8)),
        TextureFormat::ASTC_RGB_10X10
        | TextureFormat::ASTC_RGBA_10X10
        | TextureFormat::ASTC_HDR_10X10 => Some((10, 10)),
        TextureFormat::ASTC_RGB_12X12
        | TextureFormat::ASTC_RGBA_12X12
        | TextureFormat::ASTC_HDR_12X12 => Some((12, 12)),
        _ => None,
    }
}

fn words_to_rgba(width: u32, height: u32, decoded: &[u32]) -> Result<RgbaImage> {
    let expected = pixel_count(width, height)?;
    if decoded.len() != expected {
        return Err(Error::parse(format!(
            "decoded texture contains {} pixels, expected {expected}",
            decoded.len()
        )));
    }
    let mut rgba = allocate_bytes(
        expected
            .checked_mul(4)
            .ok_or(Error::Overflow("decoded RGBA texture size"))?,
        "decoded RGBA texture",
    )?;
    for (word, pixel) in decoded.iter().zip(rgba.chunks_exact_mut(4)) {
        let [blue, green, red, alpha] = word.to_le_bytes();
        pixel.copy_from_slice(&[red, green, blue, alpha]);
    }
    image_from_rgba(width, height, rgba)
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

fn transform_switch_layout(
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
    let (data_units, _) = data.as_chunks::<TEXEL_BYTE_SIZE>();
    let (output_units, _) = output.as_chunks_mut::<TEXEL_BYTE_SIZE>();
    let gob_offsets = if expected == 0 {
        [0; GOB_X_TEXEL_COUNT * GOB_Y_TEXEL_COUNT]
    } else {
        std::array::from_fn(|value| {
            let gob_x = ((value >> 3) & 0b10) | ((value >> 1) & 0b1);
            let gob_y = ((value >> 1) & 0b110) | (value & 0b1);
            gob_y * block_count_x + gob_x
        })
    };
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
                let linear_base = base_y
                    .checked_mul(block_count_x)
                    .and_then(|row| row.checked_add(base_x))
                    .ok_or(Error::Overflow("Switch linear texel offset"))?;
                let sequential_end = sequential_unit
                    .checked_add(gob_offsets.len())
                    .ok_or(Error::Overflow("Switch texel count"))?;
                if swizzle {
                    let destinations = output_units
                        .get_mut(sequential_unit..sequential_end)
                        .ok_or_else(|| Error::parse("invalid Switch destination texel range"))?;
                    for (destination, linear_delta) in
                        destinations.iter_mut().zip(gob_offsets.iter().copied())
                    {
                        let linear_unit = linear_base
                            .checked_add(linear_delta)
                            .ok_or(Error::Overflow("Switch linear texel offset"))?;
                        let source = data_units
                            .get(linear_unit)
                            .ok_or_else(|| Error::parse("invalid Switch source texel range"))?;
                        *destination = *source;
                    }
                } else {
                    let sources = data_units
                        .get(sequential_unit..sequential_end)
                        .ok_or_else(|| Error::parse("invalid Switch source texel range"))?;
                    for (source, linear_delta) in sources.iter().zip(gob_offsets.iter().copied()) {
                        let linear_unit = linear_base
                            .checked_add(linear_delta)
                            .ok_or(Error::Overflow("Switch linear texel offset"))?;
                        let destination = output_units.get_mut(linear_unit).ok_or_else(|| {
                            Error::parse("invalid Switch destination texel range")
                        })?;
                        *destination = *source;
                    }
                }
                sequential_unit = sequential_end;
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

fn switch_data_size(
    width: u32,
    height: u32,
    block_width: usize,
    block_height: usize,
    gobs_per_block: usize,
) -> Result<usize> {
    validate_swizzle_parameters(block_width, block_height, gobs_per_block)?;
    let width = usize::try_from(width).map_err(|_| Error::Overflow("Switch texture width"))?;
    let height = usize::try_from(height).map_err(|_| Error::Overflow("Switch texture height"))?;
    let block_count_x = ceil_div(width, block_width)?;
    let block_count_y = ceil_div(height, block_height)?;
    if block_count_x % GOB_X_TEXEL_COUNT != 0 {
        return Err(Error::parse(format!(
            "Switch block width count {block_count_x} is not divisible by {GOB_X_TEXEL_COUNT}"
        )));
    }
    let vertical_group = GOB_Y_TEXEL_COUNT
        .checked_mul(gobs_per_block)
        .ok_or(Error::Overflow("Switch vertical GOB alignment"))?;
    if block_count_y % vertical_group != 0 {
        return Err(Error::parse(format!(
            "Switch block height count {block_count_y} is not divisible by {vertical_group}"
        )));
    }
    block_count_x
        .checked_mul(block_count_y)
        .and_then(|units| units.checked_mul(TEXEL_BYTE_SIZE))
        .ok_or(Error::Overflow("Switch texture data size"))
}

fn validate_swizzle_parameters(
    block_width: usize,
    block_height: usize,
    gobs_per_block: usize,
) -> Result<()> {
    if block_width == 0 || block_height == 0 {
        return Err(Error::parse("Switch block dimensions must be nonzero"));
    }
    if gobs_per_block == 0
        || !gobs_per_block.is_power_of_two()
        || gobs_per_block > MAX_SWITCH_GOBS_PER_BLOCK
    {
        return Err(Error::parse(format!(
            "invalid Switch GOB count {gobs_per_block}"
        )));
    }
    Ok(())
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

fn crop_rgba(image: RgbaImage, width: u32, height: u32) -> Result<RgbaImage> {
    if width > image.width() || height > image.height() {
        return Err(Error::parse(format!(
            "crop {width}x{height} exceeds decoded texture {}x{}",
            image.width(),
            image.height()
        )));
    }
    if width == image.width() && height == image.height() {
        return Ok(image);
    }
    let source_width =
        usize::try_from(image.width()).map_err(|_| Error::Overflow("image width"))?;
    let target_width = usize::try_from(width).map_err(|_| Error::Overflow("crop width"))?;
    let target_height = usize::try_from(height).map_err(|_| Error::Overflow("crop height"))?;
    let source_row_bytes = source_width
        .checked_mul(4)
        .ok_or(Error::Overflow("source image row size"))?;
    let target_row_bytes = target_width
        .checked_mul(4)
        .ok_or(Error::Overflow("cropped image row size"))?;
    let output_len = target_row_bytes
        .checked_mul(target_height)
        .ok_or(Error::Overflow("cropped image size"))?;
    let mut output = image.into_raw();
    for row in 0..target_height {
        let source_start = row
            .checked_mul(source_row_bytes)
            .ok_or(Error::Overflow("crop source offset"))?;
        let source_end = source_start
            .checked_add(target_row_bytes)
            .ok_or(Error::Overflow("crop source range"))?;
        let output_start = row
            .checked_mul(target_row_bytes)
            .ok_or(Error::Overflow("crop destination offset"))?;
        let output_end = output_start
            .checked_add(target_row_bytes)
            .ok_or(Error::Overflow("crop destination range"))?;
        if source_end > output.len() || output_end > output.len() {
            return Err(Error::parse("invalid crop row"));
        }
        output.copy_within(source_start..source_end, output_start);
    }
    output.truncate(output_len);
    image_from_rgba(width, height, output)
}

fn validate_nonempty_image(image: &RgbaImage) -> Result<()> {
    if image.width() == 0 || image.height() == 0 {
        return Err(Error::parse("cannot encode an empty texture"));
    }
    Ok(())
}

fn validate_image_allocation(width: u32, height: u32, limits: Limits) -> Result<()> {
    let pixels = pixel_count(width, height)?;
    if pixels > limits.max_array_len {
        return Err(Error::limit(
            "texture pixel count",
            pixels,
            limits.max_array_len,
        ));
    }
    let bytes = pixels
        .checked_mul(4)
        .ok_or(Error::Overflow("texture RGBA size"))?;
    if bytes > limits.max_decompressed_size {
        return Err(Error::limit(
            "decoded texture size",
            bytes,
            limits.max_decompressed_size,
        ));
    }
    Ok(())
}

fn require_data_len(data: &[u8], expected: usize, kind: &str) -> Result<()> {
    if data.len() < expected {
        return Err(Error::parse(format!(
            "{kind} has {} bytes, needs at least {expected}",
            data.len()
        )));
    }
    Ok(())
}

fn image_from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<RgbaImage> {
    RgbaImage::from_raw(width, height, rgba).ok_or_else(|| {
        Error::parse(format!(
            "RGBA buffer size does not match texture dimensions {width}x{height}"
        ))
    })
}

fn allocate_bytes(length: usize, kind: &'static str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    data.try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind,
            requested: length,
        })?;
    data.resize(length, 0);
    Ok(data)
}

fn allocate_words(length: usize, kind: &'static str) -> Result<Vec<u32>> {
    let mut data = Vec::new();
    data.try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind,
            requested: length,
        })?;
    data.resize(length, 0);
    Ok(data)
}

fn pixel_count(width: u32, height: u32) -> Result<usize> {
    let width = usize::try_from(width).map_err(|_| Error::Overflow("texture width"))?;
    let height = usize::try_from(height).map_err(|_| Error::Overflow("texture height"))?;
    width
        .checked_mul(height)
        .ok_or(Error::Overflow("texture pixel count"))
}

fn ceil_div(value: usize, divisor: usize) -> Result<usize> {
    if divisor == 0 {
        return Err(Error::parse("division by zero while sizing a texture"));
    }
    value
        .checked_add(divisor - 1)
        .map(|sum| sum / divisor)
        .ok_or(Error::Overflow("texture ceiling division"))
}

fn round_up_u32(value: u32, multiple: usize, kind: &'static str) -> Result<u32> {
    if multiple == 0 {
        return Err(Error::parse(format!("{kind} alignment is zero")));
    }
    let value = usize::try_from(value).map_err(|_| Error::Overflow(kind))?;
    let rounded = ceil_div(value, multiple)?
        .checked_mul(multiple)
        .ok_or(Error::Overflow(kind))?;
    u32::try_from(rounded).map_err(|_| Error::Overflow(kind))
}

fn append_u16(output: &mut Vec<u8>, value: u16) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn append_i16(output: &mut Vec<u8>, value: i16) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn append_f16(output: &mut Vec<u8>, value: f32) {
    output.extend_from_slice(&f16::from_f32(value).to_bits().to_le_bytes());
}

fn append_f32(output: &mut Vec<u8>, value: f32) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn expand_four(value: u8) -> u8 {
    let value = value & 0x0f;
    (value << 4) | value
}

fn expand_five(value: u8) -> u8 {
    let value = value & 0x1f;
    (value << 3) | (value >> 2)
}

fn expand_six(value: u8) -> u8 {
    let value = value & 0x3f;
    (value << 2) | (value >> 4)
}

fn u16_to_u8(value: u16) -> u8 {
    ((u32::from(value) + 128) / 257) as u8
}

fn unit_f32_to_u8(value: f32) -> u8 {
    if value.is_nan() {
        return 0;
    }
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn unit_u8_to_f32(value: u8) -> f32 {
    f32::from(value) / 255.0
}

fn signed_i8_to_u8(value: i8) -> u8 {
    (i16::from(value) + 128) as u8
}

fn signed_i16_to_u8(value: i16) -> u8 {
    let normalized = i32::from(value) + 32_768;
    ((normalized * 255 + 32_767) / 65_535) as u8
}

fn display_u8_to_i8(value: u8) -> i8 {
    (i16::from(value) - 128) as i8
}

fn display_u8_to_i16(value: u8) -> i16 {
    (i32::from(value) * 257 - 32_768) as i16
}

fn decode_rgb9e5(value: u32) -> [u8; 4] {
    let exponent = ((value >> 27) & 0x1f) as i32;
    let scale = 2.0_f32.powi(exponent - 24);
    let red = unit_f32_to_u8((value & 0x1ff) as f32 * scale);
    let green = unit_f32_to_u8(((value >> 9) & 0x1ff) as f32 * scale);
    let blue = unit_f32_to_u8(((value >> 18) & 0x1ff) as f32 * scale);
    [red, green, blue, 255]
}

#[cfg(test)]
mod tests {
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
            TextureFormat::ETC_RGB4
            | TextureFormat::ETC_RGB4_3_DS
            | TextureFormat::ETC_RGBA8_3_DS => {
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
            TextureFormat::RG16_SIGNED => output
                .extend_from_slice(&[display_u8_to_i8(red) as u8, display_u8_to_i8(green) as u8]),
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
        let height =
            usize::try_from(height).map_err(|_| Error::Overflow("Switch texture height"))?;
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
                            .and_then(|row| {
                                base_x.checked_add(gob_x).and_then(|x| row.checked_add(x))
                            })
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
                            .ok_or_else(|| {
                                Error::parse("invalid Switch destination texel range")
                            })?;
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
        let mut half_pixel = Vec::new();
        for value in [0.0_f32, 0.5, 1.0, 0.25] {
            append_f16(&mut half_pixel, value);
        }
        let half = decode_raw_test(&half_pixel, 1, 1, TextureFormat::RGBA_HALF);
        assert_eq!(half.get_pixel(0, 0).0, [0, 128, 255, 64]);

        let signed = decode_raw_test(&[0x80, 0x00, 0x7f], 3, 1, TextureFormat::R8_SIGNED);
        assert_eq!(
            signed.as_raw(),
            &[0, 0, 0, 255, 128, 0, 0, 255, 255, 0, 0, 255]
        );
    }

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
                            reference_encode_raw_pixel(texture_format, pixel, &mut expected)
                                .unwrap();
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
                0, 1, 2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20, 21, 22, 23, 32, 33, 34, 35, 36, 37, 38,
                39,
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
                        let width =
                            u32::try_from(block_width * GOB_X_TEXEL_COUNT * gobs_x).unwrap();
                        let height = u32::try_from(
                            block_height * GOB_Y_TEXEL_COUNT * gobs_per_block * block_groups_y,
                        )
                        .unwrap();
                        let length = switch_data_size(
                            width,
                            height,
                            block_width,
                            block_height,
                            gobs_per_block,
                        )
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
}
