//! Native encoders for GPU-compressed textures.

use crate::enums::TextureFormat;
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::texture::TextureEncoder;
use image::RgbaImage;

/// Built-in encoder for the compressed texture formats this crate can write.
///
/// Uses etcpak for DXT/BC/ETC, bc7enc_rdo for BC7, and Arm's astcenc for ASTC
/// on little-endian x86-64 and AArch64 Linux, macOS, and Windows. Other targets
/// support raw formats or a custom [`TextureEncoder`].
#[derive(Debug, Clone, Copy, Default)]
pub struct BuiltinTextureEncoder;

impl BuiltinTextureEncoder {
    /// Reports whether native compressed-texture codecs are available.
    #[must_use]
    pub const fn is_available() -> bool {
        cfg!(all(
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "windows"
            )
        ))
    }
}

impl TextureEncoder for BuiltinTextureEncoder {
    fn encode(
        &self,
        image: &RgbaImage,
        target_texture_format: TextureFormat,
        limits: Limits,
    ) -> Result<Vec<u8>> {
        #[cfg(all(
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "macos", target_os = "windows")
        ))]
        {
            encode_native(image, target_texture_format, limits)
        }

        #[cfg(not(all(
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "macos", target_os = "windows")
        )))]
        {
            let _ = (image, limits);
            Err(Error::unsupported(format!(
                "built-in encoder for texture format {target_texture_format} on this target"
            )))
        }
    }
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn encode_native(
    image: &RgbaImage,
    texture_format: TextureFormat,
    limits: Limits,
) -> Result<Vec<u8>> {
    let (block_width, block_height, bytes_per_block) =
        encoder_layout(texture_format).ok_or_else(|| {
            Error::unsupported(format!("encoder for texture format {texture_format}"))
        })?;
    let width = usize::try_from(image.width()).map_err(|_| Error::Overflow("texture width"))?;
    let height = usize::try_from(image.height()).map_err(|_| Error::Overflow("texture height"))?;
    if width == 0 || height == 0 {
        return Err(Error::parse("cannot encode an empty texture"));
    }
    if !width.is_multiple_of(block_width) || !height.is_multiple_of(block_height) {
        return Err(Error::parse(format!(
            "{texture_format} encoder requires dimensions aligned to {block_width}x{block_height}, got {width}x{height}"
        )));
    }

    let pixel_count = width
        .checked_mul(height)
        .ok_or(Error::Overflow("texture pixel count"))?;
    if pixel_count > limits.max_array_len {
        return Err(Error::limit(
            "texture pixel count",
            pixel_count,
            limits.max_array_len,
        ));
    }
    let rgba_size = pixel_count
        .checked_mul(4)
        .ok_or(Error::Overflow("texture RGBA size"))?;
    if image.as_raw().len() != rgba_size {
        return Err(Error::parse(format!(
            "RGBA buffer has {} bytes, expected {rgba_size}",
            image.as_raw().len()
        )));
    }
    if rgba_size > limits.max_decompressed_size {
        return Err(Error::limit(
            "texture encoder input size",
            rgba_size,
            limits.max_decompressed_size,
        ));
    }

    let block_count = (width / block_width)
        .checked_mul(height / block_height)
        .ok_or(Error::Overflow("compressed texture block count"))?;
    let output_size = block_count
        .checked_mul(bytes_per_block)
        .ok_or(Error::Overflow("compressed texture output size"))?;
    if output_size > limits.max_decompressed_size {
        return Err(Error::limit(
            "encoded texture size",
            output_size,
            limits.max_decompressed_size,
        ));
    }

    match texture_format {
        TextureFormat::DXT1 | TextureFormat::DXT1_CRUNCHED => {
            encode_etcpak(image, output_size, ctt_etcpak::bc1::compress_blocks_into)
        }
        TextureFormat::DXT5 | TextureFormat::DXT5_CRUNCHED => {
            encode_etcpak(image, output_size, ctt_etcpak::bc3::compress_blocks_into)
        }
        TextureFormat::BC4 => {
            encode_etcpak(image, output_size, ctt_etcpak::bc4::compress_blocks_into)
        }
        TextureFormat::BC5 => {
            encode_etcpak(image, output_size, ctt_etcpak::bc5::compress_blocks_into)
        }
        TextureFormat::BC7 => encode_bc7(image, block_count, output_size),
        TextureFormat::ETC_RGB4
        | TextureFormat::ETC_RGB4_3_DS
        | TextureFormat::ETC_RGB4_CRUNCHED => {
            encode_etcpak_bgra(image, output_size, ctt_etcpak::etc1::compress_blocks_into)
        }
        TextureFormat::ETC2_RGB => {
            let bgra = rgba_to_bgra(image.as_raw())?;
            let surface = ctt_etcpak::Surface::new(&bgra, image.width(), image.height());
            let mut output = allocate_bytes(output_size, "ETC2 RGB texture")?;
            ctt_etcpak::etc2_rgb::compress_blocks_into(&surface, true, &mut output);
            Ok(output)
        }
        TextureFormat::ETC2_RGBA1
        | TextureFormat::ETC2_RGBA8
        | TextureFormat::ETC2_RGBA8_CRUNCHED => {
            let bgra = rgba_to_bgra(image.as_raw())?;
            let surface = ctt_etcpak::Surface::new(&bgra, image.width(), image.height());
            let mut output = allocate_bytes(output_size, "ETC2 RGBA texture")?;
            ctt_etcpak::etc2_rgba::compress_blocks_into(&surface, true, &mut output);
            Ok(output)
        }
        format if astc_block_size(format).is_some() => {
            encode_astc(image, block_width, block_height, output_size)
        }
        _ => Err(Error::unsupported(format!(
            "encoder for texture format {texture_format}"
        ))),
    }
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn encode_etcpak(
    image: &RgbaImage,
    output_size: usize,
    encode: fn(&ctt_etcpak::Surface<'_>, &mut [u8]),
) -> Result<Vec<u8>> {
    let surface = ctt_etcpak::Surface::new(image.as_raw(), image.width(), image.height());
    let mut output = allocate_bytes(output_size, "BC texture")?;
    encode(&surface, &mut output);
    Ok(output)
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn encode_etcpak_bgra(
    image: &RgbaImage,
    output_size: usize,
    encode: fn(&ctt_etcpak::Surface<'_>, &mut [u8]),
) -> Result<Vec<u8>> {
    let bgra = rgba_to_bgra(image.as_raw())?;
    let surface = ctt_etcpak::Surface::new(&bgra, image.width(), image.height());
    let mut output = allocate_bytes(output_size, "ETC texture")?;
    encode(&surface, &mut output);
    Ok(output)
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn rgba_to_bgra(rgba: &[u8]) -> Result<Vec<u8>> {
    let mut bgra = allocate_bytes(rgba.len(), "ETC encoder input")?;
    for (source, target) in rgba.chunks_exact(4).zip(bgra.chunks_exact_mut(4)) {
        target.copy_from_slice(&[source[2], source[1], source[0], source[3]]);
    }
    Ok(bgra)
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn encode_bc7(image: &RgbaImage, block_count: usize, output_size: usize) -> Result<Vec<u8>> {
    let width = usize::try_from(image.width()).map_err(|_| Error::Overflow("BC7 width"))?;
    let height = usize::try_from(image.height()).map_err(|_| Error::Overflow("BC7 height"))?;
    let mut pixels = allocate_words(
        width
            .checked_mul(height)
            .ok_or(Error::Overflow("BC7 pixel count"))?,
        "BC7 block pixels",
    )?;
    let source = image.as_raw();
    let mut output_index = 0usize;
    for block_y in 0..(height / 4) {
        for block_x in 0..(width / 4) {
            for pixel_y in 0..4 {
                let row = block_y
                    .checked_mul(4)
                    .and_then(|value| value.checked_add(pixel_y))
                    .ok_or(Error::Overflow("BC7 source row"))?;
                for pixel_x in 0..4 {
                    let column = block_x
                        .checked_mul(4)
                        .and_then(|value| value.checked_add(pixel_x))
                        .ok_or(Error::Overflow("BC7 source column"))?;
                    let source_offset = row
                        .checked_mul(width)
                        .and_then(|value| value.checked_add(column))
                        .and_then(|value| value.checked_mul(4))
                        .ok_or(Error::Overflow("BC7 source offset"))?;
                    let pixel = source
                        .get(source_offset..source_offset + 4)
                        .ok_or_else(|| Error::parse("invalid BC7 source pixel"))?;
                    pixels[output_index] = u32::from_ne_bytes(
                        pixel
                            .try_into()
                            .map_err(|_| Error::parse("invalid BC7 pixel"))?,
                    );
                    output_index = output_index
                        .checked_add(1)
                        .ok_or(Error::Overflow("BC7 reordered pixel count"))?;
                }
            }
        }
    }
    if output_index != pixels.len() {
        return Err(Error::parse("BC7 block tiling did not cover the image"));
    }

    let word_count = block_count
        .checked_mul(2)
        .ok_or(Error::Overflow("BC7 output word count"))?;
    let mut compressed = allocate_u64s(word_count, "BC7 texture")?;
    let params = ctt_bc7enc_rdo::params_init(true);
    ctt_bc7enc_rdo::compress_blocks(&mut compressed, &pixels, &params);

    let mut output = allocate_bytes(output_size, "BC7 texture bytes")?;
    for (word, bytes) in compressed.iter().zip(output.chunks_exact_mut(8)) {
        bytes.copy_from_slice(&word.to_ne_bytes());
    }
    Ok(output)
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
struct CachedAstcContext {
    context: ctt_astcenc::Context,
    used: bool,
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
std::thread_local! {
    static ASTC_CONTEXTS: std::cell::RefCell<
        std::collections::HashMap<(usize, usize), CachedAstcContext>
    > = std::cell::RefCell::new(std::collections::HashMap::new());
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn encode_astc(
    image: &RgbaImage,
    block_width: usize,
    block_height: usize,
    output_size: usize,
) -> Result<Vec<u8>> {
    let mut pixels = allocate_bytes(image.as_raw().len(), "ASTC encoder input")?;
    pixels.copy_from_slice(image.as_raw());
    let plane = pixels.as_mut_ptr().cast::<std::ffi::c_void>();
    let mut planes = [plane];
    let mut astc_image = ctt_astcenc::astcenc_image {
        dim_x: image.width(),
        dim_y: image.height(),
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
    let mut output = allocate_bytes(output_size, "ASTC texture")?;

    ASTC_CONTEXTS.with(|contexts| {
        let mut contexts = contexts
            .try_borrow_mut()
            .map_err(|_| Error::stream("ASTC encoder context is already borrowed"))?;
        let key = (block_width, block_height);
        let cached = match contexts.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let block_width =
                    u32::try_from(block_width).map_err(|_| Error::Overflow("ASTC block width"))?;
                let block_height = u32::try_from(block_height)
                    .map_err(|_| Error::Overflow("ASTC block height"))?;
                let config = ctt_astcenc::config_init(
                    ctt_astcenc::astcenc_profile_ASTCENC_PRF_LDR,
                    block_width,
                    block_height,
                    1,
                    ctt_astcenc::ASTCENC_PRE_EXHAUSTIVE,
                    ctt_astcenc::ASTCENC_FLG_USE_DECODE_UNORM8,
                )
                .map_err(|error| {
                    Error::stream(format!("failed to configure ASTC encoder: {error}"))
                })?;
                let context = ctt_astcenc::Context::new(&config).map_err(|error| {
                    Error::stream(format!("failed to create ASTC encoder: {error}"))
                })?;
                entry.insert(CachedAstcContext {
                    context,
                    used: false,
                })
            }
        };
        if cached.used {
            cached
                .context
                .compress_reset()
                .map_err(|error| Error::stream(format!("failed to reset ASTC encoder: {error}")))?;
        }
        cached.used = true;
        cached
            .context
            .compress(&mut astc_image, &swizzle, &mut output)
            .map_err(|error| Error::stream(format!("failed to encode ASTC texture: {error}")))
    })?;

    // Keep the backing plane alive until the native call above has returned.
    drop(pixels);
    Ok(output)
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn encoder_layout(texture_format: TextureFormat) -> Option<(usize, usize, usize)> {
    let layout = match texture_format {
        TextureFormat::DXT1
        | TextureFormat::DXT1_CRUNCHED
        | TextureFormat::BC4
        | TextureFormat::ETC_RGB4
        | TextureFormat::ETC_RGB4_3_DS
        | TextureFormat::ETC_RGB4_CRUNCHED
        | TextureFormat::ETC2_RGB => (4, 4, 8),
        TextureFormat::DXT5
        | TextureFormat::DXT5_CRUNCHED
        | TextureFormat::BC5
        | TextureFormat::BC7
        | TextureFormat::ETC2_RGBA1
        | TextureFormat::ETC2_RGBA8
        | TextureFormat::ETC2_RGBA8_CRUNCHED => (4, 4, 16),
        format => {
            let (width, height) = astc_block_size(format)?;
            (width, height, 16)
        }
    };
    Some(layout)
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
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

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn allocate_bytes(length: usize, kind: &'static str) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind,
            requested: length,
        })?;
    output.resize(length, 0);
    Ok(output)
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn allocate_words(length: usize, kind: &'static str) -> Result<Vec<u32>> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind,
            requested: length,
        })?;
    output.resize(length, 0);
    Ok(output)
}

#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
fn allocate_u64s(length: usize, kind: &'static str) -> Result<Vec<u64>> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind,
            requested: length,
        })?;
    output.resize(length, 0);
    Ok(output)
}
