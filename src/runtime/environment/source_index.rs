//! Dependency catalogs backed by logical asset filesystems.

use super::{
    AssetFileSystem, Error, HashMap, HashSet, Limits, MAX_CONTAINER_DEPTH, PathBuf, Result,
    dependency_match_keys, logical_relative_path, logical_split_base_and_index,
    normalize_dependency_relative, normalize_logical_path, read_asset_source_bounded, reserve_vec,
};

#[derive(Debug)]
pub(super) struct LogicalDependencyFileIndex {
    pub(super) candidates: Vec<LogicalDependencyCandidate>,
}

#[derive(Debug)]
pub(super) struct LogicalDependencyCandidate {
    pub(super) identity: String,
    pub(super) relative_path: PathBuf,
    pub(super) entry_name: String,
    pub(super) relative_key: String,
    pub(super) basename_key: String,
    pub(super) kind: LogicalDependencyCandidateKind,
}

#[derive(Debug)]
pub(super) enum LogicalDependencyCandidateKind {
    Regular {
        path: String,
    },
    Split {
        parts: Vec<LogicalDependencySplitPart>,
    },
}

#[derive(Debug)]
pub(super) struct LogicalDependencySplitPart {
    pub(super) index: usize,
    pub(super) path: String,
}

impl LogicalDependencyFileIndex {
    pub(super) fn build(
        filesystem: &dyn AssetFileSystem,
        root: &str,
        limits: Limits,
    ) -> Result<Self> {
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

    pub(super) fn find(&self, requested: &[u8]) -> Option<&LogicalDependencyCandidate> {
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
    pub(super) fn new(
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

    pub(super) fn read(&self, filesystem: &dyn AssetFileSystem, limits: Limits) -> Result<Vec<u8>> {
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
                let mut expected_index = usize::from(parts[0].index == 1);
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
    pub(super) const fn is_split(&self) -> bool {
        matches!(self, Self::Split { .. })
    }
}

pub(super) fn find_logical_dependency_candidate<F>(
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
