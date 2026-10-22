//! Nintendo Switch block-linear texture storage.

use super::*;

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
pub(super) fn transform_switch_layout(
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

pub(super) fn switch_data_size(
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

pub(super) fn validate_swizzle_parameters(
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
