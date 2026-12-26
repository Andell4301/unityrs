//! Texture payload resolution, decoding, and image replacement.

use super::*;
use crate::texture_array::Texture2DArray;
use crate::version::UnityVersion;

/// A Texture2D's identifying fields and top mip, without retaining the encoded payload.
#[derive(Debug)]
pub struct DecodedTexture2D {
    pub name: String,
    /// Raw Unity `TextureFormat` value.
    pub format: i32,
    pub image_count: i32,
    /// Absent when the texture has neither inline data nor a declared stream.
    pub image: Option<RgbaImage>,
}

struct TextureInput<'a> {
    width: i32,
    height: i32,
    format: i32,
    image_data: Cow<'a, [u8]>,
    platform_blob: Cow<'a, [u8]>,
}

fn texture_version(version: &UnityVersion) -> TextureVersion {
    (
        u32::from(version.major),
        u32::from(version.minor),
        u32::from(version.build),
        u32::from(version.type_number),
    )
}

impl<'a> ObjectRef<'a> {
    /// Decodes a Texture2D using the asset file's version and target platform.
    pub fn decode_texture2d(
        &self,
        resources: Option<&ResourceStore>,
        flip: bool,
    ) -> Result<RgbaImage> {
        let value = self.parse_value()?;
        self.decode_texture2d_from_value(&value, resources, flip)
    }

    /// Reads metadata and decodes the top mip in one pass, using this file's
    /// version, platform and limits. Set `flip` for a top-left image origin.
    ///
    /// Inline data takes precedence over the attached bundle, then `resources`.
    /// A missing or out-of-bounds declared stream returns an error. A texture
    /// with no payload still returns its metadata with `image` set to `None`.
    pub fn decode_texture2d_with_info(
        &self,
        resources: Option<&ResourceStore>,
        flip: bool,
    ) -> Result<DecodedTexture2D> {
        let value = self.parse_value()?;
        let input = self.texture_input(&value, resources, true)?;
        let format = input.format;
        let image = if input.image_data.is_empty() {
            None
        } else {
            Some(self.decode_texture_input(input, flip, self.file.limits(), false)?)
        };
        Ok(DecodedTexture2D {
            name: value.get_str("m_Name").unwrap_or_default().to_owned(),
            format,
            image_count: value.get_i32("m_ImageCount").unwrap_or(1),
            image,
        })
    }

    /// Decodes the top mip of each Texture2DArray layer in storage order,
    /// using the asset file's version, target platform and limits.
    /// Set `flip` to return each layer with a top-left origin. Streamed layers
    /// use the supplied resource store or, if omitted, the attached bundle.
    pub fn decode_texture2d_array(
        &self,
        resources: Option<&ResourceStore>,
        flip: bool,
    ) -> Result<Vec<RgbaImage>> {
        let limits = self.file.limits();
        let mut value = self.parse_value()?;
        let array = Texture2DArray::take_from_value(&mut value, limits)?;
        let platform_blob = borrow_optional_bytes(value.get("m_PlatformBlob"))?;
        let mut bundle_resources;
        let resources = if resources.is_none()
            && array.image_data.as_ref().is_none_or(Vec::is_empty)
            && let Some(bundle) = self.bundle
        {
            bundle_resources = ResourceStore::new(limits);
            bundle_resources.extend_bundle(bundle)?;
            Some(&bundle_resources)
        } else {
            resources
        };
        array.decode_images_with_limits(
            texture_version(self.unity_version()?),
            self.file.target_platform,
            (!platform_blob.is_empty()).then_some(platform_blob.as_ref()),
            flip,
            resources,
            limits,
        )
    }

    /// Decodes every serialized Texture2D mip level, largest to smallest.
    pub fn decode_texture2d_mipmaps(
        &self,
        resources: Option<&ResourceStore>,
        flip: bool,
    ) -> Result<Vec<RgbaImage>> {
        self.decode_texture2d_mipmaps_from(resources, flip, 0)
    }

    /// Decodes the suffix beginning at the given serialized mip level (zero is
    /// the largest). Skipped levels still participate in payload validation.
    pub fn decode_texture2d_mipmaps_from(
        &self,
        resources: Option<&ResourceStore>,
        flip: bool,
        first_level: usize,
    ) -> Result<Vec<RgbaImage>> {
        let value = self.parse_value()?;
        let texture = match resources {
            Some(resources) => self.texture2d_from_value_with_resources(&value, resources)?,
            None => self.texture2d_from_value(&value)?,
        };
        texture.decode_mipmaps_from(
            texture_version(self.unity_version()?),
            self.file.target_platform,
            flip,
            first_level,
        )
    }

    pub(crate) fn decode_texture2d_from_value(
        &self,
        value: &Value,
        resources: Option<&ResourceStore>,
        flip: bool,
    ) -> Result<RgbaImage> {
        let input = self.texture_input(value, resources, false)?;
        self.decode_texture_input(input, flip, self.file.limits(), false)
    }

    pub(crate) fn decode_texture2d_with_limits(
        &self,
        resources: Option<&ResourceStore>,
        flip: bool,
        limits: Limits,
    ) -> Result<RgbaImage> {
        let value = self.parse_value()?;
        let input = self.texture_input(&value, resources, false)?;
        self.decode_texture_input(input, flip, limits, true)
    }

    fn texture_input<'b>(
        &'b self,
        value: &'b Value,
        resources: Option<&'b ResourceStore>,
        require_stream: bool,
    ) -> Result<TextureInput<'b>> {
        ensure_object_root(value)?;
        let mut image_data =
            borrow_optional_bytes(value.get("image_data").or_else(|| value.get("image data")))?;

        let stream = value.get("m_StreamData");
        let stream_path = stream
            .and_then(|stream| stream.get_str("path"))
            .unwrap_or("");
        let stream_offset = stream
            .and_then(|stream| stream.get_u64("offset"))
            .unwrap_or(0);
        let stream_size = stream
            .and_then(|stream| stream.get_u64("size"))
            .unwrap_or(0);
        let is_streamed = !stream_path.is_empty() && stream_size > 0;

        if image_data.is_empty()
            && is_streamed
            && let Some(bundle) = self.bundle
        {
            let offset = usize::try_from(stream_offset)
                .map_err(|_| Error::Overflow("texture stream offset"))?;
            let size =
                usize::try_from(stream_size).map_err(|_| Error::Overflow("texture stream size"))?;
            match bundle.resolve_stream_slice(stream_path, offset, size) {
                Ok(data) => image_data = Cow::Borrowed(data),
                Err(error) if require_stream && resources.is_none() => return Err(error),
                Err(error) => warn!(
                    "texture '{}': stream resolution failed: {}",
                    value.get_str("m_Name").unwrap_or(""),
                    error
                ),
            }
        }
        // Preserve the owned conversion path's error ordering: bundle stream
        // resolution precedes platform-blob conversion, while ResourceStore
        // fallback follows it.
        let platform_blob = borrow_optional_bytes(value.get("m_PlatformBlob"))?;
        if image_data.is_empty() && stream_size > 0 {
            if !stream_path.is_empty()
                && let Some(resources) = resources
            {
                let slice =
                    resources.resolve(stream_path.as_bytes(), stream_offset, stream_size)?;
                image_data = Cow::Borrowed(slice.data());
            } else if require_stream {
                return Err(Error::stream(format!(
                    "unresolved Texture2D stream {stream_path:?}"
                )));
            }
        }
        Ok(TextureInput {
            width: value.get_i32("m_Width").unwrap_or(0),
            height: value.get_i32("m_Height").unwrap_or(0),
            format: value.get_i32("m_TextureFormat").unwrap_or(0),
            image_data,
            platform_blob,
        })
    }

    fn decode_texture_input(
        &self,
        input: TextureInput<'_>,
        flip: bool,
        limits: Limits,
        enforce_input_limit: bool,
    ) -> Result<RgbaImage> {
        let TextureInput {
            width,
            height,
            format,
            image_data,
            platform_blob,
        } = input;
        if enforce_input_limit && image_data.len() > limits.max_input_size {
            return Err(Error::limit(
                "Sprite texture data",
                image_data.len(),
                limits.max_input_size,
            ));
        }

        let dimensions = || -> Result<(u32, u32)> {
            let width = u32::try_from(width)
                .map_err(|_| Error::parse(format!("negative texture width {width}")))?;
            let height = u32::try_from(height)
                .map_err(|_| Error::parse(format!("negative texture height {height}")))?;
            Ok((width, height))
        };
        let (width, height, version) = if enforce_input_limit {
            let (width, height) = dimensions()?;
            let version = self.file.parsed_unity_version.as_ref().ok_or_else(|| {
                Error::parse(format!(
                    "Texture2D source has no parseable Unity version: {:?}",
                    self.file.unity_version.to_string_lossy()
                ))
            })?;
            (width, height, version)
        } else {
            let version = self.unity_version()?;
            let (width, height) = dimensions()?;
            (width, height, version)
        };
        parse_image_data_with_limits(
            &image_data,
            width,
            height,
            TextureFormat::from(format),
            texture_version(version),
            self.file.target_platform,
            (!platform_blob.is_empty()).then_some(platform_blob.as_ref()),
            flip,
            limits,
        )
    }

    pub(super) fn texture2d_from_value(&self, value: &Value) -> Result<Texture2DData> {
        extract_texture2d(value, self.bundle)
    }

    pub(super) fn texture2d_from_value_with_resources(
        &self,
        value: &Value,
        resources: &ResourceStore,
    ) -> Result<Texture2DData> {
        let mut texture = self.texture2d_from_value(value)?;
        texture.resolve_stream(resources)?;
        Ok(texture)
    }

    pub(super) fn unity_version(&self) -> Result<&UnityVersion> {
        self.file.parsed_unity_version.as_ref().ok_or_else(|| {
            Error::parse(format!(
                "asset file has no parseable Unity version: {:?}",
                self.file.unity_version.to_string_lossy()
            ))
        })
    }
}
pub struct Texture2DData {
    pub name: String,
    pub width: i32,
    pub height: i32,
    /// Raw Unity `TextureFormat` value.
    pub format: i32,
    pub image_count: i32,
    pub mip_map: Option<bool>,
    pub mip_count: Option<i32>,
    pub complete_image_size: Option<u32>,
    pub color_space: Option<i32>,
    pub platform_blob: Vec<u8>,
    /// Encoded pixel data.
    pub image_data: Vec<u8>,
    pub stream_path: String,
    pub stream_offset: u64,
    pub stream_size: u64,
}

impl Texture2DData {
    pub fn is_streamed(&self) -> bool {
        !self.stream_path.is_empty() && self.stream_size > 0
    }

    pub fn resolve_stream(&mut self, resources: &ResourceStore) -> Result<()> {
        if !self.image_data.is_empty() || !self.is_streamed() {
            return Ok(());
        }
        let data = resources
            .resolve(
                self.stream_path.as_bytes(),
                self.stream_offset,
                self.stream_size,
            )?
            .data();
        self.image_data = copy_bytes(data, "streamed Texture2D data")?;
        Ok(())
    }

    pub fn decode(
        &self,
        version: TextureVersion,
        platform: BuildTarget,
        flip: bool,
    ) -> Result<RgbaImage> {
        let width = u32::try_from(self.width)
            .map_err(|_| Error::parse(format!("negative texture width {}", self.width)))?;
        let height = u32::try_from(self.height)
            .map_err(|_| Error::parse(format!("negative texture height {}", self.height)))?;
        parse_image_data(
            &self.image_data,
            width,
            height,
            TextureFormat::from(self.format),
            version,
            platform,
            (!self.platform_blob.is_empty()).then_some(self.platform_blob.as_slice()),
            flip,
        )
    }

    /// Decodes the complete, sequential mip chain for a single-image
    /// Texture2D. Crunch and Switch block-linear multi-mip layouts remain
    /// fail-closed because their per-level byte ranges are not independently
    /// addressable by the existing decoder.
    pub fn decode_mipmaps(
        &self,
        version: TextureVersion,
        platform: BuildTarget,
        flip: bool,
    ) -> Result<Vec<RgbaImage>> {
        self.decode_mipmaps_from(version, platform, flip, 0)
    }

    /// Decodes first_level through the smallest serialized level. Every level's
    /// byte range is checked, including those skipped before the returned suffix.
    pub fn decode_mipmaps_from(
        &self,
        version: TextureVersion,
        platform: BuildTarget,
        flip: bool,
        first_level: usize,
    ) -> Result<Vec<RgbaImage>> {
        let width = u32::try_from(self.width)
            .map_err(|_| Error::parse(format!("negative texture width {}", self.width)))?;
        let height = u32::try_from(self.height)
            .map_err(|_| Error::parse(format!("negative texture height {}", self.height)))?;
        let mip_count = self.mip_count.unwrap_or(1);
        let mip_count = usize::try_from(mip_count)
            .map_err(|_| Error::parse(format!("invalid Texture2D mip count {mip_count}")))?;
        if mip_count == 0 {
            return Err(Error::parse("Texture2D mip count must be at least one"));
        }
        if first_level >= mip_count {
            return Err(Error::parse(format!(
                "Texture2D first mip level {first_level} is outside the {mip_count}-level chain"
            )));
        }
        if self.image_count != 1 {
            return Err(Error::unsupported(format!(
                "Texture2D mip decoding for image count {}",
                self.image_count
            )));
        }
        let mut maximum_mips = 1usize;
        let mut maximum_dimension = width.max(height);
        while maximum_dimension > 1 {
            maximum_dimension = (maximum_dimension / 2).max(1);
            maximum_mips = maximum_mips
                .checked_add(1)
                .ok_or(Error::Overflow("Texture2D mip count"))?;
        }
        if mip_count > maximum_mips {
            return Err(Error::parse(format!(
                "Texture2D has {mip_count} mips but {width}x{height} permits at most {maximum_mips}"
            )));
        }
        if mip_count == 1 {
            return self
                .decode(version, platform, flip)
                .map(|image| vec![image]);
        }
        let platform_blob =
            (!self.platform_blob.is_empty()).then_some(self.platform_blob.as_slice());
        if TextureSwizzler::is_switch_swizzled(platform, platform_blob)? {
            return Err(Error::unsupported(
                "multi-mip Switch block-linear Texture2D decoding",
            ));
        }
        let texture_format = TextureFormat::from(self.format);
        let mut images = Vec::with_capacity(mip_count - first_level);
        let mut offset = 0usize;
        let mut mip_width = width;
        let mut mip_height = height;
        for level in 0..mip_count {
            let level_size = expected_level_data_size(mip_width, mip_height, texture_format)?
                .ok_or_else(|| Error::unsupported("multi-mip Crunch Texture2D decoding"))?;
            let end = offset
                .checked_add(level_size)
                .ok_or(Error::Overflow("Texture2D mip data range"))?;
            let data = self.image_data.get(offset..end).ok_or_else(|| {
                Error::parse(format!(
                    "Texture2D mip {level} needs byte range {offset}..{end}, but only {} bytes are available",
                    self.image_data.len()
                ))
            })?;
            if level >= first_level {
                images.push(parse_image_data(
                    data,
                    mip_width,
                    mip_height,
                    texture_format,
                    version,
                    platform,
                    platform_blob,
                    flip,
                )?);
            }
            offset = end;
            mip_width = (mip_width / 2).max(1);
            mip_height = (mip_height / 2).max(1);
        }
        if let Some(complete_size) = self.complete_image_size
            && usize::try_from(complete_size).ok() != Some(offset)
        {
            return Err(Error::parse(format!(
                "Texture2D decoded mip chain uses {offset} bytes but m_CompleteImageSize is {complete_size}"
            )));
        }
        Ok(images)
    }

    pub fn replace_image(
        &mut self,
        image: &RgbaImage,
        target_format: TextureFormat,
        platform: BuildTarget,
        flip: bool,
    ) -> Result<()> {
        self.replace_image_with_mipmaps(image, target_format, platform, flip, 1)
    }

    pub fn replace_image_with_encoder(
        &mut self,
        image: &RgbaImage,
        target_format: TextureFormat,
        platform: BuildTarget,
        flip: bool,
        encoder: &dyn TextureEncoder,
    ) -> Result<()> {
        self.replace_image_with_mipmaps_and_encoder(
            image,
            target_format,
            platform,
            flip,
            1,
            encoder,
        )
    }

    /// Replaces the image and builds up to `mipmap_count` levels. Levels
    /// smaller than 4x4 are omitted.
    pub fn replace_image_with_mipmaps(
        &mut self,
        image: &RgbaImage,
        target_format: TextureFormat,
        platform: BuildTarget,
        flip: bool,
        mipmap_count: u32,
    ) -> Result<()> {
        self.replace_image_with_mipmaps_inner(
            image,
            target_format,
            platform,
            flip,
            mipmap_count,
            None,
        )
    }

    pub fn replace_image_with_mipmaps_and_encoder(
        &mut self,
        image: &RgbaImage,
        target_format: TextureFormat,
        platform: BuildTarget,
        flip: bool,
        mipmap_count: u32,
        encoder: &dyn TextureEncoder,
    ) -> Result<()> {
        self.replace_image_with_mipmaps_inner(
            image,
            target_format,
            platform,
            flip,
            mipmap_count,
            Some(encoder),
        )
    }

    fn replace_image_with_mipmaps_inner(
        &mut self,
        image: &RgbaImage,
        target_format: TextureFormat,
        platform: BuildTarget,
        flip: bool,
        mipmap_count: u32,
        encoder: Option<&dyn TextureEncoder>,
    ) -> Result<()> {
        if mipmap_count == 0 {
            return Err(Error::parse("Texture2D mipmap count must be at least one"));
        }
        let limits = Limits::default();
        let platform_blob =
            (!self.platform_blob.is_empty()).then_some(self.platform_blob.as_slice());
        let (mut data, format) = image_to_texture2d_with_limits_and_encoder(
            image,
            target_format,
            platform,
            platform_blob,
            flip,
            limits,
            encoder,
        )?;
        let mut actual_mipmap_count = 1u32;
        let mut width = image.width();
        let mut height = image.height();
        let mut level = None;
        for _ in 1..mipmap_count {
            width /= 2;
            height /= 2;
            if width < 4 || height < 4 {
                break;
            }
            let resized = image::imageops::resize(
                level.as_ref().unwrap_or(image),
                width,
                height,
                image::imageops::FilterType::CatmullRom,
            );
            let (encoded, encoded_format) = image_to_texture2d_with_limits_and_encoder(
                &resized,
                target_format,
                platform,
                platform_blob,
                flip,
                limits,
                encoder,
            )?;
            if encoded_format != format {
                return Err(Error::parse(
                    "Texture2D mip levels selected inconsistent texture formats",
                ));
            }
            data.try_reserve(encoded.len())
                .map_err(|_| Error::Allocation {
                    kind: "Texture2D mipmap data",
                    requested: encoded.len(),
                })?;
            data.extend_from_slice(&encoded);
            actual_mipmap_count = actual_mipmap_count
                .checked_add(1)
                .ok_or(Error::Overflow("Texture2D mipmap count"))?;
            level = Some(resized);
        }
        self.width = i32::try_from(image.width()).map_err(|_| Error::Overflow("texture width"))?;
        self.height =
            i32::try_from(image.height()).map_err(|_| Error::Overflow("texture height"))?;
        self.complete_image_size =
            Some(u32::try_from(data.len()).map_err(|_| Error::Overflow("texture image size"))?);
        self.mip_map = Some(actual_mipmap_count > 1);
        self.mip_count = Some(
            i32::try_from(actual_mipmap_count)
                .map_err(|_| Error::Overflow("Texture2D mipmap count"))?,
        );
        self.format = format.0;
        self.image_data = data;
        self.stream_path.clear();
        self.stream_offset = 0;
        self.stream_size = 0;
        Ok(())
    }

    /// Copies the edited fields into a dynamic Texture2D value for
    /// [`SerializedFile::write_object_value`].
    pub fn apply_to_value(&self, root: &mut Value) -> Result<()> {
        for (name, value) in [
            ("m_Width", Value::Int(i64::from(self.width))),
            ("m_Height", Value::Int(i64::from(self.height))),
            ("m_TextureFormat", Value::Int(i64::from(self.format))),
            ("m_ImageCount", Value::Int(i64::from(self.image_count))),
        ] {
            if !root.set(name, value) {
                return Err(Error::parse("Texture2D value root is not a struct"));
            }
        }
        if root.get("m_MipCount").is_some()
            && let Some(mip_count) = self.mip_count
        {
            root.set("m_MipCount", Value::Int(i64::from(mip_count)));
        }
        if root.get("m_MipMap").is_some()
            && let Some(mip_map) = self.mip_map
        {
            root.set("m_MipMap", Value::Bool(mip_map));
        }
        if root.get("m_CompleteImageSize").is_some()
            && let Some(size) = self.complete_image_size
        {
            root.set("m_CompleteImageSize", Value::UInt(u64::from(size)));
        }
        if root.get("m_ColorSpace").is_some()
            && let Some(color_space) = self.color_space
        {
            root.set("m_ColorSpace", Value::Int(i64::from(color_space)));
        }
        if root.get("m_PlatformBlob").is_some() {
            root.set("m_PlatformBlob", Value::Bytes(self.platform_blob.clone()));
        }
        let image_field = if root.get("image_data").is_some() {
            "image_data"
        } else if root.get("image data").is_some() {
            "image data"
        } else {
            return Err(Error::parse("Texture2D value has no image data field"));
        };
        root.set(image_field, Value::Bytes(self.image_data.clone()));
        if let Some(stream) = root.get_mut("m_StreamData") {
            if stream.get("path").is_some() {
                stream.set("path", Value::String(self.stream_path.clone().into()));
            }
            if stream.get("offset").is_some() {
                stream.set("offset", Value::UInt(self.stream_offset));
            }
            if stream.get("size").is_some() {
                stream.set("size", Value::UInt(self.stream_size));
            }
        }
        Ok(())
    }
}
fn extract_texture2d(value: &Value, bundle: Option<&UnityBundle>) -> Result<Texture2DData> {
    ensure_object_root(value)?;
    let name = value
        .get("m_Name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let width = value.get("m_Width").and_then(|v| v.as_i32()).unwrap_or(0);
    let height = value.get("m_Height").and_then(|v| v.as_i32()).unwrap_or(0);
    let format = value
        .get("m_TextureFormat")
        .and_then(|v| v.as_i32())
        .unwrap_or(0);
    let image_count = value
        .get("m_ImageCount")
        .and_then(|v| v.as_i32())
        .unwrap_or(1);

    let mut image_data = value
        .get("image_data")
        .or_else(|| value.get("image data"))
        .map(Value::try_to_bytes)
        .transpose()?
        .flatten()
        .unwrap_or_default();

    let mut stream_path = String::new();
    let mut stream_offset = 0u64;
    let mut stream_size = 0u64;

    if let Some(sd) = value.get("m_StreamData") {
        stream_path = sd
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        stream_offset = sd.get("offset").and_then(Value::as_u64).unwrap_or(0);
        stream_size = sd.get("size").and_then(Value::as_u64).unwrap_or(0);
    }

    if image_data.is_empty()
        && stream_size > 0
        && !stream_path.is_empty()
        && let Some(bundle) = bundle
    {
        let offset =
            usize::try_from(stream_offset).map_err(|_| Error::Overflow("texture stream offset"))?;
        let size =
            usize::try_from(stream_size).map_err(|_| Error::Overflow("texture stream size"))?;
        match bundle.resolve_stream(&stream_path, offset, size) {
            Ok(data) => image_data = data,
            Err(e) => warn!("texture '{}': stream resolution failed: {}", name, e),
        }
    }

    Ok(Texture2DData {
        name,
        width,
        height,
        format,
        image_count,
        mip_count: value.get("m_MipCount").and_then(Value::as_i32),
        mip_map: value.get("m_MipMap").and_then(Value::as_bool),
        complete_image_size: value.get("m_CompleteImageSize").and_then(Value::as_u32),
        color_space: value.get("m_ColorSpace").and_then(Value::as_i32),
        platform_blob: value
            .get("m_PlatformBlob")
            .map(Value::try_to_bytes)
            .transpose()?
            .flatten()
            .unwrap_or_default(),
        image_data,
        stream_path,
        stream_offset,
        stream_size,
    })
}

pub(super) fn borrow_optional_bytes(value: Option<&Value>) -> Result<Cow<'_, [u8]>> {
    match value {
        Some(Value::Bytes(bytes)) => Ok(Cow::Borrowed(bytes)),
        Some(value) => match value.try_to_bytes()? {
            Some(bytes) => Ok(Cow::Owned(bytes)),
            None => Ok(Cow::Borrowed(&[][..])),
        },
        None => Ok(Cow::Borrowed(&[][..])),
    }
}
