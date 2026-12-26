//! Checked image allocation, alpha merging, cropping, and packing transforms.

use super::*;

pub(super) fn validate_existing_image(
    image: &RgbaImage,
    limits: Limits,
    kind: &'static str,
) -> Result<()> {
    let pixels = image_pixel_count(image.width(), image.height())?;
    check_limit(kind, pixels, limits.max_array_len)?;
    let bytes = pixels
        .checked_mul(4)
        .ok_or(Error::Overflow("RGBA image byte count"))?;
    check_limit(kind, bytes, limits.max_decompressed_size)
}

pub(super) fn new_rgba_image(
    width: u32,
    height: u32,
    limits: Limits,
    kind: &'static str,
) -> Result<RgbaImage> {
    let pixels = image_pixel_count(width, height)?;
    check_limit(kind, pixels, limits.max_array_len)?;
    let bytes = pixels
        .checked_mul(4)
        .ok_or(Error::Overflow("RGBA image byte count"))?;
    check_limit(kind, bytes, limits.max_decompressed_size)?;
    let mut data = Vec::new();
    data.try_reserve_exact(bytes)
        .map_err(|_| Error::Allocation {
            kind,
            requested: bytes,
        })?;
    data.resize(bytes, 0);
    RgbaImage::from_raw(width, height, data)
        .ok_or_else(|| Error::parse(format!("invalid {kind} dimensions {width}x{height}")))
}

pub(super) fn image_pixel_count(width: u32, height: u32) -> Result<usize> {
    let width = usize::try_from(width).map_err(|_| Error::Overflow("image width"))?;
    let height = usize::try_from(height).map_err(|_| Error::Overflow("image height"))?;
    width
        .checked_mul(height)
        .ok_or(Error::Overflow("image pixel count"))
}

pub(super) fn merge_alpha_texture(
    texture: &RgbaImage,
    alpha_texture: Option<&RgbaImage>,
    limits: Limits,
) -> Result<Option<RgbaImage>> {
    let Some(alpha_texture) = alpha_texture else {
        return Ok(None);
    };
    let mut merged = new_rgba_image(
        texture.width(),
        texture.height(),
        limits,
        "Sprite merged texture",
    )?;
    // An ImageBuffer may have spare bytes beyond the last pixel.
    let source = texture
        .as_raw()
        .get(..merged.as_raw().len())
        .ok_or_else(|| Error::parse("Sprite texture is truncated"))?;
    merged.as_mut().copy_from_slice(source);
    apply_alpha_texture(&mut merged, alpha_texture, limits)?;
    Ok(Some(merged))
}

pub(super) fn apply_alpha_texture(
    texture: &mut RgbaImage,
    alpha_texture: &RgbaImage,
    limits: Limits,
) -> Result<()> {
    validate_existing_image(alpha_texture, limits, "Sprite alpha texture")?;
    if texture.dimensions() != alpha_texture.dimensions() {
        return Err(Error::parse(format!(
            "Sprite texture is {}x{}, but alpha texture is {}x{}",
            texture.width(),
            texture.height(),
            alpha_texture.width(),
            alpha_texture.height()
        )));
    }
    for (pixel, alpha) in texture.pixels_mut().zip(alpha_texture.pixels()) {
        pixel[3] = alpha[0];
    }
    Ok(())
}

pub(super) fn crop_image(image: &RgbaImage, rect: PixelRect, limits: Limits) -> Result<RgbaImage> {
    let end_x = rect
        .x
        .checked_add(rect.width)
        .ok_or(Error::Overflow("Sprite crop x range"))?;
    let end_y = rect
        .y
        .checked_add(rect.height)
        .ok_or(Error::Overflow("Sprite crop y range"))?;
    if end_x > image.width() || end_y > image.height() {
        return Err(Error::parse("Sprite crop exceeds source texture"));
    }
    let mut cropped = new_rgba_image(rect.width, rect.height, limits, "Sprite crop")?;
    if rect.width == 0 || rect.height == 0 {
        return Ok(cropped);
    }
    let source_row_bytes = usize::try_from(image.width())
        .map_err(|_| Error::Overflow("Sprite crop source width"))?
        .checked_mul(4)
        .ok_or(Error::Overflow("Sprite crop source row"))?;
    let crop_row_bytes = usize::try_from(rect.width)
        .map_err(|_| Error::Overflow("Sprite crop width"))?
        .checked_mul(4)
        .ok_or(Error::Overflow("Sprite crop row"))?;
    let x_offset = usize::try_from(rect.x)
        .map_err(|_| Error::Overflow("Sprite crop x"))?
        .checked_mul(4)
        .ok_or(Error::Overflow("Sprite crop x offset"))?;
    let first_row = usize::try_from(rect.y)
        .map_err(|_| Error::Overflow("Sprite crop y"))?
        .checked_mul(source_row_bytes)
        .ok_or(Error::Overflow("Sprite crop y offset"))?;
    let source = image.as_raw();
    for (row, destination) in cropped
        .as_mut()
        .chunks_exact_mut(crop_row_bytes)
        .enumerate()
    {
        let source_start = row
            .checked_mul(source_row_bytes)
            .and_then(|offset| offset.checked_add(first_row))
            .and_then(|offset| offset.checked_add(x_offset))
            .ok_or(Error::Overflow("Sprite crop source offset"))?;
        let source_end = source_start
            .checked_add(crop_row_bytes)
            .ok_or(Error::Overflow("Sprite crop source range"))?;
        let source_row = source
            .get(source_start..source_end)
            .ok_or_else(|| Error::parse("Sprite crop source row is truncated"))?;
        destination.copy_from_slice(source_row);
    }
    Ok(cropped)
}

pub(super) fn apply_packing_rotation(
    mut image: RgbaImage,
    rotation: SpritePackingRotation,
    limits: Limits,
) -> Result<RgbaImage> {
    match rotation {
        value if value == SpritePackingRotation::K_SPR_FLIP_HORIZONTAL => {
            flip_horizontal_in_place(&mut image);
        }
        value if value == SpritePackingRotation::K_SPR_FLIP_VERTICAL => {
            flip_vertical_in_place(&mut image);
        }
        value if value == SpritePackingRotation::K_SPR_ROTATE180 => {
            flip_horizontal_in_place(&mut image);
            flip_vertical_in_place(&mut image);
        }
        value if value == SpritePackingRotation::K_SPR_ROTATE90 => {
            image = rotate_clockwise_90(&image, limits)?;
        }
        _ => {}
    }
    Ok(image)
}

fn flip_horizontal_in_place(image: &mut RgbaImage) {
    image::imageops::flip_horizontal_in_place(image);
}

pub(super) fn flip_vertical_in_place(image: &mut RgbaImage) {
    image::imageops::flip_vertical_in_place(image);
}

fn rotate_clockwise_90(image: &RgbaImage, limits: Limits) -> Result<RgbaImage> {
    let mut rotated = new_rgba_image(
        image.height(),
        image.width(),
        limits,
        "Sprite packed rotation",
    )?;
    for source_y in 0..image.height() {
        for source_x in 0..image.width() {
            let destination_x = image
                .height()
                .checked_sub(1)
                .and_then(|value| value.checked_sub(source_y))
                .ok_or(Error::Overflow("Sprite packed rotation x"))?;
            let destination_y = source_x;
            let pixel = *checked_pixel(image, source_x, source_y, "Sprite packed rotation")?;
            *checked_pixel_mut(
                &mut rotated,
                destination_x,
                destination_y,
                "Sprite packed rotation",
            )? = pixel;
        }
    }
    Ok(rotated)
}

pub(super) fn checked_pixel<'a>(
    image: &'a RgbaImage,
    x: u32,
    y: u32,
    kind: &'static str,
) -> Result<&'a Rgba<u8>> {
    image
        .get_pixel_checked(x, y)
        .ok_or_else(|| Error::parse(format!("{kind} pixel ({x}, {y}) is out of bounds")))
}

pub(super) fn checked_pixel_mut<'a>(
    image: &'a mut RgbaImage,
    x: u32,
    y: u32,
    kind: &'static str,
) -> Result<&'a mut Rgba<u8>> {
    image
        .get_pixel_mut_checked(x, y)
        .ok_or_else(|| Error::parse(format!("{kind} pixel ({x}, {y}) is out of bounds")))
}
