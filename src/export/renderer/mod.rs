//! MeshRenderer, SkinnedMeshRenderer, Material, and texture export.
//!
//! Providers resolve assets; render composes OBJ/MTL output; material and
//! texture modules decode inputs, while paths enforces filesystem rules.

use crate::dynamic::DynamicObject;
use crate::enums::ClassIDType;
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::mesh::Mesh;
use crate::object::Texture2DData;
use crate::reference::{ExternalResolver, PPtr};
use crate::resource::{ResourceSlice, ResourceStore};
use crate::serialized::SerializedFile;
use crate::value::Value;
use crate::version::UnityVersion;
use image::codecs::png::PngEncoder;
use indexmap::IndexMap;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

mod export;
mod material;
mod paths;
mod provider;
mod render;
mod texture;
mod util;

pub use export::{
    ExportedTexture, RendererExport, export_renderer, export_renderer_local,
    export_renderer_with_limits,
};
pub use material::{MaterialData, MaterialTexture};
use material::{ensure_struct, unity_name};
pub use paths::sanitize_export_name;
use paths::{NameAllocator, validate_relative_path, write_checked_file};
use provider::{AssetProvider, LocalOnlyResolver, ResolvedAsset, SerializedAssetProvider};
use render::export_with_provider;
use texture::{resolve_stream_data, serialized_version, texture_from_value};
use util::{
    check_limit, finite_or_zero, format_error, optional_usize, require_class,
    require_material_class, required_i32, required_pointer,
};

#[cfg(test)]
mod tests;
