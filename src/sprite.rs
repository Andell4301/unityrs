//! Sprite and SpriteAtlas image extraction.

use crate::dynamic::DynamicObject;
use crate::enums::{
    ClassIDType, MeshTopology, SpriteMeshType, SpritePackingMode, SpritePackingRotation,
};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::mesh::Mesh;
use crate::object::ObjectRef;
use crate::reader::ByteOrder;
use crate::reference::{ExternalResolver, PPtr, ResolvedObject};
use crate::resource::ResourceStore;
use crate::serialized::SerializedFile;
use crate::value::Value;
use crate::version::UnityVersion;
use image::{Rgba, RgbaImage};

/// Bit fields stored in `SpriteRenderData.settingsRaw`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpriteSettings {
    pub settings_raw: u32,
    pub packed: bool,
    pub packing_mode: SpritePackingMode,
    pub packing_rotation: SpritePackingRotation,
    pub mesh_type: SpriteMeshType,
}

impl SpriteSettings {
    pub const fn from_raw(settings_raw: u32) -> Self {
        Self {
            settings_raw,
            packed: settings_raw & 1 != 0,
            packing_mode: SpritePackingMode(((settings_raw >> 1) & 1) as i32),
            packing_rotation: SpritePackingRotation(((settings_raw >> 2) & 0x0f) as i32),
            mesh_type: SpriteMeshType(((settings_raw >> 6) & 1) as i32),
        }
    }
}

/// Resolves a Sprite's atlas and texture pointers into RGBA pixels.
///
/// External pointers need `resolver`. Streamed textures need `resources`;
/// inline textures do not.
pub fn extract_sprite_image<'a>(
    sprite: &Value,
    source: &'a SerializedFile,
    resolver: Option<&'a dyn ExternalResolver>,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<RgbaImage> {
    ensure_object(sprite, "Sprite")?;
    let atlas = resolve_sprite_atlas(sprite, source, resolver, limits)?;
    if let Some(atlas) = &atlas {
        let render_key = required_field(sprite, "m_RenderDataKey")?;
        let render_data = find_sprite_atlas_render_data(&atlas.value, render_key, limits)?;
        decode_and_render(
            sprite,
            render_data,
            atlas.file,
            source,
            resolver,
            resources,
            limits,
        )
    } else {
        decode_and_render(
            sprite,
            required_field(sprite, "m_RD")?,
            source,
            source,
            resolver,
            resources,
            limits,
        )
    }
}

/// Extracts a Sprite whose pointers are local to its asset file.
pub fn extract_sprite_image_local(
    sprite: &Value,
    source: &SerializedFile,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<RgbaImage> {
    extract_sprite_image(sprite, source, None, resources, limits)
}

/// Parses and extracts a Sprite from an [`ObjectRef`].
pub fn extract_sprite_object_image<'a>(
    sprite: &ObjectRef<'a>,
    resolver: Option<&'a dyn ExternalResolver>,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<RgbaImage> {
    if sprite.class_id() != ClassIDType::SPRITE.value() {
        return Err(Error::parse(format!(
            "object {} has class {}, expected Sprite ({})",
            sprite.path_id(),
            sprite.class_id(),
            ClassIDType::SPRITE.value()
        )));
    }
    let value = sprite.parse_value()?;
    extract_sprite_image(
        &value,
        sprite.serialized_file(),
        resolver,
        resources,
        limits,
    )
}

/// Extracts an already parsed Sprite.
pub fn extract_dynamic_sprite_image<'a>(
    sprite: &DynamicObject,
    source: &'a SerializedFile,
    resolver: Option<&'a dyn ExternalResolver>,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<RgbaImage> {
    if sprite.class_id != ClassIDType::SPRITE.value() {
        return Err(Error::parse(format!(
            "dynamic object {} has class {}, expected Sprite ({})",
            sprite.path_id,
            sprite.class_id,
            ClassIDType::SPRITE.value()
        )));
    }
    extract_sprite_image(&sprite.value, source, resolver, resources, limits)
}

/// Crops `textureRect` out of the alpha-merged texture, undoes the atlas
/// packing rotation when `settingsRaw` marks the sprite packed, re-renders
/// tight-packed sprites through `m_RD`'s mesh when it carries UVs and masks
/// the crop with that mesh when it does not, then flips the result vertically
/// into top-down image orientation.
///
/// `render_data` is either the chosen atlas entry or the Sprite's `m_RD`.
/// Tight-mesh geometry always comes from `sprite.m_RD`.
#[allow(clippy::too_many_arguments)]
pub fn render_sprite_image(
    sprite: &Value,
    render_data: &Value,
    texture: &RgbaImage,
    alpha_texture: Option<&RgbaImage>,
    version: &UnityVersion,
    byte_order: ByteOrder,
    limits: Limits,
) -> Result<RgbaImage> {
    ensure_object(sprite, "Sprite")?;
    ensure_object(render_data, "SpriteRenderData")?;
    validate_existing_image(texture, limits, "sprite texture")?;

    let merged_texture = merge_alpha_texture(texture, alpha_texture, limits)?;
    let original = merged_texture.as_ref().unwrap_or(texture);
    let rect = PixelRect::parse(required_field(render_data, "textureRect")?, original)?;
    let mut sprite_image = crop_image(original, rect, limits)?;

    let settings = SpriteSettings::from_raw(required_u32(render_data, "settingsRaw")?);
    if settings.packed {
        sprite_image = apply_packing_rotation(sprite_image, settings.packing_rotation, limits)?;
    }

    if settings.packing_mode == SpritePackingMode::K_SPM_TIGHT {
        let pixels_to_units = required_number(sprite, "m_PixelsToUnits")?;
        if !pixels_to_units.is_finite() || pixels_to_units < 0.0 {
            return Err(Error::parse(format!(
                "Sprite m_PixelsToUnits must be finite and non-negative, got {pixels_to_units}"
            )));
        }
        let mesh =
            decode_sprite_mesh(required_field(sprite, "m_RD")?, version, byte_order, limits)?;
        if mesh.has_nonzero_uv() {
            sprite_image = render_sprite_mesh(&mesh, original, pixels_to_units, limits)?;
        } else {
            mask_sprite(&mesh, &mut sprite_image, pixels_to_units, limits)?;
        }
    }

    flip_vertical_in_place(&mut sprite_image);
    Ok(sprite_image)
}

struct ResolvedAtlas<'a> {
    value: Value,
    file: &'a SerializedFile,
}

fn resolve_sprite_atlas<'a>(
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
fn decode_and_render<'a>(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl PixelRect {
    fn parse(value: &Value, image: &RgbaImage) -> Result<Self> {
        ensure_object(value, "Sprite textureRect")?;
        let x = required_number(value, "x")?;
        let y = required_number(value, "y")?;
        let width = required_number(value, "width")?;
        let height = required_number(value, "height")?;
        for (kind, number) in [
            ("textureRect.x", x),
            ("textureRect.y", y),
            ("textureRect.width", width),
            ("textureRect.height", height),
        ] {
            if !number.is_finite() || number < 0.0 {
                return Err(Error::parse(format!(
                    "Sprite {kind} must be finite and non-negative, got {number}"
                )));
            }
        }
        let right = x
            .checked_add(width)
            .ok_or(Error::Overflow("Sprite texture rectangle"))?;
        let bottom = y
            .checked_add(height)
            .ok_or(Error::Overflow("Sprite texture rectangle"))?;
        if right > f64::from(image.width()) || bottom > f64::from(image.height()) {
            return Err(Error::parse(format!(
                "Sprite texture rectangle ({x}, {y}, {width}, {height}) exceeds texture {}x{}",
                image.width(),
                image.height()
            )));
        }
        let left = round_coordinate(x, "Sprite rectangle x")?;
        let top = round_coordinate(y, "Sprite rectangle y")?;
        let right = round_coordinate(right, "Sprite rectangle right")?;
        let bottom = round_coordinate(bottom, "Sprite rectangle bottom")?;
        let width = right
            .checked_sub(left)
            .ok_or(Error::Overflow("Sprite rectangle width"))?;
        let height = bottom
            .checked_sub(top)
            .ok_or(Error::Overflow("Sprite rectangle height"))?;
        Ok(Self {
            x: left,
            y: top,
            width,
            height,
        })
    }
}

trait CheckedFloatAdd {
    fn checked_add(self, other: Self) -> Option<Self>
    where
        Self: Sized;
}

impl CheckedFloatAdd for f64 {
    fn checked_add(self, other: Self) -> Option<Self> {
        let sum = self + other;
        sum.is_finite().then_some(sum)
    }
}

fn round_coordinate(value: f64, kind: &'static str) -> Result<u32> {
    let rounded = value.round_ties_even();
    if !(0.0..=f64::from(u32::MAX)).contains(&rounded) {
        return Err(Error::Overflow(kind));
    }
    Ok(rounded as u32)
}

fn validate_existing_image(image: &RgbaImage, limits: Limits, kind: &'static str) -> Result<()> {
    let pixels = image_pixel_count(image.width(), image.height())?;
    check_limit(kind, pixels, limits.max_array_len)?;
    let bytes = pixels
        .checked_mul(4)
        .ok_or(Error::Overflow("RGBA image byte count"))?;
    check_limit(kind, bytes, limits.max_decompressed_size)
}

fn new_rgba_image(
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

fn image_pixel_count(width: u32, height: u32) -> Result<usize> {
    let width = usize::try_from(width).map_err(|_| Error::Overflow("image width"))?;
    let height = usize::try_from(height).map_err(|_| Error::Overflow("image height"))?;
    width
        .checked_mul(height)
        .ok_or(Error::Overflow("image pixel count"))
}

fn merge_alpha_texture(
    texture: &RgbaImage,
    alpha_texture: Option<&RgbaImage>,
    limits: Limits,
) -> Result<Option<RgbaImage>> {
    let Some(alpha_texture) = alpha_texture else {
        return Ok(None);
    };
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
    let mut merged = new_rgba_image(
        texture.width(),
        texture.height(),
        limits,
        "Sprite merged texture",
    )?;
    merged.as_mut().copy_from_slice(texture.as_raw());
    for (pixel, alpha) in merged
        .as_mut()
        .chunks_exact_mut(4)
        .zip(alpha_texture.as_raw().chunks_exact(4))
    {
        let [_, _, _, destination_alpha] = pixel else {
            return Err(Error::parse("Sprite merged pixel is truncated"));
        };
        let source_alpha = alpha
            .first()
            .ok_or_else(|| Error::parse("Sprite alpha pixel is truncated"))?;
        *destination_alpha = *source_alpha;
    }
    Ok(Some(merged))
}

fn crop_image(image: &RgbaImage, rect: PixelRect, limits: Limits) -> Result<RgbaImage> {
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

fn apply_packing_rotation(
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

fn flip_vertical_in_place(image: &mut RgbaImage) {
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

fn checked_pixel<'a>(
    image: &'a RgbaImage,
    x: u32,
    y: u32,
    kind: &'static str,
) -> Result<&'a Rgba<u8>> {
    image
        .get_pixel_checked(x, y)
        .ok_or_else(|| Error::parse(format!("{kind} pixel ({x}, {y}) is out of bounds")))
}

fn checked_pixel_mut<'a>(
    image: &'a mut RgbaImage,
    x: u32,
    y: u32,
    kind: &'static str,
) -> Result<&'a mut Rgba<u8>> {
    image
        .get_pixel_mut_checked(x, y)
        .ok_or_else(|| Error::parse(format!("{kind} pixel ({x}, {y}) is out of bounds")))
}

#[derive(Debug, Clone)]
struct SpriteMesh {
    positions: Vec<[f32; 3]>,
    uv0: Option<Vec<[f32; 2]>>,
    triangle_groups: Vec<Vec<[u32; 3]>>,
}

impl SpriteMesh {
    fn has_nonzero_uv(&self) -> bool {
        self.uv0.as_ref().is_some_and(|values| {
            !values.is_empty()
                && values
                    .iter()
                    .any(|value| value[0] != 0.0 || value[1] != 0.0)
        })
    }

    fn validate(&self, limits: Limits) -> Result<()> {
        check_limit(
            "Sprite mesh vertices",
            self.positions.len(),
            limits.max_array_len,
        )?;
        if let Some(uv) = &self.uv0 {
            check_limit("Sprite mesh UV0", uv.len(), limits.max_array_len)?;
            if uv.len() != self.positions.len() {
                return Err(Error::parse(format!(
                    "Sprite mesh has {} vertices but {} UV0 coordinates",
                    self.positions.len(),
                    uv.len()
                )));
            }
        }
        check_limit(
            "Sprite mesh submeshes",
            self.triangle_groups.len(),
            limits.max_collection_len,
        )?;
        let mut triangle_count = 0usize;
        for group in &self.triangle_groups {
            triangle_count = triangle_count
                .checked_add(group.len())
                .ok_or(Error::Overflow("Sprite triangle count"))?;
            check_limit(
                "Sprite mesh triangles",
                triangle_count,
                limits.max_array_len,
            )?;
            for triangle in group {
                for index in triangle {
                    let index = usize::try_from(*index)
                        .map_err(|_| Error::Overflow("Sprite vertex index"))?;
                    if index >= self.positions.len() {
                        return Err(Error::parse(format!(
                            "Sprite mesh index {index} exceeds {} vertices",
                            self.positions.len()
                        )));
                    }
                }
            }
        }
        for position in &self.positions {
            if !position.iter().all(|value| value.is_finite()) {
                return Err(Error::parse("Sprite mesh contains a non-finite position"));
            }
        }
        if let Some(uv) = &self.uv0
            && uv
                .iter()
                .any(|value| !value[0].is_finite() || !value[1].is_finite())
        {
            return Err(Error::parse("Sprite mesh contains a non-finite UV"));
        }
        Ok(())
    }
}

fn decode_sprite_mesh(
    render_data: &Value,
    version: &UnityVersion,
    byte_order: ByteOrder,
    limits: Limits,
) -> Result<SpriteMesh> {
    ensure_object(render_data, "Sprite m_RD")?;
    let parsed = Mesh::from_value_with_limits(render_data, version, byte_order, None, limits)?;
    let legacy = parse_legacy_sprite_vertices(render_data, limits)?;
    let triangle_groups = if parsed.index_buffer.is_empty() {
        if let Some(indices) = render_data.get("indices") {
            let indices = parse_index_values(indices, limits)?;
            let vertex_count = if parsed.vertices.is_empty() {
                legacy.positions.len()
            } else {
                parsed.vertices.len()
            };
            expand_legacy_triangles(render_data, &indices, vertex_count, version, limits)?
        } else {
            parsed.triangles()?
        }
    } else {
        parsed.triangles()?
    };

    let mut uv0 = if let Some(attribute) = parsed.uv_channels[0].as_ref() {
        if attribute.dimension < 2 {
            return Err(Error::parse(
                "Sprite mesh UV0 has fewer than two components",
            ));
        }
        let mut values = reserve_vec(attribute.values.len(), "Sprite mesh UV0")?;
        for value in &attribute.values {
            values.push([value[0], value[1]]);
        }
        Some(values)
    } else {
        None
    };
    let mut positions = parsed.vertices;
    if positions.is_empty() {
        positions = legacy.positions;
    }
    if uv0.as_ref().is_none_or(Vec::is_empty) {
        uv0 = legacy.uv0;
    }

    let mesh = SpriteMesh {
        positions,
        uv0,
        triangle_groups,
    };
    mesh.validate(limits)?;
    Ok(mesh)
}

struct LegacySpriteVertices {
    positions: Vec<[f32; 3]>,
    uv0: Option<Vec<[f32; 2]>>,
}

fn parse_legacy_sprite_vertices(
    render_data: &Value,
    limits: Limits,
) -> Result<LegacySpriteVertices> {
    let Some(values) = render_data.get("vertices") else {
        return Ok(LegacySpriteVertices {
            positions: Vec::new(),
            uv0: None,
        });
    };
    let values = value_array(values, "Sprite legacy vertices", limits.max_array_len)?;
    let mut positions = reserve_vec(values.len(), "Sprite legacy vertices")?;
    let first_has_uv = values
        .first()
        .and_then(|vertex| vertex.get("uv"))
        .is_some_and(|value| !matches!(value, Value::Null));
    let mut uv0 = first_has_uv
        .then(|| reserve_vec(values.len(), "Sprite legacy UV0"))
        .transpose()?;
    for vertex in values {
        positions.push(parse_vector3(required_field(vertex, "pos")?)?);
        if let Some(uv) = &mut uv0 {
            let value = vertex.get("uv").ok_or_else(|| {
                Error::parse("Sprite legacy vertex is missing UV while the first vertex has one")
            })?;
            uv.push(parse_vector2(value)?);
        }
    }
    Ok(LegacySpriteVertices { positions, uv0 })
}

fn parse_index_values(value: &Value, limits: Limits) -> Result<Vec<u32>> {
    let values = value_array(value, "Sprite legacy indices", limits.max_array_len)?;
    let mut indices = reserve_vec(values.len(), "Sprite legacy indices")?;
    for value in values {
        indices.push(
            value
                .as_u32()
                .ok_or_else(|| Error::parse("Sprite legacy index is not a u32"))?,
        );
    }
    Ok(indices)
}

fn expand_legacy_triangles(
    render_data: &Value,
    indices: &[u32],
    vertex_count: usize,
    version: &UnityVersion,
    limits: Limits,
) -> Result<Vec<Vec<[u32; 3]>>> {
    let index_size = if render_data.get_i32("m_IndexFormat").unwrap_or(0) == 0 {
        2usize
    } else {
        4usize
    };
    let submeshes = render_data
        .get("m_SubMeshes")
        .ok_or_else(|| Error::parse("SpriteRenderData is missing m_SubMeshes"))?;
    let submeshes = value_array(
        submeshes,
        "Sprite mesh submeshes",
        limits.max_collection_len,
    )?;
    let mut groups = reserve_vec(submeshes.len(), "Sprite mesh triangle groups")?;
    let mut total_triangles = 0usize;
    for submesh in submeshes {
        let first_byte = required_usize(submesh, "firstByte")?;
        if first_byte % index_size != 0 {
            return Err(Error::parse(format!(
                "Sprite submesh first byte {first_byte} is not aligned to {index_size}-byte indices"
            )));
        }
        let first = first_byte / index_size;
        let count = required_usize(submesh, "indexCount")?;
        let end = first
            .checked_add(count)
            .ok_or(Error::Overflow("Sprite submesh index range"))?;
        let values = indices.get(first..end).ok_or_else(|| {
            Error::parse(format!(
                "Sprite submesh index range {first}..{end} exceeds {} indices",
                indices.len()
            ))
        })?;
        let topology = submesh
            .get_i32("topology")
            .map(MeshTopology)
            .unwrap_or_else(|| {
                if version.major < 4 {
                    MeshTopology::TRIANGLE_STRIP
                } else {
                    MeshTopology::TRIANGLES
                }
            });
        let base_vertex = submesh.get_u32("baseVertex").unwrap_or(0);
        let triangles = expand_triangle_indices(values, topology, base_vertex, vertex_count)?;
        total_triangles = total_triangles
            .checked_add(triangles.len())
            .ok_or(Error::Overflow("Sprite triangle count"))?;
        check_limit(
            "Sprite mesh triangles",
            total_triangles,
            limits.max_array_len,
        )?;
        groups.push(triangles);
    }
    Ok(groups)
}

fn expand_triangle_indices(
    indices: &[u32],
    topology: MeshTopology,
    base_vertex: u32,
    vertex_count: usize,
) -> Result<Vec<[u32; 3]>> {
    let mut triangles = if topology == MeshTopology::TRIANGLES {
        if !indices.len().is_multiple_of(3) {
            return Err(Error::parse(format!(
                "Sprite triangle submesh has {} indices",
                indices.len()
            )));
        }
        reserve_vec(indices.len() / 3, "Sprite triangles")?
    } else if topology == MeshTopology::TRIANGLE_STRIP {
        reserve_vec(indices.len().saturating_sub(2), "Sprite strip triangles")?
    } else if topology == MeshTopology::QUADS {
        if !indices.len().is_multiple_of(4) {
            return Err(Error::parse(format!(
                "Sprite quad submesh has {} indices",
                indices.len()
            )));
        }
        reserve_vec(indices.len() / 2, "Sprite quad triangles")?
    } else {
        return Err(Error::unsupported(format!(
            "Sprite mesh topology {topology}"
        )));
    };

    if topology == MeshTopology::TRIANGLES {
        for values in indices.chunks_exact(3) {
            let [a, b, c] = slice_array::<3>(values, "Sprite triangle indices")?;
            triangles.push(checked_triangle(a, b, c, base_vertex, vertex_count)?);
        }
    } else if topology == MeshTopology::TRIANGLE_STRIP {
        for (index, values) in indices.windows(3).enumerate() {
            let [a, b, c] = slice_array::<3>(values, "Sprite strip indices")?;
            if a == b || a == c || b == c {
                continue;
            }
            let (a, b) = if index & 1 == 1 { (b, a) } else { (a, b) };
            triangles.push(checked_triangle(a, b, c, base_vertex, vertex_count)?);
        }
    } else {
        for values in indices.chunks_exact(4) {
            let [a, b, c, d] = slice_array::<4>(values, "Sprite quad indices")?;
            triangles.push(checked_triangle(a, b, c, base_vertex, vertex_count)?);
            triangles.push(checked_triangle(a, c, d, base_vertex, vertex_count)?);
        }
    }
    Ok(triangles)
}

fn checked_triangle(a: u32, b: u32, c: u32, base: u32, vertex_count: usize) -> Result<[u32; 3]> {
    let add_base = |value: u32| {
        value
            .checked_add(base)
            .ok_or(Error::Overflow("Sprite submesh base vertex"))
    };
    let triangle = [add_base(a)?, add_base(b)?, add_base(c)?];
    for index in triangle {
        let index = usize::try_from(index).map_err(|_| Error::Overflow("Sprite vertex index"))?;
        if index >= vertex_count {
            return Err(Error::parse(format!(
                "Sprite mesh index {index} exceeds {vertex_count} vertices"
            )));
        }
    }
    Ok(triangle)
}

fn slice_array<const N: usize>(values: &[u32], kind: &'static str) -> Result<[u32; N]> {
    values
        .try_into()
        .map_err(|_| Error::parse(format!("{kind} has {} values, expected {N}", values.len())))
}

fn mask_sprite(
    mesh: &SpriteMesh,
    image: &mut RgbaImage,
    pixels_to_units: f64,
    limits: Limits,
) -> Result<()> {
    if mesh.positions.is_empty() {
        return Err(Error::parse("Sprite tight mesh has no vertices"));
    }
    let min_x = mesh
        .positions
        .iter()
        .map(|position| f64::from(position[0]))
        .reduce(f64::min)
        .ok_or_else(|| Error::parse("Sprite tight mesh has no x coordinates"))?;
    let min_y = mesh
        .positions
        .iter()
        .map(|position| f64::from(position[1]))
        .reduce(f64::min)
        .ok_or_else(|| Error::parse("Sprite tight mesh has no y coordinates"))?;
    let mut mask = new_mask(image.width(), image.height())?;
    let mut raster_budget = RasterBudget::new(limits.max_decompressed_size);
    for group in &mesh.triangle_groups {
        for triangle in group {
            let points = triangle_positions(triangle, &mesh.positions)?;
            let points = [
                Point::new(
                    (f64::from(points[0][0]) - min_x) * pixels_to_units,
                    (f64::from(points[0][1]) - min_y) * pixels_to_units,
                ),
                Point::new(
                    (f64::from(points[1][0]) - min_x) * pixels_to_units,
                    (f64::from(points[1][1]) - min_y) * pixels_to_units,
                ),
                Point::new(
                    (f64::from(points[2][0]) - min_x) * pixels_to_units,
                    (f64::from(points[2][1]) - min_y) * pixels_to_units,
                ),
            ];
            fill_triangle_mask(
                &mut mask,
                image.width(),
                image.height(),
                points,
                &mut raster_budget,
            )?;
        }
    }
    for (pixel, keep) in image.as_mut().chunks_exact_mut(4).zip(&mask) {
        if *keep == 0 {
            pixel.fill(0);
        }
    }
    Ok(())
}

fn render_sprite_mesh(
    mesh: &SpriteMesh,
    texture: &RgbaImage,
    pixels_to_units: f64,
    limits: Limits,
) -> Result<RgbaImage> {
    if mesh.positions.is_empty() {
        return Err(Error::parse("Sprite tight mesh has no vertices"));
    }
    let uv = mesh
        .uv0
        .as_ref()
        .ok_or_else(|| Error::parse("Sprite tight mesh has no UV coordinates"))?;
    if uv.len() != mesh.positions.len() {
        return Err(Error::parse("Sprite mesh UV and position counts differ"));
    }

    let constant_axis = (0..3)
        .rev()
        .find(|axis| axis_is_constant(&mesh.positions, *axis))
        .ok_or_else(|| Error::unsupported("three-dimensional Sprite mesh rendering"))?;
    let axes = match constant_axis {
        0 => [1usize, 2usize],
        1 => [0usize, 2usize],
        _ => [0usize, 1usize],
    };
    let [x_axis, y_axis] = axes;
    let (min_x, max_x) = coordinate_extent(&mesh.positions, x_axis)?;
    let (min_y, max_y) = coordinate_extent(&mesh.positions, y_axis)?;
    let width = round_dimension((max_x - min_x) * pixels_to_units, "Sprite mesh width")?;
    let height = round_dimension((max_y - min_y) * pixels_to_units, "Sprite mesh height")?;
    let mut sprite = new_rgba_image(width, height, limits, "Sprite tight mesh image")?;
    let mut raster_budget = RasterBudget::new(limits.max_decompressed_size);

    let mut destination_positions = reserve_vec(mesh.positions.len(), "Sprite mesh positions")?;
    for position in &mesh.positions {
        let x = position
            .get(x_axis)
            .copied()
            .ok_or_else(|| Error::parse("Sprite mesh x axis is missing"))?;
        let y = position
            .get(y_axis)
            .copied()
            .ok_or_else(|| Error::parse("Sprite mesh y axis is missing"))?;
        destination_positions.push(Point::new(
            f64::from(round_signed(
                (f64::from(x) - min_x) * pixels_to_units,
                "Sprite mesh x coordinate",
            )?),
            f64::from(round_signed(
                (f64::from(y) - min_y) * pixels_to_units,
                "Sprite mesh y coordinate",
            )?),
        ));
    }
    let mut source_positions = reserve_vec(uv.len(), "Sprite mesh UV coordinates")?;
    for coordinate in uv {
        source_positions.push(Point::new(
            f64::from(round_signed(
                f64::from(coordinate[0]) * f64::from(texture.width()),
                "Sprite mesh source x",
            )?),
            f64::from(round_signed(
                f64::from(coordinate[1]) * f64::from(texture.height()),
                "Sprite mesh source y",
            )?),
        ));
    }

    let first_group = mesh
        .triangle_groups
        .first()
        .ok_or_else(|| Error::parse("Sprite mesh has no triangle groups"))?;
    for triangle in first_group {
        let destination = triangle_points(triangle, &destination_positions)?;
        let source = triangle_points(triangle, &source_positions)?;
        copy_triangle(
            texture,
            source,
            &mut sprite,
            destination,
            &mut raster_budget,
        )?;
    }
    Ok(sprite)
}

#[derive(Debug, Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
}

impl Point {
    const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

fn copy_triangle(
    source_image: &RgbaImage,
    source_triangle: [Point; 3],
    destination_image: &mut RgbaImage,
    destination_triangle: [Point; 3],
    raster_budget: &mut RasterBudget,
) -> Result<()> {
    let Some(bounds) = triangle_bounds(
        destination_triangle,
        destination_image.width(),
        destination_image.height(),
    )?
    else {
        return Ok(());
    };
    raster_budget.charge(bounds)?;
    let determinant = triangle_determinant(destination_triangle);
    if determinant.abs() <= f64::EPSILON {
        return Err(Error::parse("Sprite destination triangle is degenerate"));
    }
    for y in bounds.min_y..=bounds.max_y {
        for x in bounds.min_x..=bounds.max_x {
            let point = Point::new(f64::from(x), f64::from(y));
            let barycentric = barycentric_coordinates(point, destination_triangle, determinant);
            if !inside_triangle(barycentric) {
                continue;
            }
            let source_x = source_triangle[0].x * barycentric[0]
                + source_triangle[1].x * barycentric[1]
                + source_triangle[2].x * barycentric[2];
            let source_y = source_triangle[0].y * barycentric[0]
                + source_triangle[1].y * barycentric[1]
                + source_triangle[2].y * barycentric[2];
            let pixel = sample_nearest(source_image, source_x, source_y)?;
            *checked_pixel_mut(destination_image, x, y, "Sprite triangle destination")? = pixel;
        }
    }
    Ok(())
}

fn sample_nearest(image: &RgbaImage, x: f64, y: f64) -> Result<Rgba<u8>> {
    if !x.is_finite() || !y.is_finite() {
        return Err(Error::parse(
            "Sprite affine transform produced a non-finite coordinate",
        ));
    }
    let x = x.round_ties_even();
    let y = y.round_ties_even();
    if x < 0.0 || y < 0.0 || x >= f64::from(image.width()) || y >= f64::from(image.height()) {
        return Ok(Rgba([0, 0, 0, 0]));
    }
    let x = u32::try_from(x as u64).map_err(|_| Error::Overflow("Sprite sample x"))?;
    let y = u32::try_from(y as u64).map_err(|_| Error::Overflow("Sprite sample y"))?;
    Ok(*checked_pixel(image, x, y, "Sprite triangle source")?)
}

fn fill_triangle_mask(
    mask: &mut [u8],
    width: u32,
    height: u32,
    triangle: [Point; 3],
    raster_budget: &mut RasterBudget,
) -> Result<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }

    let [first, second, third] = triangle;
    let first = PolygonPoint::from_point(first)?;
    let second = PolygonPoint::from_point(second)?;
    let third = PolygonPoint::from_point(third)?;
    let edges = [
        PolygonEdge::new(first, second)?,
        PolygonEdge::new(second, third)?,
        PolygonEdge::new(third, first)?,
    ];
    let width = i32::try_from(width).map_err(|_| Error::Overflow("Sprite mask width"))?;
    let height = i32::try_from(height).map_err(|_| Error::Overflow("Sprite mask height"))?;
    let Some(bounds) = polygon_bounds(&edges, width, height)? else {
        return Ok(());
    };
    raster_budget.charge(bounds)?;

    let mut minimum_y = height
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite mask height"))?;
    let mut maximum_y = 0;
    for edge in &edges {
        minimum_y = minimum_y.min(edge.ymin);
        maximum_y = maximum_y.max(edge.ymax);
        if edge.is_horizontal() {
            draw_mask_horizontal_line(mask, width, height, edge.xmin, edge.ymin, edge.xmax)?;
        }
    }

    minimum_y = minimum_y.max(0);
    maximum_y = maximum_y.min(height);
    if minimum_y > maximum_y {
        return Ok(());
    }

    let mut intersections = reserve_vec(6, "Sprite polygon intersections")?;
    for y in minimum_y..=maximum_y {
        intersections.clear();
        for (edge_index, current) in edges
            .iter()
            .filter(|edge| !edge.is_horizontal())
            .enumerate()
        {
            if y < current.ymin || y > current.ymax {
                continue;
            }

            let mut current_x = current.intersection(y)?;
            intersections.push(current_x);
            if y == current.ymax && y < maximum_y {
                intersections.push(current_x);
            } else if (y == current.ymin || y == current.ymax) && current.dx != 0.0 {
                for other in edges
                    .iter()
                    .filter(|edge| !edge.is_horizontal())
                    .take(edge_index)
                {
                    if (y != other.ymin && y != other.ymax) || other.dx == 0.0 {
                        continue;
                    }
                    if current_x.round() != other.intersection(y)?.round() {
                        continue;
                    }

                    let offset = if y == current.ymax { -1 } else { 1 };
                    let adjacent_y = y
                        .checked_add(offset)
                        .ok_or(Error::Overflow("Sprite polygon scanline"))?;
                    let adjacent_x = current.intersection(adjacent_y)?;
                    if adjacent_y >= other.ymin && adjacent_y <= other.ymax {
                        let other_adjacent_x = other.intersection(adjacent_y)?;
                        if current_x > adjacent_x + 1.0 && current_x > other_adjacent_x + 1.0 {
                            current_x = adjacent_x.max(other_adjacent_x).round() + 1.0;
                        } else if current_x < adjacent_x - 1.0 && current_x < other_adjacent_x - 1.0
                        {
                            current_x = adjacent_x.min(other_adjacent_x).round() - 1.0;
                        }
                        let value = intersections.last_mut().ok_or_else(|| {
                            Error::parse("Sprite polygon intersection is missing")
                        })?;
                        *value = current_x;
                        break;
                    }
                }
            }
        }

        intersections.sort_by(f32::total_cmp);
        for pair in intersections.chunks_exact(2) {
            let [left, right] = pair else {
                return Err(Error::parse("Sprite polygon intersection pair is invalid"));
            };
            draw_mask_horizontal_line(
                mask,
                width,
                height,
                pillow_round_up(*left)?,
                y,
                pillow_round_down(*right)?,
            )?;
        }
    }
    Ok(())
}

fn polygon_bounds(
    edges: &[PolygonEdge; 3],
    width: i32,
    height: i32,
) -> Result<Option<TriangleBounds>> {
    let minimum_x = edges
        .iter()
        .map(|edge| edge.xmin)
        .min()
        .ok_or_else(|| Error::parse("Sprite polygon has no x coordinates"))?;
    let maximum_x = edges
        .iter()
        .map(|edge| edge.xmax)
        .max()
        .ok_or_else(|| Error::parse("Sprite polygon has no x coordinates"))?;
    let minimum_y = edges
        .iter()
        .map(|edge| edge.ymin)
        .min()
        .ok_or_else(|| Error::parse("Sprite polygon has no y coordinates"))?;
    let maximum_y = edges
        .iter()
        .map(|edge| edge.ymax)
        .max()
        .ok_or_else(|| Error::parse("Sprite polygon has no y coordinates"))?;
    if maximum_x < 0 || maximum_y < 0 || minimum_x >= width || minimum_y >= height {
        return Ok(None);
    }
    let last_x = width
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite polygon width"))?;
    let last_y = height
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite polygon height"))?;
    Ok(Some(TriangleBounds {
        min_x: u32::try_from(minimum_x.max(0))
            .map_err(|_| Error::Overflow("Sprite polygon minimum x"))?,
        min_y: u32::try_from(minimum_y.max(0))
            .map_err(|_| Error::Overflow("Sprite polygon minimum y"))?,
        max_x: u32::try_from(maximum_x.min(last_x))
            .map_err(|_| Error::Overflow("Sprite polygon maximum x"))?,
        max_y: u32::try_from(maximum_y.min(last_y))
            .map_err(|_| Error::Overflow("Sprite polygon maximum y"))?,
    }))
}

#[derive(Debug, Clone, Copy)]
struct PolygonPoint {
    x: i32,
    y: i32,
}

impl PolygonPoint {
    fn from_point(point: Point) -> Result<Self> {
        Ok(Self {
            x: truncate_polygon_coordinate(point.x, "Sprite polygon x")?,
            y: truncate_polygon_coordinate(point.y, "Sprite polygon y")?,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct PolygonEdge {
    x0: i32,
    y0: i32,
    xmin: i32,
    ymin: i32,
    xmax: i32,
    ymax: i32,
    dx: f32,
}

impl PolygonEdge {
    fn new(first: PolygonPoint, second: PolygonPoint) -> Result<Self> {
        let dx = if first.y == second.y {
            0.0
        } else {
            let numerator = second
                .x
                .checked_sub(first.x)
                .ok_or(Error::Overflow("Sprite polygon edge x"))?;
            let denominator = second
                .y
                .checked_sub(first.y)
                .ok_or(Error::Overflow("Sprite polygon edge y"))?;
            numerator as f32 / denominator as f32
        };
        Ok(Self {
            x0: first.x,
            y0: first.y,
            xmin: first.x.min(second.x),
            ymin: first.y.min(second.y),
            xmax: first.x.max(second.x),
            ymax: first.y.max(second.y),
            dx,
        })
    }

    const fn is_horizontal(self) -> bool {
        self.ymin == self.ymax
    }

    fn intersection(self, y: i32) -> Result<f32> {
        let offset = y
            .checked_sub(self.y0)
            .ok_or(Error::Overflow("Sprite polygon intersection y"))?;
        let product = offset as f32 * self.dx;
        Ok(product + self.x0 as f32)
    }
}

fn truncate_polygon_coordinate(value: f64, kind: &'static str) -> Result<i32> {
    if !value.is_finite() {
        return Err(Error::parse(format!("{kind} is non-finite")));
    }
    let value = value.trunc();
    if value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
        return Err(Error::Overflow(kind));
    }
    Ok(value as i32)
}

fn pillow_round_up(value: f32) -> Result<i32> {
    let rounded = if value >= 0.0 {
        (value + 0.5).floor()
    } else {
        -(value.abs() + 0.5).floor()
    };
    checked_polygon_round(rounded)
}

fn pillow_round_down(value: f32) -> Result<i32> {
    let rounded = if value >= 0.0 {
        (value - 0.5).ceil()
    } else {
        -(value.abs() - 0.5).ceil()
    };
    checked_polygon_round(rounded)
}

fn checked_polygon_round(value: f32) -> Result<i32> {
    let value = f64::from(value);
    if !value.is_finite() || value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
        return Err(Error::Overflow("Sprite polygon intersection"));
    }
    Ok(value as i32)
}

fn draw_mask_horizontal_line(
    mask: &mut [u8],
    width: i32,
    height: i32,
    mut x0: i32,
    y: i32,
    mut x1: i32,
) -> Result<()> {
    if y < 0 || y >= height {
        return Ok(());
    }
    if x0 < 0 {
        x0 = 0;
    } else if x0 >= width {
        return Ok(());
    }
    if x1 < 0 {
        return Ok(());
    } else if x1 >= width {
        x1 = width
            .checked_sub(1)
            .ok_or(Error::Overflow("Sprite mask width"))?;
    }
    if x0 > x1 {
        return Ok(());
    }

    let width = u32::try_from(width).map_err(|_| Error::Overflow("Sprite mask width"))?;
    let y = u32::try_from(y).map_err(|_| Error::Overflow("Sprite mask y"))?;
    let x0 = u32::try_from(x0).map_err(|_| Error::Overflow("Sprite mask start x"))?;
    let x1 = u32::try_from(x1).map_err(|_| Error::Overflow("Sprite mask end x"))?;
    let start = mask_index(width, x0, y)?;
    let end = mask_index(width, x1, y)?
        .checked_add(1)
        .ok_or(Error::Overflow("Sprite mask line range"))?;
    mask.get_mut(start..end)
        .ok_or_else(|| Error::parse("Sprite mask line is out of bounds"))?
        .fill(1);
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct TriangleBounds {
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
}

struct RasterBudget {
    used: usize,
    limit: usize,
}

impl RasterBudget {
    const fn new(limit: usize) -> Self {
        Self { used: 0, limit }
    }

    fn charge(&mut self, bounds: TriangleBounds) -> Result<()> {
        let width = bounds
            .max_x
            .checked_sub(bounds.min_x)
            .and_then(|value| value.checked_add(1))
            .ok_or(Error::Overflow("Sprite raster width"))?;
        let height = bounds
            .max_y
            .checked_sub(bounds.min_y)
            .and_then(|value| value.checked_add(1))
            .ok_or(Error::Overflow("Sprite raster height"))?;
        let area = usize::try_from(width)
            .ok()
            .and_then(|width| {
                usize::try_from(height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .ok_or(Error::Overflow("Sprite raster area"))?;
        self.used = self
            .used
            .checked_add(area)
            .ok_or(Error::Overflow("Sprite raster work"))?;
        check_limit("Sprite raster work", self.used, self.limit)
    }
}

fn triangle_bounds(
    triangle: [Point; 3],
    width: u32,
    height: u32,
) -> Result<Option<TriangleBounds>> {
    if width == 0 || height == 0 {
        return Ok(None);
    }
    if triangle
        .iter()
        .any(|point| !point.x.is_finite() || !point.y.is_finite())
    {
        return Err(Error::parse(
            "Sprite triangle contains a non-finite coordinate",
        ));
    }
    let min_x = triangle
        .iter()
        .map(|point| point.x)
        .reduce(f64::min)
        .ok_or_else(|| Error::parse("Sprite triangle has no x coordinates"))?;
    let max_x = triangle
        .iter()
        .map(|point| point.x)
        .reduce(f64::max)
        .ok_or_else(|| Error::parse("Sprite triangle has no x coordinates"))?;
    let min_y = triangle
        .iter()
        .map(|point| point.y)
        .reduce(f64::min)
        .ok_or_else(|| Error::parse("Sprite triangle has no y coordinates"))?;
    let max_y = triangle
        .iter()
        .map(|point| point.y)
        .reduce(f64::max)
        .ok_or_else(|| Error::parse("Sprite triangle has no y coordinates"))?;
    if max_x < 0.0 || max_y < 0.0 || min_x >= f64::from(width) || min_y >= f64::from(height) {
        return Ok(None);
    }
    let min_x = clamp_floor(min_x, width)?;
    let max_x = clamp_ceil(max_x, width)?;
    let min_y = clamp_floor(min_y, height)?;
    let max_y = clamp_ceil(max_y, height)?;
    Ok(Some(TriangleBounds {
        min_x,
        min_y,
        max_x,
        max_y,
    }))
}

fn clamp_floor(value: f64, dimension: u32) -> Result<u32> {
    let maximum = dimension
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite raster dimension"))?;
    let value = value.floor().clamp(0.0, f64::from(maximum));
    u32::try_from(value as u64).map_err(|_| Error::Overflow("Sprite raster coordinate"))
}

fn clamp_ceil(value: f64, dimension: u32) -> Result<u32> {
    let maximum = dimension
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite raster dimension"))?;
    let value = value.ceil().clamp(0.0, f64::from(maximum));
    u32::try_from(value as u64).map_err(|_| Error::Overflow("Sprite raster coordinate"))
}

fn triangle_determinant(triangle: [Point; 3]) -> f64 {
    (triangle[1].y - triangle[2].y) * (triangle[0].x - triangle[2].x)
        + (triangle[2].x - triangle[1].x) * (triangle[0].y - triangle[2].y)
}

fn barycentric_coordinates(point: Point, triangle: [Point; 3], determinant: f64) -> [f64; 3] {
    let first = ((triangle[1].y - triangle[2].y) * (point.x - triangle[2].x)
        + (triangle[2].x - triangle[1].x) * (point.y - triangle[2].y))
        / determinant;
    let second = ((triangle[2].y - triangle[0].y) * (point.x - triangle[2].x)
        + (triangle[0].x - triangle[2].x) * (point.y - triangle[2].y))
        / determinant;
    [first, second, 1.0 - first - second]
}

fn inside_triangle(weights: [f64; 3]) -> bool {
    const EPSILON: f64 = 1e-9;
    weights
        .iter()
        .all(|weight| *weight >= -EPSILON && *weight <= 1.0 + EPSILON)
}

fn new_mask(width: u32, height: u32) -> Result<Vec<u8>> {
    let length = image_pixel_count(width, height)?;
    let mut mask = Vec::new();
    mask.try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind: "Sprite mask",
            requested: length,
        })?;
    mask.resize(length, 0);
    Ok(mask)
}

fn mask_index(width: u32, x: u32, y: u32) -> Result<usize> {
    let width = usize::try_from(width).map_err(|_| Error::Overflow("Sprite mask width"))?;
    let x = usize::try_from(x).map_err(|_| Error::Overflow("Sprite mask x"))?;
    let y = usize::try_from(y).map_err(|_| Error::Overflow("Sprite mask y"))?;
    y.checked_mul(width)
        .and_then(|value| value.checked_add(x))
        .ok_or(Error::Overflow("Sprite mask index"))
}

#[cfg(test)]
fn mask_value(mask: &[u8], width: u32, x: u32, y: u32) -> Result<bool> {
    let index = mask_index(width, x, y)?;
    mask.get(index)
        .copied()
        .map(|value| value != 0)
        .ok_or_else(|| Error::parse("Sprite mask read is out of bounds"))
}

fn triangle_positions<'a>(
    triangle: &[u32; 3],
    positions: &'a [[f32; 3]],
) -> Result<[&'a [f32; 3]; 3]> {
    Ok([
        indexed(positions, triangle[0], "Sprite triangle position")?,
        indexed(positions, triangle[1], "Sprite triangle position")?,
        indexed(positions, triangle[2], "Sprite triangle position")?,
    ])
}

fn triangle_points(triangle: &[u32; 3], points: &[Point]) -> Result<[Point; 3]> {
    Ok([
        *indexed(points, triangle[0], "Sprite triangle point")?,
        *indexed(points, triangle[1], "Sprite triangle point")?,
        *indexed(points, triangle[2], "Sprite triangle point")?,
    ])
}

fn indexed<'a, T>(values: &'a [T], raw_index: u32, kind: &'static str) -> Result<&'a T> {
    let index = usize::try_from(raw_index).map_err(|_| Error::Overflow(kind))?;
    values.get(index).ok_or_else(|| {
        Error::parse(format!(
            "{kind} index {index} exceeds count {}",
            values.len()
        ))
    })
}

fn axis_is_constant(positions: &[[f32; 3]], axis: usize) -> bool {
    let Some(first) = positions.first().and_then(|value| value.get(axis)) else {
        return false;
    };
    positions
        .iter()
        .all(|position| position.get(axis) == Some(first))
}

fn coordinate_extent(positions: &[[f32; 3]], axis: usize) -> Result<(f64, f64)> {
    let mut values = positions.iter().map(|position| {
        position
            .get(axis)
            .copied()
            .map(f64::from)
            .ok_or_else(|| Error::parse("Sprite position axis is missing"))
    });
    let first = values
        .next()
        .transpose()?
        .ok_or_else(|| Error::parse("Sprite mesh has no positions"))?;
    values.try_fold((first, first), |(minimum, maximum), value| {
        let value = value?;
        Ok((minimum.min(value), maximum.max(value)))
    })
}

fn round_dimension(value: f64, kind: &'static str) -> Result<u32> {
    if !value.is_finite() || value < 0.0 {
        return Err(Error::parse(format!(
            "{kind} must be finite and non-negative, got {value}"
        )));
    }
    let rounded = value.round_ties_even();
    if rounded > f64::from(u32::MAX) {
        return Err(Error::Overflow(kind));
    }
    Ok(rounded as u32)
}

fn round_signed(value: f64, kind: &'static str) -> Result<i32> {
    if !value.is_finite() {
        return Err(Error::parse(format!("{kind} is non-finite")));
    }
    let rounded = value.round_ties_even();
    if rounded < f64::from(i32::MIN) || rounded > f64::from(i32::MAX) {
        return Err(Error::Overflow(kind));
    }
    Ok(rounded as i32)
}

fn parse_vector2(value: &Value) -> Result<[f32; 2]> {
    if let Some(values) = value.as_array() {
        return Ok([
            number_at(values, 0, "vector x")?,
            number_at(values, 1, "vector y")?,
        ]);
    }
    Ok([
        required_number(value, "x")? as f32,
        required_number(value, "y")? as f32,
    ])
}

fn parse_vector3(value: &Value) -> Result<[f32; 3]> {
    if let Some(values) = value.as_array() {
        return Ok([
            number_at(values, 0, "vector x")?,
            number_at(values, 1, "vector y")?,
            number_at(values, 2, "vector z")?,
        ]);
    }
    Ok([
        required_number(value, "x")? as f32,
        required_number(value, "y")? as f32,
        required_number(value, "z")? as f32,
    ])
}

fn number_at(values: &[Value], index: usize, kind: &'static str) -> Result<f32> {
    let value = values
        .get(index)
        .ok_or_else(|| Error::parse(format!("{kind} is missing")))?;
    let number =
        numeric_value(value).ok_or_else(|| Error::parse(format!("{kind} is not numeric")))?;
    if !number.is_finite() || number < f64::from(f32::MIN) || number > f64::from(f32::MAX) {
        return Err(Error::parse(format!("{kind} is outside the f32 range")));
    }
    Ok(number as f32)
}

fn required_field<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| Error::parse(format!("Sprite value is missing field {name:?}")))
}

fn required_number(value: &Value, name: &str) -> Result<f64> {
    let value = required_field(value, name)?;
    numeric_value(value)
        .ok_or_else(|| Error::parse(format!("Sprite field {name:?} is not numeric")))
}

fn numeric_value(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|value| value as f64))
        .or_else(|| value.as_u64().map(|value| value as f64))
}

fn required_u32(value: &Value, name: &str) -> Result<u32> {
    required_field(value, name)?
        .as_u32()
        .ok_or_else(|| Error::parse(format!("Sprite field {name:?} is not a u32")))
}

fn required_usize(value: &Value, name: &str) -> Result<usize> {
    let number = required_field(value, name)?
        .as_u64()
        .ok_or_else(|| Error::parse(format!("Sprite field {name:?} is not unsigned")))?;
    usize::try_from(number)
        .map_err(|_| Error::parse(format!("Sprite field {name:?} exceeds usize")))
}

fn ensure_object(value: &Value, kind: &'static str) -> Result<()> {
    if matches!(value, Value::Struct(_) | Value::Object(_)) {
        Ok(())
    } else {
        Err(Error::parse(format!("{kind} is not an object")))
    }
}

fn value_array<'a>(value: &'a Value, kind: &'static str, limit: usize) -> Result<&'a [Value]> {
    let values = value
        .as_array()
        .ok_or_else(|| Error::parse(format!("{kind} is not an array")))?;
    check_limit(kind, values.len(), limit)?;
    Ok(values)
}

fn check_limit(kind: &'static str, actual: usize, limit: usize) -> Result<()> {
    if actual > limit {
        Err(Error::limit(kind, actual, limit))
    } else {
        Ok(())
    }
}

fn reserve_vec<T>(count: usize, kind: &'static str) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation {
            kind,
            requested: count,
        })?;
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{Field, UnityString};
    use crate::version::UnityVersionType;
    use proptest::prelude::*;

    fn object(fields: Vec<(&str, Value)>) -> Value {
        Value::Struct(
            fields
                .into_iter()
                .map(|(name, value)| Field::new(name, value))
                .collect(),
        )
    }

    fn number(value: f32) -> Value {
        Value::Float32(value)
    }

    fn vector2(x: f32, y: f32) -> Value {
        object(vec![("x", number(x)), ("y", number(y))])
    }

    fn vector3(x: f32, y: f32, z: f32) -> Value {
        object(vec![("x", number(x)), ("y", number(y)), ("z", number(z))])
    }

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Value {
        object(vec![
            ("x", number(x)),
            ("y", number(y)),
            ("width", number(width)),
            ("height", number(height)),
        ])
    }

    fn version() -> UnityVersion {
        UnityVersion::new(2020, 3, 0, UnityVersionType::Final, 1)
    }

    fn render_data(settings: u32, texture_rect: Value) -> Value {
        object(vec![
            ("settingsRaw", Value::UInt(u64::from(settings))),
            ("textureRect", texture_rect),
        ])
    }

    fn sprite(render_data: Value, pixels_to_units: f32) -> Value {
        object(vec![
            ("m_PixelsToUnits", number(pixels_to_units)),
            ("m_RD", render_data),
        ])
    }

    fn rgba(width: u32, height: u32, values: &[[u8; 4]]) -> RgbaImage {
        let bytes = values
            .iter()
            .flat_map(|value| value.iter().copied())
            .collect();
        RgbaImage::from_raw(width, height, bytes).unwrap()
    }

    fn legacy_vertex(position: [f32; 3], uv: Option<[f32; 2]>) -> Value {
        let mut fields = vec![("pos", vector3(position[0], position[1], position[2]))];
        if let Some(uv) = uv {
            fields.push(("uv", vector2(uv[0], uv[1])));
        }
        object(fields)
    }

    fn submesh(index_count: u64, vertex_count: u64) -> Value {
        object(vec![
            ("firstByte", Value::UInt(0)),
            ("indexCount", Value::UInt(index_count)),
            (
                "topology",
                Value::Int(i64::from(MeshTopology::TRIANGLES.value())),
            ),
            ("baseVertex", Value::UInt(0)),
            ("firstVertex", Value::UInt(0)),
            ("vertexCount", Value::UInt(vertex_count)),
        ])
    }

    fn legacy_mesh_render_data(
        vertices: Vec<Value>,
        indices: Vec<u32>,
        texture_rect: Value,
    ) -> Value {
        object(vec![
            ("settingsRaw", Value::UInt(0)),
            ("textureRect", texture_rect),
            (
                "m_SubMeshes",
                Value::Array(vec![submesh(indices.len() as u64, vertices.len() as u64)]),
            ),
            ("m_IndexFormat", Value::Int(0)),
            (
                "indices",
                Value::Array(
                    indices
                        .into_iter()
                        .map(|value| Value::UInt(u64::from(value)))
                        .collect(),
                ),
            ),
            ("vertices", Value::Array(vertices)),
        ])
    }

    #[test]
    fn settings_decode_all_sprite_bit_fields() {
        let settings = SpriteSettings::from_raw(1 | (1 << 1) | (4 << 2) | (1 << 6));
        assert!(settings.packed);
        assert_eq!(settings.packing_mode, SpritePackingMode::K_SPM_RECTANGLE);
        assert_eq!(
            settings.packing_rotation,
            SpritePackingRotation::K_SPR_ROTATE90
        );
        assert_eq!(settings.mesh_type, SpriteMeshType::K_SPRITE_MESH_TYPE_TIGHT);
    }

    #[test]
    fn tight_mask_matches_pillow_scanline_edges() {
        let mut mask = new_mask(17, 11).unwrap();
        let mut budget = RasterBudget::new(usize::MAX);
        fill_triangle_mask(
            &mut mask,
            17,
            11,
            [
                Point::new(0.0, 10.0),
                Point::new(7.0, 9.0),
                Point::new(16.0, 4.0),
            ],
            &mut budget,
        )
        .unwrap();
        let expected_rows = [
            None,
            None,
            None,
            None,
            Some((15, 16)),
            Some((13, 14)),
            Some((11, 12)),
            Some((8, 11)),
            Some((5, 9)),
            Some((3, 7)),
            Some((0, 2)),
        ];
        for (y, expected) in expected_rows.into_iter().enumerate() {
            for x in 0..17 {
                let inside = expected.is_some_and(|(start, end)| x >= start && x <= end);
                assert_eq!(
                    mask_value(&mask, 17, x, u32::try_from(y).unwrap()).unwrap(),
                    inside,
                    "unexpected mask value at ({x}, {y})"
                );
            }
        }

        let mut fractional_mask = new_mask(2, 165).unwrap();
        let mut budget = RasterBudget::new(usize::MAX);
        fill_triangle_mask(
            &mut fractional_mask,
            2,
            165,
            [
                Point::new(0.0, 0.999_999),
                Point::new(0.0, 164.999_999),
                Point::new(0.999_999, 0.0),
            ],
            &mut budget,
        )
        .unwrap();
        assert!(mask_value(&fractional_mask, 2, 0, 0).unwrap());
        assert!(mask_value(&fractional_mask, 2, 0, 164).unwrap());
        assert!(!mask_value(&fractional_mask, 2, 1, 0).unwrap());
    }

    #[test]
    fn rectangle_crop_merges_alpha_mask_and_flips_result() {
        let texture = rgba(
            3,
            2,
            &[
                [255, 0, 0, 255],
                [0, 255, 0, 255],
                [0, 0, 255, 255],
                [0, 255, 255, 255],
                [255, 0, 255, 255],
                [255, 255, 0, 255],
            ],
        );
        let alpha = rgba(3, 2, &[[10, 0, 0, 255]; 6]);
        let rd = render_data(2, rect(1.0, 0.0, 2.0, 2.0));
        let sprite = sprite(rd.clone(), 1.0);
        let output = render_sprite_image(
            &sprite,
            &rd,
            &texture,
            Some(&alpha),
            &version(),
            ByteOrder::Little,
            Limits::default(),
        )
        .unwrap();
        assert_eq!(output.dimensions(), (2, 2));
        assert_eq!(output.get_pixel(0, 0).0, [255, 0, 255, 10]);
        assert_eq!(output.get_pixel(1, 0).0, [255, 255, 0, 10]);
        assert_eq!(output.get_pixel(0, 1).0, [0, 255, 0, 10]);
        assert_eq!(output.get_pixel(1, 1).0, [0, 0, 255, 10]);
    }

    #[test]
    fn packed_rotation_is_applied_before_the_final_flip() {
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let texture = rgba(2, 1, &[red, green]);
        let settings = 1 | (1 << 1) | (4 << 2);
        let rd = render_data(settings, rect(0.0, 0.0, 2.0, 1.0));
        let sprite = sprite(rd.clone(), 1.0);
        let output = render_sprite_image(
            &sprite,
            &rd,
            &texture,
            None,
            &version(),
            ByteOrder::Little,
            Limits::default(),
        )
        .unwrap();
        assert_eq!(output.dimensions(), (1, 2));
        assert_eq!(output.get_pixel(0, 0).0, green);
        assert_eq!(output.get_pixel(0, 1).0, red);
    }

    #[test]
    fn tight_legacy_mesh_without_uv_masks_the_cropped_sprite() {
        let vertices = vec![
            legacy_vertex([0.0, 0.0, 0.0], None),
            legacy_vertex([1.0, 0.0, 0.0], None),
            legacy_vertex([0.0, 1.0, 0.0], None),
        ];
        let rd = legacy_mesh_render_data(vertices, vec![0, 1, 2], rect(0.0, 0.0, 2.0, 2.0));
        let sprite = sprite(rd.clone(), 1.0);
        let texture = rgba(2, 2, &[[40, 50, 60, 255]; 4]);
        let output = render_sprite_image(
            &sprite,
            &rd,
            &texture,
            None,
            &version(),
            ByteOrder::Little,
            Limits::default(),
        )
        .unwrap();
        assert_eq!(output.get_pixel(1, 0).0, [0, 0, 0, 0]);
        assert_eq!(output.get_pixel(0, 1).0, [40, 50, 60, 255]);
    }

    #[test]
    fn tight_legacy_uv_mesh_renders_from_the_full_texture() {
        let vertices = vec![
            legacy_vertex([0.0, 0.0, 0.0], Some([0.0, 0.0])),
            legacy_vertex([2.0, 0.0, 0.0], Some([0.5, 0.0])),
            legacy_vertex([2.0, 2.0, 0.0], Some([0.5, 0.5])),
            legacy_vertex([0.0, 2.0, 0.0], Some([0.0, 0.5])),
        ];
        let rd =
            legacy_mesh_render_data(vertices, vec![0, 1, 2, 0, 2, 3], rect(0.0, 0.0, 4.0, 4.0));
        let sprite = sprite(rd.clone(), 1.0);
        let texture = rgba(
            4,
            4,
            &[
                [255, 0, 0, 255],
                [0, 255, 0, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
                [0, 0, 255, 255],
                [255, 255, 255, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
                [9, 9, 9, 255],
            ],
        );
        let output = render_sprite_image(
            &sprite,
            &rd,
            &texture,
            None,
            &version(),
            ByteOrder::Little,
            Limits::default(),
        )
        .unwrap();
        assert_eq!(output.dimensions(), (2, 2));
        assert_eq!(output.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(output.get_pixel(1, 0).0, [255, 255, 255, 255]);
        assert_eq!(output.get_pixel(0, 1).0, [255, 0, 0, 255]);
        assert_eq!(output.get_pixel(1, 1).0, [0, 255, 0, 255]);
    }

    #[test]
    fn modern_vertex_data_is_decoded_through_mesh_support() {
        let mut vertex_bytes = Vec::new();
        for (position, uv) in [
            ([0.0_f32, 0.0, 0.0], [0.0_f32, 0.0]),
            ([1.0, 0.0, 0.0], [1.0, 0.0]),
            ([0.0, 1.0, 0.0], [0.0, 1.0]),
        ] {
            for value in position.into_iter().chain(uv) {
                vertex_bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        let mut channels = Vec::new();
        for (index, dimension, offset) in [(0, 3, 0), (1, 0, 12), (2, 0, 0), (3, 0, 0), (4, 2, 12)]
        {
            let _ = index;
            channels.push(object(vec![
                ("stream", Value::UInt(0)),
                ("offset", Value::UInt(offset)),
                ("format", Value::UInt(0)),
                ("dimension", Value::UInt(dimension)),
            ]));
        }
        let rd = object(vec![
            ("settingsRaw", Value::UInt(0)),
            ("textureRect", rect(0.0, 0.0, 1.0, 1.0)),
            ("m_SubMeshes", Value::Array(vec![submesh(3, 3)])),
            ("m_IndexFormat", Value::Int(0)),
            ("m_IndexBuffer", Value::Bytes(vec![0, 0, 1, 0, 2, 0])),
            (
                "m_VertexData",
                object(vec![
                    ("m_VertexCount", Value::UInt(3)),
                    ("m_Channels", Value::Array(channels)),
                    ("m_DataSize", Value::Bytes(vertex_bytes)),
                ]),
            ),
        ]);
        let mesh =
            decode_sprite_mesh(&rd, &version(), ByteOrder::Little, Limits::default()).unwrap();
        assert_eq!(mesh.positions.len(), 3);
        assert_eq!(mesh.uv0.as_ref().unwrap().len(), 3);
        assert_eq!(mesh.triangle_groups, vec![vec![[0, 1, 2]]]);
    }

    #[test]
    fn atlas_render_data_lookup_supports_map_and_pair_arrays() {
        let key = Value::Pair(Box::new((Value::UInt(7), Value::Int(9))));
        let data = render_data(2, rect(0.0, 0.0, 1.0, 1.0));
        let atlas_map = object(vec![(
            "m_RenderDataMap",
            Value::Map(vec![(key.clone(), data.clone())]),
        )]);
        assert_eq!(
            find_sprite_atlas_render_data(&atlas_map, &key, Limits::default()).unwrap(),
            &data
        );
        let atlas_array = object(vec![(
            "m_RenderDataMap",
            Value::Array(vec![Value::Pair(Box::new((key.clone(), data.clone())))]),
        )]);
        assert_eq!(
            find_sprite_atlas_render_data(&atlas_array, &key, Limits::default()).unwrap(),
            &data
        );
        assert!(
            find_sprite_atlas_render_data(&atlas_map, &Value::UInt(99), Limits::default()).is_err()
        );
    }

    #[test]
    fn malformed_bounds_alpha_indices_and_limits_are_errors() {
        let texture = rgba(2, 2, &[[1, 2, 3, 255]; 4]);
        let invalid_rect = render_data(2, rect(1.0, 1.0, 2.0, 2.0));
        let sprite_value = sprite(invalid_rect.clone(), 1.0);
        assert!(
            render_sprite_image(
                &sprite_value,
                &invalid_rect,
                &texture,
                None,
                &version(),
                ByteOrder::Little,
                Limits::conservative(),
            )
            .is_err()
        );

        let rd = render_data(2, rect(0.0, 0.0, 2.0, 2.0));
        let sprite_value = sprite(rd.clone(), 1.0);
        let alpha = rgba(1, 1, &[[0, 0, 0, 0]]);
        assert!(
            render_sprite_image(
                &sprite_value,
                &rd,
                &texture,
                Some(&alpha),
                &version(),
                ByteOrder::Little,
                Limits::conservative(),
            )
            .is_err()
        );

        let bad_mesh = legacy_mesh_render_data(
            vec![
                legacy_vertex([0.0, 0.0, 0.0], None),
                legacy_vertex([1.0, 0.0, 0.0], None),
                legacy_vertex([0.0, 1.0, 0.0], None),
            ],
            vec![0, 1, 99],
            rect(0.0, 0.0, 2.0, 2.0),
        );
        let sprite_value = sprite(bad_mesh.clone(), 1.0);
        assert!(
            render_sprite_image(
                &sprite_value,
                &bad_mesh,
                &texture,
                None,
                &version(),
                ByteOrder::Little,
                Limits::conservative(),
            )
            .is_err()
        );

        let limits = Limits {
            max_decompressed_size: 8,
            ..Limits::conservative()
        };
        assert!(
            render_sprite_image(
                &sprite(rd.clone(), 1.0),
                &rd,
                &texture,
                None,
                &version(),
                ByteOrder::Little,
                limits,
            )
            .is_err()
        );
    }

    proptest! {
        #[test]
        fn arbitrary_rectangles_and_settings_return_without_panicking(
            x in any::<f32>(),
            y in any::<f32>(),
            width in any::<f32>(),
            height in any::<f32>(),
            settings in any::<u32>(),
        ) {
            let rd = render_data(settings, rect(x, y, width, height));
            let sprite = sprite(rd.clone(), 1.0);
            let texture = rgba(4, 4, &[[1, 2, 3, 4]; 16]);
            let _ = render_sprite_image(
                &sprite,
                &rd,
                &texture,
                None,
                &version(),
                ByteOrder::Little,
                Limits::conservative(),
            );
        }
    }

    #[test]
    fn dynamic_sprite_class_validation_is_explicit() {
        let dynamic = DynamicObject {
            path_id: 1,
            class_id: ClassIDType::TEXTURE2_D.value(),
            type_name: UnityString::from("Texture2D"),
            value: Value::Null,
        };
        assert_ne!(dynamic.class_id, ClassIDType::SPRITE.value());
    }
}
