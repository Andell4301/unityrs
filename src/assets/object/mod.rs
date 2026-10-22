//! Typed accessors for serialized Unity objects.

use crate::audio::AudioClip;
use crate::bundle::UnityBundle;
use crate::container::AssetContainer;
use crate::enums::{BuildTarget, TextureFormat};
use crate::environment::Environment;
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::mesh::Mesh;
use crate::resource::ResourceStore;
use crate::serialized::{ObjectInfo, SerializedFile};
use crate::shader::export_shader;
use crate::texture::{
    TextureEncoder, TextureSwizzler, TextureVersion, expected_level_data_size,
    image_to_texture2d_with_limits_and_encoder, parse_image_data, parse_image_data_with_limits,
};
use crate::typetree::{CodecOptions, deserialize_with_options};
use crate::value::{UnityString, Value};
use image::RgbaImage;
use indexmap::IndexMap;
use std::borrow::Cow;
use tracing::warn;

mod accessors;
mod texture;

pub use texture::Texture2DData;
#[cfg(test)]
use texture::borrow_optional_bytes;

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
mod tests;
