//! Object iteration, container paths and resource queries.

use super::{
    Arc, AssetContainer, Environment, EnvironmentEntry, EnvironmentFile, Error, ExternalResolver,
    ObjectInfo, ObjectRef, ResourceFile, ResourceStore, Result, SerializedFile, UnityString,
    pointer_resolves_to_object, simplify_name, slice,
};

/// Depth-first iteration over environment nodes.
pub struct EnvironmentFiles<'a> {
    pub(super) stack: Vec<slice::Iter<'a, EnvironmentEntry>>,
}

impl<'a> EnvironmentFiles<'a> {
    pub(super) fn new(entries: &'a [EnvironmentEntry]) -> Self {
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

pub(super) fn find_serialized_mut<'a>(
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

impl Environment {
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
        resource.slice(name, offset, size)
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
}

impl ResourceFile {
    pub(super) fn slice(&self, name: &str, offset: u64, size: usize) -> Result<&[u8]> {
        let start = usize::try_from(offset).map_err(|_| Error::Overflow("resource offset"))?;
        let end = start
            .checked_add(size)
            .ok_or(Error::Overflow("resource range"))?;
        self.data().get(start..end).ok_or_else(|| {
            Error::parse(format!(
                "resource {name:?} range {start}..{end} exceeds {} bytes",
                self.len()
            ))
        })
    }
}
