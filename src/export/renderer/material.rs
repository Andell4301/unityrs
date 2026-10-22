//! Unity material properties and Wavefront material data.

use super::{Cow, Error, IndexMap, Limits, PPtr, Result, Value, check_limit};

/// A texture slot from a Unity Material property sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialTexture {
    pub property: String,
    pub texture: PPtr,
}

/// Material data representable in Wavefront MTL.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialData {
    pub name: String,
    pub ambient: [f32; 4],
    pub diffuse: [f32; 4],
    pub specular: [f32; 4],
    pub shininess: f32,
    pub transparency: f32,
    pub textures: Vec<MaterialTexture>,
}

impl MaterialData {
    /// Parses a Material's `m_SavedProperties` into Wavefront MTL fields.
    ///
    /// Reads `_SColor`, `_Color` and `_SpecularColor` from `m_Colors`, and
    /// `_Shininess` and `_Transparency` from `m_Floats`. Anything absent or
    /// null keeps its default: ambient `0.2, 0.2, 0.2, 1.0`, diffuse
    /// `0.8, 0.8, 0.8, 1.0`, specular `0.2, 0.2, 0.2, 1.0`, shininess `20.0`,
    /// transparency `0.0`. Non-null `m_TexEnvs` textures become
    /// [`MaterialTexture`] slots in file order.
    pub fn from_value(root: &Value) -> Result<Self> {
        Self::from_value_with_limits(root, Limits::default())
    }

    /// Parses a Material under explicit allocation limits.
    pub fn from_value_with_limits(root: &Value, limits: Limits) -> Result<Self> {
        ensure_struct(root, "Material")?;
        let name = unity_name(root, "m_Name").unwrap_or_default();
        check_limit("material name", name.len(), limits.max_string_size)?;
        let saved = root
            .get("m_SavedProperties")
            .ok_or_else(|| Error::parse("Material is missing m_SavedProperties"))?;
        ensure_struct(saved, "Material property sheet")?;

        let mut ambient = [0.2, 0.2, 0.2, 1.0];
        let mut diffuse = [0.8, 0.8, 0.8, 1.0];
        let mut specular = [0.2, 0.2, 0.2, 1.0];
        if let Some(value) = saved.get("m_Colors") {
            visit_properties(value, limits, "material colors", |key, value| {
                if !matches!(value, Value::Null) {
                    let color = parse_color(value)?;
                    match key {
                        "_SColor" => ambient = color,
                        "_Color" => diffuse = color,
                        "_SpecularColor" => specular = color,
                        _ => {}
                    }
                }
                Ok(())
            })?;
        }

        let mut shininess = 20.0;
        let mut transparency = 0.0;
        if let Some(value) = saved.get("m_Floats") {
            visit_properties(value, limits, "material floats", |key, value| {
                if !matches!(value, Value::Null) {
                    let number = required_number(value, "material float")?;
                    match key {
                        "_Shininess" => shininess = number,
                        "_Transparency" => transparency = number,
                        _ => {}
                    }
                }
                Ok(())
            })?;
        }

        let mut texture_properties = IndexMap::<String, PPtr>::new();
        if let Some(value) = saved.get("m_TexEnvs") {
            visit_properties(
                value,
                limits,
                "material texture environments",
                |key, value| {
                    if matches!(value, Value::Null) {
                        return Ok(());
                    }
                    let pointer_value = value.get("m_Texture").ok_or_else(|| {
                        Error::parse("material texture environment has no m_Texture")
                    })?;
                    let pointer = PPtr::from_value(pointer_value)?;
                    if !pointer.is_null() {
                        texture_properties.insert(key.to_owned(), pointer);
                    }
                    Ok(())
                },
            )?;
        }
        check_limit(
            "material texture slot count",
            texture_properties.len(),
            limits.max_collection_len,
        )?;

        let mut textures = Vec::new();
        textures
            .try_reserve_exact(texture_properties.len())
            .map_err(|_| Error::Allocation {
                kind: "material texture slots",
                requested: texture_properties.len(),
            })?;
        textures.extend(
            texture_properties
                .into_iter()
                .map(|(property, texture)| MaterialTexture { property, texture }),
        );

        Ok(Self {
            name,
            ambient,
            diffuse,
            specular,
            shininess,
            transparency,
            textures,
        })
    }
}

pub(super) fn visit_properties<F>(
    value: &Value,
    limits: Limits,
    kind: &'static str,
    mut visit: F,
) -> Result<()>
where
    F: FnMut(&str, &Value) -> Result<()>,
{
    let count = match value {
        Value::Map(entries) => entries.len(),
        Value::Array(entries) => entries.len(),
        Value::Object(entries) => entries.len(),
        Value::Null => 0,
        _ => return Err(Error::parse(format!("{kind} is not a property collection"))),
    };
    check_limit(kind, count, limits.max_collection_len)?;
    match value {
        Value::Map(entries) => {
            for (key, value) in entries {
                let key = property_key(key, limits)?;
                visit(key.as_ref(), value)?;
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                if let Some((key, value)) = entry.as_pair() {
                    let key = property_key(key, limits)?;
                    visit(key.as_ref(), value)?;
                } else {
                    let key = entry
                        .get("first")
                        .or_else(|| entry.get("key"))
                        .ok_or_else(|| Error::parse(format!("{kind} entry has no key")))?;
                    let value = entry
                        .get("second")
                        .or_else(|| entry.get("value"))
                        .ok_or_else(|| Error::parse(format!("{kind} entry has no value")))?;
                    let key = property_key(key, limits)?;
                    visit(key.as_ref(), value)?;
                }
            }
        }
        Value::Object(entries) => {
            for (key, value) in entries {
                check_limit("material property name", key.len(), limits.max_string_size)?;
                visit(key, value)?;
            }
        }
        Value::Null => {}
        _ => return Err(Error::parse(format!("{kind} is not a property collection"))),
    }
    Ok(())
}

pub(super) fn property_key<'a>(value: &'a Value, limits: Limits) -> Result<Cow<'a, str>> {
    let key = value
        .as_unity_string()
        .or_else(|| value.get("name").and_then(Value::as_unity_string))
        .ok_or_else(|| Error::parse("material property key is not a string or FastPropertyName"))?
        .to_string_lossy();
    check_limit("material property name", key.len(), limits.max_string_size)?;
    Ok(key)
}

pub(super) fn parse_color(value: &Value) -> Result<[f32; 4]> {
    if let Some(values) = value.as_array() {
        let get = |index| {
            values
                .get(index)
                .ok_or_else(|| Error::parse("material color has fewer than four components"))
                .and_then(|value| required_number(value, "material color component"))
        };
        return Ok([get(0)?, get(1)?, get(2)?, get(3)?]);
    }
    let component = |upper, lower| {
        value
            .get(upper)
            .or_else(|| value.get(lower))
            .ok_or_else(|| Error::parse(format!("material color is missing {upper}")))
            .and_then(|value| required_number(value, "material color component"))
    };
    Ok([
        component("R", "r")?,
        component("G", "g")?,
        component("B", "b")?,
        component("A", "a")?,
    ])
}

pub(super) fn required_number(value: &Value, kind: &'static str) -> Result<f32> {
    match value {
        Value::Float32(number) => Ok(*number),
        Value::Float(number) => Ok(*number as f32),
        Value::Int(number) => Ok(*number as f32),
        Value::UInt(number) => Ok(*number as f32),
        _ => Err(Error::parse(format!("{kind} is not numeric"))),
    }
}

pub(super) fn unity_name(root: &Value, field: &str) -> Option<String> {
    root.get(field)
        .and_then(Value::as_unity_string)
        .map(|name| name.to_string_lossy().into_owned())
}

pub(super) fn ensure_struct(value: &Value, kind: &str) -> Result<()> {
    if matches!(value, Value::Struct(_) | Value::Object(_)) {
        Ok(())
    } else {
        Err(Error::parse(format!("{kind} value is not a struct")))
    }
}
