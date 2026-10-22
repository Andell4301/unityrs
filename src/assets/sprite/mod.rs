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

mod atlas;
mod geometry;
mod pixels;
mod raster;
mod render;
mod values;

pub use atlas::find_sprite_atlas_render_data;
use atlas::{decode_and_render, resolve_sprite_atlas};
use geometry::{
    axis_is_constant, coordinate_extent, decode_sprite_mesh, round_dimension, round_signed,
    triangle_points, triangle_positions,
};
use pixels::{
    apply_packing_rotation, checked_pixel, checked_pixel_mut, crop_image, flip_vertical_in_place,
    image_pixel_count, merge_alpha_texture, new_rgba_image, validate_existing_image,
};
#[cfg(test)]
use raster::mask_value;
use raster::{
    barycentric_coordinates, fill_triangle_mask, inside_triangle, new_mask, triangle_bounds,
    triangle_determinant,
};
use render::{mask_sprite, render_sprite_mesh};
use values::{
    check_limit, ensure_object, parse_vector2, parse_vector3, required_field, required_number,
    required_u32, required_usize, reserve_vec, value_array,
};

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

#[cfg(test)]
mod tests;
