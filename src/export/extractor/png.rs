//! Bounded PNG encoding without excess output capacity.

use image::ImageEncoder;

use super::{Error, Limits, PngEncoder, Result, Write, io};

/// A contiguous PNG sink that requests only the bytes needed for each encoder
/// write. `Vec<u8>`'s amortized growth can otherwise retain almost twice the
/// encoded payload beside the decoded RGBA image.
pub(super) struct ExactPngOutput(Vec<u8>);

impl Write for ExactPngOutput {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.reserve_exact(buffer.len());
        self.0.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn encode_png(image: &image::RgbaImage, limits: Limits) -> Result<Vec<u8>> {
    let byte_count = usize::try_from(image.width())
        .ok()
        .and_then(|width| {
            usize::try_from(image.height())
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(Error::Overflow("extracted image size"))?;
    if byte_count > limits.max_decompressed_size {
        return Err(Error::limit(
            "extracted image size",
            byte_count,
            limits.max_decompressed_size,
        ));
    }
    let mut png = ExactPngOutput(Vec::new());
    PngEncoder::new(&mut png)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|error| Error::parse(format!("failed to encode PNG: {error}")))?;
    if png.0.len() > limits.max_decompressed_size {
        return Err(Error::limit(
            "extracted PNG size",
            png.0.len(),
            limits.max_decompressed_size,
        ));
    }
    Ok(png.0)
}
