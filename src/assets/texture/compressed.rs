//! Block codec dispatch, bounded decoding, and ASTC HDR handling.

use super::*;

pub(super) fn decode_compressed(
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

pub(super) fn run_decoder<F>(texture_format: TextureFormat, decoder: F) -> Result<()>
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

pub(super) fn astc_block_size(texture_format: TextureFormat) -> Option<(usize, usize)> {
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
