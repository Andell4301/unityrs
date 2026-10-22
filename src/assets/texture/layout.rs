//! Texture format sizes, edit formats, and checked dimension arithmetic.

use super::*;

pub(super) fn compressed_layout(texture_format: TextureFormat) -> Option<CompressedLayout> {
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

pub(super) fn raw_bytes_per_pixel(texture_format: TextureFormat) -> Option<usize> {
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

pub(super) fn is_crunched(texture_format: TextureFormat) -> bool {
    matches!(
        texture_format,
        TextureFormat::DXT1_CRUNCHED
            | TextureFormat::DXT5_CRUNCHED
            | TextureFormat::ETC_RGB4_CRUNCHED
            | TextureFormat::ETC2_RGBA8_CRUNCHED
    )
}

pub(super) fn is_xbox_swap_format(texture_format: TextureFormat) -> bool {
    matches!(
        texture_format,
        TextureFormat::RGB565
            | TextureFormat::DXT1
            | TextureFormat::DXT1_CRUNCHED
            | TextureFormat::DXT5
            | TextureFormat::DXT5_CRUNCHED
    )
}

pub(super) fn switch_storage_format(texture_format: TextureFormat) -> TextureFormat {
    match texture_format {
        TextureFormat::RGB24 => TextureFormat::RGBA32,
        TextureFormat::BGR24 => TextureFormat::BGRA32,
        _ => texture_format,
    }
}

pub(super) fn uncompressed_edit_format(target: TextureFormat) -> TextureFormat {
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

pub(super) fn compressed_edit_format(target: TextureFormat) -> Option<TextureFormat> {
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
pub(super) fn pixel_count(width: u32, height: u32) -> Result<usize> {
    let width = usize::try_from(width).map_err(|_| Error::Overflow("texture width"))?;
    let height = usize::try_from(height).map_err(|_| Error::Overflow("texture height"))?;
    width
        .checked_mul(height)
        .ok_or(Error::Overflow("texture pixel count"))
}

pub(super) fn ceil_div(value: usize, divisor: usize) -> Result<usize> {
    if divisor == 0 {
        return Err(Error::parse("division by zero while sizing a texture"));
    }
    value
        .checked_add(divisor - 1)
        .map(|sum| sum / divisor)
        .ok_or(Error::Overflow("texture ceiling division"))
}

pub(super) fn round_up_u32(value: u32, multiple: usize, kind: &'static str) -> Result<u32> {
    if multiple == 0 {
        return Err(Error::parse(format!("{kind} alignment is zero")));
    }
    let value = usize::try_from(value).map_err(|_| Error::Overflow(kind))?;
    let rounded = ceil_div(value, multiple)?
        .checked_mul(multiple)
        .ok_or(Error::Overflow(kind))?;
    u32::try_from(rounded).map_err(|_| Error::Overflow(kind))
}
