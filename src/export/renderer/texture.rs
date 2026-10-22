//! Typed texture conversion and streamed payload resolution.

use super::{
    Error, Limits, ResourceSlice, ResourceStore, Result, SerializedFile, Texture2DData,
    UnityVersion, Value, check_limit, copy_bytes, ensure_struct, required_i32, unity_name,
};

pub(super) fn texture_from_value(
    root: &Value,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<Texture2DData> {
    ensure_struct(root, "Texture2D")?;
    let name = unity_name(root, "m_Name").unwrap_or_default();
    check_limit("texture name", name.len(), limits.max_string_size)?;
    let width = required_i32(root, "m_Width", "texture width")?;
    let height = required_i32(root, "m_Height", "texture height")?;
    if width < 0 || height < 0 {
        return Err(Error::parse(format!(
            "negative texture dimensions {width}x{height}"
        )));
    }
    let format = required_i32(root, "m_TextureFormat", "texture format")?;
    let mut image_data = root
        .get("image_data")
        .or_else(|| root.get("image data"))
        .map(Value::try_to_bytes)
        .transpose()?
        .flatten()
        .unwrap_or_default();
    check_limit(
        "texture image data",
        image_data.len(),
        limits.max_input_size,
    )?;
    let mut stream_path = String::new();
    let mut stream_path_bytes = Vec::new();
    let mut stream_offset = 0;
    let mut stream_size = 0;
    if let Some(stream) = root.get("m_StreamData")
        && !matches!(stream, Value::Null)
    {
        if let Some(path) = stream.get("path").and_then(Value::as_unity_string) {
            check_limit("texture stream path", path.len(), limits.max_string_size)?;
            stream_path_bytes = copy_bytes(path.as_bytes(), "texture stream path")?;
            stream_path = path.to_string_lossy().into_owned();
        }
        stream_offset = stream.get_u64("offset").unwrap_or(0);
        stream_size = stream.get_u64("size").unwrap_or(0);
    }
    if image_data.is_empty() && !stream_path.is_empty() && stream_size > 0 {
        let resources = resources.ok_or_else(|| {
            Error::stream(format!(
                "texture {name:?} is streamed, but no ResourceStore was supplied"
            ))
        })?;
        let data = resources
            .resolve(&stream_path_bytes, stream_offset, stream_size)?
            .data();
        image_data = copy_bytes(data, "streamed renderer texture")?;
    }
    Ok(Texture2DData {
        name,
        width,
        height,
        format,
        image_count: root.get_i32("m_ImageCount").unwrap_or(1),
        mip_map: root.get_bool("m_MipMap"),
        mip_count: root.get_i32("m_MipCount"),
        complete_image_size: root.get_u32("m_CompleteImageSize"),
        color_space: root.get_i32("m_ColorSpace"),
        platform_blob: root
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

pub(super) fn resolve_stream_data<'a>(
    root: &Value,
    resources: Option<&'a ResourceStore>,
) -> Result<Option<ResourceSlice<'a>>> {
    let Some(stream) = root.get("m_StreamData") else {
        return Ok(None);
    };
    if matches!(stream, Value::Null) {
        return Ok(None);
    }
    let path = stream
        .get("path")
        .and_then(Value::as_unity_string)
        .filter(|path| !path.is_empty());
    let size = stream.get_u64("size").unwrap_or(0);
    let Some(path) = path.filter(|_| size > 0) else {
        return Ok(None);
    };
    let resources = resources.ok_or_else(|| {
        Error::stream("mesh vertex data is streamed, but no ResourceStore was supplied")
    })?;
    let offset = stream.get_u64("offset").unwrap_or(0);
    resources.resolve(path.as_bytes(), offset, size).map(Some)
}

pub(super) fn serialized_version(file: &SerializedFile) -> Result<UnityVersion> {
    file.parsed_unity_version.clone().map_or_else(
        || UnityVersion::parse(&file.unity_version.to_string_lossy()),
        Ok,
    )
}
