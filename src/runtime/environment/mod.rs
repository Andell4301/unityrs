//! Loading, resolving, and saving Unity file trees.
//!
//! Construction, host/source loading, dependency discovery, resolution and
//! writing live in separate modules; this facade keeps the public API stable.

use crate::bundle::{
    BundleEntry, SeekableBundleParse, UnityBundle, parse_seekable_unityfs,
    probe_file_system_entry_names,
};
use crate::compression::CompressionCodecRegistry;
use crate::container::AssetContainer;
use crate::encryption::AssetBundleKey;
use crate::error::{Error, Result};
use crate::filesystem::{
    AssetFileSystem, logical_basename, logical_parent, normalize_logical_path,
};
use crate::limits::Limits;
use crate::object::ObjectRef;
use crate::reference::{ExternalResolver, PPtr};
use crate::resource::ResourceStore;
use crate::serialized::{FileIdentifier, ObjectInfo, SerializedFile};
use crate::typetree::TypeTree;
use crate::typetree_generator::{
    GeneratedMonoBehaviourTypeTree, MonoScriptIdentity, TypeTreeGenerationFailure,
    TypeTreeGenerationReport, TypeTreeGenerator,
};
use crate::value::{UnityString, Value};
use crate::web::{WebFile, WebFileEntry};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::slice;
use std::sync::Arc;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

mod builder;
mod dependencies;
mod detection;
mod generation;
mod host_index;
mod loading;
mod model;
mod on_demand;
mod parsing;
mod query;
mod resolution;
mod resources;
mod saving;
mod source;
mod source_index;
mod util;
mod writable_cab;

use dependencies::{
    dependency_match_keys, dependency_relative_path, find_dependency_candidate,
    normalize_dependency_relative, strip_split_suffix, validate_dependency_file,
};
pub use detection::detect_file_kind;
use detection::{
    has_resource_suffix, has_web_signature, safe_archive_name, zip_declared_entry_count,
};

use host_index::{DependencyCandidate, DependencyCandidateMatch, DependencyFileIndex};
pub(crate) use loading::ReaderInput;
pub use model::{
    DEFAULT_WRITABLE_CAB_NAME, DependencyLoadReport, EnvironmentEntry, EnvironmentFile, FileKind,
    LoadedDependency, ResourceFile, SourceRefreshReport, UnresolvedDependency, WritableCab,
};
use parsing::{
    LoadBudget, apply_fallback_version, parse_bundle_environment_file, parse_entry,
    set_entry_dependency,
};
pub use query::EnvironmentFiles;
use resolution::pointer_resolves_to_object;

use saving::{save_environment_file, set_entry_compression_codecs};
use source::{logical_relative_path, logical_split_base_and_index, read_asset_source_bounded};
use source_index::LogicalDependencyFileIndex;
use util::{
    clone_bytes, display_file_name, display_relative_path, read_file_bounded, reserve_vec,
    simplify_name, split_base_and_index, split_part_path,
};
use writable_cab::try_clone_environment_string;

const MAX_CONTAINER_DEPTH: usize = 64;

const RESOURCE_SUFFIXES: [&str; 5] = [".ress", ".resource", ".config", ".xml", ".dat"];

/// A parsed tree of Unity files.
#[derive(Clone)]
pub struct Environment {
    pub entries: Vec<EnvironmentEntry>,
    limits: Limits,
    loaded_bytes: usize,
    loaded_nodes: usize,
    asset_bundle_key: Option<AssetBundleKey>,
    compression_codecs: Option<CompressionCodecRegistry>,
    type_tree_generator: Option<Arc<dyn TypeTreeGenerator>>,
    asset_source: Option<RetainedAssetSource>,
}

#[derive(Clone)]
struct RetainedAssetSource {
    filesystem: Arc<dyn AssetFileSystem>,
    root: String,
    primary_path: String,
    primary_entry_index: usize,
    loaded_paths: HashSet<String>,
}

impl fmt::Debug for Environment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Environment")
            .field("entries", &self.entries)
            .field("loaded_bytes", &self.loaded_bytes)
            .field("loaded_nodes", &self.loaded_nodes)
            .field("asset_bundle_key", &self.asset_bundle_key)
            .field("compression_codecs", &self.compression_codecs)
            .field(
                "type_tree_generator",
                &self.type_tree_generator.as_ref().map(|_| "configured"),
            )
            .field(
                "asset_source",
                &self.asset_source.as_ref().map(|source| {
                    (
                        source.root.as_str(),
                        source.primary_path.as_str(),
                        source.loaded_paths.len(),
                    )
                }),
            )
            .finish()
    }
}

impl Default for Environment {
    fn default() -> Self {
        Self::with_limits(Limits::default())
    }
}

#[cfg(test)]
mod tests;
