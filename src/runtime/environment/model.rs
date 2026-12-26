//! Environment entries, resource handles and load reports.

use super::{
    Arc, Error, Limits, PathBuf, Range, Result, SerializedFile, UnityBundle, UnityString, WebFile,
    fmt, save_environment_file,
};

/// Default name for the writable streamed-resource CAB created by
/// [`Environment::get_writable_cab`](crate::environment::Environment::get_writable_cab). Pass your own name to
/// [`Environment::get_writable_cab_named`](crate::environment::Environment::get_writable_cab_named).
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
    pub(super) data: Arc<Vec<u8>>,
    pub(super) range: Range<usize>,
    changed: bool,
}

impl ResourceFile {
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            range: 0..data.len(),
            data: Arc::new(data),
            changed: false,
        }
    }

    pub(super) fn from_shared(data: Arc<Vec<u8>>, range: Range<usize>) -> Result<Self> {
        if data.get(range.clone()).is_none() {
            return Err(Error::stream(format!(
                "environment resource range {}..{} exceeds {} bytes",
                range.start,
                range.end,
                data.len()
            )));
        }
        Ok(Self {
            data,
            range,
            changed: false,
        })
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
        self.changed = true;
    }

    pub fn is_changed(&self) -> bool {
        self.changed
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

/// Result of refreshing an [`AssetFileSystem`](crate::filesystem::AssetFileSystem)-backed environment.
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
