//! Dependency discovery and loading from host or retained sources.

use super::{
    AssetFileSystem, Component, DependencyCandidate, DependencyCandidateMatch, DependencyFileIndex,
    DependencyLoadReport, Environment, EnvironmentEntry, Error, FileIdentifier, HashMap, HashSet,
    Limits, LoadedDependency, LogicalDependencyFileIndex, MAX_CONTAINER_DEPTH, Path, PathBuf,
    Result, UnresolvedDependency, VecDeque, fs, reserve_vec, slice,
};

#[derive(Debug)]
pub(super) struct DependencySource {
    pub(super) name: String,
    pub(super) externals: Vec<FileIdentifier>,
    pub(super) depth: usize,
}

pub(super) fn collect_dependency_sources(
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

pub(super) fn dependency_relative_path(root: &Path, path: &Path) -> Result<PathBuf> {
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

pub(super) fn validate_dependency_file(root: &Path, path: &Path, expected: &Path) -> Result<()> {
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

pub(super) fn find_dependency_candidate<F>(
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

pub(super) fn dependency_match_keys(requested: &[u8]) -> (Option<String>, Option<String>, bool) {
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

pub(super) fn normalize_dependency_relative(requested: &str) -> Option<String> {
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

pub(super) fn dependency_basename(requested: &[u8]) -> Option<String> {
    let requested = String::from_utf8_lossy(requested).replace('\\', "/");
    requested
        .rsplit('/')
        .find(|component| !component.is_empty())
        .and_then(strip_split_suffix)
        .filter(|component| !component.is_empty())
        .map(str::to_owned)
}

pub(super) fn strip_split_suffix(name: &str) -> Option<&str> {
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

pub(super) fn has_split_suffix(name: &str) -> bool {
    strip_split_suffix(name).is_some_and(|base| base.len() < name.len())
}

pub(super) fn push_loaded(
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

pub(super) fn push_unresolved(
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

pub(super) fn dependency_error_is_hard(error: &Error) -> bool {
    matches!(
        error,
        Error::LimitExceeded { .. } | Error::Overflow(_) | Error::Allocation { .. }
    )
}

impl Environment {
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

    pub(super) fn load_dependencies_from_source_index(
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
}
