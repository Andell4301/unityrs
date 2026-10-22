//! Streamed-resource discovery and loading.

use super::{
    AssetFileSystem, DependencyFileIndex, Environment, Error, HashSet, Limits,
    LogicalDependencyFileIndex, Path, PathBuf, Result, UnityString, Value,
};

pub(super) fn collect_streamed_resource_paths(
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

pub(super) fn streamed_resource_candidates(
    path: &[u8],
    limits: Limits,
) -> Result<Vec<UnityString>> {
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

impl Environment {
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

    pub(super) fn load_streamed_resources_from_source_index(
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
}
