//! Decoded, alpha-merged textures shared by sprites in one extraction.

use std::borrow::Cow;

use super::{Limits, ResolvedObject, Result, RgbaImage, SerializedFile};

// A path ID alone is ambiguous across files. These addresses identify the
// resolved files in one immutably borrowed Environment and are never dereferenced.
type TextureId = (*const SerializedFile, i64);

#[derive(PartialEq, Eq)]
pub(super) struct TextureKey {
    color: TextureId,
    alpha: Option<TextureId>,
    limits: Limits,
}

impl TextureKey {
    pub(super) fn new(
        color: ResolvedObject<'_>,
        alpha: Option<ResolvedObject<'_>>,
        limits: Limits,
    ) -> Self {
        let id =
            |object: ResolvedObject<'_>| (std::ptr::from_ref(object.file), object.info.path_id);
        Self {
            color: id(color),
            alpha: alpha.map(id),
            limits,
        }
    }
}

/// The default is uncached for single-sprite public calls. An extraction owns
/// one bounded cache and discards it before the environment can change.
#[derive(Default)]
pub(crate) struct SpriteTextureCache {
    entries: Vec<(TextureKey, RgbaImage)>,
    retained: usize,
    max_bytes: usize,
    max_entries: usize,
}

impl SpriteTextureCache {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            max_bytes: limits.max_decompressed_size.min(64 * 1024 * 1024),
            max_entries: limits.max_collection_len.min(16),
            ..Self::default()
        }
    }

    pub(super) fn get_or_decode(
        &mut self,
        key: TextureKey,
        decode: impl FnOnce() -> Result<RgbaImage>,
    ) -> Result<Cow<'_, RgbaImage>> {
        if let Some(index) = self.entries.iter().rposition(|(entry, _)| *entry == key) {
            // Most recent at the end. The small entry cap bounds this scan
            // and moving an RgbaImage only moves its buffer handle.
            self.entries[index..].rotate_left(1);
        } else {
            let image = decode()?;
            let bytes = image.as_raw().capacity();
            if self.max_entries == 0 || bytes > self.max_bytes {
                return Ok(Cow::Owned(image));
            }
            while self.entries.len() >= self.max_entries || self.retained > self.max_bytes - bytes {
                self.retained -= self.entries.remove(0).1.as_raw().capacity();
            }
            // Reuse is optional. Return the decoded image on allocation failure.
            if self.entries.try_reserve(1).is_err() {
                return Ok(Cow::Owned(image));
            }
            self.entries.push((key, image));
            self.retained += bytes;
        }
        Ok(Cow::Borrowed(
            &self.entries.last().expect("cache hit or insertion").1,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    fn key(id: i64) -> TextureKey {
        TextureKey {
            color: (std::ptr::null(), id),
            alpha: None,
            limits: Limits::default(),
        }
    }

    #[test]
    fn both_cache_limits_evict_the_least_recently_used_page() -> Result<()> {
        for (bytes, count) in [(8, 16), (1024, 2)] {
            let mut cache = SpriteTextureCache::new(Limits {
                max_decompressed_size: bytes,
                max_collection_len: count,
                ..Limits::default()
            });
            let mut decodes = Vec::new();
            for id in [1, 2, 1, 3, 1, 2] {
                let image = cache.get_or_decode(key(id), || {
                    decodes.push(id);
                    Ok(RgbaImage::from_pixel(1, 1, image::Rgba([id as u8; 4])))
                })?;
                assert_eq!(image.get_pixel(0, 0).0, [id as u8; 4]);
                assert!(cache.retained <= bytes);
                assert!(cache.entries.len() <= count);
            }
            assert_eq!(decodes, [1, 2, 3, 2]);
        }
        Ok(())
    }

    #[test]
    fn failed_or_oversize_decodes_leave_cached_pages_intact() -> Result<()> {
        let mut cache = SpriteTextureCache::new(Limits {
            max_decompressed_size: 4,
            ..Limits::default()
        });
        cache.get_or_decode(key(1), || Ok(RgbaImage::new(1, 1)))?;
        assert!(
            cache
                .get_or_decode(key(2), || Err(Error::parse("test")))
                .is_err()
        );
        let image = cache.get_or_decode(key(2), || Ok(RgbaImage::new(2, 1)))?;
        assert!(matches!(image, Cow::Owned(_)));
        cache.get_or_decode(key(1), || panic!("valid cached page evicted"))?;
        Ok(())
    }
}
