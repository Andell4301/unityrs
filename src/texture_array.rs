//! Texture2DArray parsing and slice decoding.

use crate::audio::StreamedResource;
use crate::dynamic::DynamicObject;
use crate::enums::{BuildTarget, TextureFormat};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::resource::ResourceStore;
use crate::texture::{TextureVersion, expected_level_data_size, parse_image_data_with_limits};
use crate::value::{UnityString, Value};
use image::RgbaImage;

/// Maps Unity `GraphicsFormat` enum values onto this crate's `TextureFormat`;
/// unmapped values return `None`.
///
/// A mapped value is not a promise that the format decodes: a few, `YUY2` among
/// them, have no decoder and fail later as unsupported.
pub const fn graphics_format_to_texture_format(graphics_format: i32) -> Option<TextureFormat> {
    match graphics_format {
        1 | 5 => Some(TextureFormat::R8),
        2 | 6 => Some(TextureFormat::RG16),
        3 | 7 => Some(TextureFormat::RGB24),
        4 | 8 => Some(TextureFormat::RGBA32),
        9 => Some(TextureFormat::R8_SIGNED),
        10 => Some(TextureFormat::RG16_SIGNED),
        11 => Some(TextureFormat::RGB24_SIGNED),
        12 => Some(TextureFormat::RGBA32_SIGNED),
        13 | 21 | 29 => Some(TextureFormat::R16),
        14 | 22 | 30 => Some(TextureFormat::RG32),
        15 | 23 | 31 => Some(TextureFormat::RGB48),
        16 | 24 | 32 => Some(TextureFormat::RGBA64),
        17 | 25 | 33 => Some(TextureFormat::R16_SIGNED),
        18 | 26 | 34 => Some(TextureFormat::RG32_SIGNED),
        19 | 27 | 35 => Some(TextureFormat::RGB48_SIGNED),
        20 | 28 | 36 => Some(TextureFormat::RGBA64_SIGNED),
        56 | 58 => Some(TextureFormat::BGR24),
        57 | 59 => Some(TextureFormat::BGRA32),
        96 | 97 => Some(TextureFormat::DXT1),
        98 | 99 => Some(TextureFormat::DXT3),
        100 | 101 => Some(TextureFormat::DXT5),
        102 => Some(TextureFormat::BC4),
        104 => Some(TextureFormat::BC5),
        106 => Some(TextureFormat::BC6_H),
        108 | 109 => Some(TextureFormat::BC7),
        110 | 111 => Some(TextureFormat::PVRTC_RGB2),
        112 | 113 => Some(TextureFormat::PVRTC_RGB4),
        114 | 115 => Some(TextureFormat::PVRTC_RGBA2),
        116 | 117 => Some(TextureFormat::PVRTC_RGBA4),
        118 => Some(TextureFormat::ETC_RGB4),
        119 | 120 => Some(TextureFormat::ETC2_RGB),
        121 | 122 => Some(TextureFormat::ETC2_RGBA1),
        123 | 124 => Some(TextureFormat::ETC2_RGBA8),
        125 => Some(TextureFormat::EAC_R),
        126 => Some(TextureFormat::EAC_R_SIGNED),
        127 => Some(TextureFormat::EAC_RG),
        128 => Some(TextureFormat::EAC_RG_SIGNED),
        129 | 130 => Some(TextureFormat::ASTC_RGBA_4X4),
        131 | 132 => Some(TextureFormat::ASTC_RGBA_5X5),
        133 | 134 => Some(TextureFormat::ASTC_RGBA_6X6),
        135 | 136 => Some(TextureFormat::ASTC_RGBA_8X8),
        137 | 138 => Some(TextureFormat::ASTC_RGBA_10X10),
        139 | 140 => Some(TextureFormat::ASTC_RGBA_12X12),
        141 => Some(TextureFormat::YUY2),
        _ => None,
    }
}

/// Data needed to inspect and decode a Unity `Texture2DArray`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture2DArray {
    pub name: UnityString,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub data_size: usize,
    /// Raw `GraphicsFormat` value from `m_Format`.
    pub format: i32,
    pub mip_count: u32,
    pub color_space: i32,
    pub is_readable: bool,
    pub image_data: Option<Vec<u8>>,
    pub stream_data: Option<StreamedResource>,
    pub downscale_fallback: Option<bool>,
    pub forced_fallback_format: Option<i32>,
    pub ignore_mipmap_limit: Option<bool>,
    pub is_alpha_channel_optional: Option<bool>,
    pub mipmap_limit_group_name: Option<UnityString>,
    pub mips_stripped: Option<u32>,
    pub usage_mode: Option<i32>,
}

impl Texture2DArray {
    pub fn from_dynamic(object: &DynamicObject) -> Result<Self> {
        Self::from_value(&object.value)
    }

    pub fn from_dynamic_with_limits(object: &DynamicObject, limits: Limits) -> Result<Self> {
        Self::from_value_with_limits(&object.value, limits)
    }

    pub fn from_value(value: &Value) -> Result<Self> {
        Self::from_value_with_limits(value, Limits::default())
    }

    pub fn from_value_with_limits(value: &Value, limits: Limits) -> Result<Self> {
        if value.as_fields().is_none() && value.as_object().is_none() {
            return Err(Error::parse(
                "Texture2DArray root is not a struct or object",
            ));
        }

        let name =
            optional_string(value, &["m_Name"], "Texture2DArray name", limits)?.unwrap_or_default();
        let width = required_u32(value, &["m_Width"], "Texture2DArray width")?;
        let height = required_u32(value, &["m_Height"], "Texture2DArray height")?;
        let depth = required_u32(value, &["m_Depth"], "Texture2DArray depth")?;
        let data_size_u64 = required_u64(value, &["m_DataSize"], "Texture2DArray data size")?;
        let data_size = usize::try_from(data_size_u64)
            .map_err(|_| Error::Overflow("Texture2DArray data size"))?;
        let format = required_i32(value, &["m_Format"], "Texture2DArray graphics format")?;
        let mip_count = required_u32(value, &["m_MipCount"], "Texture2DArray mip count")?;
        let color_space = required_i32(value, &["m_ColorSpace"], "Texture2DArray color space")?;
        let is_readable = required_bool(value, &["m_IsReadable"], "Texture2DArray readability")?;

        check_size_limit("Texture2DArray data", data_size, limits.max_input_size)?;
        let image_data =
            optional_bytes(value, &["image_data", "image data", "m_ImageData"], limits)?;
        let stream_data = optional_stream(value, limits)?;

        let array = Self {
            name,
            width,
            height,
            depth,
            data_size,
            format,
            mip_count,
            color_space,
            is_readable,
            image_data,
            stream_data,
            downscale_fallback: optional_bool(value, &["m_DownscaleFallback"])?,
            forced_fallback_format: optional_i32(value, &["m_ForcedFallbackFormat"])?,
            ignore_mipmap_limit: optional_bool(value, &["m_IgnoreMipmapLimit"])?,
            is_alpha_channel_optional: optional_bool(value, &["m_IsAlphaChannelOptional"])?,
            mipmap_limit_group_name: optional_string(
                value,
                &["m_MipmapLimitGroupName"],
                "Texture2DArray mipmap limit group name",
                limits,
            )?,
            mips_stripped: optional_u32(value, &["m_MipsStripped"])?,
            usage_mode: optional_i32(value, &["m_UsageMode"])?,
        };
        array.validate_layout(limits)?;
        Ok(array)
    }

    pub fn texture_format(&self) -> Result<TextureFormat> {
        graphics_format_to_texture_format(self.format).ok_or_else(|| {
            Error::unsupported(format!(
                "GraphicsFormat {} is not supported for Texture2DArray",
                self.format
            ))
        })
    }

    /// Returns the payload, resolving `m_StreamData` if present.
    pub fn payload<'a>(&'a self, resources: Option<&'a ResourceStore>) -> Result<&'a [u8]> {
        if let Some(data) = self.image_data.as_deref().filter(|data| !data.is_empty()) {
            return Ok(data);
        }
        let stream = self.stream_data.as_ref().ok_or_else(|| {
            Error::stream("Texture2DArray contains neither inline data nor m_StreamData")
        })?;
        if stream.source.is_empty() {
            return Err(Error::stream(
                "Texture2DArray m_StreamData has an empty path",
            ));
        }
        let resources = resources.ok_or_else(|| {
            Error::stream(
                "Texture2DArray uses an external resource but no ResourceStore was supplied",
            )
        })?;
        Ok(resources
            .resolve(stream.source.as_bytes(), stream.offset, stream.size)?
            .data())
    }

    /// Decodes every element flipped to top-down image orientation. Use
    /// [`Self::decode_images`] to keep Unity's bottom-up layout or to pass a
    /// platform blob.
    pub fn images(
        &self,
        version: TextureVersion,
        resources: Option<&ResourceStore>,
    ) -> Result<Vec<RgbaImage>> {
        self.images_with_limits(version, resources, Limits::default())
    }

    pub fn images_with_limits(
        &self,
        version: TextureVersion,
        resources: Option<&ResourceStore>,
        limits: Limits,
    ) -> Result<Vec<RgbaImage>> {
        self.decode_images_with_limits(version, BuildTarget::from(0), None, true, resources, limits)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn decode_images(
        &self,
        version: TextureVersion,
        platform: BuildTarget,
        platform_blob: Option<&[u8]>,
        flip: bool,
        resources: Option<&ResourceStore>,
    ) -> Result<Vec<RgbaImage>> {
        self.decode_images_with_limits(
            version,
            platform,
            platform_blob,
            flip,
            resources,
            Limits::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn decode_images_with_limits(
        &self,
        version: TextureVersion,
        platform: BuildTarget,
        platform_blob: Option<&[u8]>,
        flip: bool,
        resources: Option<&ResourceStore>,
        limits: Limits,
    ) -> Result<Vec<RgbaImage>> {
        let (depth, texture_size) = self.validate_layout(limits)?;
        let texture_format = self.texture_format()?;
        if let Some(expected_size) =
            expected_level_data_size(self.width, self.height, texture_format)?
            && texture_size < expected_size
        {
            return Err(Error::parse(format!(
                "Texture2DArray slice has {texture_size} bytes but its top mip requires {expected_size}"
            )));
        }

        let payload = self.payload(resources)?;
        let declared = payload.get(..self.data_size).ok_or_else(|| {
            Error::parse(format!(
                "Texture2DArray declares {} bytes but its payload contains {}",
                self.data_size,
                payload.len()
            ))
        })?;
        let mut chunks = declared.chunks_exact(texture_size);
        let mut images = Vec::new();
        images
            .try_reserve_exact(depth)
            .map_err(|_| Error::Allocation {
                kind: "Texture2DArray images",
                requested: depth,
            })?;
        for slice in &mut chunks {
            images.push(parse_image_data_with_limits(
                slice,
                self.width,
                self.height,
                texture_format,
                version,
                platform,
                platform_blob,
                flip,
                limits,
            )?);
        }
        if !chunks.remainder().is_empty() || images.len() != depth {
            return Err(Error::parse(
                "Texture2DArray payload did not split into its declared depth",
            ));
        }
        Ok(images)
    }

    fn validate_layout(&self, limits: Limits) -> Result<(usize, usize)> {
        let depth =
            usize::try_from(self.depth).map_err(|_| Error::Overflow("Texture2DArray depth"))?;
        if depth == 0 {
            return Err(Error::parse(
                "Texture2DArray depth must be greater than zero",
            ));
        }
        if depth > limits.max_collection_len {
            return Err(Error::limit(
                "Texture2DArray depth",
                depth,
                limits.max_collection_len,
            ));
        }
        if self.data_size == 0 {
            return Err(Error::parse(
                "Texture2DArray data size must be greater than zero",
            ));
        }
        check_size_limit("Texture2DArray data", self.data_size, limits.max_input_size)?;
        if !self.data_size.is_multiple_of(depth) {
            return Err(Error::parse(format!(
                "Texture2DArray data size {} is not divisible by depth {depth}",
                self.data_size
            )));
        }
        let texture_size = self.data_size / depth;

        let output_size = usize::try_from(self.width)
            .map_err(|_| Error::Overflow("Texture2DArray width"))?
            .checked_mul(
                usize::try_from(self.height)
                    .map_err(|_| Error::Overflow("Texture2DArray height"))?,
            )
            .and_then(|pixels| pixels.checked_mul(4))
            .and_then(|slice_size| slice_size.checked_mul(depth))
            .ok_or(Error::Overflow("Texture2DArray decoded image size"))?;
        check_size_limit(
            "Texture2DArray decoded images",
            output_size,
            limits.max_decompressed_size,
        )?;
        Ok((depth, texture_size))
    }
}

fn find_value<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| value.get(name))
}

fn required_u64(value: &Value, names: &[&str], description: &str) -> Result<u64> {
    let field = find_value(value, names)
        .ok_or_else(|| Error::parse(format!("{description} field is missing")))?;
    field
        .as_u64()
        .ok_or_else(|| Error::parse(format!("{description} is not a nonnegative integer")))
}

fn required_u32(value: &Value, names: &[&str], description: &str) -> Result<u32> {
    let field = find_value(value, names)
        .ok_or_else(|| Error::parse(format!("{description} field is missing")))?;
    field
        .as_u32()
        .ok_or_else(|| Error::parse(format!("{description} is not a 32-bit unsigned integer")))
}

fn required_i32(value: &Value, names: &[&str], description: &str) -> Result<i32> {
    let field = find_value(value, names)
        .ok_or_else(|| Error::parse(format!("{description} field is missing")))?;
    field
        .as_i32()
        .ok_or_else(|| Error::parse(format!("{description} is not a 32-bit integer")))
}

fn required_bool(value: &Value, names: &[&str], description: &str) -> Result<bool> {
    let field = find_value(value, names)
        .ok_or_else(|| Error::parse(format!("{description} field is missing")))?;
    field
        .as_bool()
        .ok_or_else(|| Error::parse(format!("{description} is not a boolean")))
}

fn optional_u32(value: &Value, names: &[&str]) -> Result<Option<u32>> {
    let name = names.first().copied().unwrap_or("optional field");
    let Some(field) = find_value(value, names) else {
        return Ok(None);
    };
    if matches!(field, Value::Null) {
        return Ok(None);
    }
    field
        .as_u32()
        .map(Some)
        .ok_or_else(|| Error::parse(format!("{name} is not a 32-bit unsigned integer")))
}

fn optional_i32(value: &Value, names: &[&str]) -> Result<Option<i32>> {
    let name = names.first().copied().unwrap_or("optional field");
    let Some(field) = find_value(value, names) else {
        return Ok(None);
    };
    if matches!(field, Value::Null) {
        return Ok(None);
    }
    field
        .as_i32()
        .map(Some)
        .ok_or_else(|| Error::parse(format!("{name} is not a 32-bit integer")))
}

fn optional_bool(value: &Value, names: &[&str]) -> Result<Option<bool>> {
    let name = names.first().copied().unwrap_or("optional field");
    let Some(field) = find_value(value, names) else {
        return Ok(None);
    };
    if matches!(field, Value::Null) {
        return Ok(None);
    }
    field
        .as_bool()
        .map(Some)
        .ok_or_else(|| Error::parse(format!("{name} is not a boolean")))
}

fn optional_string(
    value: &Value,
    names: &[&str],
    description: &'static str,
    limits: Limits,
) -> Result<Option<UnityString>> {
    let Some(field) = find_value(value, names) else {
        return Ok(None);
    };
    if matches!(field, Value::Null) {
        return Ok(None);
    }
    let string = field
        .as_unity_string()
        .ok_or_else(|| Error::parse(format!("{description} is not a string")))?;
    check_size_limit(description, string.len(), limits.max_string_size)?;
    Ok(Some(string.clone()))
}

fn optional_bytes(value: &Value, names: &[&str], limits: Limits) -> Result<Option<Vec<u8>>> {
    let Some(field) = find_value(value, names) else {
        return Ok(None);
    };
    if matches!(field, Value::Null) {
        return Ok(None);
    }
    let len = match field {
        Value::Bytes(bytes) => bytes.len(),
        Value::Array(items) => items.len(),
        _ => {
            return Err(Error::parse(
                "Texture2DArray image data is not a byte array",
            ));
        }
    };
    check_size_limit("Texture2DArray inline data", len, limits.max_input_size)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| Error::Allocation {
            kind: "Texture2DArray inline data",
            requested: len,
        })?;
    match field {
        Value::Bytes(source) => bytes.extend_from_slice(source),
        Value::Array(items) => {
            for item in items {
                let byte = item
                    .as_u64()
                    .and_then(|number| u8::try_from(number).ok())
                    .ok_or_else(|| {
                        Error::parse("Texture2DArray image data contains a non-byte value")
                    })?;
                bytes.push(byte);
            }
        }
        _ => {
            return Err(Error::parse(
                "Texture2DArray image data is not a byte array",
            ));
        }
    }
    Ok(Some(bytes))
}

fn optional_stream(value: &Value, limits: Limits) -> Result<Option<StreamedResource>> {
    let Some(field) = find_value(value, &["m_StreamData"]) else {
        return Ok(None);
    };
    if matches!(field, Value::Null) {
        return Ok(None);
    }
    let stream = StreamedResource::from_value(field)?;
    check_size_limit(
        "Texture2DArray stream path",
        stream.source.len(),
        limits.max_string_size,
    )?;
    let size = usize::try_from(stream.size)
        .map_err(|_| Error::Overflow("Texture2DArray streamed data size"))?;
    check_size_limit("Texture2DArray streamed data", size, limits.max_input_size)?;
    Ok(Some(stream))
}

fn check_size_limit(kind: &'static str, actual: usize, limit: usize) -> Result<()> {
    if actual > limit {
        Err(Error::limit(kind, actual, limit))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Field;

    const NO_VERSION: TextureVersion = (0, 0, 0, 0);

    fn field(name: &str, value: Value) -> Field {
        Field::new(name, value)
    }

    fn array_value(image_data: Option<Value>, depth: i64, data_size: i64) -> Value {
        let mut fields = vec![
            field("m_Name", Value::String("layers".into())),
            field("m_Width", Value::Int(1)),
            field("m_Height", Value::Int(1)),
            field("m_Depth", Value::Int(depth)),
            field("m_DataSize", Value::Int(data_size)),
            field("m_Format", Value::Int(4)),
            field("m_MipCount", Value::Int(1)),
            field("m_ColorSpace", Value::Int(1)),
            field("m_IsReadable", Value::Bool(true)),
        ];
        if let Some(data) = image_data {
            fields.push(field("image data", data));
        }
        Value::Struct(fields)
    }

    fn pixel(image: &RgbaImage) -> Option<[u8; 4]> {
        image.pixels().next().map(|pixel| pixel.0)
    }

    #[test]
    fn graphics_format_map_covers_every_supported_texture_format() {
        let expected = [
            (1, TextureFormat::R8),
            (5, TextureFormat::R8),
            (10, TextureFormat::RG16_SIGNED),
            (16, TextureFormat::RGBA64),
            (33, TextureFormat::R16_SIGNED),
            (56, TextureFormat::BGR24),
            (59, TextureFormat::BGRA32),
            (96, TextureFormat::DXT1),
            (99, TextureFormat::DXT3),
            (101, TextureFormat::DXT5),
            (102, TextureFormat::BC4),
            (104, TextureFormat::BC5),
            (106, TextureFormat::BC6_H),
            (109, TextureFormat::BC7),
            (111, TextureFormat::PVRTC_RGB2),
            (117, TextureFormat::PVRTC_RGBA4),
            (118, TextureFormat::ETC_RGB4),
            (120, TextureFormat::ETC2_RGB),
            (124, TextureFormat::ETC2_RGBA8),
            (128, TextureFormat::EAC_RG_SIGNED),
            (129, TextureFormat::ASTC_RGBA_4X4),
            (140, TextureFormat::ASTC_RGBA_12X12),
            (141, TextureFormat::YUY2),
        ];
        for (graphics, texture) in expected {
            assert_eq!(graphics_format_to_texture_format(graphics), Some(texture));
        }
        for unsupported in [0, 37, 60, 103, 105, 107, 145, 151, i32::MAX] {
            assert_eq!(graphics_format_to_texture_format(unsupported), None);
        }
    }

    #[test]
    fn decodes_inline_slices() {
        let value = array_value(
            Some(Value::Bytes(vec![255, 0, 0, 255, 0, 255, 0, 128])),
            2,
            8,
        );
        let array = Texture2DArray::from_value(&value).expect("valid array");
        let images = array.images(NO_VERSION, None).expect("decoded images");
        assert_eq!(images.len(), 2);
        assert_eq!(images.first().and_then(pixel), Some([255, 0, 0, 255]));
        assert_eq!(images.get(1).and_then(pixel), Some([0, 255, 0, 128]));
    }

    #[test]
    fn resolves_streamed_slices() {
        let mut value = array_value(Some(Value::Bytes(Vec::new())), 2, 8);
        let stream = Value::Struct(vec![
            field("path", Value::String("archive:/shared.assets.resS".into())),
            field("offset", Value::UInt(2)),
            field("size", Value::UInt(8)),
        ]);
        assert!(value.set("m_StreamData", stream));
        let array = Texture2DArray::from_value(&value).expect("valid streamed array");
        let mut resources = ResourceStore::default();
        resources
            .insert(
                "shared.assets.resS",
                vec![9, 9, 10, 20, 30, 40, 50, 60, 70, 80],
            )
            .expect("resource insertion");
        let images = array
            .images(NO_VERSION, Some(&resources))
            .expect("decoded images");
        assert_eq!(images.len(), 2);
        assert_eq!(images.first().and_then(pixel), Some([10, 20, 30, 40]));
        assert_eq!(images.get(1).and_then(pixel), Some([50, 60, 70, 80]));
    }

    #[test]
    fn rejects_invalid_depth_and_slice_layout() {
        let zero_depth = array_value(Some(Value::Bytes(vec![0; 8])), 0, 8);
        assert!(Texture2DArray::from_value(&zero_depth).is_err());

        let remainder = array_value(Some(Value::Bytes(vec![0; 7])), 2, 7);
        assert!(Texture2DArray::from_value(&remainder).is_err());

        let short_payload = array_value(Some(Value::Bytes(vec![0; 4])), 2, 8);
        let array = Texture2DArray::from_value(&short_payload).expect("valid metadata");
        assert!(array.images(NO_VERSION, None).is_err());
    }

    #[test]
    fn rejects_slices_smaller_than_the_top_mip() {
        let mut value = array_value(Some(Value::Bytes(vec![0; 8])), 2, 8);
        assert!(value.set("m_Width", Value::Int(2)));
        assert!(value.set("m_Height", Value::Int(2)));
        let array = Texture2DArray::from_value(&value).expect("valid metadata");
        assert!(array.images(NO_VERSION, None).is_err());
    }

    #[test]
    fn applies_depth_and_decoded_size_limits() {
        let value = array_value(Some(Value::Bytes(vec![0; 8])), 2, 8);
        let limits = Limits {
            max_collection_len: 1,
            ..Limits::default()
        };
        assert!(Texture2DArray::from_value_with_limits(&value, limits).is_err());

        let limits = Limits {
            max_decompressed_size: 7,
            ..Limits::default()
        };
        assert!(Texture2DArray::from_value_with_limits(&value, limits).is_err());
    }

    #[test]
    fn unsupported_graphics_format_fails_at_decode_time() {
        let mut value = array_value(Some(Value::Bytes(vec![0; 4])), 1, 4);
        assert!(value.set("m_Format", Value::Int(107)));
        let array = Texture2DArray::from_value(&value).expect("object still parses");
        assert!(matches!(array.texture_format(), Err(Error::Unsupported(_))));
    }
}
