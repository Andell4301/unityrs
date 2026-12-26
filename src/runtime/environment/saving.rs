//! Recursive environment serialization and ZIP output.

use std::io::Write;

use super::{
    Arc, BundleEntry, CompressionCodecRegistry, Cursor, Environment, EnvironmentEntry,
    EnvironmentFile, EnvironmentFiles, Error, Limits, MAX_CONTAINER_DEPTH, Result,
    SimpleFileOptions, WebFileEntry, ZipWriter, clone_bytes, reserve_vec, safe_archive_name,
    try_clone_environment_string,
};

pub(super) fn set_entry_compression_codecs(
    entry: &mut EnvironmentEntry,
    codecs: &CompressionCodecRegistry,
) {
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

pub(super) fn save_environment_file(
    file: &EnvironmentFile,
    limits: Limits,
    depth: usize,
) -> Result<Vec<u8>> {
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

pub(super) fn save_zip_entries(
    entries: &[EnvironmentEntry],
    limits: Limits,
    depth: usize,
) -> Result<Vec<u8>> {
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

impl EnvironmentEntry {
    /// Whether this entry or a descendant has tracked changes. See
    /// [`Environment::save_changed`] for the kinds of edits tracked.
    pub fn is_changed(&self) -> bool {
        EnvironmentFiles::new(std::slice::from_ref(self)).any(|entry| match &entry.file {
            EnvironmentFile::Serialized(file) => file.is_changed(),
            EnvironmentFile::Resource(resource) => resource.is_changed(),
            EnvironmentFile::Bundle { bundle, entries } => {
                bundle.header_changed
                    || bundle.entries.len() != entries.len()
                    || bundle
                        .entries
                        .iter()
                        .zip(entries)
                        .any(|(a, b)| a.name != b.name)
            }
            EnvironmentFile::Web { web, entries } => {
                web.header_changed()
                    || web.entries.len() != entries.len()
                    || web
                        .entries
                        .iter()
                        .zip(entries)
                        .any(|(a, b)| a.path != b.name)
            }
            EnvironmentFile::Zip { .. } => false,
        })
    }
}

impl Environment {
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
        Self::save_roots(self.entries.iter(), limits)
    }

    /// Serializes only roots with tracked edits, in load order. Tracks object
    /// replacements, resource writes, writable CAB creation, platform and
    /// header setters, packer changes, and bundle/WebData child names.
    ///
    /// For direct metadata edits, call [`crate::SerializedFile::mark_changed`].
    /// For untracked changes such as editing ZIP member names directly, save
    /// the affected [`EnvironmentEntry`] explicitly. Saving does not clear edits.
    pub fn save_changed(&self) -> Result<Vec<(String, Vec<u8>)>> {
        self.save_changed_with_limits(self.limits)
    }

    pub fn save_changed_with_limits(&self, limits: Limits) -> Result<Vec<(String, Vec<u8>)>> {
        Self::save_roots(
            self.entries.iter().filter(|entry| entry.is_changed()),
            limits,
        )
    }

    fn save_roots<'a>(
        entries: impl Iterator<Item = &'a EnvironmentEntry>,
        limits: Limits,
    ) -> Result<Vec<(String, Vec<u8>)>> {
        let mut saved = Vec::new();
        reserve_vec(&mut saved, entries.size_hint().0, "environment saved roots")?;
        let mut total = 0usize;
        for entry in entries {
            if saved.len() >= limits.max_archive_entries {
                return Err(Error::limit(
                    "environment output file count",
                    saved.len().saturating_add(1),
                    limits.max_archive_entries,
                ));
            }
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
            saved.try_reserve(1).map_err(|_| Error::Allocation {
                kind: "environment saved roots",
                requested: saved.len().saturating_add(1),
            })?;
            let name = try_clone_environment_string(&entry.name, "environment saved root name")?;
            saved.push((name, data));
        }
        Ok(saved)
    }

    /// Serializes the sole root. For an [`AssetFileSystem`](crate::filesystem::AssetFileSystem)-backed environment,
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
}
