//! Image format selection and bounded encoding for textures and sprites.

use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::path::PathBuf;

use image::{DynamicImage, ImageFormat, RgbaImage};

use super::{Error, Limits, Result};

/// Keep the original extension for formats we can encode from an RGBA8 image.
/// Both the encoder and the reusable-file path must use the same decision.
pub(super) fn image_destination(mut path: PathBuf) -> (PathBuf, ImageFormat) {
    use ImageFormat::{Bmp, Gif, Jpeg, Png, Qoi, Tga, Tiff, WebP};
    let format = match path.extension().and_then(ImageFormat::from_extension) {
        Some(format @ (Png | Jpeg | Gif | WebP | Tga | Bmp | Tiff | Qoi)) => format,
        _ => {
            path.set_extension("png");
            Png
        }
    };
    (path, format)
}

pub(super) fn encode_image(
    suggested: PathBuf,
    image: RgbaImage,
    limits: Limits,
) -> Result<(PathBuf, Vec<u8>)> {
    let (path, format) = image_destination(suggested);
    if image.width() == 0 || image.height() == 0 {
        return Err(Error::parse("cannot encode an empty image"));
    }
    let bytes = image.as_raw().len();
    if bytes > limits.max_decompressed_size {
        return Err(Error::limit(
            "extracted image size",
            bytes,
            limits.max_decompressed_size,
        ));
    }

    let mut output = ImageOutput {
        bytes: Cursor::new(Vec::new()),
        limit: limits.max_decompressed_size,
        failure: None,
    };
    // DynamicImage converts RGBA to RGB when required by the encoder (JPEG).
    let result = DynamicImage::ImageRgba8(image).write_to(&mut output, format);
    // Some codecs write a trailer on drop and cannot propagate its I/O error.
    if let Some(failure) = output.failure {
        return Err(failure);
    }
    result.map_err(|error| Error::parse(format!("failed to encode {format:?}: {error}")))?;
    Ok((path, output.bytes.into_inner()))
}

/// A seekable sink allows TIFF to backfill its header. Enforce the bound at
/// each write, before growing the buffer, including writes after a seek.
struct ImageOutput {
    bytes: Cursor<Vec<u8>>,
    limit: usize,
    failure: Option<Error>,
}

impl ImageOutput {
    fn reserve_write(&mut self, len: usize) -> Result<()> {
        let end = usize::try_from(self.bytes.position())
            .ok()
            .and_then(|offset| offset.checked_add(len))
            .ok_or(Error::Overflow("encoded image size"))?;
        if end > self.limit {
            return Err(Error::limit("encoded image size", end, self.limit));
        }
        let bytes = self.bytes.get_mut();
        let capacity = bytes.capacity();
        if end > capacity {
            // BMP can write one pixel at a time. Grow in small chunks while
            // avoiding a second image's worth of unused output capacity.
            let next = capacity.saturating_add(capacity.min(64 * 1024));
            let target = end.max(next).min(self.limit);
            bytes
                .try_reserve_exact(target - bytes.len())
                .map_err(|_| Error::Allocation {
                    kind: "encoded image",
                    requested: target,
                })?;
        }
        Ok(())
    }
}

impl Write for ImageOutput {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if let Err(error) = self.reserve_write(buffer.len()) {
            self.failure.get_or_insert(error);
            return Err(io::Error::other("cannot grow encoded image"));
        }
        self.bytes.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for ImageOutput {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(pos)
    }
}
