//! File discovery over host and virtual asset sources.
//!
//! Logical paths use `/` separators and are independent of host filesystem
//! paths.

use crate::error::{Error, Result};
use crate::limits::Limits;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use walkdir::WalkDir;

/// A named file source used by [`crate::Environment`].
pub trait AssetFileSystem: Send + Sync {
    /// Reads a logical path. Returns `Ok(None)` when it does not exist.
    fn read(&self, path: &str, max_size: usize) -> Result<Option<Vec<u8>>>;

    /// Recursively lists logical paths below `directory`.
    fn list(&self, directory: &str, limits: Limits) -> Result<Vec<String>>;
}

/// An immutable in-memory file source.
#[derive(Debug, Clone, Default)]
pub struct MemoryFileSystem {
    files: Arc<BTreeMap<String, Vec<u8>>>,
}

impl MemoryFileSystem {
    pub fn new<I, N>(files: I) -> Result<Self>
    where
        I: IntoIterator<Item = (N, Vec<u8>)>,
        N: Into<String>,
    {
        let mut output = BTreeMap::new();
        for (name, data) in files {
            let name = normalize_logical_path(&name.into())?;
            if name.is_empty() {
                return Err(Error::parse("virtual filesystem path is empty"));
            }
            output.insert(name, data);
        }
        Ok(Self {
            files: Arc::new(output),
        })
    }

    pub fn files(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.files
    }
}

impl AssetFileSystem for MemoryFileSystem {
    fn read(&self, path: &str, max_size: usize) -> Result<Option<Vec<u8>>> {
        let path = normalize_logical_path(path)?;
        let Some(data) = self.files.get(&path) else {
            return Ok(None);
        };
        if data.len() > max_size {
            return Err(Error::limit("virtual file size", data.len(), max_size));
        }
        let mut output = Vec::new();
        output
            .try_reserve_exact(data.len())
            .map_err(|_| Error::Allocation {
                kind: "virtual file data",
                requested: data.len(),
            })?;
        output.extend_from_slice(data);
        Ok(Some(output))
    }

    fn list(&self, directory: &str, limits: Limits) -> Result<Vec<String>> {
        let directory = normalize_logical_directory(directory)?;
        let mut output = Vec::new();
        for path in self.files.keys() {
            if !logical_path_is_below(path, &directory) {
                continue;
            }
            if output.len() >= limits.max_archive_entries {
                return Err(Error::limit(
                    "virtual filesystem entry count",
                    output.len().saturating_add(1),
                    limits.max_archive_entries,
                ));
            }
            output.try_reserve(1).map_err(|_| Error::Allocation {
                kind: "virtual filesystem paths",
                requested: output.len().saturating_add(1),
            })?;
            output.push(path.clone());
        }
        Ok(output)
    }
}

/// A host-filesystem source rooted at a canonical directory.
///
/// Logical paths are relative to the root. Symlinks and paths that escape the
/// root are rejected.
#[derive(Debug, Clone)]
pub struct LocalFileSystem {
    root: PathBuf,
}

impl LocalFileSystem {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let metadata = fs::symlink_metadata(root)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(Error::InvalidPath(root.to_path_buf()));
        }
        Ok(Self {
            root: fs::canonicalize(root)?,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, logical_path: &str) -> Result<PathBuf> {
        let logical_path = normalize_logical_path(logical_path)?;
        if logical_path.is_empty() {
            return Err(Error::parse("filesystem path is empty"));
        }
        let path = self.root.join(logical_path);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error.into()),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(Error::InvalidPath(path));
        }
        let canonical = fs::canonicalize(&path)?;
        if !canonical.starts_with(&self.root) {
            return Err(Error::InvalidPath(path));
        }
        Ok(canonical)
    }
}

impl AssetFileSystem for LocalFileSystem {
    fn read(&self, path: &str, max_size: usize) -> Result<Option<Vec<u8>>> {
        let path = self.resolve(path)?;
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let size = usize::try_from(metadata.len()).map_err(|_| Error::Overflow("file size"))?;
        if size > max_size {
            return Err(Error::limit("file size", size, max_size));
        }
        let data = fs::read(path)?;
        if data.len() > max_size {
            return Err(Error::limit("file size", data.len(), max_size));
        }
        Ok(Some(data))
    }

    fn list(&self, directory: &str, limits: Limits) -> Result<Vec<String>> {
        let directory = normalize_logical_directory(directory)?;
        let physical = if directory.is_empty() {
            self.root.clone()
        } else {
            self.root.join(&directory)
        };
        let metadata = fs::symlink_metadata(&physical)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(Error::InvalidPath(physical));
        }

        let maximum_depth = limits.max_type_tree_depth.min(64).saturating_add(1);
        let mut output = Vec::new();
        for result in WalkDir::new(&physical)
            .follow_links(false)
            .max_depth(maximum_depth)
            .into_iter()
            .filter_entry(|entry| entry.depth() == 0 || !entry.file_type().is_symlink())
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
            if output.len() >= limits.max_archive_entries {
                return Err(Error::limit(
                    "filesystem entry count",
                    output.len().saturating_add(1),
                    limits.max_archive_entries,
                ));
            }
            let canonical = fs::canonicalize(entry.path())?;
            if !canonical.starts_with(&self.root) {
                return Err(Error::InvalidPath(entry.into_path()));
            }
            let relative = canonical
                .strip_prefix(&self.root)
                .map_err(|_| Error::InvalidPath(canonical.clone()))?;
            let logical = relative
                .components()
                .filter_map(|component| match component {
                    Component::Normal(value) => Some(value.to_string_lossy()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            if logical.len() > limits.max_string_size {
                return Err(Error::limit(
                    "filesystem logical path",
                    logical.len(),
                    limits.max_string_size,
                ));
            }
            output.try_reserve(1).map_err(|_| Error::Allocation {
                kind: "filesystem paths",
                requested: output.len().saturating_add(1),
            })?;
            output.push(logical);
        }
        output.sort_unstable();
        Ok(output)
    }
}

pub(crate) fn normalize_logical_path(path: &str) -> Result<String> {
    let path = path.replace('\\', "/");
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(Error::parse(format!(
                        "logical path escapes its source root: {path:?}"
                    )));
                }
            }
            value => parts.push(value),
        }
    }
    Ok(parts.join("/"))
}

pub(crate) fn logical_parent(path: &str) -> Result<String> {
    let path = normalize_logical_path(path)?;
    Ok(path
        .rsplit_once('/')
        .map_or_else(String::new, |(parent, _)| parent.to_owned()))
}

pub(crate) fn logical_basename(path: &str) -> Result<&str> {
    let path = path.trim_end_matches(['/', '\\']);
    path.rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| Error::parse("logical path has no filename"))
}

fn normalize_logical_directory(directory: &str) -> Result<String> {
    normalize_logical_path(directory.trim_end_matches(['/', '\\']))
}

fn logical_path_is_below(path: &str, directory: &str) -> bool {
    directory.is_empty()
        || path == directory
        || path
            .strip_prefix(directory)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_filesystem_normalizes_and_bounds_reads() {
        let filesystem = MemoryFileSystem::new([
            ("assets\\main.assets", vec![1, 2, 3]),
            ("assets/main.resS", vec![4, 5]),
            ("other.bin", vec![6]),
        ])
        .unwrap();
        assert_eq!(
            filesystem.read("assets/./main.assets", 3).unwrap(),
            Some(vec![1, 2, 3])
        );
        assert!(matches!(
            filesystem.read("assets/main.assets", 2),
            Err(Error::LimitExceeded { .. })
        ));
        assert_eq!(
            filesystem.list("assets", Limits::default()).unwrap(),
            vec!["assets/main.assets", "assets/main.resS"]
        );
    }

    #[test]
    fn logical_paths_cannot_escape_the_source_root() {
        assert_eq!(normalize_logical_path("a/b/../c").unwrap(), "a/c");
        assert!(normalize_logical_path("../secret").is_err());
        assert!(normalize_logical_path("a/../../secret").is_err());
        assert_eq!(logical_parent("a/b/file.assets").unwrap(), "a/b");
        assert_eq!(logical_basename("a\\b/file.assets").unwrap(), "file.assets");
    }
}
