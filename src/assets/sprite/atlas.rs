//! SpriteAtlas lookup and texture pointer resolution.

use super::*;

pub(super) fn resolve_sprite_atlas<'a>(
    sprite: &Value,
    source: &'a SerializedFile,
    resolver: Option<&'a dyn ExternalResolver>,
    limits: Limits,
) -> Result<Option<ResolvedAtlas<'a>>> {
    if let Some(pointer_value) = sprite.get("m_SpriteAtlas")
        && !matches!(pointer_value, Value::Null)
    {
        let pointer = PPtr::from_value(pointer_value)?;
        if !pointer.is_null() {
            let resolved = resolve_pointer(pointer, source, resolver)?;
            if resolved.info.class_id != ClassIDType::SPRITE_ATLAS.value() {
                return Err(Error::parse(format!(
                    "Sprite atlas pointer resolves to class {}, expected {}",
                    resolved.info.class_id,
                    ClassIDType::SPRITE_ATLAS.value()
                )));
            }
            return Ok(Some(ResolvedAtlas {
                value: resolved.parse()?,
                file: resolved.file,
            }));
        }
    }

    let Some(tags_value) = sprite.get("m_AtlasTags") else {
        return Ok(None);
    };
    let tags = value_array(tags_value, "Sprite atlas tags", limits.max_collection_len)?;
    let Some(first_tag) = tags.first().and_then(Value::as_unity_string) else {
        return Ok(None);
    };
    if source.objects.len() > limits.max_collection_len {
        return Err(Error::limit(
            "Sprite atlas search objects",
            source.objects.len(),
            limits.max_collection_len,
        ));
    }
    for object in &source.objects {
        if object.class_id != ClassIDType::SPRITE_ATLAS.value() {
            continue;
        }
        let Ok(value) = source.read_object_value(object.path_id) else {
            continue;
        };
        let matches = value
            .get("m_Name")
            .and_then(Value::as_unity_string)
            .is_some_and(|name| name.as_bytes() == first_tag.as_bytes());
        if matches {
            return Ok(Some(ResolvedAtlas {
                value,
                file: source,
            }));
        }
    }
    Ok(None)
}

/// Finds `SpriteAtlasData` by the Sprite's composite render key.
pub fn find_sprite_atlas_render_data<'a>(
    atlas: &'a Value,
    render_key: &Value,
    limits: Limits,
) -> Result<&'a Value> {
    let map = required_field(atlas, "m_RenderDataMap")?;
    match map {
        Value::Map(entries) => {
            check_limit(
                "SpriteAtlas render-data entries",
                entries.len(),
                limits.max_collection_len,
            )?;
            entries
                .iter()
                .find(|(key, _)| key == render_key)
                .map(|(_, value)| value)
                .ok_or_else(|| Error::parse("Sprite render-data key is absent from SpriteAtlas"))
        }
        Value::Array(entries) => {
            check_limit(
                "SpriteAtlas render-data entries",
                entries.len(),
                limits.max_collection_len,
            )?;
            for entry in entries {
                if let Some((key, value)) = entry.as_pair() {
                    if key == render_key {
                        return Ok(value);
                    }
                } else if let (Some(key), Some(value)) = (entry.get("first"), entry.get("second"))
                    && key == render_key
                {
                    return Ok(value);
                }
            }
            Err(Error::parse(
                "Sprite render-data key is absent from SpriteAtlas",
            ))
        }
        _ => Err(Error::parse("SpriteAtlas m_RenderDataMap is not a map")),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn decode_and_render<'a>(
    sprite: &Value,
    render_data: &Value,
    render_data_source: &'a SerializedFile,
    sprite_source: &'a SerializedFile,
    resolver: Option<&'a dyn ExternalResolver>,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<RgbaImage> {
    let texture_pointer = PPtr::from_value(required_field(render_data, "texture")?)?;
    if texture_pointer.is_null() {
        return Err(Error::parse("SpriteRenderData texture pointer is null"));
    }
    let texture = decode_texture_pointer(
        texture_pointer,
        render_data_source,
        resolver,
        resources,
        limits,
    )?;
    let alpha_texture = match render_data.get("alphaTexture") {
        Some(value) if !matches!(value, Value::Null) => {
            let pointer = PPtr::from_value(value)?;
            if pointer.is_null() {
                None
            } else {
                Some(decode_texture_pointer(
                    pointer,
                    render_data_source,
                    resolver,
                    resources,
                    limits,
                )?)
            }
        }
        _ => None,
    };
    let version = sprite_source.parsed_unity_version.as_ref().ok_or_else(|| {
        Error::parse(format!(
            "Sprite source has no parseable Unity version: {:?}",
            sprite_source.unity_version.to_string_lossy()
        ))
    })?;
    render_sprite_image(
        sprite,
        render_data,
        &texture,
        alpha_texture.as_ref(),
        version,
        sprite_source.byte_order,
        limits,
    )
}

fn decode_texture_pointer<'a>(
    pointer: PPtr,
    source: &'a SerializedFile,
    resolver: Option<&'a dyn ExternalResolver>,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<RgbaImage> {
    let resolved = resolve_pointer(pointer, source, resolver)?;
    if resolved.info.class_id != ClassIDType::TEXTURE2_D.value() {
        return Err(Error::parse(format!(
            "Sprite texture pointer resolves to class {}, expected Texture2D ({})",
            resolved.info.class_id,
            ClassIDType::TEXTURE2_D.value()
        )));
    }
    let object = resolved.object_ref();
    object.decode_texture2d_with_limits(resources, false, limits)
}

fn resolve_pointer<'a>(
    pointer: PPtr,
    source: &'a SerializedFile,
    resolver: Option<&'a dyn ExternalResolver>,
) -> Result<ResolvedObject<'a>> {
    if pointer.file_id == 0 {
        pointer.resolve_local(source)
    } else {
        pointer.resolve(
            source,
            resolver.ok_or_else(|| {
                Error::stream(format!(
                    "PPtr file ID {} requires an external resolver",
                    pointer.file_id
                ))
            })?,
        )
    }
}
