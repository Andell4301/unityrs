//! Asset extraction with checked output paths.
//!
//! The pipeline coordinates traversal, per-asset exporters and bounded writing.
//! Paths, JSON, image encoding and GameObject traversal have focused implementations.

use crate::audio::{AudioClip, AudioDecoder};
use crate::container::AssetContainer;
use crate::dynamic::DynamicObject;
use crate::enums::ClassIDType;
use crate::environment::Environment;
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::object::ObjectRef;
use crate::reference::{PPtr, ResolvedObject};
use crate::renderer::sanitize_export_name;
use crate::resource::ResourceStore;
use crate::serialized::{FileIdentifier, SerializedFile};
use crate::sprite::SpriteTextureCache;
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

mod assets;
mod game_object;
mod images;
mod json;
mod model;
mod paths;
mod pipeline;
mod writing;

#[cfg(test)]
use assets::{audio_outputs, mono_behaviour_output, texture2d_has_zero_width};
use assets::{export_object, object_export_name};
use game_object::{export_game_object_graph, object_output_can_be_reused, reusable_output_path};
#[cfg(test)]
use game_object::{points_to_unavailable_builtin, push_depth_first_children};
use images::{encode_image, image_destination};
use json::{encode_pretty_json, type_tree_contains_typeless_data};
pub use model::{
    AssetFilter, AssetFilterContext, AudioOutputNaming, ExportedAsset, ExtractOptions,
    ExtractionCollisionPolicy, ExtractionFailure, ExtractionReport, WrittenExtractionReport,
};
use model::{ExtractionResources, MAX_REUSABLE_OUTPUTS, ObjectExport, ObjectIdentity};
pub use paths::checked_export_path;
use paths::{
    allocate_output_path, container_path, game_object_output_directory, normalize_relative_path,
    with_default_extension, with_replaced_extension,
};
use pipeline::{
    asset_filter_includes, export_resolved, is_exportable_class, is_known_export_class,
    object_identity, record_failure,
};
#[cfg(test)]
use pipeline::{export_type_priority, handle_container_result, sprite_dependency_pointers};
pub use pipeline::{
    extract_assets, extract_assets_to_directory, extract_assets_to_directory_with_filter,
    extract_assets_with_filter,
};
use writing::AssetDirectoryWriter;
pub use writing::write_extracted_assets;

#[cfg(test)]
mod tests;
