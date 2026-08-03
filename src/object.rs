//! Typed accessors for serialized Unity objects.

use super::audio::AudioClip;
use super::bundle::UnityBundle;
use super::container::AssetContainer;
use super::enums::{BuildTarget, TextureFormat};
use super::environment::Environment;
use super::error::{Error, Result};
use super::limits::{Limits, copy_bytes};
use super::mesh::Mesh;
use super::resource::ResourceStore;
use super::serialized::{ObjectInfo, SerializedFile};
use super::shader::export_shader;
use super::texture::{
    TextureEncoder, TextureSwizzler, TextureVersion, expected_level_data_size,
    image_to_texture2d_with_limits_and_encoder, parse_image_data, parse_image_data_with_limits,
};
use super::typetree::{CodecOptions, deserialize_with_options};
use super::value::{UnityString, Value};
use image::RgbaImage;
use indexmap::IndexMap;
use std::borrow::Cow;
use tracing::warn;

pub struct ObjectRef<'a> {
    pub info: &'a ObjectInfo,
    file: &'a SerializedFile,
    bundle: Option<&'a UnityBundle>,
}

impl<'a> ObjectRef<'a> {
    pub fn new(
        info: &'a ObjectInfo,
        file: &'a SerializedFile,
        bundle: Option<&'a UnityBundle>,
    ) -> Self {
        Self { info, file, bundle }
    }

    pub fn path_id(&self) -> i64 {
        self.info.path_id
    }
    pub fn class_id(&self) -> i32 {
        self.info.class_id
    }

    pub const fn serialized_file(&self) -> &'a SerializedFile {
        self.file
    }

    pub const fn bundle(&self) -> Option<&'a UnityBundle> {
        self.bundle
    }

    /// Looks up this object's AssetBundle container path.
    ///
    /// Every loaded asset file contributes its `m_Container`, including
    /// dependency-only CABs: direct entries use last-write-wins, preload
    /// entries use first-write-wins and never replace a direct entry, and
    /// entries whose pointer does not resolve to this object are skipped. The
    /// environment is required because an [`ObjectRef`] may come from a
    /// standalone [`SerializedFile`].
    pub fn container(&self, environment: &Environment) -> Result<Option<UnityString>> {
        environment.container_path_for(self.file, self.info.path_id)
    }

    pub fn raw_data(&self) -> Result<&[u8]> {
        self.info.raw_data()
    }

    /// Reads only the leading fields of the object schema, stopping once
    /// `m_Name` (or `name`) has been decoded. Objects whose root schema has no
    /// `m_Name` or `name` field return `None` without deserializing the
    /// payload.
    pub fn peek_name(&self) -> Result<Option<crate::value::UnityString>> {
        let data = self.file.object_data(self.info)?;
        let tree = self.file.type_tree(self.info).ok_or_else(|| {
            Error::parse(format!(
                "no typetree for object path_id={} class_id={}",
                self.info.path_id, self.info.type_id
            ))
        })?;
        let Some(root) = tree.root() else {
            return Ok(None);
        };
        let Some(name_index) = root
            .children
            .iter()
            .position(|child| child.name_is("m_Name") || child.name_is("name"))
        else {
            return Ok(None);
        };
        let mut prefix_root = root.clone();
        prefix_root.children.truncate(name_index.saturating_add(1));
        let prefix_tree = crate::typetree::TypeTree {
            nodes: vec![prefix_root],
        };
        let value = deserialize_with_options(
            data,
            self.file.byte_order,
            &prefix_tree,
            CodecOptions {
                limits: self.file.limits(),
                require_exact_consumption: false,
                referenced_types: Some(self.file),
            },
        )?;
        Ok(value
            .get("m_Name")
            .or_else(|| value.get("name"))
            .and_then(Value::as_unity_string)
            .cloned())
    }

    /// Deserializes the full TypeTree into a field map.
    pub fn parse(&self) -> Result<IndexMap<String, Value>> {
        self.parse_value()?
            .try_into_object_map()?
            .ok_or_else(|| Error::parse("object TypeTree root did not deserialize to a struct"))
    }

    /// Deserializes against a caller-supplied TypeTree instead of the one
    /// stored in the file.
    pub fn parse_with_type_tree(
        &self,
        tree: &crate::typetree::TypeTree,
        require_exact_consumption: bool,
    ) -> Result<IndexMap<String, Value>> {
        self.parse_value_with_type_tree(tree, require_exact_consumption)?
            .try_into_object_map()?
            .ok_or_else(|| Error::parse("object TypeTree root did not deserialize to a struct"))
    }

    /// Deserializes the full TypeTree without dropping duplicate root fields.
    pub fn parse_value(&self) -> Result<Value> {
        let tree = self.file.type_tree(self.info).ok_or_else(|| {
            Error::parse(format!(
                "no typetree for object path_id={} class_id={}",
                self.info.path_id, self.info.type_id
            ))
        })?;
        self.parse_value_with_type_tree(tree, true)
    }

    /// Deserializes against a caller-supplied schema instead of the file's.
    /// With `require_exact_consumption` disabled, the TypeTree may leave
    /// trailing object bytes unread instead of erroring.
    pub fn parse_value_with_type_tree(
        &self,
        tree: &crate::typetree::TypeTree,
        require_exact_consumption: bool,
    ) -> Result<Value> {
        let data = self.file.object_data(self.info)?;
        deserialize_with_options(
            data,
            self.file.byte_order,
            tree,
            CodecOptions {
                limits: self.file.limits(),
                require_exact_consumption,
                referenced_types: Some(self.file),
            },
        )
    }

    pub fn as_texture2d(&self) -> Result<Texture2DData> {
        let value = self.parse_value()?;
        self.texture2d_from_value(&value)
    }

    pub fn as_texture2d_with_resources(&self, resources: &ResourceStore) -> Result<Texture2DData> {
        let value = self.parse_value()?;
        self.texture2d_from_value_with_resources(&value, resources)
    }

    pub fn as_text_asset(&self) -> Result<TextAssetData> {
        let value = self.parse_value()?;
        self.text_asset_from_value(&value)
    }

    pub(crate) fn text_asset_from_value(&self, value: &Value) -> Result<TextAssetData> {
        ensure_object_root(value)?;
        let script = match value.get("m_Script") {
            Some(value @ (Value::Bytes(_) | Value::Array(_))) => {
                value.try_to_bytes()?.unwrap_or_default()
            }
            Some(Value::String(s)) => copy_bytes(s.as_bytes(), "TextAsset script")?,
            _ => Vec::new(),
        };
        Ok(TextAssetData {
            name: value
                .get("m_Name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            script,
        })
    }

    pub fn as_mono_behaviour(&self) -> Result<MonoBehaviourData> {
        let props = self.parse()?;
        Ok(MonoBehaviourData { props })
    }

    pub fn as_game_object(&self) -> Result<GameObjectData> {
        let props = self.parse()?;
        let name = props
            .get("m_Name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut component_path_ids = Vec::new();
        if let Some(v) = props.get("m_Component") {
            collect_path_ids(v, &mut component_path_ids);
        }
        Ok(GameObjectData {
            name,
            component_path_ids,
        })
    }

    pub fn as_font(&self) -> Result<FontData> {
        let value = self.parse_value()?;
        self.font_from_value(&value)
    }

    pub(crate) fn font_from_value(&self, value: &Value) -> Result<FontData> {
        ensure_object_root(value)?;
        Ok(FontData {
            name: value
                .get("m_Name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            font_data: value
                .get("m_FontData")
                .map(Value::try_to_bytes)
                .transpose()?
                .flatten()
                .unwrap_or_default(),
        })
    }

    pub fn as_audio_clip(&self) -> Result<AudioClip> {
        AudioClip::from_value(&self.parse_value()?)
    }

    pub fn as_asset_container(&self) -> Result<AssetContainer> {
        AssetContainer::from_asset_bundle_with_limits(&self.parse_value()?, &self.file.limits())
    }

    /// Decodes a Mesh and resolves streamed vertex data from its bundle.
    pub fn as_mesh(&self) -> Result<Mesh> {
        let value = self.parse_value()?;
        let streamed = match (mesh_stream_info(&value)?, self.bundle) {
            (Some((path, offset, size)), Some(bundle)) => {
                let offset =
                    usize::try_from(offset).map_err(|_| Error::Overflow("mesh stream offset"))?;
                let size =
                    usize::try_from(size).map_err(|_| Error::Overflow("mesh stream size"))?;
                Some(bundle.resolve_stream(&path, offset, size)?)
            }
            (Some(_), None) => {
                return Err(Error::stream(
                    "Mesh uses streamed vertex data but no bundle or ResourceStore was supplied",
                ));
            }
            (None, _) => None,
        };
        Mesh::from_value_with_limits(
            &value,
            self.unity_version()?,
            self.file.byte_order,
            streamed.as_deref(),
            self.file.limits(),
        )
    }

    /// Decodes a Mesh using the supplied resource store.
    pub fn as_mesh_with_resources(&self, resources: &ResourceStore) -> Result<Mesh> {
        let value = self.parse_value()?;
        self.mesh_from_value_with_resources(&value, resources)
    }

    pub(crate) fn mesh_from_value_with_resources(
        &self,
        value: &Value,
        resources: &ResourceStore,
    ) -> Result<Mesh> {
        let stream = mesh_stream_info(value)?
            .map(|(path, offset, size)| resources.resolve(path.as_bytes(), offset, size))
            .transpose()?;
        Mesh::from_value_with_limits(
            value,
            self.unity_version()?,
            self.file.byte_order,
            stream.as_ref().map(|slice| slice.data()),
            self.file.limits(),
        )
    }

    pub fn export_shader(&self) -> Result<String> {
        let value = self.parse_value()?;
        self.export_shader_from_value(&value)
    }

    pub(crate) fn export_shader_from_value(&self, value: &Value) -> Result<String> {
        export_shader(value, self.unity_version()?, &self.file.limits())
    }

    /// Decodes a Texture2D using the asset file's version and target platform.
    pub fn decode_texture2d(
        &self,
        resources: Option<&ResourceStore>,
        flip: bool,
    ) -> Result<RgbaImage> {
        let value = self.parse_value()?;
        self.decode_texture2d_from_value(&value, resources, flip)
    }

    /// Decodes every serialized Texture2D mip level, largest to smallest.
    pub fn decode_texture2d_mipmaps(
        &self,
        resources: Option<&ResourceStore>,
        flip: bool,
    ) -> Result<Vec<RgbaImage>> {
        let value = self.parse_value()?;
        let texture = match resources {
            Some(resources) => self.texture2d_from_value_with_resources(&value, resources)?,
            None => self.texture2d_from_value(&value)?,
        };
        let version = self.unity_version()?;
        texture.decode_mipmaps(
            (
                u32::from(version.major),
                u32::from(version.minor),
                u32::from(version.build),
                u32::from(version.type_number),
            ),
            self.file.target_platform,
            flip,
        )
    }

    pub(crate) fn decode_texture2d_from_value(
        &self,
        value: &Value,
        resources: Option<&ResourceStore>,
        flip: bool,
    ) -> Result<RgbaImage> {
        self.decode_texture2d_from_value_with_limits(
            value,
            resources,
            flip,
            Limits::default(),
            false,
        )
    }

    pub(crate) fn decode_texture2d_with_limits(
        &self,
        resources: Option<&ResourceStore>,
        flip: bool,
        limits: Limits,
    ) -> Result<RgbaImage> {
        let value = self.parse_value()?;
        self.decode_texture2d_from_value_with_limits(&value, resources, flip, limits, true)
    }

    fn decode_texture2d_from_value_with_limits(
        &self,
        value: &Value,
        resources: Option<&ResourceStore>,
        flip: bool,
        limits: Limits,
        enforce_input_limit: bool,
    ) -> Result<RgbaImage> {
        ensure_object_root(value)?;
        let width = value.get("m_Width").and_then(Value::as_i32).unwrap_or(0);
        let height = value.get("m_Height").and_then(Value::as_i32).unwrap_or(0);
        let format = value
            .get("m_TextureFormat")
            .and_then(Value::as_i32)
            .unwrap_or(0);
        let inline_data =
            borrow_optional_bytes(value.get("image_data").or_else(|| value.get("image data")))?;

        let stream = value.get("m_StreamData");
        let stream_path = stream
            .and_then(|stream| stream.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let stream_offset = stream
            .and_then(|stream| stream.get("offset"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stream_size = stream
            .and_then(|stream| stream.get("size"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let is_streamed = !stream_path.is_empty() && stream_size > 0;

        let mut bundle_data = None;
        if inline_data.is_empty()
            && is_streamed
            && let Some(bundle) = self.bundle
        {
            let offset = usize::try_from(stream_offset)
                .map_err(|_| Error::Overflow("texture stream offset"))?;
            let size =
                usize::try_from(stream_size).map_err(|_| Error::Overflow("texture stream size"))?;
            match bundle.resolve_stream(stream_path, offset, size) {
                Ok(data) => bundle_data = Some(data),
                Err(error) => warn!(
                    "texture '{}': stream resolution failed: {}",
                    value
                        .get("m_Name")
                        .and_then(|name| name.as_str())
                        .unwrap_or(""),
                    error
                ),
            }
        }
        // Preserve the owned conversion path's error ordering: bundle stream
        // resolution precedes platform-blob conversion, while ResourceStore
        // fallback follows it.
        let platform_blob = borrow_optional_bytes(value.get("m_PlatformBlob"))?;
        let resource_data = if inline_data.is_empty() && bundle_data.is_none() && is_streamed {
            resources
                .map(|resources| {
                    resources.resolve(stream_path.as_bytes(), stream_offset, stream_size)
                })
                .transpose()?
        } else {
            None
        };
        let image_data = if !inline_data.is_empty() {
            inline_data.as_ref()
        } else if let Some(data) = bundle_data.as_deref() {
            data
        } else if let Some(data) = &resource_data {
            data.data()
        } else {
            &[]
        };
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
            image_data,
            width,
            height,
            TextureFormat::from(format),
            (
                u32::from(version.major),
                u32::from(version.minor),
                u32::from(version.build),
                u32::from(version.type_number),
            ),
            self.file.target_platform,
            (!platform_blob.is_empty()).then_some(platform_blob.as_ref()),
            flip,
            limits,
        )
    }

    fn texture2d_from_value(&self, value: &Value) -> Result<Texture2DData> {
        extract_texture2d(value, self.bundle)
    }

    fn texture2d_from_value_with_resources(
        &self,
        value: &Value,
        resources: &ResourceStore,
    ) -> Result<Texture2DData> {
        let mut texture = self.texture2d_from_value(value)?;
        texture.resolve_stream(resources)?;
        Ok(texture)
    }

    fn unity_version(&self) -> Result<&super::version::UnityVersion> {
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
        let mut images = Vec::with_capacity(mip_count);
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

pub struct TextAssetData {
    pub name: String,
    pub script: Vec<u8>,
}

pub struct MonoBehaviourData {
    pub props: IndexMap<String, Value>,
}

impl MonoBehaviourData {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.props.get(key)
    }
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.props.get(key)?.as_str()
    }
    pub fn get_array(&self, key: &str) -> Option<&Vec<Value>> {
        self.props.get(key)?.as_array()
    }
    pub fn get_object(&self, key: &str) -> Option<&IndexMap<String, Value>> {
        self.props.get(key)?.as_object()
    }
    pub fn to_json(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        for (k, v) in &self.props {
            map.insert(k.clone(), v.to_json());
        }
        serde_json::Value::Object(map)
    }
}

pub struct GameObjectData {
    pub name: String,
    pub component_path_ids: Vec<i64>,
}

pub struct FontData {
    pub name: String,
    pub font_data: Vec<u8>,
}

impl FontData {
    pub fn extension(&self) -> &'static str {
        if self.font_data.starts_with(b"OTTO") {
            "otf"
        } else {
            "ttf"
        }
    }
}

fn mesh_stream_info(root: &Value) -> Result<Option<(String, u64, u64)>> {
    let Some(stream) = root.get("m_StreamData") else {
        return Ok(None);
    };
    let path = stream
        .get("path")
        .or_else(|| stream.get("m_Source"))
        .and_then(Value::as_unity_string)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let offset = stream
        .get("offset")
        .or_else(|| stream.get("m_Offset"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let size = stream
        .get("size")
        .or_else(|| stream.get("m_Size"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if path.is_empty() || size == 0 {
        Ok(None)
    } else {
        Ok(Some((path, offset, size)))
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

fn borrow_optional_bytes(value: Option<&Value>) -> Result<Cow<'_, [u8]>> {
    match value {
        Some(Value::Bytes(bytes)) => Ok(Cow::Borrowed(bytes)),
        Some(value) => match value.try_to_bytes()? {
            Some(bytes) => Ok(Cow::Owned(bytes)),
            None => Ok(Cow::Borrowed(&[][..])),
        },
        None => Ok(Cow::Borrowed(&[][..])),
    }
}

fn ensure_object_root(value: &Value) -> Result<()> {
    if matches!(value, Value::Struct(_) | Value::Object(_)) {
        Ok(())
    } else {
        Err(Error::parse(
            "object TypeTree root did not deserialize to a struct",
        ))
    }
}

fn collect_path_ids(value: &Value, out: &mut Vec<i64>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_path_ids(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(pid) = map.get("m_PathID").and_then(|v| v.as_i64()) {
                if pid != 0 {
                    out.push(pid);
                }
                return;
            }
            for key in ["component", "m_Component", "data"] {
                if let Some(child) = map.get(key) {
                    collect_path_ids(child, out);
                }
            }
        }
        Value::Struct(_) => {
            if let Some(pid) = value.get("m_PathID").and_then(Value::as_i64) {
                if pid != 0 {
                    out.push(pid);
                }
                return;
            }
            for key in ["component", "m_Component", "data"] {
                if let Some(child) = value.get(key) {
                    collect_path_ids(child, out);
                }
            }
        }
        Value::Pair(pair) => {
            collect_path_ids(&pair.0, out);
            collect_path_ids(&pair.1, out);
        }
        Value::Map(entries) => {
            for (key, item) in entries {
                collect_path_ids(key, out);
                collect_path_ids(item, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba32_two_mip_texture(image_data: Vec<u8>) -> Texture2DData {
        Texture2DData {
            name: "mips".to_owned(),
            width: 2,
            height: 2,
            format: TextureFormat::RGBA32.value(),
            image_count: 1,
            mip_map: Some(true),
            mip_count: Some(2),
            complete_image_size: Some(20),
            color_space: Some(1),
            platform_blob: Vec::new(),
            image_data,
            stream_path: String::new(),
            stream_offset: 0,
            stream_size: 0,
        }
    }

    #[test]
    fn borrowed_typed_conversion_still_rejects_non_object_roots() {
        assert!(ensure_object_root(&Value::Struct(Vec::new())).is_ok());
        assert!(ensure_object_root(&Value::Object(IndexMap::new())).is_ok());
        assert!(ensure_object_root(&Value::Array(Vec::new())).is_err());
    }

    #[test]
    fn texture_byte_values_are_borrowed_while_numeric_arrays_are_converted() {
        let bytes = Value::Bytes(vec![1, 2, 3]);
        let borrowed = borrow_optional_bytes(Some(&bytes)).unwrap();
        assert!(matches!(&borrowed, Cow::Borrowed(_)));
        assert_eq!(borrowed.as_ptr(), bytes.as_bytes().unwrap().as_ptr());

        let array = Value::Array(vec![Value::UInt(4), Value::UInt(5)]);
        let converted = borrow_optional_bytes(Some(&array)).unwrap();
        assert!(matches!(&converted, Cow::Owned(_)));
        assert_eq!(converted.as_ref(), [4, 5]);
    }

    #[test]
    fn decodes_each_sequential_rgba32_mip_level() {
        let mut bytes = vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        bytes.extend_from_slice(&[17, 34, 51, 68]);
        let images = rgba32_two_mip_texture(bytes)
            .decode_mipmaps((6000, 0, 68, 1), BuildTarget::ANDROID, false)
            .unwrap();
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].dimensions(), (2, 2));
        assert_eq!(images[0].get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert_eq!(images[1].dimensions(), (1, 1));
        assert_eq!(images[1].get_pixel(0, 0).0, [17, 34, 51, 68]);
    }

    #[test]
    fn complete_mip_decode_rejects_a_truncated_chain() {
        let error = rgba32_two_mip_texture(vec![0; 19])
            .decode_mipmaps((6000, 0, 68, 1), BuildTarget::ANDROID, false)
            .unwrap_err();
        assert!(error.to_string().contains("mip 1"));
    }
}
