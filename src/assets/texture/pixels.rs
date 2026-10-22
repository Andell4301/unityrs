//! RGBA image validation, allocation, cropping, and row transforms.

use super::*;

/// Swaps complete RGBA rows instead of routing every pixel through the generic
/// image buffer interface.
pub(super) fn flip_vertical_rgba_in_place(image: &mut RgbaImage) {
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
pub(super) fn words_to_rgba(width: u32, height: u32, decoded: &[u32]) -> Result<RgbaImage> {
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
pub(super) fn crop_rgba(image: RgbaImage, width: u32, height: u32) -> Result<RgbaImage> {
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

pub(super) fn validate_nonempty_image(image: &RgbaImage) -> Result<()> {
    if image.width() == 0 || image.height() == 0 {
        return Err(Error::parse("cannot encode an empty texture"));
    }
    Ok(())
}

pub(super) fn validate_image_allocation(width: u32, height: u32, limits: Limits) -> Result<()> {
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

pub(super) fn require_data_len(data: &[u8], expected: usize, kind: &str) -> Result<()> {
    if data.len() < expected {
        return Err(Error::parse(format!(
            "{kind} has {} bytes, needs at least {expected}",
            data.len()
        )));
    }
    Ok(())
}

pub(super) fn image_from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<RgbaImage> {
    RgbaImage::from_raw(width, height, rgba).ok_or_else(|| {
        Error::parse(format!(
            "RGBA buffer size does not match texture dimensions {width}x{height}"
        ))
    })
}

pub(super) fn allocate_bytes(length: usize, kind: &'static str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    data.try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind,
            requested: length,
        })?;
    data.resize(length, 0);
    Ok(data)
}

pub(super) fn allocate_words(length: usize, kind: &'static str) -> Result<Vec<u32>> {
    let mut data = Vec::new();
    data.try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind,
            requested: length,
        })?;
    data.resize(length, 0);
    Ok(data)
}
