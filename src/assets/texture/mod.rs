//! Texture2D decoding, raw encoding, and Nintendo Switch block-linear layout.

use crate::enums::{BuildTarget, TextureFormat};
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use half::f16;
use image::RgbaImage;
use std::borrow::Cow;
use std::panic::{AssertUnwindSafe, catch_unwind};

mod compressed;
mod encoding;
mod layout;
mod pixels;
mod raw;
mod swizzle;

use compressed::decode_compressed;
#[cfg(test)]
use compressed::{astc_block_size, run_decoder};
pub use encoding::{
    encode_raw_image, encode_raw_image_with_limits, image_to_texture2d,
    image_to_texture2d_with_encoder, image_to_texture2d_with_limits,
    image_to_texture2d_with_limits_and_encoder,
};
use layout::{
    ceil_div, compressed_edit_format, compressed_layout, is_crunched, is_xbox_swap_format,
    pixel_count, raw_bytes_per_pixel, round_up_u32, switch_storage_format,
    uncompressed_edit_format,
};
use pixels::{
    allocate_bytes, allocate_words, crop_rgba, flip_vertical_rgba_in_place, image_from_rgba,
    require_data_len, validate_image_allocation, validate_nonempty_image, words_to_rgba,
};
use raw::{
    append_f16, append_f32, append_i16, append_u16, decode_raw, display_u8_to_i8,
    display_u8_to_i16, unit_u8_to_f32,
};
#[cfg(test)]
use raw::{
    decode_rgb9e5, expand_five, expand_four, expand_six, signed_i8_to_u8, signed_i16_to_u8,
    u16_to_u8, unit_f32_to_u8,
};
pub use swizzle::TextureSwizzler;
use swizzle::switch_data_size;
#[cfg(test)]
use swizzle::{transform_switch_layout, validate_swizzle_parameters};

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
/// Swaps each pair of bytes for Xbox 360 texture storage.
pub fn swap_bytes_for_xbox(image_data: &[u8]) -> Result<Vec<u8>> {
    let mut swapped = copy_bytes(image_data, "Xbox texture byte swap")?;
    for pair in swapped.chunks_exact_mut(2) {
        pair.swap(0, 1);
    }
    Ok(swapped)
}
#[derive(Debug, Clone, Copy)]
struct CompressedLayout {
    width: usize,
    height: usize,
    bytes: usize,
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

#[cfg(test)]
mod tests;
