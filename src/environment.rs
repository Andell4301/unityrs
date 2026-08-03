//! Loading, resolving, and saving Unity file trees.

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
use crate::typetree::{CodecOptions, TypeTree, deserialize_with_options};
use crate::typetree_generator::{
    GeneratedMonoBehaviourTypeTree, MonoScriptIdentity, TypeTreeGenerationFailure,
    TypeTreeGenerationReport, TypeTreeGenerator,
};
use crate::value::{UnityString, Value};
use crate::web::{WebFile, WebFileEntry};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::slice;
use std::sync::Arc;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

const MAX_CONTAINER_DEPTH: usize = 64;
const RESOURCE_SUFFIXES: [&str; 5] = [".ress", ".resource", ".config", ".xml", ".dat"];

/// Default name for the writable streamed-resource CAB created by
/// [`Environment::get_writable_cab`]. Pass your own name to
/// [`Environment::get_writable_cab_named`].
pub const DEFAULT_WRITABLE_CAB_NAME: &str = "CAB-EditedStream.resS";

/// A detected Unity file type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Serialized,
    Bundle,
    Web,
    Zip,
    Resource,
}

/// Opaque data not recognized as a supported Unity file.
#[derive(Clone)]
pub struct ResourceFile {
    data: Arc<Vec<u8>>,
    range: Range<usize>,
}

impl ResourceFile {
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            range: 0..data.len(),
            data: Arc::new(data),
        }
    }

    fn from_shared(data: Arc<Vec<u8>>, range: Range<usize>) -> Result<Self> {
        if data.get(range.clone()).is_none() {
            return Err(Error::stream(format!(
                "environment resource range {}..{} exceeds {} bytes",
                range.start,
                range.end,
                data.len()
            )));
        }
        Ok(Self { data, range })
    }

    pub fn data(&self) -> &[u8] {
        self.data.get(self.range.clone()).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.data().len()
    }

    pub fn is_empty(&self) -> bool {
        self.range.is_empty()
    }

    /// Replaces the payload.
    pub fn set_data(&mut self, data: Vec<u8>) {
        self.range = 0..data.len();
        self.data = Arc::new(data);
    }
}

impl fmt::Debug for ResourceFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceFile")
            .field("len", &self.len())
            .finish()
    }
}

/// A writable streamed-resource file and its external reference in the owning
/// [`SerializedFile`].
///
/// `file_id` is Unity's one-based external file ID; `external_index` is the
/// corresponding zero-based index in `SerializedFile::externals`.
#[derive(Debug)]
pub struct WritableCab<'a> {
    pub resource: &'a mut ResourceFile,
    pub archive_path: UnityString,
    pub external_index: usize,
    pub file_id: i32,
}

/// A parsed file or container node.
#[derive(Clone)]
pub enum EnvironmentFile {
    Serialized(SerializedFile),
    Bundle {
        bundle: UnityBundle,
        entries: Vec<EnvironmentEntry>,
    },
    Web {
        web: WebFile,
        entries: Vec<EnvironmentEntry>,
    },
    Zip {
        entries: Vec<EnvironmentEntry>,
    },
    Resource(ResourceFile),
}

impl EnvironmentFile {
    pub const fn kind(&self) -> FileKind {
        match self {
            Self::Serialized(_) => FileKind::Serialized,
            Self::Bundle { .. } => FileKind::Bundle,
            Self::Web { .. } => FileKind::Web,
            Self::Zip { .. } => FileKind::Zip,
            Self::Resource(_) => FileKind::Resource,
        }
    }

    pub fn children(&self) -> &[EnvironmentEntry] {
        match self {
            Self::Bundle { entries, .. } | Self::Web { entries, .. } | Self::Zip { entries } => {
                entries
            }
            Self::Serialized(_) | Self::Resource(_) => &[],
        }
    }

    pub fn children_mut(&mut self) -> &mut [EnvironmentEntry] {
        match self {
            Self::Bundle { entries, .. } | Self::Web { entries, .. } | Self::Zip { entries } => {
                entries
            }
            Self::Serialized(_) | Self::Resource(_) => &mut [],
        }
    }

    pub const fn as_serialized(&self) -> Option<&SerializedFile> {
        match self {
            Self::Serialized(file) => Some(file),
            _ => None,
        }
    }

    pub fn as_serialized_mut(&mut self) -> Option<&mut SerializedFile> {
        match self {
            Self::Serialized(file) => Some(file),
            _ => None,
        }
    }

    pub const fn as_resource(&self) -> Option<&ResourceFile> {
        match self {
            Self::Resource(file) => Some(file),
            _ => None,
        }
    }

    pub fn as_resource_mut(&mut self) -> Option<&mut ResourceFile> {
        match self {
            Self::Resource(file) => Some(file),
            _ => None,
        }
    }

    /// Serializes this node and any modified descendants.
    pub fn save(&self) -> Result<Vec<u8>> {
        self.save_with_limits(Limits::default())
    }

    /// Serializes this node with explicit allocation and output limits.
    pub fn save_with_limits(&self, limits: Limits) -> Result<Vec<u8>> {
        save_environment_file(self, limits, 0)
    }
}

impl fmt::Debug for EnvironmentFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Serialized(file) => formatter
                .debug_struct("Serialized")
                .field("version", &file.version)
                .field("objects", &file.objects.len())
                .finish(),
            Self::Bundle { bundle, entries } => formatter
                .debug_struct("Bundle")
                .field("signature", &bundle.signature)
                .field("entries", &entries.len())
                .finish(),
            Self::Web { web, entries } => formatter
                .debug_struct("Web")
                .field("signature", &web.signature)
                .field("compression", &web.compression)
                .field("entries", &entries.len())
                .finish(),
            Self::Zip { entries } => formatter
                .debug_struct("Zip")
                .field("entries", &entries.len())
                .finish(),
            Self::Resource(file) => file.fmt(formatter),
        }
    }
}

/// A named root or container entry.
#[derive(Debug, Clone)]
pub struct EnvironmentEntry {
    pub name: String,
    pub file: EnvironmentFile,
}

/// An asset loaded to satisfy an external reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedDependency {
    pub requested_by: String,
    pub requested_path: crate::value::UnityString,
    /// Path relative to the search directory or logical source root.
    pub relative_path: PathBuf,
}

/// An external reference that could not be resolved to an asset file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedDependency {
    pub requested_by: String,
    pub requested_path: crate::value::UnityString,
    pub reason: String,
}

/// Result of dependency discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DependencyLoadReport {
    pub loaded: Vec<LoadedDependency>,
    pub unresolved: Vec<UnresolvedDependency>,
}

impl DependencyLoadReport {
    pub fn is_complete(&self) -> bool {
        self.unresolved.is_empty()
    }
}

/// Result of refreshing an [`AssetFileSystem`]-backed environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceRefreshReport {
    pub dependencies: DependencyLoadReport,
    pub loaded_resources: usize,
}

impl SourceRefreshReport {
    pub fn is_complete(&self) -> bool {
        self.dependencies.is_complete()
    }
}

impl EnvironmentEntry {
    pub const fn kind(&self) -> FileKind {
        self.file.kind()
    }

    pub fn children(&self) -> &[EnvironmentEntry] {
        self.file.children()
    }

    pub fn children_mut(&mut self) -> &mut [EnvironmentEntry] {
        self.file.children_mut()
    }

    /// Serializes this entry and any modified descendants.
    pub fn save(&self) -> Result<Vec<u8>> {
        self.file.save()
    }

    pub fn save_with_limits(&self, limits: Limits) -> Result<Vec<u8>> {
        self.file.save_with_limits(limits)
    }
}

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

impl Environment {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn with_limits(limits: Limits) -> Self {
        Self {
            entries: Vec::new(),
            limits,
            loaded_bytes: 0,
            loaded_nodes: 0,
            asset_bundle_key: None,
            compression_codecs: None,
            type_tree_generator: None,
            asset_source: None,
        }
    }

    pub const fn with_key(limits: Limits, key: AssetBundleKey) -> Self {
        Self {
            entries: Vec::new(),
            limits,
            loaded_bytes: 0,
            loaded_nodes: 0,
            asset_bundle_key: Some(key),
            compression_codecs: None,
            type_tree_generator: None,
            asset_source: None,
        }
    }

    /// Creates an empty environment with custom bundle codecs.
    pub fn with_compression_codecs(limits: Limits, codecs: CompressionCodecRegistry) -> Self {
        let mut environment = Self::with_limits(limits);
        environment.compression_codecs = Some(codecs);
        environment
    }

    /// Creates a keyed environment with custom bundle codecs.
    pub fn with_key_and_compression_codecs(
        limits: Limits,
        key: AssetBundleKey,
        codecs: CompressionCodecRegistry,
    ) -> Self {
        let mut environment = Self::with_key(limits, key);
        environment.compression_codecs = Some(codecs);
        environment
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_named_bytes_with_limits("memory", data, Limits::default())
    }

    pub fn from_bytes_with_limits(data: Vec<u8>, limits: Limits) -> Result<Self> {
        Self::from_named_bytes_with_limits("memory", data, limits)
    }

    pub fn from_bytes_with_codecs(data: Vec<u8>, codecs: CompressionCodecRegistry) -> Result<Self> {
        Self::from_named_bytes_with_codecs_and_limits("memory", data, codecs, Limits::default())
    }

    pub fn from_named_bytes(name: impl Into<String>, data: Vec<u8>) -> Result<Self> {
        Self::from_named_bytes_with_limits(name, data, Limits::default())
    }

    pub fn from_named_bytes_with_limits(
        name: impl Into<String>,
        data: Vec<u8>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_limits(limits);
        environment.add_bytes(name, data)?;
        Ok(environment)
    }

    pub fn from_named_bytes_with_codecs(
        name: impl Into<String>,
        data: Vec<u8>,
        codecs: CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::from_named_bytes_with_codecs_and_limits(name, data, codecs, Limits::default())
    }

    pub fn from_named_bytes_with_codecs_and_limits(
        name: impl Into<String>,
        data: Vec<u8>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_compression_codecs(limits, codecs);
        environment.add_bytes(name, data)?;
        Ok(environment)
    }

    pub fn from_named_bytes_with_key(
        name: impl Into<String>,
        data: Vec<u8>,
        key: impl Into<AssetBundleKey>,
    ) -> Result<Self> {
        let mut environment = Self::with_key(Limits::default(), key.into());
        environment.add_bytes(name, data)?;
        Ok(environment)
    }

    pub fn from_named_bytes_with_key_and_codecs(
        name: impl Into<String>,
        data: Vec<u8>,
        key: impl Into<AssetBundleKey>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key_and_compression_codecs(limits, key.into(), codecs);
        environment.add_bytes(name, data)?;
        Ok(environment)
    }

    /// Loads one logical file and retains its source for later dependency and
    /// streamed-resource refreshes.
    ///
    /// Reads only the requested file or split group. Its parent directory
    /// becomes the source root.
    pub fn from_filesystem(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
    ) -> Result<Self> {
        Self::from_filesystem_with_limits(filesystem, logical_path, Limits::default())
    }

    pub fn from_filesystem_with_limits(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_limits(limits);
        environment.load_from_filesystem(filesystem, logical_path)?;
        Ok(environment)
    }

    /// Loads one logical file and retains an explicit root for dependency and
    /// resource discovery.
    pub fn from_filesystem_at_root(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
    ) -> Result<Self> {
        Self::from_filesystem_at_root_with_limits(
            filesystem,
            logical_root,
            logical_path,
            Limits::default(),
        )
    }

    pub fn from_filesystem_at_root_with_limits(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_limits(limits);
        environment.load_from_filesystem_at_root(filesystem, logical_root, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_at_root_with_codecs(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        codecs: CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::from_filesystem_at_root_with_codecs_and_limits(
            filesystem,
            logical_root,
            logical_path,
            codecs,
            Limits::default(),
        )
    }

    pub fn from_filesystem_at_root_with_codecs_and_limits(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_compression_codecs(limits, codecs);
        environment.load_from_filesystem_at_root(filesystem, logical_root, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_at_root_with_key(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        key: impl Into<AssetBundleKey>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key(limits, key.into());
        environment.load_from_filesystem_at_root(filesystem, logical_root, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_at_root_with_key_and_codecs(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        key: impl Into<AssetBundleKey>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key_and_compression_codecs(limits, key.into(), codecs);
        environment.load_from_filesystem_at_root(filesystem, logical_root, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_with_codecs(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        codecs: CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::from_filesystem_with_codecs_and_limits(
            filesystem,
            logical_path,
            codecs,
            Limits::default(),
        )
    }

    pub fn from_filesystem_with_codecs_and_limits(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_compression_codecs(limits, codecs);
        environment.load_from_filesystem(filesystem, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_with_key(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        key: impl Into<AssetBundleKey>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key(limits, key.into());
        environment.load_from_filesystem(filesystem, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_with_key_and_codecs(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        key: impl Into<AssetBundleKey>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key_and_compression_codecs(limits, key.into(), codecs);
        environment.load_from_filesystem(filesystem, logical_path)?;
        Ok(environment)
    }

    /// Loads a file, split group, or directory without searching sibling files.
    /// Use [`Self::load_eager`] to resolve sibling assets and resources.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        Self::load_with_limits(path, Limits::default())
    }

    pub fn load_with_limits(path: impl AsRef<Path>, limits: Limits) -> Result<Self> {
        let mut environment = Self::with_limits(limits);
        environment.load_path(path)?;
        Ok(environment)
    }

    pub fn load_with_codecs(
        path: impl AsRef<Path>,
        codecs: CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::load_with_codecs_and_limits(path, codecs, Limits::default())
    }

    pub fn load_with_codecs_and_limits(
        path: impl AsRef<Path>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_compression_codecs(limits, codecs);
        environment.load_path(path)?;
        Ok(environment)
    }

    pub fn load_with_key(
        path: impl AsRef<Path>,
        key: impl Into<AssetBundleKey>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key(limits, key.into());
        environment.load_path(path)?;
        Ok(environment)
    }

    pub fn load_with_key_and_codecs(
        path: impl AsRef<Path>,
        key: impl Into<AssetBundleKey>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key_and_compression_codecs(limits, key.into(), codecs);
        environment.load_path(path)?;
        Ok(environment)
    }

    /// Loads a path, then resolves its external references and streamed
    /// resources from the files that sit alongside it.
    ///
    /// The directory containing `path` is indexed, subdirectories included to
    /// a bounded depth, and searched for the referenced asset files and
    /// `.resS`-style streamed resources. A `path` that is itself a directory
    /// is loaded as-is, with no additional search.
    pub fn load_eager(path: impl AsRef<Path>) -> Result<Self> {
        Self::load_eager_with_limits(path, Limits::default())
    }

    pub fn load_eager_with_limits(path: impl AsRef<Path>, limits: Limits) -> Result<Self> {
        let path = path.as_ref();
        let mut environment = Self::with_limits(limits);
        environment.load_path(path)?;
        if !path.is_dir() {
            let directory = dependency_search_directory(path);
            let _ = environment.load_dependencies_from(&directory)?;
            environment.load_streamed_resources_from(&directory)?;
        }
        Ok(environment)
    }

    pub fn load_eager_with_codecs(
        path: impl AsRef<Path>,
        codecs: CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::load_eager_with_codecs_and_limits(path, codecs, Limits::default())
    }

    pub fn load_eager_with_codecs_and_limits(
        path: impl AsRef<Path>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let path = path.as_ref();
        let mut environment = Self::with_compression_codecs(limits, codecs);
        environment.load_path(path)?;
        if !path.is_dir() {
            let directory = dependency_search_directory(path);
            let _ = environment.load_dependencies_from(&directory)?;
            environment.load_streamed_resources_from(&directory)?;
        }
        Ok(environment)
    }

    pub fn load_eager_with_key(
        path: impl AsRef<Path>,
        key: impl Into<AssetBundleKey>,
        limits: Limits,
    ) -> Result<Self> {
        let path = path.as_ref();
        let mut environment = Self::with_key(limits, key.into());
        environment.load_path(path)?;
        if !path.is_dir() {
            let directory = dependency_search_directory(path);
            let _ = environment.load_dependencies_from(&directory)?;
            environment.load_streamed_resources_from(&directory)?;
        }
        Ok(environment)
    }

    pub const fn limits(&self) -> Limits {
        self.limits
    }

    pub const fn loaded_bytes(&self) -> usize {
        self.loaded_bytes
    }

    pub const fn loaded_nodes(&self) -> usize {
        self.loaded_nodes
    }

    /// Returns the codecs used for bundle loading and saving.
    pub fn compression_codecs(&self) -> Option<&CompressionCodecRegistry> {
        self.compression_codecs.as_ref()
    }

    /// Applies bundle codecs to future loads and all loaded bundles.
    pub fn set_compression_codecs(&mut self, codecs: CompressionCodecRegistry) {
        for entry in &mut self.entries {
            set_entry_compression_codecs(entry, &codecs);
        }
        self.compression_codecs = Some(codecs);
    }

    /// Returns the source retained for [`Self::refresh_source`].
    pub fn asset_filesystem(&self) -> Option<&dyn AssetFileSystem> {
        self.asset_source
            .as_ref()
            .map(|source| source.filesystem.as_ref())
    }

    pub fn source_root(&self) -> Option<&str> {
        self.asset_source
            .as_ref()
            .map(|source| source.root.as_str())
    }

    pub fn source_path(&self) -> Option<&str> {
        self.asset_source
            .as_ref()
            .map(|source| source.primary_path.as_str())
    }

    /// Loads one logical file and retains its source. Call
    /// [`Self::refresh_source`] to resolve dependencies and resources.
    pub fn load_from_filesystem(
        &mut self,
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
    ) -> Result<()> {
        let logical_path = normalize_logical_path(logical_path.as_ref())?;
        let logical_root = logical_parent(&logical_path)?;
        self.load_from_filesystem_at_root(filesystem, logical_root, logical_path)
    }

    /// Loads one logical file and retains an explicit search root.
    pub fn load_from_filesystem_at_root(
        &mut self,
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
    ) -> Result<()> {
        if self.asset_source.is_some() {
            return Err(Error::unsupported(
                "environment already has a retained AssetFileSystem source",
            ));
        }
        let root = normalize_logical_path(logical_root.as_ref())?;
        let requested_path = normalize_logical_path(logical_path.as_ref())?;
        if root.len() > self.limits.max_string_size {
            return Err(Error::limit(
                "asset source root path",
                root.len(),
                self.limits.max_string_size,
            ));
        }
        if requested_path.len() > self.limits.max_string_size {
            return Err(Error::limit(
                "asset source primary path",
                requested_path.len(),
                self.limits.max_string_size,
            ));
        }
        logical_relative_path(&root, &requested_path)?;

        let (primary_path, data) =
            read_logical_primary(filesystem.as_ref(), &requested_path, self.limits)?;
        logical_relative_path(&root, &primary_path)?;
        let entry_name = logical_basename(&primary_path)?.to_owned();

        let mut loaded_paths = HashSet::new();
        loaded_paths.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "retained asset source paths",
            requested: 1,
        })?;
        loaded_paths.insert(primary_path.clone());
        let primary_entry_index = self.entries.len();
        let previous_loaded_bytes = self.loaded_bytes;
        let previous_loaded_nodes = self.loaded_nodes;
        if let Err(error) = self.add_bytes(entry_name, data) {
            self.entries.truncate(primary_entry_index);
            self.loaded_bytes = previous_loaded_bytes;
            self.loaded_nodes = previous_loaded_nodes;
            return Err(error);
        }
        self.asset_source = Some(RetainedAssetSource {
            filesystem,
            root,
            primary_path,
            primary_entry_index,
            loaded_paths,
        });
        Ok(())
    }

    /// Adds a file and parses any nested supported containers.
    pub fn add_bytes(&mut self, name: impl Into<String>, data: Vec<u8>) -> Result<()> {
        self.add_bytes_with_dependency(name.into(), data, false)
    }

    fn add_dependency_bytes(&mut self, name: String, data: Vec<u8>) -> Result<()> {
        self.add_bytes_with_dependency(name, data, true)
    }

    fn add_bytes_with_dependency(
        &mut self,
        name: String,
        data: Vec<u8>,
        is_dependency: bool,
    ) -> Result<()> {
        let previous_entry_count = self.entries.len();
        let previous_loaded_bytes = self.loaded_bytes;
        let previous_loaded_nodes = self.loaded_nodes;
        let parse_result = {
            let mut budget = LoadBudget {
                limits: self.limits,
                loaded_bytes: &mut self.loaded_bytes,
                loaded_nodes: &mut self.loaded_nodes,
                asset_bundle_key: self.asset_bundle_key,
                compression_codecs: self.compression_codecs.as_ref(),
            };
            parse_entry(name, data, 0, &mut budget)
        };
        let mut entry = match parse_result {
            Ok(entry) => entry,
            Err(error) => {
                self.loaded_bytes = previous_loaded_bytes;
                self.loaded_nodes = previous_loaded_nodes;
                return Err(error);
            }
        };
        set_entry_dependency(&mut entry, is_dependency);
        if let Err(error) = reserve_vec(&mut self.entries, 1, "environment root entries") {
            self.loaded_bytes = previous_loaded_bytes;
            self.loaded_nodes = previous_loaded_nodes;
            return Err(error);
        }
        self.entries.push(entry);
        if let Some(generator) = self.type_tree_generator.as_ref().map(Arc::clone)
            && let Err(error) = self.populate_monobehaviour_type_trees(generator.as_ref())
        {
            self.entries.truncate(previous_entry_count);
            self.loaded_bytes = previous_loaded_bytes;
            self.loaded_nodes = previous_loaded_nodes;
            return Err(error);
        }
        Ok(())
    }

    /// Tries the low-memory parser for one ordinary host-file UnityFS bundle.
    /// Returns `Ok(false)` when the existing byte-buffered path is required.
    fn try_add_seekable_unityfs(&mut self, name: String, path: &Path) -> Result<bool> {
        if self.asset_bundle_key.is_some()
            || self
                .compression_codecs
                .as_ref()
                .is_some_and(|codecs| !codecs.is_empty())
        {
            return Ok(false);
        }

        let metadata_len =
            usize::try_from(fs::metadata(path)?.len()).map_err(|_| Error::Overflow("file size"))?;
        if metadata_len > self.limits.max_input_size {
            return Err(Error::limit(
                "environment input file size",
                metadata_len,
                self.limits.max_input_size,
            ));
        }
        // Preserve parse_entry's validation and error ordering for unusual
        // host filenames by leaving them on the established buffered path.
        if name.len() > self.limits.max_string_size {
            return Ok(false);
        }
        let previous_entry_count = self.entries.len();
        let previous_loaded_bytes = self.loaded_bytes;
        let previous_loaded_nodes = self.loaded_nodes;
        let parse_result = (|| -> Result<Option<EnvironmentFile>> {
            let mut budget = LoadBudget {
                limits: self.limits,
                loaded_bytes: &mut self.loaded_bytes,
                loaded_nodes: &mut self.loaded_nodes,
                asset_bundle_key: self.asset_bundle_key,
                compression_codecs: self.compression_codecs.as_ref(),
            };
            let mut source = File::open(path)?;
            // Match parse_entry by enforcing the aggregate byte and node
            // budgets before allocating the decompressed bundle storage.
            budget.charge(metadata_len, 0)?;
            let parsed = match parse_seekable_unityfs(
                &mut source,
                budget.limits,
                &CompressionCodecRegistry::default(),
            ) {
                // Compatibility errors retry through the established
                // byte-buffered implementation. An allocation failure must
                // not trigger another large attempt.
                Err(error @ Error::Allocation { .. }) => return Err(error),
                Err(_) => return Ok(None),
                Ok(parsed) => parsed,
            };
            match parsed {
                SeekableBundleParse::Parsed {
                    bundle,
                    physical_size,
                } => {
                    if physical_size > metadata_len {
                        budget.charge_expansion(physical_size - metadata_len)?;
                    } else {
                        *budget.loaded_bytes = budget
                            .loaded_bytes
                            .checked_sub(metadata_len - physical_size)
                            .ok_or(Error::Overflow("environment expanded byte count"))?;
                    }
                    parse_bundle_environment_file(bundle, physical_size, 0, &mut budget).map(Some)
                }
                SeekableBundleParse::BufferedFallback => Ok(None),
            }
        })();
        let mut entry = match parse_result {
            Ok(Some(file)) => EnvironmentEntry { name, file },
            Ok(None) => {
                self.loaded_bytes = previous_loaded_bytes;
                self.loaded_nodes = previous_loaded_nodes;
                return Ok(false);
            }
            Err(error) => {
                self.entries.truncate(previous_entry_count);
                self.loaded_bytes = previous_loaded_bytes;
                self.loaded_nodes = previous_loaded_nodes;
                return Err(error);
            }
        };
        set_entry_dependency(&mut entry, false);
        if let Err(error) = reserve_vec(&mut self.entries, 1, "environment root entries") {
            self.loaded_bytes = previous_loaded_bytes;
            self.loaded_nodes = previous_loaded_nodes;
            return Err(error);
        }
        self.entries.push(entry);
        if let Some(generator) = self.type_tree_generator.as_ref().map(Arc::clone)
            && let Err(error) = self.populate_monobehaviour_type_trees(generator.as_ref())
        {
            self.entries.truncate(previous_entry_count);
            self.loaded_bytes = previous_loaded_bytes;
            self.loaded_nodes = previous_loaded_nodes;
            return Err(error);
        }
        Ok(true)
    }

    /// Adds a file, split group, or directory to this environment.
    pub fn load_path(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if path.is_dir() {
            return self.load_directory(path);
        }

        if path.is_file() {
            if let Some((base, _)) = split_base_and_index(path) {
                let name = display_file_name(&base)?;
                return self.load_split_base(&base, name);
            }
            let name = display_file_name(path)?;
            if self.try_add_seekable_unityfs(name.clone(), path)? {
                return Ok(());
            }
            let data = read_file_bounded(path, self.limits.max_input_size)?;
            return self.add_bytes(name, data);
        }

        let split_zero = split_part_path(path, 0);
        if split_zero.is_file() {
            return self.load_split_base(path, display_file_name(path)?);
        }

        Err(Error::InvalidPath(path.to_path_buf()))
    }

    /// Recursively loads regular files below `directory` without following symlinks.
    pub fn load_directory(&mut self, directory: impl AsRef<Path>) -> Result<()> {
        let directory = directory.as_ref();
        if !directory.is_dir() {
            return Err(Error::InvalidPath(directory.to_path_buf()));
        }

        let mut paths = Vec::new();
        for result in WalkDir::new(directory)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| entry.file_name() != ".git")
        {
            let entry = result.map_err(|error| Error::stream(error.to_string()))?;
            if !entry.file_type().is_file() {
                continue;
            }
            if paths.len() >= self.limits.max_archive_entries {
                return Err(Error::limit(
                    "environment directory file count",
                    paths.len().saturating_add(1),
                    self.limits.max_archive_entries,
                ));
            }
            reserve_vec(&mut paths, 1, "environment directory paths")?;
            paths.push(entry.into_path());
        }
        paths.sort_unstable();

        let mut loaded_split_bases = HashSet::new();
        loaded_split_bases
            .try_reserve(paths.len())
            .map_err(|_| Error::Allocation {
                kind: "environment split-file set",
                requested: paths.len(),
            })?;

        for path in paths {
            if let Some((base, _)) = split_base_and_index(&path) {
                if !loaded_split_bases.insert(base.clone()) {
                    continue;
                }
                let name = display_relative_path(directory, &base)?;
                self.load_split_base(&base, name)?;
            } else {
                let name = display_relative_path(directory, &path)?;
                let data = read_file_bounded(&path, self.limits.max_input_size)?;
                self.add_bytes(name, data)?;
            }
        }
        Ok(())
    }

    /// Resolves external `FileIdentifier`s below `directory`.
    ///
    /// Matching is case-insensitive. Full relative paths take precedence over
    /// basenames. If those names do not match, UnityFS directory metadata is
    /// searched for a unique serialized-file name without decoding bundle data
    /// blocks. Symlinks are ignored, split files are joined, and newly loaded
    /// SerializedFiles are followed recursively. The shallow [`Self::load`]
    /// constructors do not call this method.
    pub fn load_dependencies_from(
        &mut self,
        directory: impl AsRef<Path>,
    ) -> Result<DependencyLoadReport> {
        let initial_sources = collect_dependency_sources(&self.entries, 0, self.limits)?;
        if initial_sources
            .iter()
            .all(|source| source.externals.is_empty())
        {
            return Ok(DependencyLoadReport::default());
        }
        let mut index = DependencyFileIndex::build(directory.as_ref(), self.limits)?;
        let dependency_key = self.asset_bundle_key;
        let dependency_codecs = self.compression_codecs.clone().unwrap_or_default();
        let mut queue = VecDeque::new();
        queue
            .try_reserve(initial_sources.len())
            .map_err(|_| Error::Allocation {
                kind: "dependency traversal queue",
                requested: initial_sources.len(),
            })?;
        queue.extend(initial_sources);

        let mut loaded_targets = HashSet::new();
        loaded_targets
            .try_reserve(index.candidates.len())
            .map_err(|_| Error::Allocation {
                kind: "loaded dependency set",
                requested: index.candidates.len(),
            })?;
        let mut failed_targets = HashMap::<PathBuf, String>::new();
        failed_targets
            .try_reserve(index.candidates.len())
            .map_err(|_| Error::Allocation {
                kind: "failed dependency map",
                requested: index.candidates.len(),
            })?;

        let mut report = DependencyLoadReport::default();
        let mut reference_count = 0usize;
        let depth_limit = self.limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH);

        while let Some(source) = queue.pop_front() {
            for external in source.externals {
                reference_count = reference_count
                    .checked_add(1)
                    .ok_or(Error::Overflow("dependency reference count"))?;
                if reference_count > self.limits.max_archive_entries {
                    return Err(Error::limit(
                        "dependency reference count",
                        reference_count,
                        self.limits.max_archive_entries,
                    ));
                }
                if external.path.len() > self.limits.max_string_size {
                    return Err(Error::limit(
                        "dependency path length",
                        external.path.len(),
                        self.limits.max_string_size,
                    ));
                }
                let requested_name = dependency_basename(external.path.as_bytes());
                let Some(requested_name) = requested_name else {
                    push_unresolved(
                        &mut report,
                        &source.name,
                        &external,
                        "dependency path is empty",
                    )?;
                    continue;
                };
                if self.find_serialized(&requested_name).is_some() {
                    continue;
                }

                let candidate_index = match index.find_dependency(
                    external.path.as_bytes(),
                    self.limits,
                    dependency_key.as_ref(),
                    &dependency_codecs,
                )? {
                    DependencyCandidateMatch::Candidate(index) => index,
                    DependencyCandidateMatch::AmbiguousInternalAlias => {
                        push_unresolved(
                            &mut report,
                            &source.name,
                            &external,
                            "dependency name appears in multiple bundle directories",
                        )?;
                        continue;
                    }
                    DependencyCandidateMatch::Missing => {
                        push_unresolved(
                            &mut report,
                            &source.name,
                            &external,
                            "dependency was not found below the search directory",
                        )?;
                        continue;
                    }
                };
                let candidate = index.candidates.get(candidate_index).ok_or_else(|| {
                    Error::parse("dependency alias index selected a missing candidate")
                })?;
                let identity = candidate.identity().ok_or_else(|| {
                    Error::parse("dependency index contains a candidate without files")
                })?;
                if loaded_targets.contains(identity) {
                    push_unresolved(
                        &mut report,
                        &source.name,
                        &external,
                        "matching file was already loaded under a different asset name",
                    )?;
                    continue;
                }
                if let Some(reason) = failed_targets.get(identity) {
                    push_unresolved(&mut report, &source.name, &external, reason)?;
                    continue;
                }

                let dependency_depth = source
                    .depth
                    .checked_add(1)
                    .ok_or(Error::Overflow("dependency recursion depth"))?;
                if dependency_depth >= depth_limit {
                    return Err(Error::limit(
                        "dependency recursion depth",
                        dependency_depth.saturating_add(1),
                        depth_limit,
                    ));
                }

                let data = match candidate.read(&index.root, self.limits) {
                    Ok(data) => data,
                    Err(error) if dependency_error_is_hard(&error) => return Err(error),
                    Err(error) => {
                        let reason = format!("failed to read dependency: {error}");
                        failed_targets.insert(identity.to_path_buf(), reason.clone());
                        push_unresolved(&mut report, &source.name, &external, &reason)?;
                        continue;
                    }
                };

                let previous_entry_count = self.entries.len();
                let previous_loaded_bytes = self.loaded_bytes;
                let previous_loaded_nodes = self.loaded_nodes;
                let load_result = self.add_dependency_bytes(candidate.entry_name.clone(), data);
                if let Err(error) = load_result {
                    self.entries.truncate(previous_entry_count);
                    self.loaded_bytes = previous_loaded_bytes;
                    self.loaded_nodes = previous_loaded_nodes;
                    if dependency_error_is_hard(&error) {
                        return Err(error);
                    }
                    let reason = format!("failed to parse dependency: {error}");
                    failed_targets.insert(identity.to_path_buf(), reason.clone());
                    push_unresolved(&mut report, &source.name, &external, &reason)?;
                    continue;
                }

                if self.find_serialized(&requested_name).is_none() {
                    self.entries.truncate(previous_entry_count);
                    self.loaded_bytes = previous_loaded_bytes;
                    self.loaded_nodes = previous_loaded_nodes;
                    let reason =
                        format!("matching file did not contain SerializedFile {requested_name:?}");
                    failed_targets.insert(identity.to_path_buf(), reason.clone());
                    push_unresolved(&mut report, &source.name, &external, &reason)?;
                    continue;
                }

                let new_sources = self
                    .entries
                    .last()
                    .map(|entry| {
                        collect_dependency_sources(
                            std::slice::from_ref(entry),
                            dependency_depth,
                            self.limits,
                        )
                    })
                    .transpose()?
                    .unwrap_or_default();
                queue
                    .try_reserve(new_sources.len())
                    .map_err(|_| Error::Allocation {
                        kind: "dependency traversal queue",
                        requested: new_sources.len(),
                    })?;
                queue.extend(new_sources);
                loaded_targets.insert(identity.to_path_buf());
                push_loaded(
                    &mut report,
                    &source.name,
                    &external,
                    &candidate.relative_path,
                )?;
            }
        }
        Ok(report)
    }

    /// Loads filesystem resources referenced by TypeTree objects.
    ///
    /// Resolution accepts exact paths and Unity's `.resource`, `.assets.resS`,
    /// and `.resS` filename variants.
    pub fn load_streamed_resources_from(&mut self, directory: impl AsRef<Path>) -> Result<usize> {
        let directory = directory.as_ref();
        let mut requested = HashSet::<UnityString>::new();
        for (_, file) in self.serialized_files() {
            for object in &file.objects {
                let Some(tree) = file.type_tree(object) else {
                    continue;
                };
                let has_stream_field = tree.root().is_some_and(|root| {
                    root.children
                        .iter()
                        .any(|child| child.name_is("m_StreamData") || child.name_is("m_Resource"))
                });
                if !has_stream_field {
                    continue;
                }
                let Ok(value) = file.read_object_info_value(object) else {
                    continue;
                };
                collect_streamed_resource_paths(&value, &mut requested, self.limits)?;
            }
        }
        if requested.is_empty() {
            return Ok(0);
        }
        let index = DependencyFileIndex::build(directory, self.limits)?;

        let mut loaded_identities = HashSet::<PathBuf>::new();
        let mut loaded = 0usize;
        for path in requested {
            if self
                .find_resource(path.to_string_lossy().as_ref())
                .is_some()
            {
                continue;
            }
            let candidates = streamed_resource_candidates(path.as_bytes(), self.limits)?;
            let Some(candidate) = candidates
                .iter()
                .find_map(|candidate| index.find(candidate.as_bytes()))
            else {
                continue;
            };
            let Some(identity) = candidate.identity() else {
                continue;
            };
            if !loaded_identities.insert(identity.to_path_buf()) {
                continue;
            }
            let data = candidate.read(&index.root, self.limits)?;
            self.add_dependency_bytes(candidate.entry_name.clone(), data)?;
            loaded = loaded
                .checked_add(1)
                .ok_or(Error::Overflow("loaded streamed resource count"))?;
        }
        Ok(loaded)
    }

    /// Reindexes the retained source and loads missing referenced assets and
    /// streamed resources.
    ///
    /// Call this after changing external tables or stream paths. Listing is
    /// bounded, and payloads are fetched only after a matching reference is
    /// found.
    pub fn refresh_source(&mut self) -> Result<SourceRefreshReport> {
        let (filesystem, root) = self
            .asset_source
            .as_ref()
            .map(|source| (Arc::clone(&source.filesystem), source.root.clone()))
            .ok_or_else(|| {
                Error::unsupported("environment has no retained AssetFileSystem source")
            })?;
        let index = LogicalDependencyFileIndex::build(filesystem.as_ref(), &root, self.limits)?;
        let dependencies = self.load_dependencies_from_source_index(filesystem.as_ref(), &index)?;
        let loaded_resources =
            self.load_streamed_resources_from_source_index(filesystem.as_ref(), &index)?;
        Ok(SourceRefreshReport {
            dependencies,
            loaded_resources,
        })
    }

    /// Alias for [`Self::refresh_source`].
    pub fn load_missing_from_source(&mut self) -> Result<SourceRefreshReport> {
        self.refresh_source()
    }

    fn load_dependencies_from_source_index(
        &mut self,
        filesystem: &dyn AssetFileSystem,
        index: &LogicalDependencyFileIndex,
    ) -> Result<DependencyLoadReport> {
        let initial_sources = collect_dependency_sources(&self.entries, 0, self.limits)?;
        let mut queue = VecDeque::new();
        queue
            .try_reserve(initial_sources.len())
            .map_err(|_| Error::Allocation {
                kind: "asset source dependency traversal queue",
                requested: initial_sources.len(),
            })?;
        queue.extend(initial_sources);

        let retained_paths = self
            .asset_source
            .as_ref()
            .map(|source| &source.loaded_paths)
            .ok_or_else(|| Error::stream("retained asset source disappeared"))?;
        let mut loaded_targets = HashSet::new();
        loaded_targets
            .try_reserve(index.candidates.len().max(retained_paths.len()))
            .map_err(|_| Error::Allocation {
                kind: "asset source loaded dependency set",
                requested: index.candidates.len().max(retained_paths.len()),
            })?;
        loaded_targets.extend(retained_paths.iter().cloned());
        let mut failed_targets = HashMap::<String, String>::new();
        failed_targets
            .try_reserve(index.candidates.len())
            .map_err(|_| Error::Allocation {
                kind: "asset source failed dependency map",
                requested: index.candidates.len(),
            })?;

        let mut report = DependencyLoadReport::default();
        let mut reference_count = 0usize;
        let depth_limit = self.limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH);

        while let Some(source) = queue.pop_front() {
            for external in source.externals {
                reference_count = reference_count
                    .checked_add(1)
                    .ok_or(Error::Overflow("asset source dependency reference count"))?;
                if reference_count > self.limits.max_archive_entries {
                    return Err(Error::limit(
                        "asset source dependency reference count",
                        reference_count,
                        self.limits.max_archive_entries,
                    ));
                }
                if external.path.len() > self.limits.max_string_size {
                    return Err(Error::limit(
                        "dependency path length",
                        external.path.len(),
                        self.limits.max_string_size,
                    ));
                }
                let Some(requested_name) = dependency_basename(external.path.as_bytes()) else {
                    push_unresolved(
                        &mut report,
                        &source.name,
                        &external,
                        "dependency path is empty",
                    )?;
                    continue;
                };
                if self.find_serialized(&requested_name).is_some() {
                    continue;
                }

                let Some(candidate) = index.find(external.path.as_bytes()) else {
                    push_unresolved(
                        &mut report,
                        &source.name,
                        &external,
                        "dependency was not found in the asset source catalog",
                    )?;
                    continue;
                };
                if loaded_targets.contains(&candidate.identity) {
                    push_unresolved(
                        &mut report,
                        &source.name,
                        &external,
                        "matching source file was already loaded under a different asset name",
                    )?;
                    continue;
                }
                if let Some(reason) = failed_targets.get(&candidate.identity) {
                    push_unresolved(&mut report, &source.name, &external, reason)?;
                    continue;
                }

                let dependency_depth = source
                    .depth
                    .checked_add(1)
                    .ok_or(Error::Overflow("asset source dependency recursion depth"))?;
                if dependency_depth >= depth_limit {
                    return Err(Error::limit(
                        "dependency recursion depth",
                        dependency_depth.saturating_add(1),
                        depth_limit,
                    ));
                }

                let data = match candidate.read(filesystem, self.limits) {
                    Ok(data) => data,
                    Err(error) if dependency_error_is_hard(&error) => return Err(error),
                    Err(error) => {
                        let reason = format!("failed to read dependency: {error}");
                        failed_targets.insert(candidate.identity.clone(), reason.clone());
                        push_unresolved(&mut report, &source.name, &external, &reason)?;
                        continue;
                    }
                };

                self.asset_source
                    .as_mut()
                    .ok_or_else(|| Error::stream("retained asset source disappeared"))?
                    .loaded_paths
                    .try_reserve(1)
                    .map_err(|_| Error::Allocation {
                        kind: "retained asset source paths",
                        requested: loaded_targets.len().saturating_add(1),
                    })?;
                let previous_entry_count = self.entries.len();
                let previous_loaded_bytes = self.loaded_bytes;
                let previous_loaded_nodes = self.loaded_nodes;
                if let Err(error) = self.add_dependency_bytes(candidate.entry_name.clone(), data) {
                    self.entries.truncate(previous_entry_count);
                    self.loaded_bytes = previous_loaded_bytes;
                    self.loaded_nodes = previous_loaded_nodes;
                    if dependency_error_is_hard(&error) {
                        return Err(error);
                    }
                    let reason = format!("failed to parse dependency: {error}");
                    failed_targets.insert(candidate.identity.clone(), reason.clone());
                    push_unresolved(&mut report, &source.name, &external, &reason)?;
                    continue;
                }

                if self.find_serialized(&requested_name).is_none() {
                    self.entries.truncate(previous_entry_count);
                    self.loaded_bytes = previous_loaded_bytes;
                    self.loaded_nodes = previous_loaded_nodes;
                    let reason =
                        format!("matching file did not contain SerializedFile {requested_name:?}");
                    failed_targets.insert(candidate.identity.clone(), reason.clone());
                    push_unresolved(&mut report, &source.name, &external, &reason)?;
                    continue;
                }

                let new_sources = self
                    .entries
                    .last()
                    .map(|entry| {
                        collect_dependency_sources(
                            slice::from_ref(entry),
                            dependency_depth,
                            self.limits,
                        )
                    })
                    .transpose()?
                    .unwrap_or_default();
                queue
                    .try_reserve(new_sources.len())
                    .map_err(|_| Error::Allocation {
                        kind: "asset source dependency traversal queue",
                        requested: new_sources.len(),
                    })?;
                queue.extend(new_sources);
                self.asset_source
                    .as_mut()
                    .ok_or_else(|| Error::stream("retained asset source disappeared"))?
                    .loaded_paths
                    .insert(candidate.identity.clone());
                loaded_targets.insert(candidate.identity.clone());
                push_loaded(
                    &mut report,
                    &source.name,
                    &external,
                    &candidate.relative_path,
                )?;
            }
        }
        Ok(report)
    }

    fn load_streamed_resources_from_source_index(
        &mut self,
        filesystem: &dyn AssetFileSystem,
        index: &LogicalDependencyFileIndex,
    ) -> Result<usize> {
        let mut requested = HashSet::<UnityString>::new();
        for (_, file) in self.serialized_files() {
            for object in &file.objects {
                let Some(tree) = file.type_tree(object) else {
                    continue;
                };
                let has_stream_field = tree.root().is_some_and(|root| {
                    root.children
                        .iter()
                        .any(|child| child.name_is("m_StreamData") || child.name_is("m_Resource"))
                });
                if !has_stream_field {
                    continue;
                }
                let Ok(value) = file.read_object_info_value(object) else {
                    continue;
                };
                collect_streamed_resource_paths(&value, &mut requested, self.limits)?;
            }
        }

        let retained_paths = self
            .asset_source
            .as_ref()
            .map(|source| &source.loaded_paths)
            .ok_or_else(|| Error::stream("retained asset source disappeared"))?;
        let mut loaded_identities = HashSet::new();
        loaded_identities
            .try_reserve(index.candidates.len().max(retained_paths.len()))
            .map_err(|_| Error::Allocation {
                kind: "asset source loaded resource set",
                requested: index.candidates.len().max(retained_paths.len()),
            })?;
        loaded_identities.extend(retained_paths.iter().cloned());

        let mut loaded = 0usize;
        for path in requested {
            if self
                .find_resource(path.to_string_lossy().as_ref())
                .is_some()
            {
                continue;
            }
            let candidates = streamed_resource_candidates(path.as_bytes(), self.limits)?;
            let Some(candidate) = candidates
                .iter()
                .find_map(|candidate| index.find(candidate.as_bytes()))
            else {
                continue;
            };
            if loaded_identities.contains(&candidate.identity) {
                continue;
            }
            let data = candidate.read(filesystem, self.limits)?;
            self.asset_source
                .as_mut()
                .ok_or_else(|| Error::stream("retained asset source disappeared"))?
                .loaded_paths
                .try_reserve(1)
                .map_err(|_| Error::Allocation {
                    kind: "retained asset source paths",
                    requested: loaded_identities.len().saturating_add(1),
                })?;
            let previous_entry_count = self.entries.len();
            let previous_loaded_bytes = self.loaded_bytes;
            let previous_loaded_nodes = self.loaded_nodes;
            if let Err(error) = self.add_dependency_bytes(candidate.entry_name.clone(), data) {
                self.entries.truncate(previous_entry_count);
                self.loaded_bytes = previous_loaded_bytes;
                self.loaded_nodes = previous_loaded_nodes;
                return Err(error);
            }
            self.asset_source
                .as_mut()
                .ok_or_else(|| Error::stream("retained asset source disappeared"))?
                .loaded_paths
                .insert(candidate.identity.clone());
            loaded_identities.insert(candidate.identity.clone());
            loaded = loaded
                .checked_add(1)
                .ok_or(Error::Overflow("loaded streamed resource count"))?;
        }
        Ok(loaded)
    }

    pub fn files(&self) -> EnvironmentFiles<'_> {
        EnvironmentFiles::new(&self.entries)
    }

    /// Iterates all serialized files, including dependency-only files.
    ///
    /// Use [`Self::primary_serialized_files`] to skip files loaded only as
    /// dependencies.
    pub fn serialized_files(
        &self,
    ) -> impl Iterator<Item = (&EnvironmentEntry, &SerializedFile)> + '_ {
        self.files().filter_map(|entry| {
            entry
                .file
                .as_serialized()
                .map(|serialized| (entry, serialized))
        })
    }

    /// Iterates serialized files that were not loaded only as dependencies.
    pub fn primary_serialized_files(
        &self,
    ) -> impl Iterator<Item = (&EnvironmentEntry, &SerializedFile)> + '_ {
        self.serialized_files()
            .filter(|(_, serialized)| !serialized.is_dependency)
    }

    /// Alias for [`Self::primary_serialized_files`] under the name UnityPy
    /// uses (`Environment.assets`), kept so ported code reads the same.
    pub fn assets(&self) -> impl Iterator<Item = (&EnvironmentEntry, &SerializedFile)> + '_ {
        self.primary_serialized_files()
    }

    /// Iterates objects from primary asset files with their containing entries.
    pub fn objects(
        &self,
    ) -> impl Iterator<Item = (&EnvironmentEntry, &SerializedFile, &ObjectInfo)> + '_ {
        self.primary_serialized_files()
            .flat_map(|(entry, serialized)| {
                serialized
                    .objects
                    .iter()
                    .map(move |object| (entry, serialized, object))
            })
    }

    /// Iterates lazy object handles from primary asset files. Dependency
    /// objects remain available through pointer resolution and
    /// [`Self::serialized_files`].
    pub fn object_refs(&self) -> impl Iterator<Item = (&EnvironmentEntry, ObjectRef<'_>)> + '_ {
        self.primary_serialized_files()
            .flat_map(|(entry, serialized)| {
                serialized
                    .objects
                    .iter()
                    .map(move |object| (entry, ObjectRef::new(object, serialized, None)))
            })
    }

    /// Looks up an object's AssetBundle container path.
    ///
    /// All loaded asset files contribute, including dependency-only CABs.
    /// Direct `m_Container` entries use last-write-wins; preload entries use
    /// first-write-wins and never replace a direct entry. Container entries
    /// whose pointer does not resolve to a loaded object are skipped.
    ///
    /// Files are compared by identity, so equal path IDs in different files do
    /// not alias each other.
    pub fn container_path_for(
        &self,
        target_file: &SerializedFile,
        target_path_id: i64,
    ) -> Result<Option<UnityString>> {
        if target_file.object_fast(target_path_id).is_none()
            || !self
                .serialized_files()
                .any(|(_, file)| std::ptr::eq(file, target_file))
        {
            return Ok(None);
        }

        let mut direct_path = None;
        let mut preload_path = None;
        for (_, source_file) in self.serialized_files() {
            let Some(container) = AssetContainer::from_serialized_file(source_file)? else {
                continue;
            };

            for entry in container.entries() {
                if pointer_resolves_to_object(
                    entry.info.asset,
                    source_file,
                    self,
                    target_file,
                    target_path_id,
                ) {
                    direct_path = Some(entry.path.clone());
                }
            }

            if preload_path.is_some() {
                continue;
            }
            for entry in container.entries() {
                let Ok(start) = usize::try_from(entry.info.preload_index) else {
                    continue;
                };
                let Ok(size) = usize::try_from(entry.info.preload_size) else {
                    continue;
                };
                let Some(end) = start.checked_add(size) else {
                    continue;
                };
                let Some(pointers) = container.preload_table().get(start..end) else {
                    continue;
                };
                if pointers.iter().copied().any(|pointer| {
                    pointer_resolves_to_object(
                        pointer,
                        source_file,
                        self,
                        target_file,
                        target_path_id,
                    )
                }) {
                    preload_path = Some(entry.path.clone());
                    break;
                }
            }
        }
        Ok(direct_path.or(preload_path))
    }

    /// Iterates all raw resource files.
    pub fn resources(&self) -> impl Iterator<Item = (&EnvironmentEntry, &ResourceFile)> + '_ {
        self.files()
            .filter_map(|entry| entry.file.as_resource().map(|resource| (entry, resource)))
    }

    /// Finds the last loaded node with a matching case-insensitive basename.
    pub fn find_file(&self, name: &str) -> Option<&EnvironmentEntry> {
        let simple = simplify_name(name);
        self.files()
            .filter(|entry| simplify_name(&entry.name) == simple)
            .last()
    }

    /// Finds the last loaded SerializedFile with a matching
    /// case-insensitive basename.
    ///
    /// Non-serialized nodes with a matching name do not hide an asset file.
    pub fn find_serialized(&self, name: &str) -> Option<&SerializedFile> {
        let simple = simplify_name(name);
        self.serialized_files()
            .filter(|(entry, _)| simplify_name(&entry.name) == simple)
            .map(|(_, serialized)| serialized)
            .last()
    }

    pub fn find_serialized_mut(&mut self, name: &str) -> Option<&mut SerializedFile> {
        let simple = simplify_name(name);
        find_serialized_mut(&mut self.entries, &simple)
    }

    pub fn find_resource(&self, name: &str) -> Option<&ResourceFile> {
        let simple = simplify_name(name);
        self.resources()
            .filter(|(entry, _)| simplify_name(&entry.name) == simple)
            .map(|(_, resource)| resource)
            .last()
    }

    /// Gets the default writable resource CAB beside `serialized_name` in its
    /// immediate Bundle or WebFile parent.
    pub fn get_writable_cab(&mut self, serialized_name: &str) -> Result<WritableCab<'_>> {
        self.get_writable_cab_named(serialized_name, DEFAULT_WRITABLE_CAB_NAME)
    }

    /// Gets a writable resource CAB beside a loaded SerializedFile and
    /// registers its external reference once.
    ///
    /// The SerializedFile must be a direct child of a Bundle or WebFile, and
    /// `resource_name` must be one safe archive component. On error, the entry
    /// and external tables are left unchanged.
    pub fn get_writable_cab_named(
        &mut self,
        serialized_name: &str,
        resource_name: &str,
    ) -> Result<WritableCab<'_>> {
        let plan = plan_writable_cab(self, serialized_name, resource_name)?;
        let external = if plan.add_external {
            Some(FileIdentifier {
                temp_empty: Some(UnityString::default()),
                guid: Some([0; 16]),
                kind: Some(0),
                path: UnityString::new(clone_bytes(
                    plan.archive_path.as_bytes(),
                    "writable CAB external path",
                )?),
            })
        } else {
            None
        };
        let child = if plan.create_resource {
            Some(EnvironmentEntry {
                name: try_clone_environment_string(
                    &plan.resource_name,
                    "writable CAB environment name",
                )?,
                file: EnvironmentFile::Resource(ResourceFile::new(Vec::new())),
            })
        } else {
            None
        };
        let backing = if plan.create_resource {
            Some(match plan.parent_kind {
                WritableCabParentKind::Bundle => WritableCabBackingEntry::Bundle(BundleEntry::new(
                    plan.resource_name.as_str(),
                    plan.bundle_flags,
                    Vec::new(),
                )),
                WritableCabParentKind::Web => WritableCabBackingEntry::Web(WebFileEntry::new(
                    plan.resource_name.as_str(),
                    Vec::new(),
                )),
            })
        } else {
            None
        };

        let loaded_nodes = &mut self.loaded_nodes;
        let parent = environment_file_mut_at_path(&mut self.entries, &plan.parent_path)
            .ok_or_else(|| Error::stream("writable CAB parent disappeared before commit"))?;
        match parent {
            EnvironmentFile::Bundle { bundle, entries } => {
                if plan.parent_kind != WritableCabParentKind::Bundle
                    || entries.len() != bundle.entries.len()
                {
                    return Err(Error::stream(
                        "writable CAB Bundle changed after transaction planning",
                    ));
                }
                reserve_writable_cab_vectors(
                    entries,
                    plan.serialized_index,
                    plan.create_resource,
                    plan.add_external,
                )?;
                if plan.create_resource {
                    bundle
                        .entries
                        .try_reserve_exact(1)
                        .map_err(|_| Error::Allocation {
                            kind: "writable CAB Bundle entries",
                            requested: 1,
                        })?;
                }
                commit_writable_cab_external(entries, &plan, external)?;
                if let (Some(WritableCabBackingEntry::Bundle(backing)), Some(child)) =
                    (backing, child)
                {
                    bundle.entries.push(backing);
                    entries.push(child);
                    *loaded_nodes = plan.committed_loaded_nodes;
                }
                writable_cab_result(entries, plan)
            }
            EnvironmentFile::Web { web, entries } => {
                if plan.parent_kind != WritableCabParentKind::Web
                    || entries.len() != web.entries.len()
                {
                    return Err(Error::stream(
                        "writable CAB WebFile changed after transaction planning",
                    ));
                }
                reserve_writable_cab_vectors(
                    entries,
                    plan.serialized_index,
                    plan.create_resource,
                    plan.add_external,
                )?;
                if plan.create_resource {
                    web.entries
                        .try_reserve_exact(1)
                        .map_err(|_| Error::Allocation {
                            kind: "writable CAB WebFile entries",
                            requested: 1,
                        })?;
                }
                commit_writable_cab_external(entries, &plan, external)?;
                if let (Some(WritableCabBackingEntry::Web(backing)), Some(child)) = (backing, child)
                {
                    web.entries.push(backing);
                    entries.push(child);
                    *loaded_nodes = plan.committed_loaded_nodes;
                }
                writable_cab_result(entries, plan)
            }
            EnvironmentFile::Serialized(_)
            | EnvironmentFile::Zip { .. }
            | EnvironmentFile::Resource(_) => Err(Error::unsupported(
                "writable CAB parent must be a Bundle or WebFile",
            )),
        }
    }

    /// Resolves a one-based external file ID.
    pub fn resolve_external<'a>(
        &'a self,
        source: &'a SerializedFile,
        file_id: i32,
    ) -> Result<&'a SerializedFile> {
        if file_id == 0 {
            return Ok(source);
        }
        let index = file_id
            .checked_sub(1)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| Error::parse(format!("invalid external file ID {file_id}")))?;
        let external = source.externals.get(index).ok_or_else(|| {
            Error::parse(format!(
                "external file ID {file_id} exceeds the {} recorded dependencies",
                source.externals.len()
            ))
        })?;
        let name = external
            .name()
            .ok_or_else(|| Error::parse("external dependency has no file name"))?;
        let name = String::from_utf8_lossy(name);
        ExternalResolver::resolve_external(self, source, external)
            .ok_or_else(|| Error::stream(format!("external dependency {name:?} is not loaded")))
    }

    /// Borrows a checked range from a loaded resource.
    pub fn resource_slice(&self, name: &str, offset: u64, size: usize) -> Result<&[u8]> {
        let resource = self
            .find_resource(name)
            .ok_or_else(|| Error::stream(format!("resource {name:?} is not loaded")))?;
        let start = usize::try_from(offset).map_err(|_| Error::Overflow("resource offset"))?;
        let end = start
            .checked_add(size)
            .ok_or(Error::Overflow("resource range"))?;
        resource.data().get(start..end).ok_or_else(|| {
            Error::parse(format!(
                "resource {name:?} range {start}..{end} exceeds {} bytes",
                resource.len()
            ))
        })
    }

    /// Builds a resource store from all loaded raw resources.
    pub fn resource_store(&self) -> Result<ResourceStore> {
        let mut store = ResourceStore::new(self.limits);
        for (entry, resource) in self.resources() {
            store.insert_shared(
                entry.name.as_str(),
                Arc::clone(&resource.data),
                resource.range.clone(),
            )?;
        }
        Ok(store)
    }

    /// Serializes each root and keeps its environment name.
    pub fn save_all(&self) -> Result<Vec<(String, Vec<u8>)>> {
        self.save_all_with_limits(self.limits)
    }

    pub fn save_all_with_limits(&self, limits: Limits) -> Result<Vec<(String, Vec<u8>)>> {
        if self.entries.len() > limits.max_archive_entries {
            return Err(Error::limit(
                "environment output file count",
                self.entries.len(),
                limits.max_archive_entries,
            ));
        }
        let mut saved = Vec::new();
        reserve_vec(&mut saved, self.entries.len(), "environment saved roots")?;
        let mut total = 0usize;
        for entry in &self.entries {
            let data = entry.save_with_limits(limits)?;
            total = total
                .checked_add(data.len())
                .ok_or(Error::Overflow("environment output size"))?;
            if total > limits.max_decompressed_size {
                return Err(Error::limit(
                    "environment output size",
                    total,
                    limits.max_decompressed_size,
                ));
            }
            saved.push((entry.name.clone(), data));
        }
        Ok(saved)
    }

    /// Serializes the sole root. For an [`AssetFileSystem`]-backed environment,
    /// this serializes the primary root even when refreshes added siblings.
    pub fn save(&self) -> Result<Vec<u8>> {
        if let Some(source) = &self.asset_source {
            return self
                .entries
                .get(source.primary_entry_index)
                .ok_or_else(|| Error::stream("retained asset source primary entry was removed"))?
                .save_with_limits(self.limits);
        }
        if self.entries.len() != 1 {
            return Err(Error::parse(format!(
                "saving an Environment as one file requires exactly one root, found {}",
                self.entries.len()
            )));
        }
        self.entries
            .first()
            .ok_or_else(|| Error::parse("environment root disappeared while saving"))?
            .save_with_limits(self.limits)
    }

    /// Sets a fallback engine version on files without a usable version.
    pub fn set_fallback_unity_version(&mut self, version: &str) -> Result<usize> {
        let mut updated = 0usize;
        for entry in &mut self.entries {
            apply_fallback_version(entry, version, &mut updated)?;
        }
        Ok(updated)
    }

    /// Sets the MonoBehaviour schema generator and fills missing TypeTrees in
    /// currently loaded script types.
    ///
    /// Generation is eager, so immutable object reads do not mutate the
    /// environment.
    pub fn set_type_tree_generator(
        &mut self,
        generator: Arc<dyn TypeTreeGenerator>,
    ) -> Result<TypeTreeGenerationReport> {
        self.type_tree_generator = Some(Arc::clone(&generator));
        self.populate_monobehaviour_type_trees(generator.as_ref())
    }

    pub fn type_tree_generator(&self) -> Option<&dyn TypeTreeGenerator> {
        self.type_tree_generator.as_deref()
    }

    pub fn clear_type_tree_generator(&mut self) -> Option<Arc<dyn TypeTreeGenerator>> {
        self.type_tree_generator.take()
    }

    /// Replaces built-in class-114 fallback trees with generated per-script
    /// MonoBehaviour TypeTrees.
    pub fn populate_monobehaviour_type_trees(
        &mut self,
        generator: &dyn TypeTreeGenerator,
    ) -> Result<TypeTreeGenerationReport> {
        let mut report = TypeTreeGenerationReport::default();
        let mut pending = Vec::new();

        for (file_ordinal, (entry, file)) in self.serialized_files().enumerate() {
            for (type_index, serialized_type) in file.types.iter().enumerate() {
                let Ok(type_index_i32) = i32::try_from(type_index) else {
                    return Err(Error::Overflow("MonoBehaviour serialized type index"));
                };
                let Some(object) = file.objects.iter().find(|object| {
                    object.type_index == type_index_i32
                        && object.class_id == crate::enums::ClassIDType::MONO_BEHAVIOUR.value()
                }) else {
                    continue;
                };
                if serialized_type.tree.is_some()
                    || serialized_type
                        .fallback_tree
                        .as_ref()
                        .is_some_and(|tree| !is_base_monobehaviour_tree(tree))
                {
                    report.embedded_or_custom = report
                        .embedded_or_custom
                        .checked_add(1)
                        .ok_or(Error::Overflow("custom MonoBehaviour TypeTree count"))?;
                    continue;
                }

                let identity = match resolve_monobehaviour_script_identity(self, file, object) {
                    Ok(identity) => identity,
                    Err(error) => {
                        push_type_tree_failure(
                            &mut report,
                            entry.name.as_str(),
                            type_index,
                            None,
                            error.to_string(),
                        )?;
                        continue;
                    }
                };
                let version = file.unity_version.to_string_lossy();
                match generator.generate(version.as_ref(), &identity, &file.limits()) {
                    Ok(Some(tree)) if tree.nodes.len() == 1 => {
                        if let Err(error) =
                            crate::typetree_generator::validate_tree_limits(&tree, &file.limits())
                        {
                            push_type_tree_failure(
                                &mut report,
                                entry.name.as_str(),
                                type_index,
                                Some(identity),
                                error.to_string(),
                            )?;
                            continue;
                        }
                        pending.try_reserve(1).map_err(|_| Error::Allocation {
                            kind: "generated MonoBehaviour TypeTrees",
                            requested: pending.len().saturating_add(1),
                        })?;
                        pending.push(PendingGeneratedTypeTree {
                            file_ordinal,
                            source_file: try_clone_environment_string(
                                entry.name.as_str(),
                                "TypeTree generation source name",
                            )?,
                            type_index,
                            script: identity,
                            tree,
                        });
                    }
                    Ok(Some(tree)) => push_type_tree_failure(
                        &mut report,
                        entry.name.as_str(),
                        type_index,
                        Some(identity),
                        format!(
                            "generated MonoBehaviour TypeTree has {} roots, expected one",
                            tree.nodes.len()
                        ),
                    )?,
                    Ok(None) => push_type_tree_failure(
                        &mut report,
                        entry.name.as_str(),
                        type_index,
                        Some(identity),
                        "TypeTree generator returned no schema".to_owned(),
                    )?,
                    Err(error) => push_type_tree_failure(
                        &mut report,
                        entry.name.as_str(),
                        type_index,
                        Some(identity),
                        error.to_string(),
                    )?,
                }
            }
        }

        for job in pending {
            let file =
                serialized_file_mut_by_ordinal(&mut self.entries, job.file_ordinal, &mut 0usize)
                    .ok_or_else(|| {
                        Error::stream("serialized file disappeared during TypeTree generation")
                    })?;
            let serialized_type = file.types.get_mut(job.type_index).ok_or_else(|| {
                Error::stream("serialized type disappeared during TypeTree generation")
            })?;
            serialized_type.fallback_tree = Some(job.tree);
            report
                .generated
                .try_reserve(1)
                .map_err(|_| Error::Allocation {
                    kind: "generated MonoBehaviour TypeTree report",
                    requested: report.generated.len().saturating_add(1),
                })?;
            report.generated.push(GeneratedMonoBehaviourTypeTree {
                source_file: job.source_file,
                type_index: job.type_index,
                script: job.script,
            });
        }
        Ok(report)
    }

    fn load_split_base(&mut self, base: &Path, name: String) -> Result<()> {
        let maximum_parts = self.limits.max_archive_entries;
        if maximum_parts == 0 {
            return Err(Error::limit("split-file part count", 1, 0));
        }

        let first = split_part_path(base, 0);
        if !first.is_file() {
            return Err(Error::InvalidPath(first));
        }

        let mut data = Vec::new();
        for index in 0..maximum_parts {
            let part = split_part_path(base, index);
            if !part.is_file() {
                if index == 0 {
                    return Err(Error::InvalidPath(part));
                }
                break;
            }
            let remaining = self.limits.max_input_size.saturating_sub(data.len());
            let bytes = read_file_bounded(&part, remaining)?;
            reserve_vec(&mut data, bytes.len(), "split-file data")?;
            data.extend_from_slice(&bytes);
        }

        let next = split_part_path(base, maximum_parts);
        if next.is_file() {
            return Err(Error::limit(
                "split-file part count",
                maximum_parts.saturating_add(1),
                maximum_parts,
            ));
        }
        self.add_bytes(name, data)
    }
}

struct PendingGeneratedTypeTree {
    file_ordinal: usize,
    source_file: String,
    type_index: usize,
    script: MonoScriptIdentity,
    tree: TypeTree,
}

fn dependency_search_directory(path: &Path) -> PathBuf {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn logical_relative_path(root: &str, path: &str) -> Result<String> {
    if path.is_empty() {
        return Err(Error::InvalidPath(PathBuf::from(path)));
    }
    if root.is_empty() {
        return Ok(path.to_owned());
    }
    let relative = path
        .strip_prefix(root)
        .and_then(|suffix| suffix.strip_prefix('/'))
        .filter(|suffix| !suffix.is_empty())
        .ok_or_else(|| Error::InvalidPath(PathBuf::from(path)))?;
    Ok(relative.to_owned())
}

fn logical_split_base_and_index(path: &str) -> Option<(String, usize)> {
    let basename_start = path.rfind('/').map_or(0, |index| index.saturating_add(1));
    let basename = path.get(basename_start..)?;
    let base_name = strip_split_suffix(basename)?;
    if base_name.len() == basename.len() {
        return None;
    }
    let digits = basename.get(base_name.len().checked_add(6)?..)?;
    let index = digits.parse().ok()?;
    let mut base = String::new();
    base.try_reserve_exact(basename_start.checked_add(base_name.len())?)
        .ok()?;
    base.push_str(path.get(..basename_start)?);
    base.push_str(base_name);
    Some((base, index))
}

fn logical_split_part_path(base: &str, index: usize, limits: Limits) -> Result<String> {
    let suffix = format!(".split{index}");
    let length = base
        .len()
        .checked_add(suffix.len())
        .ok_or(Error::Overflow("asset source split-file path"))?;
    if length > limits.max_string_size {
        return Err(Error::limit(
            "asset source split-file path",
            length,
            limits.max_string_size,
        ));
    }
    let mut path = String::new();
    path.try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind: "asset source split-file path",
            requested: length,
        })?;
    path.push_str(base);
    path.push_str(&suffix);
    Ok(path)
}

fn read_asset_source_bounded(
    filesystem: &dyn AssetFileSystem,
    path: &str,
    maximum: usize,
) -> Result<Option<Vec<u8>>> {
    let data = filesystem.read(path, maximum)?;
    if let Some(data) = &data
        && data.len() > maximum
    {
        return Err(Error::limit("asset source file size", data.len(), maximum));
    }
    Ok(data)
}

fn read_logical_split(
    filesystem: &dyn AssetFileSystem,
    base: &str,
    limits: Limits,
) -> Result<Option<Vec<u8>>> {
    let maximum_parts = limits.max_archive_entries;
    if maximum_parts == 0 {
        return Err(Error::limit("asset source split-file part count", 1, 0));
    }
    let mut data = Vec::new();
    for index in 0..maximum_parts {
        let path = logical_split_part_path(base, index, limits)?;
        let remaining = limits.max_input_size.saturating_sub(data.len());
        let Some(bytes) = read_asset_source_bounded(filesystem, &path, remaining)? else {
            return if index == 0 { Ok(None) } else { Ok(Some(data)) };
        };
        reserve_vec(&mut data, bytes.len(), "asset source split-file data")?;
        data.extend_from_slice(&bytes);
    }

    let next = logical_split_part_path(base, maximum_parts, limits)?;
    match read_asset_source_bounded(filesystem, &next, 0) {
        Ok(None) => Ok(Some(data)),
        Ok(Some(_)) | Err(Error::LimitExceeded { .. }) => Err(Error::limit(
            "asset source split-file part count",
            maximum_parts.saturating_add(1),
            maximum_parts,
        )),
        Err(error) => Err(error),
    }
}

fn read_logical_primary(
    filesystem: &dyn AssetFileSystem,
    requested_path: &str,
    limits: Limits,
) -> Result<(String, Vec<u8>)> {
    if requested_path.is_empty() {
        return Err(Error::InvalidPath(PathBuf::new()));
    }
    if let Some((base, _)) = logical_split_base_and_index(requested_path) {
        let data = read_logical_split(filesystem, &base, limits)?
            .ok_or_else(|| Error::InvalidPath(PathBuf::from(requested_path)))?;
        return Ok((base, data));
    }
    if let Some(data) =
        read_asset_source_bounded(filesystem, requested_path, limits.max_input_size)?
    {
        return Ok((requested_path.to_owned(), data));
    }
    let data = read_logical_split(filesystem, requested_path, limits)?
        .ok_or_else(|| Error::InvalidPath(PathBuf::from(requested_path)))?;
    Ok((requested_path.to_owned(), data))
}

fn collect_streamed_resource_paths(
    value: &Value,
    output: &mut HashSet<UnityString>,
    limits: Limits,
) -> Result<()> {
    for field_name in ["m_StreamData", "m_Resource"] {
        let Some(stream) = value.get(field_name) else {
            continue;
        };
        let path = ["path", "m_Source", "source"]
            .iter()
            .find_map(|name| stream.get(name).and_then(Value::as_unity_string));
        let Some(path) = path.filter(|path| !path.is_empty()) else {
            continue;
        };
        if path.len() > limits.max_string_size {
            return Err(Error::limit(
                "streamed resource path",
                path.len(),
                limits.max_string_size,
            ));
        }
        if output.len() >= limits.max_collection_len {
            return Err(Error::limit(
                "streamed resource path count",
                output.len().saturating_add(1),
                limits.max_collection_len,
            ));
        }
        output.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "streamed resource paths",
            requested: output.len().saturating_add(1),
        })?;
        output.insert(path.clone());
    }
    Ok(())
}

fn streamed_resource_candidates(path: &[u8], limits: Limits) -> Result<Vec<UnityString>> {
    let normalized = path
        .strip_prefix(b"archive:/")
        .or_else(|| path.strip_prefix(b"archive:\\"))
        .unwrap_or(path);
    let base = normalized
        .rsplit(|byte| matches!(byte, b'/' | b'\\'))
        .next()
        .unwrap_or(normalized);
    let stem = base
        .iter()
        .rposition(|byte| *byte == b'.')
        .and_then(|index| base.get(..index))
        .unwrap_or(base);
    let suffixes = [b".resource".as_slice(), b".assets.resS", b".resS"];
    let mut output = Vec::new();
    output
        .try_reserve_exact(suffixes.len().saturating_add(2))
        .map_err(|_| Error::Allocation {
            kind: "streamed resource filename candidates",
            requested: suffixes.len().saturating_add(2),
        })?;
    output.push(UnityString::from_bytes(path));
    if base != path {
        output.push(UnityString::from_bytes(base));
    }
    for suffix in suffixes {
        let length = stem
            .len()
            .checked_add(suffix.len())
            .ok_or(Error::Overflow("streamed resource filename"))?;
        if length > limits.max_string_size {
            return Err(Error::limit(
                "streamed resource filename",
                length,
                limits.max_string_size,
            ));
        }
        let mut candidate = Vec::new();
        candidate
            .try_reserve_exact(length)
            .map_err(|_| Error::Allocation {
                kind: "streamed resource filename",
                requested: length,
            })?;
        candidate.extend_from_slice(stem);
        candidate.extend_from_slice(suffix);
        output.push(UnityString::new(candidate));
    }
    Ok(output)
}

fn resolve_monobehaviour_script_identity(
    environment: &Environment,
    file: &SerializedFile,
    object: &ObjectInfo,
) -> Result<MonoScriptIdentity> {
    let tree = file
        .type_tree(object)
        .ok_or_else(|| Error::parse("MonoBehaviour object has no base TypeTree"))?;
    let value = deserialize_with_options(
        object.raw_data()?,
        file.byte_order,
        tree,
        CodecOptions {
            limits: file.limits(),
            require_exact_consumption: false,
            referenced_types: Some(file),
        },
    )?;
    let pointer_value = value
        .get("m_Script")
        .ok_or_else(|| Error::parse("MonoBehaviour base schema has no m_Script"))?;
    let pointer = PPtr::from_value(pointer_value)?;
    let resolved = pointer.resolve(file, environment)?;
    if resolved.info.class_id != crate::enums::ClassIDType::MONO_SCRIPT.value() {
        return Err(Error::parse(format!(
            "MonoBehaviour m_Script resolves to class {}, expected MonoScript",
            resolved.info.class_id
        )));
    }
    let script_value = resolved.file.read_object_info_value(resolved.info)?;
    Ok(MonoScriptIdentity {
        assembly_name: required_unity_string(&script_value, "m_AssemblyName")?,
        namespace: optional_unity_string(&script_value, "m_Namespace")?,
        class_name: required_unity_string(&script_value, "m_ClassName")?,
    })
}

fn required_unity_string(value: &Value, name: &str) -> Result<UnityString> {
    value
        .get(name)
        .and_then(Value::as_unity_string)
        .cloned()
        .ok_or_else(|| Error::parse(format!("MonoScript has no string {name}")))
}

fn optional_unity_string(value: &Value, name: &str) -> Result<UnityString> {
    match value.get(name) {
        Some(value) => value
            .as_unity_string()
            .cloned()
            .ok_or_else(|| Error::parse(format!("MonoScript {name} is not a string"))),
        None => Ok(UnityString::default()),
    }
}

fn is_base_monobehaviour_tree(tree: &TypeTree) -> bool {
    let Some(root) = tree.root() else {
        return true;
    };
    root.type_is("MonoBehaviour")
        && root.children.iter().all(|child| {
            matches!(
                child.name_bytes(),
                b"m_GameObject" | b"m_Enabled" | b"m_Script" | b"m_Name"
            )
        })
}

fn push_type_tree_failure(
    report: &mut TypeTreeGenerationReport,
    source_file: &str,
    type_index: usize,
    script: Option<MonoScriptIdentity>,
    message: String,
) -> Result<()> {
    report
        .failures
        .try_reserve(1)
        .map_err(|_| Error::Allocation {
            kind: "TypeTree generation failure report",
            requested: report.failures.len().saturating_add(1),
        })?;
    report.failures.push(TypeTreeGenerationFailure {
        source_file: source_file.to_owned(),
        type_index,
        script,
        message,
    });
    Ok(())
}

fn serialized_file_mut_by_ordinal<'a>(
    entries: &'a mut [EnvironmentEntry],
    target: usize,
    seen: &mut usize,
) -> Option<&'a mut SerializedFile> {
    for entry in entries {
        match &mut entry.file {
            EnvironmentFile::Serialized(file) => {
                if *seen == target {
                    return Some(file);
                }
                *seen = seen.saturating_add(1);
            }
            EnvironmentFile::Bundle { entries, .. }
            | EnvironmentFile::Web { entries, .. }
            | EnvironmentFile::Zip { entries } => {
                if let Some(file) = serialized_file_mut_by_ordinal(entries, target, seen) {
                    return Some(file);
                }
            }
            EnvironmentFile::Resource(_) => {}
        }
    }
    None
}

#[derive(Debug)]
struct DependencySource {
    name: String,
    externals: Vec<FileIdentifier>,
    depth: usize,
}

#[derive(Debug)]
struct LogicalDependencyFileIndex {
    candidates: Vec<LogicalDependencyCandidate>,
}

#[derive(Debug)]
struct LogicalDependencyCandidate {
    identity: String,
    relative_path: PathBuf,
    entry_name: String,
    relative_key: String,
    basename_key: String,
    kind: LogicalDependencyCandidateKind,
}

#[derive(Debug)]
enum LogicalDependencyCandidateKind {
    Regular {
        path: String,
    },
    Split {
        parts: Vec<LogicalDependencySplitPart>,
    },
}

#[derive(Debug)]
struct LogicalDependencySplitPart {
    index: usize,
    path: String,
}

impl LogicalDependencyFileIndex {
    fn build(filesystem: &dyn AssetFileSystem, root: &str, limits: Limits) -> Result<Self> {
        let listed = filesystem.list(root, limits)?;
        if listed.len() > limits.max_archive_entries {
            return Err(Error::limit(
                "asset source catalog entry count",
                listed.len(),
                limits.max_archive_entries,
            ));
        }

        let mut seen = HashSet::new();
        seen.try_reserve(listed.len())
            .map_err(|_| Error::Allocation {
                kind: "asset source catalog paths",
                requested: listed.len(),
            })?;
        let mut regular = Vec::new();
        let mut split_groups = HashMap::<String, Vec<LogicalDependencySplitPart>>::new();
        for listed_path in listed {
            let path = normalize_logical_path(&listed_path)?;
            if path.is_empty() || path.len() > limits.max_string_size {
                return Err(if path.is_empty() {
                    Error::parse("asset source catalog contains an empty path")
                } else {
                    Error::limit(
                        "asset source catalog path",
                        path.len(),
                        limits.max_string_size,
                    )
                });
            }
            let relative = logical_relative_path(root, &path)?;
            let path_depth = relative.split('/').count();
            let maximum_depth = limits
                .max_type_tree_depth
                .min(MAX_CONTAINER_DEPTH)
                .saturating_add(1);
            if path_depth > maximum_depth {
                return Err(Error::limit(
                    "asset source catalog path depth",
                    path_depth,
                    maximum_depth,
                ));
            }
            if !seen.insert(path.clone()) {
                continue;
            }
            if let Some((base, index)) = logical_split_base_and_index(&path) {
                if !split_groups.contains_key(&base) {
                    split_groups.try_reserve(1).map_err(|_| Error::Allocation {
                        kind: "asset source split groups",
                        requested: split_groups.len().saturating_add(1),
                    })?;
                    split_groups.insert(base.clone(), Vec::new());
                }
                let parts = split_groups
                    .get_mut(&base)
                    .ok_or_else(|| Error::parse("asset source split group disappeared"))?;
                reserve_vec(parts, 1, "asset source split parts")?;
                parts.push(LogicalDependencySplitPart { index, path });
            } else {
                reserve_vec(&mut regular, 1, "asset source files")?;
                regular.push(path);
            }
        }

        let candidate_count = regular
            .len()
            .checked_add(split_groups.len())
            .ok_or(Error::Overflow("asset source candidate count"))?;
        let mut candidates = Vec::new();
        reserve_vec(&mut candidates, candidate_count, "asset source candidates")?;
        for path in regular {
            let relative = logical_relative_path(root, &path)?;
            candidates.push(LogicalDependencyCandidate::new(
                path.clone(),
                relative,
                LogicalDependencyCandidateKind::Regular { path },
            )?);
        }
        for (base, mut parts) in split_groups {
            parts.sort_unstable_by_key(|part| part.index);
            let relative = logical_relative_path(root, &base)?;
            candidates.push(LogicalDependencyCandidate::new(
                base.clone(),
                relative,
                LogicalDependencyCandidateKind::Split { parts },
            )?);
        }
        candidates.sort_unstable_by(|left, right| {
            left.relative_key
                .cmp(&right.relative_key)
                .then_with(|| left.kind.is_split().cmp(&right.kind.is_split()))
        });
        Ok(Self { candidates })
    }

    fn find(&self, requested: &[u8]) -> Option<&LogicalDependencyCandidate> {
        let (relative, basename, explicit_split) = dependency_match_keys(requested);
        relative
            .as_ref()
            .and_then(|key| {
                find_logical_dependency_candidate(
                    &self.candidates,
                    |candidate| candidate.relative_key == *key,
                    explicit_split,
                )
            })
            .or_else(|| {
                basename.as_ref().and_then(|key| {
                    find_logical_dependency_candidate(
                        &self.candidates,
                        |candidate| candidate.basename_key == *key,
                        explicit_split,
                    )
                })
            })
    }
}

impl LogicalDependencyCandidate {
    fn new(
        identity: String,
        entry_name: String,
        kind: LogicalDependencyCandidateKind,
    ) -> Result<Self> {
        if entry_name.is_empty() {
            return Err(Error::InvalidPath(PathBuf::from(identity)));
        }
        let relative_key = normalize_dependency_relative(&entry_name)
            .ok_or_else(|| Error::InvalidPath(PathBuf::from(&identity)))?;
        let basename_key = relative_key
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| Error::InvalidPath(PathBuf::from(&identity)))?
            .to_owned();
        Ok(Self {
            identity,
            relative_path: PathBuf::from(&entry_name),
            entry_name,
            relative_key,
            basename_key,
            kind,
        })
    }

    fn read(&self, filesystem: &dyn AssetFileSystem, limits: Limits) -> Result<Vec<u8>> {
        match &self.kind {
            LogicalDependencyCandidateKind::Regular { path } => {
                read_asset_source_bounded(filesystem, path, limits.max_input_size)?
                    .ok_or_else(|| Error::InvalidPath(PathBuf::from(path)))
            }
            LogicalDependencyCandidateKind::Split { parts } => {
                if parts.is_empty() {
                    return Err(Error::parse("asset source split dependency has no parts"));
                }
                if parts.len() > limits.max_archive_entries {
                    return Err(Error::limit(
                        "asset source split-file part count",
                        parts.len(),
                        limits.max_archive_entries,
                    ));
                }
                let mut data = Vec::new();
                let mut expected_index = 0usize;
                for part in parts {
                    if part.index != expected_index {
                        return Err(Error::parse(format!(
                            "split dependency is missing .split{expected_index}"
                        )));
                    }
                    let remaining = limits.max_input_size.saturating_sub(data.len());
                    let bytes = read_asset_source_bounded(filesystem, &part.path, remaining)?
                        .ok_or_else(|| Error::InvalidPath(PathBuf::from(&part.path)))?;
                    reserve_vec(&mut data, bytes.len(), "asset source split-file data")?;
                    data.extend_from_slice(&bytes);
                    expected_index = expected_index
                        .checked_add(1)
                        .ok_or(Error::Overflow("asset source split-file index"))?;
                }
                Ok(data)
            }
        }
    }
}

impl LogicalDependencyCandidateKind {
    const fn is_split(&self) -> bool {
        matches!(self, Self::Split { .. })
    }
}

fn find_logical_dependency_candidate<F>(
    candidates: &[LogicalDependencyCandidate],
    matches_key: F,
    explicit_split: bool,
) -> Option<&LogicalDependencyCandidate>
where
    F: Fn(&LogicalDependencyCandidate) -> bool,
{
    if explicit_split {
        candidates
            .iter()
            .find(|candidate| matches_key(candidate) && candidate.kind.is_split())
            .or_else(|| candidates.iter().find(|candidate| matches_key(candidate)))
    } else {
        candidates.iter().find(|candidate| matches_key(candidate))
    }
}

#[derive(Debug)]
struct DependencyFileIndex {
    root: PathBuf,
    candidates: Vec<DependencyCandidate>,
    internal_aliases: Option<HashMap<String, DependencyInternalAlias>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DependencyInternalAlias {
    Unique(usize),
    Ambiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DependencyCandidateMatch {
    Missing,
    Candidate(usize),
    AmbiguousInternalAlias,
}

#[derive(Debug)]
struct DependencyCandidate {
    relative_path: PathBuf,
    entry_name: String,
    relative_key: String,
    basename_key: String,
    kind: DependencyCandidateKind,
}

#[derive(Debug)]
enum DependencyCandidateKind {
    Regular { path: PathBuf, canonical: PathBuf },
    Split { parts: Vec<DependencySplitPart> },
}

#[derive(Debug)]
struct DependencySplitPart {
    index: usize,
    path: PathBuf,
    canonical: PathBuf,
}

impl DependencyFileIndex {
    fn build(directory: &Path, limits: Limits) -> Result<Self> {
        let metadata = fs::symlink_metadata(directory)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(Error::InvalidPath(directory.to_path_buf()));
        }
        let root = fs::canonicalize(directory)?;
        let mut regular = Vec::new();
        let mut split_groups = HashMap::<PathBuf, Vec<DependencySplitPart>>::new();
        let walk_depth = limits
            .max_type_tree_depth
            .min(MAX_CONTAINER_DEPTH)
            .saturating_add(1);
        let mut file_count = 0usize;

        for result in WalkDir::new(directory)
            .follow_links(false)
            .max_depth(walk_depth)
            .into_iter()
            .filter_entry(|entry| {
                entry.depth() == 0
                    || (entry.file_name() != ".git" && !entry.file_type().is_symlink())
            })
        {
            let entry = match result {
                Ok(entry) => entry,
                Err(error)
                    if error.io_error().is_some_and(|error| {
                        error.kind() == std::io::ErrorKind::PermissionDenied
                    }) =>
                {
                    continue;
                }
                Err(error) => return Err(Error::stream(error.to_string())),
            };
            if !entry.file_type().is_file() {
                continue;
            }
            file_count = file_count
                .checked_add(1)
                .ok_or(Error::Overflow("dependency directory file count"))?;
            if file_count > limits.max_archive_entries {
                return Err(Error::limit(
                    "dependency directory file count",
                    file_count,
                    limits.max_archive_entries,
                ));
            }
            let path = entry.into_path();
            let canonical = fs::canonicalize(&path)?;
            if !canonical.starts_with(&root) {
                return Err(Error::InvalidPath(path));
            }
            if let Some((base, index)) = split_base_and_index(&path) {
                if !split_groups.contains_key(&base) {
                    split_groups.try_reserve(1).map_err(|_| Error::Allocation {
                        kind: "dependency split groups",
                        requested: split_groups.len().saturating_add(1),
                    })?;
                    split_groups.insert(base.clone(), Vec::new());
                }
                let parts = split_groups
                    .get_mut(&base)
                    .ok_or_else(|| Error::parse("dependency split group disappeared"))?;
                reserve_vec(parts, 1, "dependency split parts")?;
                parts.push(DependencySplitPart {
                    index,
                    path,
                    canonical,
                });
            } else {
                reserve_vec(&mut regular, 1, "dependency files")?;
                regular.push((path, canonical));
            }
        }

        let candidate_count = regular
            .len()
            .checked_add(split_groups.len())
            .ok_or(Error::Overflow("dependency candidate count"))?;
        let mut candidates = Vec::new();
        reserve_vec(&mut candidates, candidate_count, "dependency candidates")?;
        for (path, canonical) in regular {
            let relative_path = dependency_relative_path(directory, &path)?;
            candidates.push(DependencyCandidate::new(
                relative_path,
                DependencyCandidateKind::Regular { path, canonical },
            )?);
        }
        for (base, mut parts) in split_groups {
            parts.sort_unstable_by_key(|part| part.index);
            let relative_path = dependency_relative_path(directory, &base)?;
            candidates.push(DependencyCandidate::new(
                relative_path,
                DependencyCandidateKind::Split { parts },
            )?);
        }
        candidates.sort_unstable_by(|left, right| {
            left.relative_key
                .cmp(&right.relative_key)
                .then_with(|| left.kind.is_split().cmp(&right.kind.is_split()))
        });
        Ok(Self {
            root,
            candidates,
            internal_aliases: None,
        })
    }

    fn find(&self, requested: &[u8]) -> Option<&DependencyCandidate> {
        self.find_index(requested)
            .and_then(|index| self.candidates.get(index))
    }

    fn find_index(&self, requested: &[u8]) -> Option<usize> {
        let (relative, basename, explicit_split) = dependency_match_keys(requested);
        relative
            .as_ref()
            .and_then(|key| {
                find_dependency_candidate(
                    &self.candidates,
                    |candidate| candidate.relative_key == *key,
                    explicit_split,
                )
            })
            .or_else(|| {
                basename.as_ref().and_then(|key| {
                    find_dependency_candidate(
                        &self.candidates,
                        |candidate| candidate.basename_key == *key,
                        explicit_split,
                    )
                })
            })
            .and_then(|candidate| {
                self.candidates
                    .iter()
                    .position(|indexed| std::ptr::eq(indexed, candidate))
            })
    }

    fn find_dependency(
        &mut self,
        requested: &[u8],
        limits: Limits,
        key: Option<&AssetBundleKey>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<DependencyCandidateMatch> {
        if let Some(index) = self.find_index(requested) {
            return Ok(DependencyCandidateMatch::Candidate(index));
        }
        let (_, basename, _) = dependency_match_keys(requested);
        let Some(basename) = basename else {
            return Ok(DependencyCandidateMatch::Missing);
        };
        self.ensure_internal_aliases(limits, key, codecs)?;
        Ok(
            match self
                .internal_aliases
                .as_ref()
                .and_then(|aliases| aliases.get(&basename))
            {
                Some(DependencyInternalAlias::Unique(index)) => {
                    DependencyCandidateMatch::Candidate(*index)
                }
                Some(DependencyInternalAlias::Ambiguous) => {
                    DependencyCandidateMatch::AmbiguousInternalAlias
                }
                None => DependencyCandidateMatch::Missing,
            },
        )
    }

    fn ensure_internal_aliases(
        &mut self,
        limits: Limits,
        key: Option<&AssetBundleKey>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<()> {
        if self.internal_aliases.is_some() {
            return Ok(());
        }
        let mut aliases = HashMap::new();
        aliases
            .try_reserve(self.candidates.len())
            .map_err(|_| Error::Allocation {
                kind: "dependency internal bundle aliases",
                requested: self.candidates.len(),
            })?;
        let mut alias_count = 0usize;
        for (candidate_index, candidate) in self.candidates.iter().enumerate() {
            // A malformed, encrypted-without-a-key, or otherwise unsupported
            // unrelated sibling must not suppress a valid dependency in a
            // different bundle. The selected candidate is still parsed and
            // verified by the normal transactional loader below.
            let Ok(names) = candidate.probe_entry_names(&self.root, limits, key, codecs) else {
                continue;
            };
            for name in names {
                alias_count = alias_count
                    .checked_add(1)
                    .ok_or(Error::Overflow("dependency internal bundle alias count"))?;
                if alias_count > limits.max_collection_len {
                    return Err(Error::limit(
                        "dependency internal bundle alias count",
                        alias_count,
                        limits.max_collection_len,
                    ));
                }
                let Some(relative) = normalize_dependency_relative(&name) else {
                    continue;
                };
                let Some(basename) = relative
                    .rsplit('/')
                    .next()
                    .filter(|basename| !basename.is_empty())
                else {
                    continue;
                };
                match aliases.get_mut(basename) {
                    None => {
                        aliases.try_reserve(1).map_err(|_| Error::Allocation {
                            kind: "dependency internal bundle aliases",
                            requested: aliases.len().saturating_add(1),
                        })?;
                        aliases.insert(
                            basename.to_owned(),
                            DependencyInternalAlias::Unique(candidate_index),
                        );
                    }
                    Some(DependencyInternalAlias::Unique(existing))
                        if *existing != candidate_index =>
                    {
                        *aliases
                            .get_mut(basename)
                            .ok_or_else(|| Error::parse("dependency alias disappeared"))? =
                            DependencyInternalAlias::Ambiguous;
                    }
                    Some(
                        DependencyInternalAlias::Unique(_) | DependencyInternalAlias::Ambiguous,
                    ) => {}
                }
            }
        }
        self.internal_aliases = Some(aliases);
        Ok(())
    }
}

impl DependencyCandidate {
    fn new(relative_path: PathBuf, kind: DependencyCandidateKind) -> Result<Self> {
        let entry_name = relative_path.to_string_lossy().replace('\\', "/");
        if entry_name.is_empty() {
            return Err(Error::InvalidPath(relative_path));
        }
        let relative_key = normalize_dependency_relative(&entry_name)
            .ok_or_else(|| Error::InvalidPath(relative_path.clone()))?;
        let basename_key = relative_key
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| Error::InvalidPath(relative_path.clone()))?
            .to_owned();
        Ok(Self {
            relative_path,
            entry_name,
            relative_key,
            basename_key,
            kind,
        })
    }

    fn identity(&self) -> Option<&Path> {
        match &self.kind {
            DependencyCandidateKind::Regular { canonical, .. } => Some(canonical),
            DependencyCandidateKind::Split { parts } => {
                parts.first().map(|part| part.canonical.as_path())
            }
        }
    }

    fn read(&self, root: &Path, limits: Limits) -> Result<Vec<u8>> {
        match &self.kind {
            DependencyCandidateKind::Regular { path, canonical } => {
                validate_dependency_file(root, path, canonical)?;
                read_file_bounded(path, limits.max_input_size)
            }
            DependencyCandidateKind::Split { parts } => {
                if parts.is_empty() {
                    return Err(Error::parse("split dependency has no parts"));
                }
                if parts.len() > limits.max_archive_entries {
                    return Err(Error::limit(
                        "dependency split-file part count",
                        parts.len(),
                        limits.max_archive_entries,
                    ));
                }
                let mut data = Vec::new();
                let mut expected_index = 0usize;
                for part in parts {
                    if part.index != expected_index {
                        return Err(Error::parse(format!(
                            "split dependency is missing .split{expected_index}"
                        )));
                    }
                    validate_dependency_file(root, &part.path, &part.canonical)?;
                    let remaining = limits.max_input_size.saturating_sub(data.len());
                    let bytes = read_file_bounded(&part.path, remaining)?;
                    reserve_vec(&mut data, bytes.len(), "dependency split-file data")?;
                    data.extend_from_slice(&bytes);
                    expected_index = expected_index
                        .checked_add(1)
                        .ok_or(Error::Overflow("dependency split-file index"))?;
                }
                Ok(data)
            }
        }
    }

    fn probe_entry_names(
        &self,
        root: &Path,
        limits: Limits,
        key: Option<&AssetBundleKey>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<Vec<String>> {
        match &self.kind {
            DependencyCandidateKind::Regular { path, canonical } => {
                validate_dependency_file(root, path, canonical)?;
                let mut file = File::open(path)?;
                probe_file_system_entry_names(&mut file, limits, key, codecs)
            }
            DependencyCandidateKind::Split { parts } => {
                let mut reader = DependencySplitReader::new(root, parts, limits)?;
                probe_file_system_entry_names(&mut reader, limits, key, codecs)
            }
        }
    }
}

struct DependencySplitReader {
    parts: Vec<DependencyReaderPart>,
    position: u64,
    length: u64,
    current: Option<(usize, File)>,
}

struct DependencyReaderPart {
    path: PathBuf,
    start: u64,
    end: u64,
}

impl DependencySplitReader {
    fn new(root: &Path, parts: &[DependencySplitPart], limits: Limits) -> Result<Self> {
        if parts.is_empty() {
            return Err(Error::parse("split dependency has no parts"));
        }
        if parts.len() > limits.max_archive_entries {
            return Err(Error::limit(
                "dependency split-file part count",
                parts.len(),
                limits.max_archive_entries,
            ));
        }
        let mut output = Vec::new();
        reserve_vec(&mut output, parts.len(), "dependency split reader parts")?;
        let mut length = 0u64;
        for (expected_index, part) in parts.iter().enumerate() {
            if part.index != expected_index {
                return Err(Error::parse(format!(
                    "split dependency is missing .split{expected_index}"
                )));
            }
            validate_dependency_file(root, &part.path, &part.canonical)?;
            let part_length = fs::metadata(&part.path)?.len();
            let end = length
                .checked_add(part_length)
                .ok_or(Error::Overflow("dependency split reader size"))?;
            let total = usize::try_from(end)
                .map_err(|_| Error::Overflow("dependency split reader size"))?;
            if total > limits.max_input_size {
                return Err(Error::limit(
                    "dependency split-file size",
                    total,
                    limits.max_input_size,
                ));
            }
            output.push(DependencyReaderPart {
                path: part.path.clone(),
                start: length,
                end,
            });
            length = end;
        }
        Ok(Self {
            parts: output,
            position: 0,
            length,
            current: None,
        })
    }

    fn part_index(&self) -> Option<usize> {
        (self.position < self.length)
            .then(|| self.parts.partition_point(|part| part.end <= self.position))
    }
}

impl Read for DependencySplitReader {
    fn read(&mut self, mut buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut total = 0usize;
        while !buffer.is_empty() {
            let Some(index) = self.part_index() else {
                break;
            };
            let part = self.parts.get(index).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "split dependency position is outside its parts",
                )
            })?;
            if self.current.as_ref().map(|(current, _)| *current) != Some(index) {
                self.current = Some((index, File::open(&part.path)?));
            }
            let local = self.position.checked_sub(part.start).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "split dependency position precedes its part",
                )
            })?;
            let available = usize::try_from(part.end - self.position).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "split dependency part length exceeds usize",
                )
            })?;
            let requested = buffer.len().min(available);
            let (_, file) = self
                .current
                .as_mut()
                .ok_or_else(|| std::io::Error::other("split dependency file was not opened"))?;
            file.seek(SeekFrom::Start(local))?;
            let read = file.read(&mut buffer[..requested])?;
            if read == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "split dependency part ended before its recorded size",
                ));
            }
            self.position = self.position.checked_add(read as u64).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "split dependency position overflow",
                )
            })?;
            total = total.checked_add(read).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "split dependency read size overflow",
                )
            })?;
            buffer = &mut buffer[read..];
        }
        Ok(total)
    }
}

impl Seek for DependencySplitReader {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        let target = match position {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::End(offset) => i128::from(self.length) + i128::from(offset),
            SeekFrom::Current(offset) => i128::from(self.position) + i128::from(offset),
        };
        if !(0..=i128::from(u64::MAX)).contains(&target) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid split dependency seek",
            ));
        }
        self.position = target as u64;
        Ok(self.position)
    }
}

impl DependencyCandidateKind {
    const fn is_split(&self) -> bool {
        matches!(self, Self::Split { .. })
    }
}

fn collect_dependency_sources(
    entries: &[EnvironmentEntry],
    dependency_depth: usize,
    limits: Limits,
) -> Result<Vec<DependencySource>> {
    let mut output = Vec::new();
    let mut stack = Vec::new();
    reserve_vec(&mut stack, entries.len(), "dependency source traversal")?;
    for entry in entries.iter().rev() {
        stack.push((entry, 0usize));
    }
    let mut visited = 0usize;
    let tree_depth_limit = limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH);
    while let Some((entry, tree_depth)) = stack.pop() {
        visited = visited
            .checked_add(1)
            .ok_or(Error::Overflow("dependency source count"))?;
        if visited > limits.max_collection_len {
            return Err(Error::limit(
                "dependency source count",
                visited,
                limits.max_collection_len,
            ));
        }
        if tree_depth >= tree_depth_limit {
            return Err(Error::limit(
                "dependency source nesting depth",
                tree_depth.saturating_add(1),
                tree_depth_limit,
            ));
        }
        if let Some(serialized) = entry.file.as_serialized() {
            let mut externals = Vec::new();
            reserve_vec(
                &mut externals,
                serialized.externals.len(),
                "dependency references",
            )?;
            externals.extend(serialized.externals.iter().cloned());
            reserve_vec(&mut output, 1, "dependency sources")?;
            output.push(DependencySource {
                name: entry.name.clone(),
                externals,
                depth: dependency_depth,
            });
        }
        let child_depth = tree_depth
            .checked_add(1)
            .ok_or(Error::Overflow("dependency source nesting depth"))?;
        let children = entry.children();
        reserve_vec(&mut stack, children.len(), "dependency source traversal")?;
        for child in children.iter().rev() {
            stack.push((child, child_depth));
        }
    }
    Ok(output)
}

fn dependency_relative_path(root: &Path, path: &Path) -> Result<PathBuf> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Error::InvalidPath(path.to_path_buf()))?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(Error::InvalidPath(path.to_path_buf()));
    }
    Ok(relative.to_path_buf())
}

fn validate_dependency_file(root: &Path, path: &Path, expected: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(Error::InvalidPath(path.to_path_buf()));
    }
    let canonical = fs::canonicalize(path)?;
    if canonical != expected || !canonical.starts_with(root) {
        return Err(Error::InvalidPath(path.to_path_buf()));
    }
    Ok(())
}

fn find_dependency_candidate<F>(
    candidates: &[DependencyCandidate],
    matches_key: F,
    explicit_split: bool,
) -> Option<&DependencyCandidate>
where
    F: Fn(&DependencyCandidate) -> bool,
{
    if explicit_split {
        candidates
            .iter()
            .find(|candidate| matches_key(candidate) && candidate.kind.is_split())
            .or_else(|| candidates.iter().find(|candidate| matches_key(candidate)))
    } else {
        candidates.iter().find(|candidate| matches_key(candidate))
    }
}

fn dependency_match_keys(requested: &[u8]) -> (Option<String>, Option<String>, bool) {
    let requested = String::from_utf8_lossy(requested).replace('\\', "/");
    let raw_basename = requested
        .rsplit('/')
        .find(|component| !component.is_empty());
    let explicit_split = raw_basename.is_some_and(has_split_suffix);
    let basename = raw_basename
        .and_then(strip_split_suffix)
        .filter(|component| !component.is_empty())
        .map(str::to_lowercase);
    (
        normalize_dependency_relative(&requested),
        basename,
        explicit_split,
    )
}

fn normalize_dependency_relative(requested: &str) -> Option<String> {
    let requested = requested.replace('\\', "/");
    let lower = requested.to_lowercase();
    let requested = lower
        .strip_prefix("archive:/")
        .or_else(|| lower.strip_prefix("assets/"))
        .unwrap_or(&lower);
    if requested.starts_with('/') {
        return None;
    }
    let mut normalized = String::new();
    for component in requested.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." || component.contains(':') {
            return None;
        }
        if !normalized.is_empty() {
            normalized.push('/');
        }
        normalized.push_str(component);
    }
    if normalized.is_empty() {
        return None;
    }
    if let Some((prefix, name)) = normalized.rsplit_once('/') {
        let name = strip_split_suffix(name)?;
        Some(format!("{prefix}/{name}"))
    } else {
        strip_split_suffix(&normalized).map(str::to_owned)
    }
}

fn dependency_basename(requested: &[u8]) -> Option<String> {
    let requested = String::from_utf8_lossy(requested).replace('\\', "/");
    requested
        .rsplit('/')
        .find(|component| !component.is_empty())
        .and_then(strip_split_suffix)
        .filter(|component| !component.is_empty())
        .map(str::to_owned)
}

fn strip_split_suffix(name: &str) -> Option<&str> {
    let marker = name.rfind(".split");
    let Some(marker) = marker else {
        return Some(name);
    };
    let digits = name.get(marker + 6..)?;
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return Some(name);
    }
    name.get(..marker).filter(|base| !base.is_empty())
}

fn has_split_suffix(name: &str) -> bool {
    strip_split_suffix(name).is_some_and(|base| base.len() < name.len())
}

fn push_loaded(
    report: &mut DependencyLoadReport,
    requested_by: &str,
    external: &FileIdentifier,
    relative_path: &Path,
) -> Result<()> {
    reserve_vec(&mut report.loaded, 1, "loaded dependency report")?;
    report.loaded.push(LoadedDependency {
        requested_by: requested_by.to_owned(),
        requested_path: external.path.clone(),
        relative_path: relative_path.to_path_buf(),
    });
    Ok(())
}

fn push_unresolved(
    report: &mut DependencyLoadReport,
    requested_by: &str,
    external: &FileIdentifier,
    reason: &str,
) -> Result<()> {
    reserve_vec(&mut report.unresolved, 1, "unresolved dependency report")?;
    report.unresolved.push(UnresolvedDependency {
        requested_by: requested_by.to_owned(),
        requested_path: external.path.clone(),
        reason: reason.to_owned(),
    });
    Ok(())
}

fn dependency_error_is_hard(error: &Error) -> bool {
    matches!(
        error,
        Error::LimitExceeded { .. } | Error::Overflow(_) | Error::Allocation { .. }
    )
}

fn set_entry_compression_codecs(entry: &mut EnvironmentEntry, codecs: &CompressionCodecRegistry) {
    match &mut entry.file {
        EnvironmentFile::Bundle { bundle, entries } => {
            bundle.set_compression_codecs(codecs.clone());
            for child in entries {
                set_entry_compression_codecs(child, codecs);
            }
        }
        EnvironmentFile::Web { entries, .. } | EnvironmentFile::Zip { entries } => {
            for child in entries {
                set_entry_compression_codecs(child, codecs);
            }
        }
        EnvironmentFile::Serialized(_) | EnvironmentFile::Resource(_) => {}
    }
}

fn save_environment_file(file: &EnvironmentFile, limits: Limits, depth: usize) -> Result<Vec<u8>> {
    let depth_limit = limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH);
    if depth >= depth_limit {
        return Err(Error::limit(
            "environment output nesting depth",
            depth.saturating_add(1),
            depth_limit,
        ));
    }

    let output = match file {
        EnvironmentFile::Serialized(serialized) => serialized.save()?,
        EnvironmentFile::Resource(resource) => {
            clone_bytes(resource.data(), "environment resource output")?
        }
        EnvironmentFile::Bundle { bundle, entries } => {
            if entries.len() > limits.max_archive_entries {
                return Err(Error::limit(
                    "bundle output entry count",
                    entries.len(),
                    limits.max_archive_entries,
                ));
            }
            let mut rebuilt = bundle.clone();
            let mut output_entries = Vec::new();
            reserve_vec(&mut output_entries, entries.len(), "bundle output entries")?;
            for (index, child) in entries.iter().enumerate() {
                let mut entry = rebuilt
                    .entries
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| BundleEntry::new(child.name.clone(), 0, Vec::new()));
                entry.name.clone_from(&child.name);
                let child_depth = depth.saturating_add(1);
                let reuses_source = if let EnvironmentFile::Resource(resource) = &child.file {
                    if child_depth >= depth_limit {
                        return Err(Error::limit(
                            "environment output nesting depth",
                            child_depth.saturating_add(1),
                            depth_limit,
                        ));
                    }
                    if resource.len() > limits.max_decompressed_size {
                        return Err(Error::limit(
                            "environment node output size",
                            resource.len(),
                            limits.max_decompressed_size,
                        ));
                    }
                    let (storage, range) = entry.shared_storage();
                    Arc::ptr_eq(&storage, &resource.data) && range == resource.range
                } else {
                    false
                };
                if !reuses_source {
                    let data = save_environment_file(&child.file, limits, child_depth)?;
                    entry.set_data(data);
                }
                output_entries.push(entry);
            }
            rebuilt.entries = output_entries;
            rebuilt.save_with_limits(limits)?
        }
        EnvironmentFile::Web { web, entries } => {
            if entries.len() > limits.max_archive_entries {
                return Err(Error::limit(
                    "WebFile output entry count",
                    entries.len(),
                    limits.max_archive_entries,
                ));
            }
            let mut rebuilt = web.clone();
            let mut output_entries = Vec::new();
            reserve_vec(&mut output_entries, entries.len(), "WebFile output entries")?;
            for (index, child) in entries.iter().enumerate() {
                let data = save_environment_file(&child.file, limits, depth.saturating_add(1))?;
                let mut entry = rebuilt
                    .entries
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| WebFileEntry::new(child.name.clone(), Vec::new()));
                entry.path.clone_from(&child.name);
                entry.set_data(data);
                output_entries.push(entry);
            }
            rebuilt.entries = output_entries;
            rebuilt.save()?
        }
        EnvironmentFile::Zip { entries } => save_zip_entries(entries, limits, depth)?,
    };

    if output.len() > limits.max_decompressed_size {
        return Err(Error::limit(
            "environment node output size",
            output.len(),
            limits.max_decompressed_size,
        ));
    }
    Ok(output)
}

fn save_zip_entries(entries: &[EnvironmentEntry], limits: Limits, depth: usize) -> Result<Vec<u8>> {
    if entries.len() > limits.max_archive_entries {
        return Err(Error::limit(
            "ZIP output entry count",
            entries.len(),
            limits.max_archive_entries,
        ));
    }
    let cursor = Cursor::new(Vec::new());
    let mut archive = ZipWriter::new(cursor);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for entry in entries {
        if entry.name.len() > limits.max_string_size {
            return Err(Error::limit(
                "ZIP output member name length",
                entry.name.len(),
                limits.max_string_size,
            ));
        }
        let safe_name = safe_archive_name(&entry.name)?;
        let data = save_environment_file(&entry.file, limits, depth.saturating_add(1))?;
        archive.start_file(safe_name, options)?;
        archive.write_all(&data)?;
    }
    Ok(archive.finish()?.into_inner())
}

fn pointer_resolves_to_object(
    pointer: PPtr,
    source_file: &SerializedFile,
    environment: &Environment,
    target_file: &SerializedFile,
    target_path_id: i64,
) -> bool {
    if pointer.is_null() || pointer.path_id != target_path_id {
        return false;
    }
    pointer
        .resolve(source_file, environment)
        .is_ok_and(|resolved| {
            std::ptr::eq(resolved.file, target_file) && resolved.info.path_id == target_path_id
        })
}

impl ExternalResolver for Environment {
    fn resolve_external<'a>(
        &'a self,
        source: &SerializedFile,
        external: &FileIdentifier,
    ) -> Option<&'a SerializedFile> {
        let key = ExternalMatchKey::from_identifier(external)?;
        match resolve_from_source_scopes(
            &self.entries,
            source,
            &key,
            0,
            self.limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH),
        ) {
            ScopedResolution::Found(file) => return Some(file),
            ScopedResolution::Ambiguous => return None,
            ScopedResolution::SourceMissing | ScopedResolution::NoMatch => {}
        }

        match select_serialized_candidate(
            self.serialized_files()
                .map(|(entry, file)| (entry.name.as_str(), file)),
            source,
            &key,
        ) {
            CandidateMatch::Found(file) => Some(file),
            CandidateMatch::None | CandidateMatch::Ambiguous => None,
        }
    }
}

#[derive(Debug)]
struct ExternalMatchKey {
    relative: Option<String>,
    basename: String,
}

impl ExternalMatchKey {
    fn from_identifier(external: &FileIdentifier) -> Option<Self> {
        if external.name()?.is_empty() {
            return None;
        }
        let (relative, basename, _) = dependency_match_keys(external.path.as_bytes());
        Some(Self {
            relative,
            basename: basename?,
        })
    }
}

#[derive(Clone, Copy)]
enum CandidateMatch<'a> {
    None,
    Found(&'a SerializedFile),
    Ambiguous,
}

impl<'a> CandidateMatch<'a> {
    fn include(self, candidate: &'a SerializedFile) -> Self {
        match self {
            Self::None => Self::Found(candidate),
            Self::Found(existing) if std::ptr::eq(existing, candidate) => Self::Found(existing),
            Self::Found(_) | Self::Ambiguous => Self::Ambiguous,
        }
    }
}

enum ScopedResolution<'a> {
    SourceMissing,
    NoMatch,
    Found(&'a SerializedFile),
    Ambiguous,
}

fn resolve_from_source_scopes<'a>(
    entries: &'a [EnvironmentEntry],
    source: &SerializedFile,
    key: &ExternalMatchKey,
    depth: usize,
    maximum_depth: usize,
) -> ScopedResolution<'a> {
    if depth >= maximum_depth {
        return ScopedResolution::SourceMissing;
    }
    let source_is_direct_child = entries.iter().any(|entry| {
        entry
            .file
            .as_serialized()
            .is_some_and(|file| std::ptr::eq(file, source))
    });
    if source_is_direct_child {
        return candidate_to_scoped(select_serialized_candidate(
            entries.iter().filter_map(|entry| {
                entry
                    .file
                    .as_serialized()
                    .map(|file| (entry.name.as_str(), file))
            }),
            source,
            key,
        ));
    }

    for entry in entries {
        let children = entry.children();
        if children.is_empty() {
            continue;
        }
        match resolve_from_source_scopes(
            children,
            source,
            key,
            depth.saturating_add(1),
            maximum_depth,
        ) {
            ScopedResolution::SourceMissing => {}
            ScopedResolution::Found(file) => return ScopedResolution::Found(file),
            ScopedResolution::Ambiguous => return ScopedResolution::Ambiguous,
            ScopedResolution::NoMatch => {
                return candidate_to_scoped(select_serialized_candidate(
                    entries.iter().filter_map(|peer| {
                        peer.file
                            .as_serialized()
                            .map(|file| (peer.name.as_str(), file))
                    }),
                    source,
                    key,
                ));
            }
        }
    }
    ScopedResolution::SourceMissing
}

fn candidate_to_scoped(candidate: CandidateMatch<'_>) -> ScopedResolution<'_> {
    match candidate {
        CandidateMatch::None => ScopedResolution::NoMatch,
        CandidateMatch::Found(file) => ScopedResolution::Found(file),
        CandidateMatch::Ambiguous => ScopedResolution::Ambiguous,
    }
}

fn select_serialized_candidate<'a, I>(
    candidates: I,
    source: &SerializedFile,
    key: &ExternalMatchKey,
) -> CandidateMatch<'a>
where
    I: IntoIterator<Item = (&'a str, &'a SerializedFile)>,
{
    let mut exact = CandidateMatch::None;
    let mut basename = CandidateMatch::None;
    for (name, file) in candidates {
        if std::ptr::eq(file, source) {
            continue;
        }
        if key.relative.as_deref().is_some_and(|requested| {
            normalize_dependency_relative(name).as_deref() == Some(requested)
        }) {
            exact = exact.include(file);
        }
        if simplify_name(name) == key.basename {
            basename = basename.include(file);
        }
    }
    match exact {
        CandidateMatch::None => basename,
        CandidateMatch::Found(_) | CandidateMatch::Ambiguous => exact,
    }
}

/// Depth-first iteration over environment nodes.
pub struct EnvironmentFiles<'a> {
    stack: Vec<slice::Iter<'a, EnvironmentEntry>>,
}

impl<'a> EnvironmentFiles<'a> {
    fn new(entries: &'a [EnvironmentEntry]) -> Self {
        Self {
            stack: vec![entries.iter()],
        }
    }
}

impl<'a> Iterator for EnvironmentFiles<'a> {
    type Item = &'a EnvironmentEntry;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let iterator = self.stack.last_mut()?;
            if let Some(entry) = iterator.next() {
                if !entry.children().is_empty() {
                    self.stack.push(entry.children().iter());
                }
                return Some(entry);
            }
            self.stack.pop();
        }
    }
}

struct LoadBudget<'a> {
    limits: Limits,
    loaded_bytes: &'a mut usize,
    loaded_nodes: &'a mut usize,
    asset_bundle_key: Option<AssetBundleKey>,
    compression_codecs: Option<&'a CompressionCodecRegistry>,
}

impl LoadBudget<'_> {
    fn ensure_can_charge(&self, byte_count: usize, depth: usize) -> Result<()> {
        let depth_limit = self.limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH);
        if depth >= depth_limit {
            return Err(Error::limit(
                "environment nesting depth",
                depth.saturating_add(1),
                depth_limit,
            ));
        }
        if byte_count > self.limits.max_input_size {
            return Err(Error::limit(
                "environment file size",
                byte_count,
                self.limits.max_input_size,
            ));
        }
        if *self.loaded_nodes >= self.limits.max_collection_len {
            return Err(Error::limit(
                "environment file count",
                self.loaded_nodes.saturating_add(1),
                self.limits.max_collection_len,
            ));
        }
        let total = self
            .loaded_bytes
            .checked_add(byte_count)
            .ok_or(Error::Overflow("environment expanded byte count"))?;
        if total > self.limits.max_decompressed_size {
            return Err(Error::limit(
                "environment expanded byte count",
                total,
                self.limits.max_decompressed_size,
            ));
        }
        Ok(())
    }

    fn charge(&mut self, byte_count: usize, depth: usize) -> Result<()> {
        self.ensure_can_charge(byte_count, depth)?;
        *self.loaded_bytes = self
            .loaded_bytes
            .checked_add(byte_count)
            .ok_or(Error::Overflow("environment expanded byte count"))?;
        *self.loaded_nodes += 1;
        Ok(())
    }

    fn charge_expansion(&mut self, byte_count: usize) -> Result<()> {
        let total = self
            .loaded_bytes
            .checked_add(byte_count)
            .ok_or(Error::Overflow("environment expanded byte count"))?;
        if total > self.limits.max_decompressed_size {
            return Err(Error::limit(
                "environment expanded byte count",
                total,
                self.limits.max_decompressed_size,
            ));
        }
        *self.loaded_bytes = total;
        Ok(())
    }

    fn ensure_child_slots(&self, count: usize, kind: &'static str) -> Result<()> {
        let total = self
            .loaded_nodes
            .checked_add(count)
            .ok_or(Error::Overflow("environment file count"))?;
        if total > self.limits.max_collection_len {
            return Err(Error::limit(kind, total, self.limits.max_collection_len));
        }
        Ok(())
    }

    fn remaining_bytes(&self) -> usize {
        self.limits
            .max_decompressed_size
            .saturating_sub(*self.loaded_bytes)
    }
}

fn parse_entry(
    name: String,
    data: Vec<u8>,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentEntry> {
    if name.len() > budget.limits.max_string_size {
        return Err(Error::limit(
            "environment file name length",
            name.len(),
            budget.limits.max_string_size,
        ));
    }
    budget.charge(data.len(), depth)?;
    let kind = detect_file_kind(&data, Some(&name));
    let file = match kind {
        FileKind::Serialized => EnvironmentFile::Serialized(
            SerializedFile::from_bytes_with_limits(data, budget.limits)?,
        ),
        FileKind::Bundle => {
            if data.starts_with(&[0xfa; 8]) {
                return Err(Error::unsupported("encrypted Unity bundles"));
            }
            let encoded_len = data.len();
            let bundle = match (budget.asset_bundle_key, budget.compression_codecs) {
                (Some(key), Some(codecs)) => UnityBundle::from_bytes_with_key_codecs_and_limits(
                    data,
                    key.into_bytes(),
                    codecs,
                    budget.limits,
                )?,
                (Some(key), None) => UnityBundle::from_bytes_with_key_and_limits(
                    data,
                    key.into_bytes(),
                    budget.limits,
                )?,
                (None, Some(codecs)) => {
                    UnityBundle::from_bytes_with_codecs_and_limits(data, codecs, budget.limits)?
                }
                (None, None) => UnityBundle::from_bytes_with_limits(data, budget.limits)?,
            };
            parse_bundle_environment_file(bundle, encoded_len, depth, budget)?
        }
        FileKind::Web => {
            let certain = has_web_signature(&data);
            if certain {
                let encoded_len = data.len();
                let web = WebFile::from_bytes_with_limits(data, budget.limits)?;
                parse_web_file(web, encoded_len, depth, budget)?
            } else {
                let parsed = WebFile::from_bytes_with_limits(
                    clone_bytes(&data, "compressed WebFile probe")?,
                    budget.limits,
                );
                match parsed {
                    Ok(web) => parse_web_file(web, data.len(), depth, budget)?,
                    Err(_) => EnvironmentFile::Resource(ResourceFile::new(data)),
                }
            }
        }
        FileKind::Zip => parse_zip(data, depth, budget)?,
        FileKind::Resource => {
            let parsed = if data.len() >= 20 && !has_resource_suffix(Some(&name)) {
                WebFile::from_bytes_with_limits(
                    clone_bytes(&data, "Brotli WebFile probe")?,
                    budget.limits,
                )
                .ok()
            } else {
                None
            };
            match parsed {
                Some(web) => parse_web_file(web, data.len(), depth, budget)?,
                None => EnvironmentFile::Resource(ResourceFile::new(data)),
            }
        }
    };
    Ok(EnvironmentEntry { name, file })
}

fn parse_bundle_environment_file(
    bundle: UnityBundle,
    encoded_len: usize,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentFile> {
    let decoded_len = bundle.blocks.iter().try_fold(0usize, |total, block| {
        total
            .checked_add(block.uncompressed_size as usize)
            .ok_or(Error::Overflow("bundle decoded size"))
    })?;
    budget.charge_expansion(decoded_len.saturating_sub(encoded_len))?;
    budget.ensure_child_slots(bundle.entries.len(), "environment bundle child count")?;
    let mut entries = Vec::new();
    reserve_vec(
        &mut entries,
        bundle.entries.len(),
        "environment bundle children",
    )?;
    for entry in &bundle.entries {
        let child_depth = depth.saturating_add(1);
        budget.ensure_can_charge(entry.len(), child_depth)?;
        let kind = detect_file_kind(entry.data(), Some(&entry.name));
        let mut child = match kind {
            FileKind::Resource if has_resource_suffix(Some(&entry.name)) => {
                let (storage, range) = entry.shared_storage();
                parse_shared_resource_entry(
                    entry.name.clone(),
                    storage,
                    range,
                    child_depth,
                    budget,
                )?
            }
            FileKind::Serialized => {
                let (storage, range) = entry.shared_storage();
                parse_shared_serialized_entry(
                    entry.name.clone(),
                    storage,
                    range,
                    child_depth,
                    budget,
                )?
            }
            _ => {
                let child_data = clone_bytes(entry.data(), "bundle entry data")?;
                parse_entry(entry.name.clone(), child_data, child_depth, budget)?
            }
        };
        let mut ignored_count = 0;
        if crate::version::UnityVersion::parse(&bundle.unity_revision).is_ok() {
            apply_fallback_version(&mut child, &bundle.unity_revision, &mut ignored_count)?;
        }
        entries.push(child);
    }
    Ok(EnvironmentFile::Bundle { bundle, entries })
}

fn set_entry_dependency(entry: &mut EnvironmentEntry, is_dependency: bool) {
    match &mut entry.file {
        EnvironmentFile::Serialized(file) => file.is_dependency = is_dependency,
        EnvironmentFile::Bundle { entries, .. }
        | EnvironmentFile::Web { entries, .. }
        | EnvironmentFile::Zip { entries } => {
            for child in entries {
                set_entry_dependency(child, is_dependency);
            }
        }
        EnvironmentFile::Resource(_) => {}
    }
}

fn apply_fallback_version(
    entry: &mut EnvironmentEntry,
    version: &str,
    updated: &mut usize,
) -> Result<()> {
    match &mut entry.file {
        EnvironmentFile::Serialized(file) => {
            if file.set_fallback_unity_version(version)? {
                *updated = updated
                    .checked_add(1)
                    .ok_or(Error::Overflow("fallback-version asset count"))?;
            }
        }
        EnvironmentFile::Bundle { entries, .. }
        | EnvironmentFile::Web { entries, .. }
        | EnvironmentFile::Zip { entries } => {
            for child in entries {
                apply_fallback_version(child, version, updated)?;
            }
        }
        EnvironmentFile::Resource(_) => {}
    }
    Ok(())
}

fn parse_web_file(
    web: WebFile,
    encoded_len: usize,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentFile> {
    let decoded_len = web.entries.iter().try_fold(
        web.signature
            .len()
            .checked_add(5)
            .ok_or(Error::Overflow("WebFile decoded size"))?,
        |maximum, entry| {
            let end = entry
                .source_offset
                .checked_add(entry.len())
                .ok_or(Error::Overflow("WebFile decoded size"))?;
            Ok::<usize, Error>(maximum.max(end))
        },
    )?;
    budget.charge_expansion(decoded_len.saturating_sub(encoded_len))?;
    budget.ensure_child_slots(web.entries.len(), "environment WebFile child count")?;
    let mut entries = Vec::new();
    reserve_vec(
        &mut entries,
        web.entries.len(),
        "environment WebFile children",
    )?;
    for entry in &web.entries {
        let child_depth = depth.saturating_add(1);
        budget.ensure_can_charge(entry.len(), child_depth)?;
        let kind = detect_file_kind(entry.data(), Some(&entry.path));
        let child = match kind {
            FileKind::Resource if has_resource_suffix(Some(&entry.path)) => {
                let (storage, range) = entry.shared_storage();
                parse_shared_resource_entry(
                    entry.path.clone(),
                    storage,
                    range,
                    child_depth,
                    budget,
                )?
            }
            FileKind::Serialized => {
                let (storage, range) = entry.shared_storage();
                parse_shared_serialized_entry(
                    entry.path.clone(),
                    storage,
                    range,
                    child_depth,
                    budget,
                )?
            }
            _ => {
                let child_data = clone_bytes(entry.data(), "WebFile entry data")?;
                parse_entry(entry.path.clone(), child_data, child_depth, budget)?
            }
        };
        entries.push(child);
    }
    Ok(EnvironmentFile::Web { web, entries })
}

fn parse_shared_resource_entry(
    name: String,
    data: Arc<Vec<u8>>,
    range: Range<usize>,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentEntry> {
    if name.len() > budget.limits.max_string_size {
        return Err(Error::limit(
            "environment file name length",
            name.len(),
            budget.limits.max_string_size,
        ));
    }
    let size = range
        .end
        .checked_sub(range.start)
        .ok_or(Error::Overflow("environment resource range"))?;
    budget.charge(size, depth)?;
    Ok(EnvironmentEntry {
        name,
        file: EnvironmentFile::Resource(ResourceFile::from_shared(data, range)?),
    })
}

fn parse_shared_serialized_entry(
    name: String,
    data: Arc<Vec<u8>>,
    range: Range<usize>,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentEntry> {
    if name.len() > budget.limits.max_string_size {
        return Err(Error::limit(
            "environment file name length",
            name.len(),
            budget.limits.max_string_size,
        ));
    }
    let size = range
        .end
        .checked_sub(range.start)
        .ok_or(Error::Overflow("environment serialized range"))?;
    budget.charge(size, depth)?;
    Ok(EnvironmentEntry {
        name,
        file: EnvironmentFile::Serialized(SerializedFile::from_shared_range(
            data,
            range,
            budget.limits,
        )?),
    })
}

fn parse_zip(data: Vec<u8>, depth: usize, budget: &mut LoadBudget<'_>) -> Result<EnvironmentFile> {
    if let Some(count) = zip_declared_entry_count(&data)?
        && count > budget.limits.max_archive_entries
    {
        return Err(Error::limit(
            "ZIP entry count",
            count,
            budget.limits.max_archive_entries,
        ));
    }

    let cursor = Cursor::new(data.as_slice());
    let mut archive = ZipArchive::new(cursor)?;
    if archive.len() > budget.limits.max_archive_entries {
        return Err(Error::limit(
            "ZIP entry count",
            archive.len(),
            budget.limits.max_archive_entries,
        ));
    }
    budget.ensure_child_slots(archive.len(), "environment ZIP child count")?;

    let mut entries = Vec::new();
    reserve_vec(
        &mut entries,
        archive.len().min(budget.limits.max_collection_len),
        "environment ZIP children",
    )?;
    for index in 0..archive.len() {
        let (name, payload) = {
            let mut file = archive.by_index(index)?;
            if file.name().len() > budget.limits.max_string_size {
                return Err(Error::limit(
                    "ZIP member name length",
                    file.name().len(),
                    budget.limits.max_string_size,
                ));
            }
            let name = safe_archive_name(file.name())?;
            if file.is_symlink() {
                return Err(Error::InvalidPath(PathBuf::from(file.name())));
            }
            if let Some(mode) = file.unix_mode() {
                let file_type = mode & 0o170000;
                if file_type != 0 && file_type != 0o040000 && file_type != 0o100000 {
                    return Err(Error::InvalidPath(PathBuf::from(file.name())));
                }
            }
            if file.is_dir() {
                continue;
            }

            let declared =
                usize::try_from(file.size()).map_err(|_| Error::Overflow("ZIP member size"))?;
            if declared > budget.limits.max_input_size {
                return Err(Error::limit(
                    "ZIP member size",
                    declared,
                    budget.limits.max_input_size,
                ));
            }
            let remaining = budget.remaining_bytes();
            if declared > remaining {
                return Err(Error::limit(
                    "environment expanded byte count",
                    declared,
                    remaining,
                ));
            }
            budget.ensure_can_charge(declared, depth.saturating_add(1))?;

            let mut payload = Vec::new();
            reserve_vec(&mut payload, declared, "ZIP member data")?;
            let read_limit = u64::try_from(declared)
                .unwrap_or(u64::MAX)
                .saturating_add(1);
            (&mut file).take(read_limit).read_to_end(&mut payload)?;
            if payload.len() > declared {
                return Err(Error::limit("ZIP member size", payload.len(), declared));
            }
            if payload.len() != declared {
                return Err(Error::parse(format!(
                    "ZIP member {name:?} produced {} bytes; its directory declares {declared}",
                    payload.len()
                )));
            }
            (name, payload)
        };
        entries.push(parse_entry(name, payload, depth.saturating_add(1), budget)?);
    }
    Ok(EnvironmentFile::Zip { entries })
}

/// Detects a file type without allocating or trusting header lengths.
pub fn detect_file_kind(data: &[u8], name: Option<&str>) -> FileKind {
    if has_bundle_signature(data) || data.starts_with(&[0xfa; 8]) {
        return FileKind::Bundle;
    }
    if has_web_signature(data)
        || data.starts_with(b"\x1f\x8b")
        || data
            .get(0x20..0x26)
            .is_some_and(|marker| marker == b"brotli")
    {
        return FileKind::Web;
    }
    if matches!(
        data.get(..4),
        Some(b"PK\x03\x04" | b"PK\x05\x06" | b"PK\x07\x08")
    ) {
        return FileKind::Zip;
    }
    if !has_resource_suffix(name) && looks_like_serialized_file(data) {
        return FileKind::Serialized;
    }
    FileKind::Resource
}

fn has_bundle_signature(data: &[u8]) -> bool {
    ["UnityFS", "UnityRaw", "UnityWeb", "UnityArchive"]
        .iter()
        .any(|signature| {
            data.starts_with(signature.as_bytes())
                && data.get(signature.len()).is_some_and(|byte| *byte == 0)
        })
}

fn has_web_signature(data: &[u8]) -> bool {
    data.starts_with(b"UnityWebData") || data.starts_with(b"TuanjieWebData")
}

fn looks_like_serialized_file(data: &[u8]) -> bool {
    if data.len() < 20 {
        return false;
    }
    let Some(metadata_old) = read_be_u32(data, 0).map(u64::from) else {
        return false;
    };
    let Some(file_size_old) = read_be_u32(data, 4).map(u64::from) else {
        return false;
    };
    let Some(version) = read_be_u32(data, 8) else {
        return false;
    };
    let Some(data_offset_old) = read_be_u32(data, 12).map(u64::from) else {
        return false;
    };
    if !(1..=100).contains(&version) {
        return false;
    }

    let (metadata_size, file_size, data_offset, header_size) = if version >= 22 {
        if data.len() < 48 {
            return false;
        }
        let Some(metadata_size) = read_be_u32(data, 20).map(u64::from) else {
            return false;
        };
        let Some(file_size) = read_be_u64(data, 24) else {
            return false;
        };
        let Some(data_offset) = read_be_u64(data, 32) else {
            return false;
        };
        (metadata_size, file_size, data_offset, 48u64)
    } else {
        (metadata_old, file_size_old, data_offset_old, 20u64)
    };

    let Ok(input_len) = u64::try_from(data.len()) else {
        return false;
    };
    if file_size == 0
        || file_size > input_len
        || metadata_size > file_size
        || data_offset > file_size
    {
        return false;
    }
    if version >= 9 {
        header_size
            .checked_add(metadata_size)
            .is_some_and(|metadata_end| metadata_end <= file_size)
    } else {
        metadata_size
            .checked_add(1)
            .is_some_and(|metadata_with_endian| metadata_with_endian <= file_size)
    }
}

fn read_be_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn read_be_u64(data: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = data.get(offset..offset.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

fn has_resource_suffix(name: Option<&str>) -> bool {
    let Some(name) = name else {
        return false;
    };
    RESOURCE_SUFFIXES.iter().any(|suffix| {
        name.len()
            .checked_sub(suffix.len())
            .and_then(|start| name.as_bytes().get(start..))
            .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix.as_bytes()))
    })
}

fn safe_archive_name(name: &str) -> Result<String> {
    if name.is_empty() || name.contains('\0') {
        return Err(Error::InvalidPath(PathBuf::from(name)));
    }
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(Error::InvalidPath(PathBuf::from(name)));
    }

    let mut safe = String::new();
    for segment in normalized.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." || segment.contains(':') {
            return Err(Error::InvalidPath(PathBuf::from(name)));
        }
        if !safe.is_empty() {
            safe.push('/');
        }
        safe.push_str(segment);
    }
    if safe.is_empty() {
        return Err(Error::InvalidPath(PathBuf::from(name)));
    }
    Ok(safe)
}

fn zip_declared_entry_count(data: &[u8]) -> Result<Option<usize>> {
    let minimum = data.len().saturating_sub(65_557);
    let Some(relative) = data
        .get(minimum..)
        .and_then(|tail| tail.windows(4).rposition(|bytes| bytes == b"PK\x05\x06"))
    else {
        return Ok(None);
    };
    let offset = minimum
        .checked_add(relative)
        .ok_or(Error::Overflow("ZIP end record offset"))?;
    let end_record = data
        .get(offset..offset.saturating_add(22))
        .ok_or_else(|| Error::parse("truncated ZIP end-of-central-directory record"))?;
    let entries = u16::from_le_bytes(
        end_record
            .get(10..12)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| Error::parse("invalid ZIP entry count"))?,
    );
    if entries != u16::MAX {
        return Ok(Some(usize::from(entries)));
    }

    let locator_offset = offset
        .checked_sub(20)
        .ok_or_else(|| Error::parse("ZIP64 archive is missing its locator"))?;
    let locator = data
        .get(locator_offset..offset)
        .ok_or_else(|| Error::parse("truncated ZIP64 locator"))?;
    if locator.get(..4) != Some(b"PK\x06\x07") {
        return Err(Error::parse("ZIP64 archive is missing its locator"));
    }
    let record_offset = u64::from_le_bytes(
        locator
            .get(8..16)
            .ok_or_else(|| Error::parse("invalid ZIP64 locator"))?
            .try_into()
            .map_err(|_| Error::parse("invalid ZIP64 locator"))?,
    );
    let record_offset =
        usize::try_from(record_offset).map_err(|_| Error::Overflow("ZIP64 end record offset"))?;
    let record = data
        .get(record_offset..record_offset.saturating_add(40))
        .ok_or_else(|| Error::parse("truncated ZIP64 end record"))?;
    if record.get(..4) != Some(b"PK\x06\x06") {
        return Err(Error::parse("invalid ZIP64 end record signature"));
    }
    let count = u64::from_le_bytes(
        record
            .get(32..40)
            .ok_or_else(|| Error::parse("invalid ZIP64 entry count"))?
            .try_into()
            .map_err(|_| Error::parse("invalid ZIP64 entry count"))?,
    );
    Ok(Some(
        usize::try_from(count).map_err(|_| Error::Overflow("ZIP64 entry count"))?,
    ))
}

fn clone_bytes(data: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    reserve_vec(&mut output, data.len(), kind)?;
    output.extend_from_slice(data);
    Ok(output)
}

fn reserve_vec<T>(values: &mut Vec<T>, additional: usize, kind: &'static str) -> Result<()> {
    values
        .try_reserve_exact(additional)
        .map_err(|_| Error::Allocation {
            kind,
            requested: additional,
        })
}

fn read_file_bounded(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    let metadata = path.metadata()?;
    let declared = usize::try_from(metadata.len()).map_err(|_| Error::Overflow("file size"))?;
    if declared > maximum {
        return Err(Error::limit(
            "environment input file size",
            declared,
            maximum,
        ));
    }

    let mut data = Vec::new();
    reserve_vec(&mut data, declared, "environment input file")?;
    let limit = u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1);
    File::open(path)?.take(limit).read_to_end(&mut data)?;
    if data.len() > maximum {
        return Err(Error::limit(
            "environment input file size",
            data.len(),
            maximum,
        ));
    }
    Ok(data)
}

fn split_base_and_index(path: &Path) -> Option<(PathBuf, usize)> {
    let file_name = path.file_name()?.to_str()?;
    let marker = file_name.rfind(".split")?;
    let digits = file_name.get(marker + 6..)?;
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    let index = digits.parse().ok()?;
    let base_name = file_name.get(..marker)?;
    if base_name.is_empty() {
        return None;
    }
    Some((path.with_file_name(base_name), index))
}

fn split_part_path(base: &Path, index: usize) -> PathBuf {
    let mut value = base.as_os_str().to_os_string();
    value.push(format!(".split{index}"));
    PathBuf::from(value)
}

fn display_file_name(path: &Path) -> Result<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| Error::InvalidPath(path.to_path_buf()))
}

fn display_relative_path(root: &Path, path: &Path) -> Result<String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Error::InvalidPath(path.to_path_buf()))?;
    let name = relative.to_string_lossy().replace('\\', "/");
    if name.is_empty() {
        Err(Error::InvalidPath(path.to_path_buf()))
    } else {
        Ok(name)
    }
}

fn simplify_name(name: &str) -> String {
    name.rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_lowercase()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WritableCabParentKind {
    Bundle,
    Web,
}

enum WritableCabBackingEntry {
    Bundle(BundleEntry),
    Web(WebFileEntry),
}

struct WritableCabLocation {
    parent_path: Vec<usize>,
    serialized_index: usize,
}

struct WritableCabPlan {
    parent_path: Vec<usize>,
    parent_kind: WritableCabParentKind,
    serialized_index: usize,
    resource_index: usize,
    resource_name: String,
    archive_path: UnityString,
    external_index: usize,
    file_id: i32,
    bundle_flags: u32,
    create_resource: bool,
    add_external: bool,
    committed_loaded_nodes: usize,
}

fn plan_writable_cab(
    environment: &Environment,
    serialized_name: &str,
    requested_resource_name: &str,
) -> Result<WritableCabPlan> {
    check_writable_cab_string(
        serialized_name,
        "writable CAB SerializedFile selector",
        environment.limits,
    )?;
    validate_writable_cab_component(requested_resource_name, environment.limits)?;

    let mut location = None;
    let mut parent_path = Vec::new();
    locate_writable_cab_serialized(
        &environment.entries,
        &simplify_name(serialized_name),
        &mut parent_path,
        &mut location,
        0,
        environment.limits,
    )?;
    let location = location.ok_or_else(|| {
        Error::parse(format!(
            "SerializedFile {serialized_name:?} was not found in the environment"
        ))
    })?;
    if location.parent_path.is_empty() {
        return Err(Error::unsupported(
            "a top-level SerializedFile has no Bundle or WebFile for a writable CAB",
        ));
    }

    let parent = environment_file_at_path(&environment.entries, &location.parent_path)
        .ok_or_else(|| Error::stream("writable CAB parent could not be resolved"))?;
    let (parent_kind, entries, bundle_flags) = match parent {
        EnvironmentFile::Bundle { bundle, entries } => {
            if bundle.entries.len() != entries.len() {
                return Err(Error::stream(
                    "Bundle raw entries and parsed environment children are out of sync",
                ));
            }
            let flags = writable_cab_bundle_flags(entries, &bundle.entries);
            (WritableCabParentKind::Bundle, entries, flags)
        }
        EnvironmentFile::Web { web, entries } => {
            if web.entries.len() != entries.len() {
                return Err(Error::stream(
                    "WebFile raw entries and parsed environment children are out of sync",
                ));
            }
            (WritableCabParentKind::Web, entries, 0)
        }
        EnvironmentFile::Serialized(_)
        | EnvironmentFile::Zip { .. }
        | EnvironmentFile::Resource(_) => {
            return Err(Error::unsupported(
                "writable CAB parent must be a Bundle or WebFile",
            ));
        }
    };
    let serialized_entry = entries
        .get(location.serialized_index)
        .ok_or_else(|| Error::stream("writable CAB SerializedFile index is invalid"))?;
    let serialized = serialized_entry.file.as_serialized().ok_or_else(|| {
        Error::stream("writable CAB target changed from a SerializedFile during planning")
    })?;

    let serialized_archive_name = safe_archive_name(&serialized_entry.name)?;
    check_writable_cab_string(
        &serialized_archive_name,
        "writable CAB SerializedFile archive name",
        environment.limits,
    )?;

    let mut existing_resource_index = None;
    for (index, entry) in entries.iter().enumerate() {
        if !entry.name.eq_ignore_ascii_case(requested_resource_name) {
            continue;
        }
        if existing_resource_index.is_some() {
            return Err(Error::parse(format!(
                "multiple sibling entries match writable CAB {requested_resource_name:?}"
            )));
        }
        if entry.file.as_resource().is_none() {
            return Err(Error::parse(format!(
                "sibling entry {requested_resource_name:?} exists but is not a resource"
            )));
        }
        validate_writable_cab_component(&entry.name, environment.limits)?;
        existing_resource_index = Some(index);
    }
    let create_resource = existing_resource_index.is_none();
    if create_resource {
        let parent_limit = match parent_kind {
            WritableCabParentKind::Bundle => environment.limits.max_bundle_entries,
            WritableCabParentKind::Web => environment.limits.max_archive_entries,
        };
        check_writable_cab_count(
            entries.len(),
            parent_limit,
            match parent_kind {
                WritableCabParentKind::Bundle => "writable CAB Bundle entry count",
                WritableCabParentKind::Web => "writable CAB WebFile entry count",
            },
        )?;
        check_writable_cab_count(
            entries.len(),
            environment.limits.max_collection_len,
            "writable CAB environment child count",
        )?;
    }
    let committed_loaded_nodes = if create_resource {
        let count = environment
            .loaded_nodes
            .checked_add(1)
            .ok_or(Error::Overflow("environment file count"))?;
        if count > environment.limits.max_collection_len {
            return Err(Error::limit(
                "environment file count",
                count,
                environment.limits.max_collection_len,
            ));
        }
        count
    } else {
        environment.loaded_nodes
    };

    let resource_index = existing_resource_index.unwrap_or(entries.len());
    let actual_resource_name = existing_resource_index
        .and_then(|index| entries.get(index))
        .map(|entry| entry.name.as_str())
        .unwrap_or(requested_resource_name);
    let resource_name =
        try_clone_environment_string(actual_resource_name, "writable CAB resource name")?;
    let archive_path = make_writable_cab_archive_path(
        &serialized_archive_name,
        &resource_name,
        environment.limits,
    )?;

    let existing_external = serialized
        .externals
        .iter()
        .position(|external| external.path.as_bytes() == archive_path.as_bytes());
    let add_external = existing_external.is_none();
    if add_external {
        check_writable_cab_count(
            serialized.externals.len(),
            environment.limits.max_collection_len,
            "writable CAB external count",
        )?;
    }
    let external_index = existing_external.unwrap_or(serialized.externals.len());
    let file_id_usize = external_index
        .checked_add(1)
        .ok_or(Error::Overflow("writable CAB external file ID"))?;
    let file_id = i32::try_from(file_id_usize)
        .map_err(|_| Error::Overflow("writable CAB external file ID"))?;

    Ok(WritableCabPlan {
        parent_path: location.parent_path,
        parent_kind,
        serialized_index: location.serialized_index,
        resource_index,
        resource_name,
        archive_path,
        external_index,
        file_id,
        bundle_flags,
        create_resource,
        add_external,
        committed_loaded_nodes,
    })
}

fn locate_writable_cab_serialized(
    entries: &[EnvironmentEntry],
    serialized_key: &str,
    parent_path: &mut Vec<usize>,
    location: &mut Option<WritableCabLocation>,
    depth: usize,
    limits: Limits,
) -> Result<()> {
    let depth_limit = limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH);
    if depth >= depth_limit {
        return Err(Error::limit(
            "writable CAB search depth",
            depth.saturating_add(1),
            depth_limit,
        ));
    }
    for (index, entry) in entries.iter().enumerate() {
        if entry.file.as_serialized().is_some() && simplify_name(&entry.name) == serialized_key {
            if location.is_some() {
                return Err(Error::parse(format!(
                    "SerializedFile selector {serialized_key:?} is ambiguous"
                )));
            }
            let mut location_path = Vec::new();
            reserve_vec(
                &mut location_path,
                parent_path.len(),
                "writable CAB parent path",
            )?;
            location_path.extend(parent_path.iter().copied());
            *location = Some(WritableCabLocation {
                parent_path: location_path,
                serialized_index: index,
            });
        }
        let children = entry.children();
        if children.is_empty() {
            continue;
        }
        reserve_vec(parent_path, 1, "writable CAB search path")?;
        parent_path.push(index);
        let result = locate_writable_cab_serialized(
            children,
            serialized_key,
            parent_path,
            location,
            depth.saturating_add(1),
            limits,
        );
        parent_path.pop();
        result?;
    }
    Ok(())
}

fn environment_file_at_path<'a>(
    entries: &'a [EnvironmentEntry],
    path: &[usize],
) -> Option<&'a EnvironmentFile> {
    let (index, remainder) = path.split_first()?;
    let file = &entries.get(*index)?.file;
    if remainder.is_empty() {
        Some(file)
    } else {
        environment_file_at_path(file.children(), remainder)
    }
}

fn environment_file_mut_at_path<'a>(
    entries: &'a mut [EnvironmentEntry],
    path: &[usize],
) -> Option<&'a mut EnvironmentFile> {
    let (index, remainder) = path.split_first()?;
    let file = &mut entries.get_mut(*index)?.file;
    if remainder.is_empty() {
        Some(file)
    } else {
        environment_file_mut_at_path(file.children_mut(), remainder)
    }
}

fn writable_cab_bundle_flags(entries: &[EnvironmentEntry], raw_entries: &[BundleEntry]) -> u32 {
    entries
        .iter()
        .enumerate()
        .find(|(_, entry)| {
            entry.file.as_resource().is_some()
                && entry
                    .name
                    .as_bytes()
                    .get(entry.name.len().saturating_sub(5)..)
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".resS"))
        })
        .or_else(|| {
            entries
                .iter()
                .enumerate()
                .find(|(_, entry)| entry.file.as_resource().is_some())
        })
        .and_then(|(index, _)| raw_entries.get(index))
        .map_or(0, |entry| entry.flags)
}

fn reserve_writable_cab_vectors(
    entries: &mut Vec<EnvironmentEntry>,
    serialized_index: usize,
    create_resource: bool,
    add_external: bool,
) -> Result<()> {
    if create_resource {
        entries
            .try_reserve_exact(1)
            .map_err(|_| Error::Allocation {
                kind: "writable CAB environment children",
                requested: 1,
            })?;
    }
    if add_external {
        let serialized = entries
            .get_mut(serialized_index)
            .and_then(|entry| entry.file.as_serialized_mut())
            .ok_or_else(|| Error::stream("writable CAB SerializedFile disappeared"))?;
        serialized
            .externals
            .try_reserve_exact(1)
            .map_err(|_| Error::Allocation {
                kind: "writable CAB externals",
                requested: 1,
            })?;
    }
    Ok(())
}

fn commit_writable_cab_external(
    entries: &mut [EnvironmentEntry],
    plan: &WritableCabPlan,
    external: Option<FileIdentifier>,
) -> Result<()> {
    if !plan.add_external {
        return Ok(());
    }
    let external = external.ok_or_else(|| Error::stream("writable CAB external disappeared"))?;
    let serialized = entries
        .get_mut(plan.serialized_index)
        .and_then(|entry| entry.file.as_serialized_mut())
        .ok_or_else(|| Error::stream("writable CAB SerializedFile disappeared before commit"))?;
    serialized.externals.push(external);
    Ok(())
}

fn writable_cab_result(
    entries: &mut [EnvironmentEntry],
    plan: WritableCabPlan,
) -> Result<WritableCab<'_>> {
    let resource = entries
        .get_mut(plan.resource_index)
        .and_then(|entry| entry.file.as_resource_mut())
        .ok_or_else(|| Error::stream("writable CAB resource disappeared during commit"))?;
    Ok(WritableCab {
        resource,
        archive_path: plan.archive_path,
        external_index: plan.external_index,
        file_id: plan.file_id,
    })
}

fn validate_writable_cab_component(name: &str, limits: Limits) -> Result<()> {
    check_writable_cab_string(name, "writable CAB resource name", limits)?;
    let safe = safe_archive_name(name)?;
    if safe != name || safe.contains('/') {
        return Err(Error::InvalidPath(PathBuf::from(name)));
    }
    Ok(())
}

fn check_writable_cab_string(value: &str, kind: &'static str, limits: Limits) -> Result<()> {
    if value.is_empty() || value.contains('\0') {
        return Err(Error::InvalidPath(PathBuf::from(value)));
    }
    if value.len() > limits.max_string_size {
        return Err(Error::limit(kind, value.len(), limits.max_string_size));
    }
    Ok(())
}

fn check_writable_cab_count(current: usize, maximum: usize, kind: &'static str) -> Result<()> {
    let requested = current
        .checked_add(1)
        .ok_or(Error::Overflow("writable CAB entry count"))?;
    if requested > maximum {
        return Err(Error::limit(kind, requested, maximum));
    }
    Ok(())
}

fn make_writable_cab_archive_path(
    serialized_name: &str,
    resource_name: &str,
    limits: Limits,
) -> Result<UnityString> {
    let requested = b"archive:/"
        .len()
        .checked_add(serialized_name.len())
        .and_then(|length| length.checked_add(1))
        .and_then(|length| length.checked_add(resource_name.len()))
        .ok_or(Error::Overflow("writable CAB archive path"))?;
    if requested > limits.max_string_size {
        return Err(Error::limit(
            "writable CAB archive path length",
            requested,
            limits.max_string_size,
        ));
    }
    let mut path = Vec::new();
    reserve_vec(&mut path, requested, "writable CAB archive path")?;
    path.extend_from_slice(b"archive:/");
    path.extend_from_slice(serialized_name.as_bytes());
    path.push(b'/');
    path.extend_from_slice(resource_name.as_bytes());
    Ok(UnityString::new(path))
}

fn try_clone_environment_string(value: &str, kind: &'static str) -> Result<String> {
    let mut output = String::new();
    output
        .try_reserve_exact(value.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: value.len(),
        })?;
    output.push_str(value);
    Ok(output)
}

fn find_serialized_mut<'a>(
    entries: &'a mut [EnvironmentEntry],
    simple_name: &str,
) -> Option<&'a mut SerializedFile> {
    for entry in entries.iter_mut().rev() {
        let name_matches = simplify_name(&entry.name) == simple_name;
        match &mut entry.file {
            EnvironmentFile::Serialized(file) if name_matches => return Some(file),
            EnvironmentFile::Bundle { entries, .. }
            | EnvironmentFile::Web { entries, .. }
            | EnvironmentFile::Zip { entries } => {
                if let Some(file) = find_serialized_mut(entries, simple_name) {
                    return Some(file);
                }
            }
            EnvironmentFile::Serialized(_) | EnvironmentFile::Resource(_) => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::BundleEntry;
    use crate::filesystem::MemoryFileSystem;
    use crate::reader::ByteOrder;
    use crate::typetree::{Node, serialize};
    use crate::value::Field;
    use crate::web::{WebCompression, WebFileEntry};
    use crate::writer::Writer;
    use proptest::prelude::*;
    use std::io::Write;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn minimal_v22() -> Vec<u8> {
        minimal_v22_with_version("2022.3.62f2")
    }

    fn minimal_v22_with_version(version: &str) -> Vec<u8> {
        let mut metadata = Writer::new(ByteOrder::Little);
        metadata.write_cstring(version).unwrap();
        metadata.write_i32(13).unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_cstring("").unwrap();
        let metadata = metadata.into_inner();
        let unaligned_offset = 48 + metadata.len();
        let data_offset = (unaligned_offset + 15) & !15;

        let mut file = Writer::new(ByteOrder::Big);
        file.write_u32(0).unwrap();
        file.write_u32(0).unwrap();
        file.write_u32(22).unwrap();
        file.write_u32(0).unwrap();
        file.write_bool(false).unwrap();
        file.write_bytes(&[0; 3]).unwrap();
        file.write_u32(metadata.len() as u32).unwrap();
        file.write_i64(data_offset as i64).unwrap();
        file.write_i64(data_offset as i64).unwrap();
        file.write_i64(0).unwrap();
        file.write_bytes(&metadata).unwrap();
        file.write_bytes(&vec![0; data_offset - unaligned_offset])
            .unwrap();
        file.into_inner()
    }

    fn minimal_v22_with_externals(paths: &[&str]) -> Vec<u8> {
        let mut serialized = SerializedFile::from_bytes(minimal_v22()).unwrap();
        serialized.externals = paths
            .iter()
            .map(|path| FileIdentifier {
                temp_empty: Some("".into()),
                guid: Some([0; 16]),
                kind: Some(0),
                path: (*path).into(),
            })
            .collect();
        serialized.save().unwrap()
    }

    fn v22_with_typed_object(
        tree: TypeTree,
        value: Value,
        path_id: i64,
        externals: &[&str],
    ) -> Vec<u8> {
        let object_data = serialize(&value, ByteOrder::Little, &tree).unwrap();
        let tree_blob = crate::typetree::dump_blob(&tree, 22, ByteOrder::Little).unwrap();
        let mut metadata = Writer::new(ByteOrder::Little);
        metadata.write_cstring("2022.3.62f2").unwrap();
        metadata.write_i32(13).unwrap();
        metadata.write_bool(true).unwrap();
        metadata.write_i32(1).unwrap();
        metadata.write_i32(49).unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i16(-1).unwrap();
        metadata.write_bytes(&[0; 16]).unwrap();
        metadata.write_bytes(&tree_blob).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(1).unwrap();
        metadata.align(4).unwrap();
        metadata.write_i64(path_id).unwrap();
        metadata.write_i64(0).unwrap();
        metadata.write_u32(object_data.len() as u32).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(externals.len() as i32).unwrap();
        for path in externals {
            metadata.write_cstring("").unwrap();
            metadata.write_bytes(&[0; 16]).unwrap();
            metadata.write_i32(0).unwrap();
            metadata.write_cstring(path).unwrap();
        }
        metadata.write_i32(0).unwrap();
        metadata.write_cstring("").unwrap();
        let metadata = metadata.into_inner();
        let unaligned_offset = 48 + metadata.len();
        let data_offset = (unaligned_offset + 15) & !15;
        let file_size = data_offset + object_data.len();

        let mut file = Writer::new(ByteOrder::Big);
        file.write_u32(0).unwrap();
        file.write_u32(0).unwrap();
        file.write_u32(22).unwrap();
        file.write_u32(0).unwrap();
        file.write_bool(false).unwrap();
        file.write_bytes(&[0; 3]).unwrap();
        file.write_u32(metadata.len() as u32).unwrap();
        file.write_i64(file_size as i64).unwrap();
        file.write_i64(data_offset as i64).unwrap();
        file.write_i64(0).unwrap();
        file.write_bytes(&metadata).unwrap();
        file.write_bytes(&vec![0; data_offset - unaligned_offset])
            .unwrap();
        file.write_bytes(&object_data).unwrap();
        file.into_inner()
    }

    fn v22_with_monobehaviour_and_script() -> (Vec<u8>, TypeTree) {
        let version = "2022.3.62f2";
        let base_monobehaviour = crate::tpk::lookup_type_tree(
            crate::enums::ClassIDType::MONO_BEHAVIOUR.value(),
            version,
        )
        .unwrap()
        .unwrap();
        let mono_script =
            crate::tpk::lookup_type_tree(crate::enums::ClassIDType::MONO_SCRIPT.value(), version)
                .unwrap()
                .unwrap();
        let mut generated = base_monobehaviour.clone();
        let generated_root = generated.nodes.first_mut().unwrap();
        generated_root.set_type_name("Stats");
        generated_root.children.push(Node::new("int", "health"));

        let monobehaviour_value = Value::Struct(vec![
            Field::new("m_GameObject", PPtr::new(0, 0).to_value()),
            Field::new("m_Enabled", Value::UInt(1)),
            Field::new("m_Script", PPtr::new(0, 2).to_value()),
            Field::new("m_Name", Value::String("Stats component".into())),
            Field::new("health", Value::Int(42)),
        ]);
        let hash_node = mono_script
            .root()
            .unwrap()
            .children
            .iter()
            .find(|node| node.name_is("m_PropertiesHash"))
            .unwrap();
        let hash = Value::Struct(
            hash_node
                .children
                .iter()
                .map(|node| Field::new(UnityString::from_bytes(node.name_bytes()), Value::UInt(0)))
                .collect(),
        );
        let script_value = Value::Struct(vec![
            Field::new("m_Name", Value::String("Stats".into())),
            Field::new("m_ExecutionOrder", Value::Int(0)),
            Field::new("m_PropertiesHash", hash),
            Field::new("m_ClassName", Value::String("Stats".into())),
            Field::new("m_Namespace", Value::String("Game.Player".into())),
            Field::new("m_AssemblyName", Value::String("Assembly-CSharp".into())),
        ]);
        let monobehaviour_data =
            serialize(&monobehaviour_value, ByteOrder::Little, &generated).unwrap();
        let script_data = serialize(&script_value, ByteOrder::Little, &mono_script).unwrap();

        let mut object_data = Writer::new(ByteOrder::Little);
        object_data.write_bytes(&monobehaviour_data).unwrap();
        object_data.align(8).unwrap();
        let script_offset = object_data.len();
        object_data.write_bytes(&script_data).unwrap();
        let object_data = object_data.into_inner();

        let mut metadata = Writer::new(ByteOrder::Little);
        metadata.write_cstring(version).unwrap();
        metadata.write_i32(13).unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i32(2).unwrap();
        metadata
            .write_i32(crate::enums::ClassIDType::MONO_BEHAVIOUR.value())
            .unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i16(-1).unwrap();
        metadata.write_bytes(&[0; 16]).unwrap();
        metadata.write_bytes(&[0; 16]).unwrap();
        metadata
            .write_i32(crate::enums::ClassIDType::MONO_SCRIPT.value())
            .unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i16(-1).unwrap();
        metadata.write_bytes(&[0; 16]).unwrap();
        metadata.write_i32(2).unwrap();
        metadata.align(4).unwrap();
        metadata.write_i64(1).unwrap();
        metadata.write_i64(0).unwrap();
        metadata
            .write_u32(u32::try_from(monobehaviour_data.len()).unwrap())
            .unwrap();
        metadata.write_i32(0).unwrap();
        metadata.align(4).unwrap();
        metadata.write_i64(2).unwrap();
        metadata
            .write_i64(i64::try_from(script_offset).unwrap())
            .unwrap();
        metadata
            .write_u32(u32::try_from(script_data.len()).unwrap())
            .unwrap();
        metadata.write_i32(1).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_cstring("").unwrap();
        let metadata = metadata.into_inner();
        let unaligned_offset = 48 + metadata.len();
        let data_offset = (unaligned_offset + 15) & !15;
        let file_size = data_offset + object_data.len();

        let mut file = Writer::new(ByteOrder::Big);
        file.write_u32(0).unwrap();
        file.write_u32(0).unwrap();
        file.write_u32(22).unwrap();
        file.write_u32(0).unwrap();
        file.write_bool(false).unwrap();
        file.write_bytes(&[0; 3]).unwrap();
        file.write_u32(u32::try_from(metadata.len()).unwrap())
            .unwrap();
        file.write_i64(i64::try_from(file_size).unwrap()).unwrap();
        file.write_i64(i64::try_from(data_offset).unwrap()).unwrap();
        file.write_i64(0).unwrap();
        file.write_bytes(&metadata).unwrap();
        file.write_bytes(&vec![0; data_offset - unaligned_offset])
            .unwrap();
        file.write_bytes(&object_data).unwrap();
        (file.into_inner(), generated)
    }

    fn scalar_object(path_id: i64) -> Vec<u8> {
        scalar_object_with_externals(path_id, &[])
    }

    fn scalar_object_with_externals(path_id: i64, externals: &[&str]) -> Vec<u8> {
        let mut root = Node::new("TestObject", "Base");
        root.children.push(Node::new("int", "m_Value"));
        v22_with_typed_object(
            TypeTree { nodes: vec![root] },
            Value::Struct(vec![Field::new("m_Value", Value::Int(7))]),
            path_id,
            externals,
        )
    }

    fn streamed_root(externals: &[&str], path: &str) -> Vec<u8> {
        let mut stream = Node::new("StreamingInfo", "m_Resource");
        stream.children.push(Node::new("string", "m_Source"));
        let mut root = Node::new("TestObject", "Base");
        root.children.push(stream);
        v22_with_typed_object(
            TypeTree { nodes: vec![root] },
            Value::Struct(vec![Field::new(
                "m_Resource",
                Value::Struct(vec![Field::new("m_Source", Value::String(path.into()))]),
            )]),
            1,
            externals,
        )
    }

    #[derive(Clone)]
    struct CountingMemoryFileSystem {
        inner: MemoryFileSystem,
        reads: Arc<Mutex<Vec<String>>>,
    }

    impl CountingMemoryFileSystem {
        fn new(inner: MemoryFileSystem) -> Self {
            Self {
                inner,
                reads: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn reads(&self) -> Vec<String> {
            self.reads.lock().unwrap().clone()
        }
    }

    impl AssetFileSystem for CountingMemoryFileSystem {
        fn read(&self, path: &str, max_size: usize) -> Result<Option<Vec<u8>>> {
            self.reads.lock().unwrap().push(path.to_owned());
            self.inner.read(path, max_size)
        }

        fn list(&self, directory: &str, limits: Limits) -> Result<Vec<String>> {
            self.inner.list(directory, limits)
        }
    }

    struct TestDirectory {
        path: PathBuf,
    }

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "unityrs-dependencies-{label}-{}-{nonce}",
                std::process::id()
            ));
            std::fs::create_dir(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn bundle_bytes(entries: Vec<BundleEntry>) -> Vec<u8> {
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.62f2", "2022.3.62f2");
        bundle.entries = entries;
        bundle.save().unwrap()
    }

    fn web_bytes(path: &str, payload: Vec<u8>, compression: WebCompression) -> Vec<u8> {
        let web = WebFile::new(vec![WebFileEntry::new(path, payload)]);
        web.repack(compression).unwrap()
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut archive = ZipWriter::new(cursor);
        let options = SimpleFileOptions::default();
        for (name, data) in entries {
            archive.start_file(*name, options).unwrap();
            archive.write_all(data).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    #[test]
    fn detects_supported_file_families() {
        let serialized = minimal_v22();
        assert_eq!(
            detect_file_kind(&serialized, Some("CAB-main")),
            FileKind::Serialized
        );
        assert_eq!(
            detect_file_kind(&serialized, Some("CAB-main.resS")),
            FileKind::Resource
        );
        assert_eq!(detect_file_kind(b"UnityFS\0", None), FileKind::Bundle);
        assert_eq!(detect_file_kind(b"UnityWebData1.0\0", None), FileKind::Web);
        assert_eq!(
            detect_file_kind(b"TuanjieWebData1.0\0", None),
            FileKind::Web
        );
        assert_eq!(detect_file_kind(&zip_bytes(&[]), None), FileKind::Zip);
        assert_eq!(
            detect_file_kind(b"ordinary bytes", None),
            FileKind::Resource
        );
    }

    #[test]
    fn recursively_loads_web_bundle_assets_and_resources() {
        let bundle = bundle_bytes(vec![
            BundleEntry::new("CAB-main", 0, minimal_v22()),
            BundleEntry::new("CAB-main.resS", 0, b"resource bytes".to_vec()),
        ]);
        let web = web_bytes("game.bundle", bundle, WebCompression::Gzip);
        let environment = Environment::from_named_bytes("build.data", web).unwrap();

        assert_eq!(environment.entries[0].kind(), FileKind::Web);
        assert_eq!(environment.files().count(), 4);
        assert_eq!(environment.assets().count(), 1);
        assert_eq!(environment.objects().count(), 0);
        assert_eq!(
            environment.find_resource("cab-MAIN.ress").unwrap().data(),
            b"resource bytes"
        );
        assert_eq!(
            environment.resource_slice("CAB-main.resS", 2, 6).unwrap(),
            b"source"
        );
        assert_eq!(environment.find_serialized("cab-MAIN").unwrap().version, 22);

        let EnvironmentFile::Web {
            entries: web_entries,
            ..
        } = &environment.entries[0].file
        else {
            unreachable!();
        };
        let EnvironmentFile::Bundle {
            bundle,
            entries: bundle_entries,
        } = &web_entries[0].file
        else {
            unreachable!();
        };
        let resource = bundle_entries[1].file.as_resource().unwrap();
        let source_pointer = bundle.entries[1].data().as_ptr();
        assert_eq!(resource.data().as_ptr(), source_pointer);
        let serialized = bundle_entries[0].file.as_serialized().unwrap();
        assert_eq!(
            serialized.raw_bytes().as_ptr(),
            bundle.entries[0].data().as_ptr()
        );
        let store = environment.resource_store().unwrap();
        assert_eq!(
            store.find(b"CAB-main.resS").unwrap().data().as_ptr(),
            source_pointer
        );
    }

    #[test]
    fn non_serialized_name_collision_does_not_hide_an_asset_file() {
        let mut environment = Environment::new();
        environment.add_bytes("same.assets", minimal_v22()).unwrap();
        environment
            .add_bytes("same.assets", b"ordinary resource bytes".to_vec())
            .unwrap();

        assert_eq!(
            environment.find_file("same.assets").unwrap().kind(),
            FileKind::Resource
        );
        assert_eq!(
            environment.find_serialized("SAME.ASSETS").unwrap().version,
            22
        );
        assert_eq!(
            environment
                .find_serialized_mut("same.assets")
                .unwrap()
                .version,
            22
        );
    }

    #[test]
    fn external_resolution_stays_with_the_source_bundle() {
        let first = bundle_bytes(vec![
            BundleEntry::new(
                "main-a.assets",
                0,
                minimal_v22_with_externals(&["shared.assets"]),
            ),
            BundleEntry::new("shared.assets", 0, minimal_v22_with_version("2021.3.1f1")),
        ]);
        let second = bundle_bytes(vec![
            BundleEntry::new(
                "main-b.assets",
                0,
                minimal_v22_with_externals(&["SHARED.ASSETS"]),
            ),
            BundleEntry::new("shared.assets", 0, minimal_v22_with_version("2022.3.2f1")),
        ]);
        let missing_local_target = bundle_bytes(vec![BundleEntry::new(
            "main-c.assets",
            0,
            minimal_v22_with_externals(&["shared.assets"]),
        )]);

        let mut environment = Environment::from_named_bytes("first.bundle", first).unwrap();
        environment.add_bytes("second.bundle", second).unwrap();
        environment
            .add_bytes("third.bundle", missing_local_target)
            .unwrap();

        let source_a = environment
            .serialized_files()
            .find(|(entry, _)| entry.name == "main-a.assets")
            .map(|(_, file)| file)
            .unwrap();
        let source_b = environment
            .serialized_files()
            .find(|(entry, _)| entry.name == "main-b.assets")
            .map(|(_, file)| file)
            .unwrap();
        let source_c = environment
            .serialized_files()
            .find(|(entry, _)| entry.name == "main-c.assets")
            .map(|(_, file)| file)
            .unwrap();

        assert_eq!(
            environment
                .resolve_external(source_a, 1)
                .unwrap()
                .unity_version
                .as_str(),
            Some("2021.3.1f1")
        );
        assert_eq!(
            environment
                .resolve_external(source_b, 1)
                .unwrap()
                .unity_version
                .as_str(),
            Some("2022.3.2f1")
        );
        assert!(environment.resolve_external(source_c, 1).is_err());
    }

    #[test]
    fn external_resolution_uses_an_unambiguous_global_fallback() {
        let source_bundle = bundle_bytes(vec![BundleEntry::new(
            "main.assets",
            0,
            minimal_v22_with_externals(&["elsewhere.assets"]),
        )]);
        let target_bundle = bundle_bytes(vec![BundleEntry::new(
            "elsewhere.assets",
            0,
            minimal_v22_with_version("2020.3.9f1"),
        )]);
        let mut environment =
            Environment::from_named_bytes("source.bundle", source_bundle).unwrap();
        environment
            .add_bytes("target.bundle", target_bundle)
            .unwrap();
        let source = environment.find_serialized("main.assets").unwrap();

        assert_eq!(
            environment
                .resolve_external(source, 1)
                .unwrap()
                .unity_version
                .as_str(),
            Some("2020.3.9f1")
        );
    }

    #[test]
    fn bundle_engine_version_is_used_when_asset_metadata_omits_it() {
        let bundle = bundle_bytes(vec![BundleEntry::new(
            "CAB-versionless",
            0,
            minimal_v22_with_version(""),
        )]);
        let environment = Environment::from_named_bytes("version.bundle", bundle).unwrap();
        let file = environment.find_serialized("CAB-versionless").unwrap();
        assert!(file.unity_version.is_empty());
        let version = file.effective_unity_version().unwrap();
        assert_eq!((version.major, version.minor, version.build), (2022, 3, 62));
    }

    #[test]
    fn recursive_save_propagates_nested_resource_edits_and_names() {
        let bundle = bundle_bytes(vec![BundleEntry::new(
            "CAB-main.resS",
            7,
            b"old bytes".to_vec(),
        )]);
        let web = web_bytes("game.bundle", bundle, WebCompression::Gzip);
        let mut environment = Environment::from_named_bytes("build.data", web).unwrap();

        let EnvironmentFile::Web { entries, .. } = &mut environment.entries[0].file else {
            panic!("expected WebFile root")
        };
        let EnvironmentFile::Bundle { entries, .. } = &mut entries[0].file else {
            panic!("expected nested bundle")
        };
        entries[0].name = "renamed.resS".to_owned();
        entries[0]
            .file
            .as_resource_mut()
            .unwrap()
            .set_data(b"replacement resource".to_vec());

        let rebuilt = environment.save().unwrap();
        let reparsed = Environment::from_named_bytes("build.data", rebuilt).unwrap();
        assert_eq!(
            reparsed.find_resource("renamed.resS").unwrap().data(),
            b"replacement resource"
        );
        let EnvironmentFile::Web { web, entries } = &reparsed.entries[0].file else {
            panic!("expected rebuilt WebFile")
        };
        assert_eq!(web.compression, WebCompression::Gzip);
        let EnvironmentFile::Bundle { bundle, .. } = &entries[0].file else {
            panic!("expected rebuilt bundle")
        };
        assert_eq!(bundle.entries[0].flags, 7);
    }

    #[test]
    fn writable_cab_in_bundle_copies_flags_registers_external_and_round_trips() {
        let bundle = bundle_bytes(vec![
            BundleEntry::new("CAB-main", 1, minimal_v22()),
            BundleEntry::new("template.resS", 0x27, b"template".to_vec()),
        ]);
        let mut environment = Environment::from_named_bytes("game.bundle", bundle).unwrap();

        {
            let cab = environment
                .get_writable_cab_named("CAB-main", "CAB-edited.resS")
                .unwrap();
            assert_eq!(
                cab.archive_path.as_bytes(),
                b"archive:/CAB-main/CAB-edited.resS"
            );
            assert_eq!(cab.external_index, 0);
            assert_eq!(cab.file_id, 1);
            cab.resource.set_data(b"new streamed data".to_vec());
        }

        let serialized = environment.find_serialized("CAB-main").unwrap();
        assert_eq!(serialized.externals.len(), 1);
        assert_eq!(
            serialized.externals[0].path.as_bytes(),
            b"archive:/CAB-main/CAB-edited.resS"
        );
        let EnvironmentFile::Bundle { bundle, entries } = &environment.entries[0].file else {
            panic!("expected Bundle root")
        };
        assert_eq!(entries.len(), 3);
        assert_eq!(bundle.entries.len(), 3);
        assert_eq!(bundle.entries[2].flags, 0x27);

        let rebuilt = environment.save().unwrap();
        let reparsed = Environment::from_named_bytes("game.bundle", rebuilt).unwrap();
        assert_eq!(
            reparsed.find_resource("CAB-edited.resS").unwrap().data(),
            b"new streamed data"
        );
        let serialized = reparsed.find_serialized("CAB-main").unwrap();
        assert_eq!(serialized.externals.len(), 1);
        assert_eq!(
            serialized.externals[0].path.as_bytes(),
            b"archive:/CAB-main/CAB-edited.resS"
        );
        let EnvironmentFile::Bundle { bundle, .. } = &reparsed.entries[0].file else {
            panic!("expected reparsed Bundle root")
        };
        assert_eq!(bundle.entries[2].flags, 0x27);
    }

    #[test]
    fn writable_cab_in_webfile_uses_default_name_and_round_trips() {
        let web = WebFile::new(vec![WebFileEntry::new("CAB-web", minimal_v22())]);
        let bytes = web.repack(WebCompression::Gzip).unwrap();
        let mut environment = Environment::from_named_bytes("build.data", bytes).unwrap();

        {
            let cab = environment.get_writable_cab("cab-WEB").unwrap();
            assert_eq!(
                cab.archive_path.as_bytes(),
                b"archive:/CAB-web/CAB-EditedStream.resS"
            );
            cab.resource.set_data(b"web streamed data".to_vec());
        }

        let rebuilt = environment.save().unwrap();
        let reparsed = Environment::from_named_bytes("build.data", rebuilt).unwrap();
        assert_eq!(
            reparsed
                .find_resource(DEFAULT_WRITABLE_CAB_NAME)
                .unwrap()
                .data(),
            b"web streamed data"
        );
        let serialized = reparsed.find_serialized("CAB-web").unwrap();
        assert_eq!(serialized.externals.len(), 1);
        assert_eq!(
            serialized.externals[0].path.as_bytes(),
            b"archive:/CAB-web/CAB-EditedStream.resS"
        );
        let EnvironmentFile::Web { web, entries } = &reparsed.entries[0].file else {
            panic!("expected reparsed WebFile root")
        };
        assert_eq!(web.compression, WebCompression::Gzip);
        assert_eq!(web.entries.len(), 2);
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn writable_cab_reuses_resource_and_external_without_duplicates() {
        let bundle = bundle_bytes(vec![BundleEntry::new("CAB-main", 0, minimal_v22())]);
        let mut environment = Environment::from_named_bytes("game.bundle", bundle).unwrap();
        let loaded_nodes = environment.loaded_nodes();

        {
            let cab = environment
                .get_writable_cab_named("CAB-main", "shared.resS")
                .unwrap();
            cab.resource.set_data(b"first".to_vec());
        }
        let nodes_after_create = environment.loaded_nodes();
        assert_eq!(nodes_after_create, loaded_nodes + 1);

        {
            let cab = environment
                .get_writable_cab_named("cab-MAIN", "SHARED.resS")
                .unwrap();
            assert_eq!(cab.external_index, 0);
            assert_eq!(cab.file_id, 1);
            assert_eq!(cab.resource.data(), b"first");
            cab.resource.set_data(b"second".to_vec());
        }

        assert_eq!(environment.loaded_nodes(), nodes_after_create);
        let serialized = environment.find_serialized("CAB-main").unwrap();
        assert_eq!(serialized.externals.len(), 1);
        let EnvironmentFile::Bundle { bundle, entries } = &environment.entries[0].file else {
            panic!("expected Bundle root")
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(bundle.entries.len(), 2);
        assert_eq!(
            environment.find_resource("shared.resS").unwrap().data(),
            b"second"
        );

        let rebuilt = environment.save().unwrap();
        let reparsed = Environment::from_named_bytes("game.bundle", rebuilt).unwrap();
        assert_eq!(
            reparsed
                .find_serialized("CAB-main")
                .unwrap()
                .externals
                .len(),
            1
        );
        assert_eq!(
            reparsed.find_resource("shared.resS").unwrap().data(),
            b"second"
        );
    }

    #[test]
    fn writable_cab_limit_and_path_failures_are_transactional() {
        let bundle = bundle_bytes(vec![BundleEntry::new("CAB-main", 0, minimal_v22())]);
        let limits = Limits {
            max_bundle_entries: 1,
            ..Limits::default()
        };
        let mut environment =
            Environment::from_named_bytes_with_limits("game.bundle", bundle, limits).unwrap();
        let loaded_nodes = environment.loaded_nodes();

        assert!(matches!(
            environment.get_writable_cab_named("CAB-main", "new.resS"),
            Err(Error::LimitExceeded {
                kind: "writable CAB Bundle entry count",
                ..
            })
        ));
        assert!(matches!(
            environment.get_writable_cab_named("CAB-main", "../escape.resS"),
            Err(Error::InvalidPath(_))
        ));

        assert_eq!(environment.loaded_nodes(), loaded_nodes);
        assert!(environment.find_resource("new.resS").is_none());
        assert!(
            environment
                .find_serialized("CAB-main")
                .unwrap()
                .externals
                .is_empty()
        );
        let EnvironmentFile::Bundle { bundle, entries } = &environment.entries[0].file else {
            panic!("expected Bundle root")
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(bundle.entries.len(), 1);
    }

    #[test]
    fn recursive_save_rebuilds_zip_members() {
        let archive = zip_bytes(&[("nested/payload.resource", b"before")]);
        let mut environment = Environment::from_named_bytes("files.zip", archive).unwrap();
        let EnvironmentFile::Zip { entries } = &mut environment.entries[0].file else {
            panic!("expected ZIP root")
        };
        entries[0]
            .file
            .as_resource_mut()
            .unwrap()
            .set_data(b"after".to_vec());

        let rebuilt = environment.save().unwrap();
        let reparsed = Environment::from_named_bytes("files.zip", rebuilt).unwrap();
        assert_eq!(
            reparsed.find_resource("payload.resource").unwrap().data(),
            b"after"
        );
    }

    #[test]
    fn single_file_save_rejects_ambiguous_roots() {
        let mut environment = Environment::new();
        environment
            .add_bytes("one.resource", b"one".to_vec())
            .unwrap();
        environment
            .add_bytes("two.resource", b"two".to_vec())
            .unwrap();
        assert!(matches!(environment.save(), Err(Error::Parse(_))));
        assert_eq!(environment.save_all().unwrap().len(), 2);
    }

    #[test]
    fn detects_markerless_brotli_webdata_during_loading() {
        let compressed = web_bytes(
            "payload.resource",
            b"brotli resource".to_vec(),
            WebCompression::Brotli,
        );
        assert_eq!(
            detect_file_kind(&compressed, Some("build.data")),
            FileKind::Resource
        );

        let environment = Environment::from_named_bytes("build.data", compressed).unwrap();
        assert_eq!(environment.entries[0].kind(), FileKind::Web);
        assert_eq!(
            environment
                .find_resource("payload.resource")
                .unwrap()
                .data(),
            b"brotli resource"
        );
    }

    #[test]
    fn treats_non_web_gzip_as_a_resource() {
        let compressed = crate::compression::compress_gzip(b"not a web archive").unwrap();
        assert_eq!(detect_file_kind(&compressed, None), FileKind::Web);
        let environment = Environment::from_bytes(compressed.clone()).unwrap();
        let (_, resource) = environment.resources().next().unwrap();
        assert_eq!(resource.data(), compressed);
    }

    #[test]
    fn loads_zip_members_recursively() {
        let serialized = minimal_v22();
        let archive = zip_bytes(&[
            ("assets/CAB-main", serialized.as_slice()),
            ("data/main.resource", b"zip resource"),
        ]);
        let environment = Environment::from_named_bytes("application.apk", archive).unwrap();

        assert_eq!(environment.entries[0].kind(), FileKind::Zip);
        assert_eq!(environment.assets().count(), 1);
        assert_eq!(
            environment.find_resource("MAIN.resource").unwrap().data(),
            b"zip resource"
        );
    }

    #[test]
    fn rejects_unsafe_zip_paths() {
        for name in [
            "../outside",
            "/absolute",
            "C:\\outside",
            "safe/../../outside",
        ] {
            let archive = zip_bytes(&[(name, b"payload")]);
            assert!(matches!(
                Environment::from_named_bytes("unsafe.zip", archive),
                Err(Error::InvalidPath(_))
            ));
        }
    }

    #[test]
    fn enforces_zip_entry_and_nesting_limits() {
        let archive = zip_bytes(&[("one", b"1"), ("two", b"2")]);
        let limits = Limits {
            max_archive_entries: 1,
            ..Limits::default()
        };
        assert!(matches!(
            Environment::from_named_bytes_with_limits("limited.zip", archive, limits),
            Err(Error::LimitExceeded {
                kind: "ZIP entry count",
                ..
            })
        ));

        let mut nested = b"payload".to_vec();
        for index in 0..3 {
            nested = web_bytes(&format!("level-{index}.data"), nested, WebCompression::None);
        }
        let limits = Limits {
            max_type_tree_depth: 2,
            ..Limits::default()
        };
        assert!(matches!(
            Environment::from_named_bytes_with_limits("nested.data", nested, limits),
            Err(Error::LimitExceeded {
                kind: "environment nesting depth",
                ..
            })
        ));
    }

    #[test]
    fn joins_split_files_from_any_part_name() {
        let bytes = bundle_bytes(vec![BundleEntry::new(
            "payload.resource",
            0,
            b"split payload".to_vec(),
        )]);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "unityrs-environment-split-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let base = directory.join("archive.bundle");
        let midpoint = bytes.len() / 2;
        std::fs::write(split_part_path(&base, 0), &bytes[..midpoint]).unwrap();
        let second = split_part_path(&base, 1);
        std::fs::write(&second, &bytes[midpoint..]).unwrap();

        let loaded = Environment::load(&second);
        std::fs::remove_file(split_part_path(&base, 0)).unwrap();
        std::fs::remove_file(&second).unwrap();
        std::fs::remove_dir(&directory).unwrap();

        let environment = loaded.unwrap();
        assert_eq!(environment.entries[0].name, "archive.bundle");
        assert_eq!(
            environment
                .find_resource("payload.resource")
                .unwrap()
                .data(),
            b"split payload"
        );
    }

    #[test]
    fn direct_host_unityfs_load_preserves_lzma_bundle_children() {
        let directory = TestDirectory::new("seekable-lzma");
        let path = directory.path().join("streamed.bundle");
        let resource = (0..256 * 1024)
            .map(|index| ((index / 19) & 0xff) as u8)
            .collect::<Vec<_>>();
        let mut bundle = UnityBundle::new_unityfs(8, "5.x.x", "6000.0.68f1");
        bundle.entries = vec![
            BundleEntry::new("CAB-streamed", 4, minimal_v22()),
            BundleEntry::new("CAB-streamed.resS", 0, resource.clone()),
        ];
        bundle
            .reconfigure_packer(crate::bundle::BundlePacker::Lzma)
            .unwrap();
        let encoded = bundle.save().unwrap();
        let buffered = Environment::from_named_bytes("streamed.bundle", encoded.clone()).unwrap();
        std::fs::write(&path, encoded).unwrap();

        let environment = Environment::load(&path).unwrap();

        assert_eq!(environment.loaded_bytes(), buffered.loaded_bytes());
        assert_eq!(environment.loaded_nodes(), buffered.loaded_nodes());
        assert_eq!(environment.entries[0].name, "streamed.bundle");
        assert!(environment.find_serialized("CAB-streamed").is_some());
        assert_eq!(
            environment
                .find_resource("CAB-streamed.resS")
                .unwrap()
                .data(),
            resource
        );
    }

    #[test]
    fn direct_host_streaming_keeps_nested_bundles_on_buffered_child_path() {
        let directory = TestDirectory::new("seekable-nested");
        let path = directory.path().join("outer.bundle");
        let inner = bundle_bytes(vec![BundleEntry::new(
            "nested.resource",
            0,
            b"nested payload".to_vec(),
        )]);
        let mut outer = UnityBundle::new_unityfs(7, "2022.3.62f2", "2022.3.62f2");
        outer.entries = vec![BundleEntry::new("inner.bundle", 0, inner)];
        std::fs::write(&path, outer.save().unwrap()).unwrap();

        let environment = Environment::load(&path).unwrap();

        assert_eq!(
            environment.find_resource("nested.resource").unwrap().data(),
            b"nested payload"
        );
        let EnvironmentFile::Bundle { entries, .. } = &environment.entries[0].file else {
            panic!("expected streamed outer bundle")
        };
        assert!(matches!(entries[0].file, EnvironmentFile::Bundle { .. }));
    }

    #[test]
    fn direct_host_streaming_retries_malformed_unityfs_for_error_parity() {
        let directory = TestDirectory::new("seekable-malformed");
        let path = directory.path().join("truncated.bundle");
        let truncated = b"UnityFS\0\0\0\0\x08truncated".to_vec();
        std::fs::write(&path, &truncated).unwrap();

        let mut buffered = Environment::new();
        let expected = buffered
            .add_bytes("truncated.bundle", truncated)
            .unwrap_err();
        let actual = Environment::load(&path).unwrap_err();

        assert_eq!(
            std::mem::discriminant(&actual),
            std::mem::discriminant(&expected)
        );
        assert_eq!(actual.to_string(), expected.to_string());
    }

    #[test]
    fn direct_host_streaming_preserves_filename_limit_errors() {
        let directory = TestDirectory::new("seekable-name-limit");
        let path = directory.path().join("long.bundle");
        let encoded = bundle_bytes(vec![BundleEntry::new(
            "payload.resource",
            0,
            b"payload".to_vec(),
        )]);
        std::fs::write(&path, &encoded).unwrap();
        let limits = Limits {
            max_string_size: 4,
            ..Limits::default()
        };

        let expected =
            Environment::from_named_bytes_with_limits("long.bundle", encoded, limits).unwrap_err();
        let actual = Environment::load_with_limits(&path, limits).unwrap_err();

        assert_eq!(
            std::mem::discriminant(&actual),
            std::mem::discriminant(&expected)
        );
        assert_eq!(actual.to_string(), expected.to_string());
    }

    #[test]
    fn direct_host_streaming_honors_the_existing_environment_budget() {
        let directory = TestDirectory::new("seekable-budget");
        let path = directory.path().join("limited.bundle");
        let encoded = bundle_bytes(vec![BundleEntry::new(
            "payload.resource",
            0,
            vec![0x41; 64],
        )]);
        std::fs::write(&path, &encoded).unwrap();
        let limits = Limits {
            max_decompressed_size: encoded.len().saturating_add(31),
            ..Limits::default()
        };
        let mut environment = Environment::with_limits(limits);
        environment.add_bytes("seed.resource", vec![0; 32]).unwrap();
        let loaded_bytes = environment.loaded_bytes();
        let loaded_nodes = environment.loaded_nodes();

        let error = environment.load_path(&path).unwrap_err();

        assert!(matches!(
            error,
            Error::LimitExceeded {
                kind: "environment expanded byte count",
                ..
            }
        ));
        assert_eq!(environment.entries.len(), 1);
        assert_eq!(environment.loaded_bytes(), loaded_bytes);
        assert_eq!(environment.loaded_nodes(), loaded_nodes);
    }

    #[test]
    fn dependency_loading_recurses_matches_case_and_avoids_cycles_and_duplicates() {
        let directory = TestDirectory::new("recursive");
        let child_directory = directory.path().join("DePs/Sub");
        let grand_directory = directory.path().join("Elsewhere");
        std::fs::create_dir_all(&child_directory).unwrap();
        std::fs::create_dir_all(&grand_directory).unwrap();
        std::fs::write(
            child_directory.join("CHILD.Assets"),
            scalar_object_with_externals(42, &["GRAND.assets"]),
        )
        .unwrap();
        std::fs::write(
            grand_directory.join("grand.ASSETS"),
            scalar_object_with_externals(77, &["ROOT.assets"]),
        )
        .unwrap();

        let root =
            scalar_object_with_externals(1, &["deps\\sub\\child.assets", "DEPS/SUB/CHILD.ASSETS"]);
        let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
        let report = environment
            .load_dependencies_from(directory.path())
            .unwrap();

        assert!(report.is_complete());
        assert_eq!(report.loaded.len(), 2);
        assert!(report.unresolved.is_empty());
        assert_eq!(environment.serialized_files().count(), 3);
        assert_eq!(environment.assets().count(), 1);
        assert_eq!(environment.objects().count(), 1);
        assert_eq!(environment.object_refs().count(), 1);

        let root = environment.find_serialized("root.assets").unwrap();
        let child = environment.find_serialized("child.assets").unwrap();
        let grand = environment.find_serialized("GRAND.assets").unwrap();
        assert!(!root.is_dependency);
        assert!(child.is_dependency);
        assert!(grand.is_dependency);
        assert_eq!(
            PPtr::new(1, 42)
                .resolve(root, &environment)
                .unwrap()
                .info
                .path_id,
            42
        );

        let clone = environment.clone();
        assert_eq!(clone.assets().count(), 1);
        assert_eq!(clone.serialized_files().count(), 3);
        assert!(clone.find_serialized("child.assets").unwrap().is_dependency);
    }

    #[test]
    fn dependency_container_children_are_not_primary_but_remain_findable() {
        let directory = TestDirectory::new("dependency-bundle");
        let dependency = bundle_bytes(vec![
            BundleEntry::new("dependency.bundle", 0, scalar_object(42)),
            BundleEntry::new("dependency.resource", 0, b"dependency bytes".to_vec()),
        ]);
        std::fs::write(directory.path().join("dependency.bundle"), dependency).unwrap();

        let root = scalar_object_with_externals(1, &["dependency.bundle"]);
        let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
        let report = environment
            .load_dependencies_from(directory.path())
            .unwrap();

        assert!(report.is_complete());
        assert_eq!(report.loaded.len(), 1);
        assert_eq!(environment.serialized_files().count(), 2);
        assert_eq!(environment.primary_serialized_files().count(), 1);
        assert_eq!(environment.objects().count(), 1);
        assert!(
            environment
                .find_serialized("dependency.bundle")
                .unwrap()
                .is_dependency
        );
        assert_eq!(
            environment
                .find_resource("dependency.resource")
                .unwrap()
                .data(),
            b"dependency bytes"
        );

        environment
            .add_bytes("explicit.assets", scalar_object(99))
            .unwrap();
        assert_eq!(environment.assets().count(), 2);
        assert_eq!(environment.objects().count(), 2);
        assert!(
            !environment
                .find_serialized("explicit.assets")
                .unwrap()
                .is_dependency
        );
    }

    #[test]
    fn dependency_loading_resolves_numeric_bundle_by_internal_cab_name() {
        let directory = TestDirectory::new("internal-cab");
        let dependency = bundle_bytes(vec![BundleEntry::new("CAB-target", 4, scalar_object(42))]);
        std::fs::write(directory.path().join("123456"), dependency).unwrap();

        let root = scalar_object_with_externals(1, &["archive:/CAB-target/CAB-target"]);
        let mut environment = Environment::from_named_bytes("CAB-root", root).unwrap();
        let report = environment
            .load_dependencies_from(directory.path())
            .unwrap();

        assert!(report.is_complete());
        assert_eq!(report.loaded.len(), 1);
        assert_eq!(report.loaded[0].relative_path, PathBuf::from("123456"));
        let source = environment.find_serialized("CAB-root").unwrap();
        let resolved = PPtr::new(1, 42).resolve(source, &environment).unwrap();
        assert_eq!(resolved.info.path_id, 42);
        assert!(std::ptr::eq(
            resolved.file,
            environment.find_serialized("CAB-target").unwrap()
        ));
    }

    #[test]
    fn internal_cab_probe_reads_split_bundle_metadata_without_joining_payloads() {
        let directory = TestDirectory::new("split-internal-cab");
        let dependency = bundle_bytes(vec![BundleEntry::new(
            "CAB-split-target",
            4,
            scalar_object(42),
        )]);
        let midpoint = dependency.len() / 2;
        let base = directory.path().join("654321");
        std::fs::write(split_part_path(&base, 0), &dependency[..midpoint]).unwrap();
        std::fs::write(split_part_path(&base, 1), &dependency[midpoint..]).unwrap();

        let root = scalar_object_with_externals(1, &["archive:/CAB-split-target/CAB-split-target"]);
        let mut environment = Environment::from_named_bytes("CAB-root", root).unwrap();
        let report = environment
            .load_dependencies_from(directory.path())
            .unwrap();

        assert!(report.is_complete());
        assert_eq!(report.loaded.len(), 1);
        assert_eq!(report.loaded[0].relative_path, PathBuf::from("654321"));
        let source = environment.find_serialized("CAB-root").unwrap();
        assert_eq!(
            PPtr::new(1, 42)
                .resolve(source, &environment)
                .unwrap()
                .info
                .path_id,
            42
        );
    }

    #[test]
    fn ambiguous_internal_cab_names_remain_unresolved() {
        let directory = TestDirectory::new("ambiguous-internal-cab");
        for (filename, path_id) in [("100", 42), ("200", 77)] {
            let dependency = bundle_bytes(vec![BundleEntry::new(
                "CAB-shared",
                4,
                scalar_object(path_id),
            )]);
            std::fs::write(directory.path().join(filename), dependency).unwrap();
        }

        let root = scalar_object_with_externals(1, &["archive:/CAB-shared/CAB-shared"]);
        let mut environment = Environment::from_named_bytes("CAB-root", root).unwrap();
        let report = environment
            .load_dependencies_from(directory.path())
            .unwrap();

        assert!(report.loaded.is_empty());
        assert_eq!(report.unresolved.len(), 1);
        assert!(
            report.unresolved[0]
                .reason
                .contains("multiple bundle directories")
        );
        assert_eq!(environment.serialized_files().count(), 1);
    }

    #[test]
    fn direct_dependency_filename_precedes_an_internal_cab_alias() {
        let directory = TestDirectory::new("direct-before-internal-cab");
        let aliased = bundle_bytes(vec![BundleEntry::new("CAB-direct", 4, scalar_object(77))]);
        std::fs::write(directory.path().join("000000"), aliased).unwrap();
        std::fs::write(directory.path().join("CAB-direct"), scalar_object(42)).unwrap();

        let root = scalar_object_with_externals(1, &["archive:/CAB-direct/CAB-direct"]);
        let mut environment = Environment::from_named_bytes("CAB-root", root).unwrap();
        let report = environment
            .load_dependencies_from(directory.path())
            .unwrap();

        assert!(report.is_complete());
        assert_eq!(report.loaded.len(), 1);
        assert_eq!(report.loaded[0].relative_path, PathBuf::from("CAB-direct"));
        let source = environment.find_serialized("CAB-root").unwrap();
        assert_eq!(
            PPtr::new(1, 42)
                .resolve(source, &environment)
                .unwrap()
                .info
                .path_id,
            42
        );
    }

    #[test]
    fn failed_dependency_addition_keeps_primary_role_and_counters_transactional() {
        let mut environment =
            Environment::from_named_bytes("root.assets", scalar_object(1)).unwrap();
        let entry_count = environment.entries.len();
        let loaded_bytes = environment.loaded_bytes();
        let loaded_nodes = environment.loaded_nodes();
        let malformed = b"UnityFS\0".to_vec();

        assert!(
            environment
                .add_dependency_bytes("bad.bundle".to_owned(), malformed)
                .is_err()
        );
        assert_eq!(environment.entries.len(), entry_count);
        assert_eq!(environment.loaded_bytes(), loaded_bytes);
        assert_eq!(environment.loaded_nodes(), loaded_nodes);
        assert_eq!(environment.assets().count(), 1);
        assert!(
            !environment
                .find_serialized("root.assets")
                .unwrap()
                .is_dependency
        );
    }

    #[test]
    fn dependency_loading_joins_split_parts_from_any_requested_suffix() {
        let directory = TestDirectory::new("split");
        let parts_directory = directory.path().join("Parts");
        std::fs::create_dir_all(&parts_directory).unwrap();
        let child = minimal_v22();
        let midpoint = child.len() / 2;
        let base = parts_directory.join("child.assets");
        std::fs::write(&base, b"ordinary unsplit file").unwrap();
        std::fs::write(split_part_path(&base, 0), &child[..midpoint]).unwrap();
        std::fs::write(split_part_path(&base, 1), &child[midpoint..]).unwrap();

        let root = minimal_v22_with_externals(&["parts/CHILD.assets.split7"]);
        let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
        let report = environment
            .load_dependencies_from(directory.path())
            .unwrap();

        assert!(report.is_complete());
        assert_eq!(report.loaded.len(), 1);
        assert_eq!(
            report.loaded[0].relative_path,
            PathBuf::from("Parts/child.assets")
        );
        assert!(environment.find_serialized("child.assets").is_some());
    }

    #[test]
    fn malformed_split_and_missing_files_are_reported_without_partial_entries() {
        let directory = TestDirectory::new("unresolved");
        let child = minimal_v22();
        let midpoint = child.len() / 2;
        let base = directory.path().join("broken.assets");
        std::fs::write(split_part_path(&base, 0), &child[..midpoint]).unwrap();
        std::fs::write(split_part_path(&base, 2), &child[midpoint..]).unwrap();

        let root = minimal_v22_with_externals(&["broken.assets", "missing.assets"]);
        let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
        let loaded_bytes = environment.loaded_bytes();
        let loaded_nodes = environment.loaded_nodes();
        let report = environment
            .load_dependencies_from(directory.path())
            .unwrap();

        assert_eq!(report.loaded.len(), 0);
        assert_eq!(report.unresolved.len(), 2);
        assert!(report.unresolved[0].reason.contains("split1"));
        assert!(report.unresolved[1].reason.contains("not found"));
        assert_eq!(environment.entries.len(), 1);
        assert_eq!(environment.loaded_bytes(), loaded_bytes);
        assert_eq!(environment.loaded_nodes(), loaded_nodes);
    }

    #[cfg(unix)]
    #[test]
    fn dependency_loading_does_not_follow_symlinks_or_parent_paths() {
        use std::os::unix::fs::symlink;

        let parent = TestDirectory::new("symlink-parent");
        let directory = parent.path().join("allowed");
        std::fs::create_dir(&directory).unwrap();
        let outside = parent.path().join("outside.assets");
        std::fs::write(&outside, minimal_v22()).unwrap();
        symlink(&outside, directory.join("linked.assets")).unwrap();

        let root = minimal_v22_with_externals(&["linked.assets", "../outside.assets"]);
        let mut environment = Environment::from_named_bytes("root.assets", root).unwrap();
        let report = environment.load_dependencies_from(&directory).unwrap();

        assert_eq!(report.loaded.len(), 0);
        assert_eq!(report.unresolved.len(), 2);
        assert_eq!(environment.entries.len(), 1);
    }

    #[test]
    fn dependency_and_resource_discovery_skip_indexing_without_references() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let missing = std::env::temp_dir().join(format!(
            "unityrs-unused-discovery-root-{}-{nonce}",
            std::process::id()
        ));
        let mut environment = Environment::from_named_bytes("root.assets", minimal_v22()).unwrap();

        let dependencies = environment.load_dependencies_from(&missing).unwrap();
        assert!(dependencies.loaded.is_empty());
        assert!(dependencies.unresolved.is_empty());
        assert_eq!(
            environment.load_streamed_resources_from(&missing).unwrap(),
            0
        );
    }

    #[test]
    fn dependency_recursion_honors_the_depth_limit() {
        let directory = TestDirectory::new("depth");
        std::fs::write(
            directory.path().join("child.assets"),
            minimal_v22_with_externals(&["grand.assets"]),
        )
        .unwrap();
        std::fs::write(directory.path().join("grand.assets"), minimal_v22()).unwrap();
        let limits = Limits {
            max_type_tree_depth: 2,
            ..Limits::default()
        };
        let root = minimal_v22_with_externals(&["child.assets"]);
        let mut environment =
            Environment::from_named_bytes_with_limits("root.assets", root, limits).unwrap();
        let error = environment
            .load_dependencies_from(directory.path())
            .unwrap_err();
        assert!(matches!(
            error,
            Error::LimitExceeded {
                kind: "dependency recursion depth",
                ..
            }
        ));
    }

    #[test]
    fn retained_memory_source_loads_references_on_demand_and_refreshes_after_mutation() {
        let child = scalar_object_with_externals(42, &["GRAND.assets"]);
        let midpoint = child.len() / 2;
        let root = streamed_root(
            &["deps\\CHILD.assets.split7"],
            "archive:/payloads/Main.resS",
        );
        let filesystem = MemoryFileSystem::new([
            ("Catalog/Data/Main.assets", root),
            (
                "Catalog/Deps/child.AsSeTs.split0",
                child[..midpoint].to_vec(),
            ),
            (
                "Catalog/Deps/child.AsSeTs.split1",
                child[midpoint..].to_vec(),
            ),
            ("Catalog/Streams/Main.resource", b"stream payload".to_vec()),
            (
                "Catalog/Streams/Later.assets.resS",
                b"later stream payload".to_vec(),
            ),
            ("Catalog/Elsewhere/grand.AsSeTs", scalar_object(77)),
            ("Catalog/Late.assets", scalar_object(99)),
            ("Catalog/unreferenced.bin", b"must stay unread".to_vec()),
        ])
        .unwrap();
        let counting = CountingMemoryFileSystem::new(filesystem);
        let reads = counting.clone();
        let mut environment = Environment::from_filesystem_at_root(
            Arc::new(counting),
            "Catalog",
            "Catalog/Data/Main.assets",
        )
        .unwrap();

        assert_eq!(environment.source_root(), Some("Catalog"));
        assert_eq!(environment.source_path(), Some("Catalog/Data/Main.assets"));
        assert_eq!(environment.entries.len(), 1);
        assert_eq!(reads.reads(), vec!["Catalog/Data/Main.assets"]);

        let report = environment.refresh_source().unwrap();
        assert!(report.is_complete());
        assert_eq!(report.dependencies.loaded.len(), 2);
        assert_eq!(report.loaded_resources, 1);
        assert_eq!(environment.serialized_files().count(), 3);
        assert_eq!(environment.assets().count(), 1);
        assert_eq!(environment.objects().count(), 1);
        assert_eq!(environment.object_refs().count(), 1);
        assert!(
            !environment
                .find_serialized("Main.assets")
                .unwrap()
                .is_dependency
        );
        assert!(
            environment
                .find_serialized("child.assets")
                .unwrap()
                .is_dependency
        );
        assert!(
            environment
                .find_serialized("grand.assets")
                .unwrap()
                .is_dependency
        );
        assert_eq!(
            environment.find_resource("main.resource").unwrap().data(),
            b"stream payload"
        );
        let after_first_refresh = reads.reads();
        assert!(after_first_refresh.contains(&"Catalog/Deps/child.AsSeTs.split0".to_owned()));
        assert!(after_first_refresh.contains(&"Catalog/Deps/child.AsSeTs.split1".to_owned()));
        assert!(after_first_refresh.contains(&"Catalog/Streams/Main.resource".to_owned()));
        assert!(after_first_refresh.contains(&"Catalog/Elsewhere/grand.AsSeTs".to_owned()));
        assert!(!after_first_refresh.contains(&"Catalog/Late.assets".to_owned()));
        assert!(!after_first_refresh.contains(&"Catalog/Streams/Later.assets.resS".to_owned()));
        assert!(!after_first_refresh.contains(&"Catalog/unreferenced.bin".to_owned()));

        let source = environment.find_serialized("Main.assets").unwrap();
        let resolved = PPtr::new(1, 42).resolve(source, &environment).unwrap();
        assert_eq!(resolved.info.path_id, 42);

        environment
            .find_serialized_mut("Main.assets")
            .unwrap()
            .externals
            .push(FileIdentifier {
                temp_empty: Some("".into()),
                guid: Some([0; 16]),
                kind: Some(0),
                path: "LATE.ASSETS".into(),
            });
        environment
            .find_serialized_mut("Main.assets")
            .unwrap()
            .write_object_value(
                1,
                &Value::Struct(vec![Field::new(
                    "m_Resource",
                    Value::Struct(vec![Field::new(
                        "m_Source",
                        Value::String("archive:/payloads/Later.bin".into()),
                    )]),
                )]),
            )
            .unwrap();
        let second = environment.load_missing_from_source().unwrap();
        assert!(second.is_complete());
        assert_eq!(second.dependencies.loaded.len(), 1);
        assert_eq!(second.loaded_resources, 1);
        assert!(environment.find_serialized("late.assets").is_some());
        assert!(
            environment
                .find_serialized("late.assets")
                .unwrap()
                .is_dependency
        );
        assert_eq!(environment.assets().count(), 1);
        assert_eq!(environment.objects().count(), 1);
        assert_eq!(
            environment
                .find_resource("Later.assets.resS")
                .unwrap()
                .data(),
            b"later stream payload"
        );
        assert!(reads.reads().contains(&"Catalog/Late.assets".to_owned()));

        let saved = environment.save().unwrap();
        let saved = SerializedFile::from_bytes(saved).unwrap();
        assert_eq!(saved.objects.len(), 1);
        assert_eq!(saved.externals.len(), 2);
    }

    #[test]
    fn retained_memory_source_opens_primary_split_group_from_any_part() {
        let root = streamed_root(&[], "");
        let midpoint = root.len() / 2;
        let filesystem = MemoryFileSystem::new([
            ("game/root.assets.split0", root[..midpoint].to_vec()),
            ("game/root.assets.split1", root[midpoint..].to_vec()),
        ])
        .unwrap();
        let environment =
            Environment::from_filesystem(Arc::new(filesystem), "game/root.assets.split1").unwrap();

        assert_eq!(environment.source_path(), Some("game/root.assets"));
        assert_eq!(environment.entries[0].name, "root.assets");
        assert_eq!(environment.serialized_files().count(), 1);
        assert!(SerializedFile::from_bytes(environment.save().unwrap()).is_ok());
    }

    #[test]
    fn retained_memory_source_enforces_catalog_limits() {
        let filesystem = MemoryFileSystem::new([
            ("catalog/root.assets", minimal_v22()),
            ("catalog/a.bin", vec![1]),
            ("catalog/b.bin", vec![2]),
        ])
        .unwrap();
        let limits = Limits {
            max_archive_entries: 2,
            ..Limits::default()
        };
        let mut environment = Environment::from_filesystem_with_limits(
            Arc::new(filesystem),
            "catalog/root.assets",
            limits,
        )
        .unwrap();
        assert!(matches!(
            environment.refresh_source(),
            Err(Error::LimitExceeded { .. })
        ));
    }

    #[test]
    fn retained_typetree_generator_attaches_to_files_loaded_later() {
        let (fixture, generated_tree) = v22_with_monobehaviour_and_script();
        let mut static_generator = crate::typetree_generator::StaticTypeTreeGenerator::new();
        static_generator.insert("Assembly-CSharp.dll", "Game.Player.Stats", generated_tree);
        let static_generator: Arc<dyn TypeTreeGenerator> = Arc::new(static_generator);
        let mut environment = Environment::new();
        let initial = environment
            .set_type_tree_generator(Arc::clone(&static_generator))
            .unwrap();
        assert!(initial.generated.is_empty());
        assert!(initial.failures.is_empty());

        environment.add_bytes("scripts.assets", fixture).unwrap();
        let (_, file) = environment.serialized_files().next().unwrap();
        assert!(
            file.types[0]
                .fallback_tree
                .as_ref()
                .unwrap()
                .root()
                .unwrap()
                .children
                .iter()
                .any(|node| node.name_is("health"))
        );
        let value = file.read_object_value(1).unwrap();
        assert_eq!(value.get("health").and_then(Value::as_i64), Some(42));

        let repeated = environment
            .populate_monobehaviour_type_trees(static_generator.as_ref())
            .unwrap();
        assert!(repeated.generated.is_empty());
        assert_eq!(repeated.embedded_or_custom, 1);
    }

    #[test]
    fn retained_source_refresh_applies_configured_typetree_generator_to_dependencies() {
        let (fixture, generated_tree) = v22_with_monobehaviour_and_script();
        let filesystem = MemoryFileSystem::new([
            (
                "catalog/root.assets",
                minimal_v22_with_externals(&["scripts.assets"]),
            ),
            ("catalog/scripts.assets", fixture),
        ])
        .unwrap();
        let mut environment = Environment::from_filesystem_at_root(
            Arc::new(filesystem),
            "catalog",
            "catalog/root.assets",
        )
        .unwrap();
        let mut static_generator = crate::typetree_generator::StaticTypeTreeGenerator::new();
        static_generator.insert("Assembly-CSharp", "Game.Player.Stats", generated_tree);
        environment
            .set_type_tree_generator(Arc::new(static_generator))
            .unwrap();

        let refresh = environment.refresh_source().unwrap();
        assert_eq!(refresh.dependencies.loaded.len(), 1);
        let file = environment.find_serialized("scripts.assets").unwrap();
        let value = file.read_object_value(1).unwrap();
        assert_eq!(value.get("health").and_then(Value::as_i64), Some(42));
    }

    #[test]
    fn typetree_generation_reports_resolved_identity_when_schema_is_missing() {
        let (fixture, _) = v22_with_monobehaviour_and_script();
        let mut environment = Environment::from_named_bytes("scripts.assets", fixture).unwrap();
        let report = environment
            .set_type_tree_generator(Arc::new(
                crate::typetree_generator::StaticTypeTreeGenerator::new(),
            ))
            .unwrap();

        assert_eq!(report.failures.len(), 1);
        assert_eq!(
            report.failures[0].script,
            Some(MonoScriptIdentity::new(
                "Assembly-CSharp",
                "Game.Player",
                "Stats"
            ))
        );
        assert!(report.failures[0].message.contains("returned no schema"));
    }

    #[test]
    fn typetree_generation_recognizes_legacy_negative_script_type_ids() {
        let (fixture, generated_tree) = v22_with_monobehaviour_and_script();
        let mut environment = Environment::from_named_bytes("legacy.assets", fixture).unwrap();
        let EnvironmentFile::Serialized(file) = &mut environment.entries[0].file else {
            panic!("fixture was not parsed as a SerializedFile");
        };
        // Before format 16, script type IDs are negative while their objects
        // still use class 114.
        file.types[0].class_id = -7;

        let mut static_generator = crate::typetree_generator::StaticTypeTreeGenerator::new();
        static_generator.insert("Assembly-CSharp", "Game.Player.Stats", generated_tree);
        let report = environment
            .set_type_tree_generator(Arc::new(static_generator))
            .unwrap();
        assert_eq!(report.generated.len(), 1);
        assert!(report.failures.is_empty());
        assert_eq!(
            report.generated[0].script,
            MonoScriptIdentity::new("Assembly-CSharp", "Game.Player", "Stats")
        );
    }

    #[test]
    fn enforces_total_expanded_byte_budget() {
        let bundle = bundle_bytes(vec![BundleEntry::new("large.resource", 0, vec![0x41; 64])]);
        let limits = Limits {
            max_decompressed_size: bundle.len().saturating_add(32),
            ..Limits::default()
        };
        assert!(matches!(
            Environment::from_named_bytes_with_limits("limited.bundle", bundle, limits),
            Err(Error::LimitExceeded {
                kind: "environment expanded byte count",
                ..
            })
        ));
    }

    #[test]
    fn enforces_top_level_name_limit() {
        let limits = Limits {
            max_string_size: 3,
            ..Limits::default()
        };
        assert!(matches!(
            Environment::from_named_bytes_with_limits("four", b"data".to_vec(), limits),
            Err(Error::LimitExceeded {
                kind: "environment file name length",
                ..
            })
        ));
    }

    proptest! {
        #[test]
        fn arbitrary_short_inputs_do_not_panic(data in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = detect_file_kind(&data, Some("fuzz.data"));
            let mut limits = Limits::conservative();
            limits.max_input_size = 1024;
            limits.max_decompressed_size = 4096;
            limits.max_collection_len = 64;
            limits.max_archive_entries = 64;
            let _ = Environment::from_named_bytes_with_limits("fuzz.data", data, limits);
        }
    }
}
