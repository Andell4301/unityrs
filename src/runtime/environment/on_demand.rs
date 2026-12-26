//! Explicit, single-reference loads from a selected host or logical root.

use super::dependencies::dependency_basename;
use super::resources::streamed_resource_candidates;
use super::{
    CompressionCodecRegistry, DependencyCandidateMatch, DependencyFileIndex, Environment,
    EnvironmentEntry, EnvironmentFile, Error, FileKind, LogicalDependencyFileIndex, PPtr, Path,
    ResourceFile, Result, UnityString, normalize_dependency_relative, parse_entry, simplify_name,
};
use crate::reference::ResolvedObject;

// An archive prefix can refer to a CAB inside an unrelated bundle. A
// directory on an ordinary relative path, however, disambiguates siblings.
fn require_relative_path(name: &str, relative: &str) -> bool {
    relative.contains('/') && !name.to_ascii_lowercase().starts_with("archive:")
}

impl Environment {
    /// Resolves one pointer, searching below `directory` only if its external
    /// file is missing. An exact source path wins over a unique basename.
    /// A successful lookup keeps the dependency loaded, without following its
    /// own external references.
    pub fn resolve_pptr_from(
        &mut self,
        source_name: &str,
        pointer: PPtr,
        directory: impl AsRef<Path>,
    ) -> Result<ResolvedObject<'_>> {
        self.resolve_pptr_on_demand(source_name, pointer, Some(directory.as_ref()))
    }

    /// Like [`Self::resolve_pptr_from`], using the filesystem and search root
    /// retained by [`Self::from_filesystem`] or [`Self::from_filesystem_at_root`].
    pub fn resolve_pptr_from_source(
        &mut self,
        source_name: &str,
        pointer: PPtr,
    ) -> Result<ResolvedObject<'_>> {
        self.resolve_pptr_on_demand(source_name, pointer, None)
    }

    fn resolve_pptr_on_demand(
        &mut self,
        source_name: &str,
        pointer: PPtr,
        directory: Option<&Path>,
    ) -> Result<ResolvedObject<'_>> {
        // New roots append to the traversal. Remember the original ordinal
        // even if the incoming bundle contains another file of the same name.
        let (ordinal, (_, source)) = {
            let name = simplify_name(source_name);
            let relative = normalize_dependency_relative(source_name);
            let exact = |entry: &EnvironmentEntry| {
                relative.is_some() && normalize_dependency_relative(&entry.name) == relative
            };
            let has_exact = self.serialized_files().any(|(entry, _)| exact(entry));
            let mut matches = self
                .serialized_files()
                .enumerate()
                .filter(|(_, (entry, _))| {
                    if has_exact {
                        exact(entry)
                    } else {
                        simplify_name(&entry.name) == name
                    }
                });
            let source = matches.next().ok_or_else(|| {
                Error::stream(format!("source asset {source_name:?} is not loaded"))
            })?;
            if matches.next().is_some() {
                return Err(Error::stream(format!(
                    "source asset {source_name:?} is ambiguous"
                )));
            }
            source
        };
        if !pointer.is_null() && pointer.file_id > 0 {
            let index = usize::try_from(pointer.file_id - 1)
                .map_err(|_| Error::Overflow("external file ID"))?;
            let external = source.externals.get(index).ok_or_else(|| {
                Error::stream(format!("invalid PPtr file ID {}", pointer.file_id))
            })?;
            if external.path.len() > self.limits.max_string_size {
                return Err(Error::limit(
                    "dependency path length",
                    external.path.len(),
                    self.limits.max_string_size,
                ));
            }
            let basename = dependency_basename(external.path.as_bytes())
                .ok_or_else(|| Error::stream("dependency path is empty"))?;
            let path = external.path.to_string_lossy();
            let relative = normalize_dependency_relative(&path)
                .ok_or_else(|| Error::stream("invalid dependency path"))?;
            let exact = require_relative_path(&path, &relative);
            // An ambiguous target already in memory must remain ambiguous.
            let basename = simplify_name(&basename);
            if !self.serialized_files().any(|(entry, file)| {
                !std::ptr::eq(file, source)
                    && if exact {
                        normalize_dependency_relative(&entry.name).as_ref() == Some(&relative)
                    } else {
                        simplify_name(&entry.name) == basename
                    }
            }) {
                let path = external.path.clone();
                self.load_one(directory, &[path], FileKind::Serialized, exact, |env| {
                    env.resolve_at(ordinal, pointer).map(|_| ())
                })?;
            }
        }
        self.resolve_at(ordinal, pointer)
    }

    fn resolve_at(&self, ordinal: usize, pointer: PPtr) -> Result<ResolvedObject<'_>> {
        let (_, source) = self
            .serialized_files()
            .nth(ordinal)
            .ok_or_else(|| Error::stream("source asset disappeared during resolution"))?;
        pointer.resolve(source, self)
    }

    /// Borrows a resource range, loading just the matching file below
    /// `directory` if needed. Tries Unity's common streamed-resource suffixes.
    pub fn resource_slice_from(
        &mut self,
        name: &str,
        offset: u64,
        size: usize,
        directory: impl AsRef<Path>,
    ) -> Result<&[u8]> {
        self.resource_slice_on_demand(name, offset, size, Some(directory.as_ref()))
    }

    /// Like [`Self::resource_slice_from`], using the retained filesystem root.
    pub fn resource_slice_from_source(
        &mut self,
        name: &str,
        offset: u64,
        size: usize,
    ) -> Result<&[u8]> {
        self.resource_slice_on_demand(name, offset, size, None)
    }

    fn resource_slice_on_demand(
        &mut self,
        name: &str,
        offset: u64,
        size: usize,
        directory: Option<&Path>,
    ) -> Result<&[u8]> {
        if name.len() > self.limits.max_string_size {
            return Err(Error::limit(
                "resource path",
                name.len(),
                self.limits.max_string_size,
            ));
        }
        if name.is_empty() || name.ends_with(['/', '\\']) {
            return Err(Error::stream("resource path has no filename"));
        }
        let relative = normalize_dependency_relative(name)
            .ok_or_else(|| Error::stream("invalid resource path"))?;
        let (parent, base) = relative.rsplit_once('/').unwrap_or(("", &relative));
        let mut limits = self.limits;
        limits.max_string_size = limits
            .max_string_size
            .saturating_sub(relative.len() - base.len());
        let mut names = streamed_resource_candidates(base.as_bytes(), limits)?;
        // Keep an explicit .splitN request when choosing between an
        // unsplit file and its split group in the source index.
        if let Some(first) = names.first_mut() {
            *first = name.into();
        }
        // Preserve the directory for alternate suffixes too.
        if !parent.is_empty() {
            for alias in names.iter_mut().skip(1) {
                *alias = format!("{parent}/{}", alias.to_string_lossy()).into();
            }
        }
        let fallback = !require_relative_path(name, &relative);
        if self.requested_resource(&names, fallback).is_none() {
            self.load_one(directory, &names, FileKind::Resource, !fallback, |env| {
                let found = env
                    .requested_resource(&names, fallback)
                    .ok_or_else(|| Error::stream("expected a matching resource file"))?;
                found.slice(name, offset, size).map(|_| ())
            })?;
        }
        self.requested_resource(&names, fallback)
            .ok_or_else(|| Error::stream("resource disappeared during lookup"))?
            .slice(name, offset, size)
    }

    fn requested_resource(&self, names: &[UnityString], fallback: bool) -> Option<&ResourceFile> {
        for name in names {
            let relative = normalize_dependency_relative(&name.to_string_lossy())?;
            if let Some((_, resource)) = self
                .resources()
                .filter(|(entry, _)| {
                    normalize_dependency_relative(&entry.name).as_ref() == Some(&relative)
                })
                .last()
            {
                return Some(resource);
            }
        }
        if fallback {
            names
                .iter()
                .find_map(|name| self.find_resource(&name.to_string_lossy()))
        } else {
            None
        }
    }

    fn load_one(
        &mut self,
        directory: Option<&Path>,
        paths: &[UnityString],
        kind: FileKind,
        require_exact: bool,
        validate: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<()> {
        let requested = paths
            .first()
            .ok_or_else(|| Error::stream("empty dependency path"))?;
        let missing = || {
            Error::stream(format!(
                "dependency {:?} was not found",
                requested.to_string_lossy()
            ))
        };
        // Source indexes normally fall back to a basename. Reject that
        // fallback before reading a file or trying the next suffix.
        let matches = |name: &UnityString, key: &str| {
            !require_exact
                || normalize_dependency_relative(&name.to_string_lossy()).as_deref() == Some(key)
        };
        let (name, data, identity) = if let Some(directory) = directory {
            let mut index = DependencyFileIndex::build(directory, self.limits)?;
            let candidate = if kind == FileKind::Serialized {
                match index.find_dependency(
                    requested.as_bytes(),
                    self.limits,
                    self.asset_bundle_key.as_ref(),
                    self.compression_codecs
                        .as_ref()
                        .unwrap_or(&CompressionCodecRegistry::default()),
                )? {
                    DependencyCandidateMatch::Candidate(i) => index
                        .candidates
                        .get(i)
                        .filter(|candidate| matches(requested, &candidate.relative_key)),
                    DependencyCandidateMatch::Missing => None,
                    DependencyCandidateMatch::AmbiguousInternalAlias => {
                        return Err(Error::stream(
                            "dependency appears in multiple bundle directories",
                        ));
                    }
                }
            } else {
                paths.iter().find_map(|name| {
                    index
                        .find(name.as_bytes())
                        .filter(|candidate| matches(name, &candidate.relative_key))
                })
            }
            .ok_or_else(missing)?;
            (
                candidate.entry_name.clone(),
                candidate.read(&index.root, self.limits)?,
                None,
            )
        } else {
            let source = self.asset_source.as_mut().ok_or_else(|| {
                Error::unsupported("environment has no retained AssetFileSystem source")
            })?;
            let index = LogicalDependencyFileIndex::build(
                source.filesystem.as_ref(),
                &source.root,
                self.limits,
            )?;
            let candidate = paths
                .iter()
                .find_map(|name| {
                    index
                        .find(name.as_bytes())
                        .filter(|candidate| matches(name, &candidate.relative_key))
                })
                .ok_or_else(missing)?;
            if source.loaded_paths.contains(&candidate.identity) {
                return Err(Error::stream(
                    "dependency already loaded under another name",
                ));
            }
            source
                .loaded_paths
                .try_reserve(1)
                .map_err(|_| Error::Allocation {
                    kind: "retained asset source paths",
                    requested: source.loaded_paths.len().saturating_add(1),
                })?;
            (
                candidate.entry_name.clone(),
                candidate.read(source.filesystem.as_ref(), self.limits)?,
                Some(candidate.identity.clone()),
            )
        };
        self.add_root(true, validate, |budget| {
            if kind == FileKind::Resource {
                if name.len() > budget.limits.max_string_size {
                    return Err(Error::limit(
                        "environment file name length",
                        name.len(),
                        budget.limits.max_string_size,
                    ));
                }
                // A streamed payload may itself start with a container signature.
                budget.charge(data.len(), 0)?;
                Ok(EnvironmentEntry {
                    name,
                    file: EnvironmentFile::Resource(ResourceFile::new(data)),
                })
            } else {
                parse_entry(name, data, 0, budget)
            }
        })?;
        if let (Some(source), Some(identity)) = (&mut self.asset_source, identity) {
            source.loaded_paths.insert(identity);
        }
        Ok(())
    }
}
