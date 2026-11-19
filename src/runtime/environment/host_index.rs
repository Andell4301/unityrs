//! Host dependency catalogs and seekable readers over split files.

use super::{
    AssetBundleKey, CompressionCodecRegistry, Error, File, HashMap, Limits, MAX_CONTAINER_DEPTH,
    Path, PathBuf, Read, Result, Seek, SeekFrom, WalkDir, dependency_match_keys,
    dependency_relative_path, find_dependency_candidate, fs, normalize_dependency_relative,
    probe_file_system_entry_names, read_file_bounded, reserve_vec, split_base_and_index,
    validate_dependency_file,
};

#[derive(Debug)]
pub(super) struct DependencyFileIndex {
    pub(super) root: PathBuf,
    pub(super) candidates: Vec<DependencyCandidate>,
    pub(super) internal_aliases: Option<HashMap<String, DependencyInternalAlias>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DependencyInternalAlias {
    Unique(usize),
    Ambiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DependencyCandidateMatch {
    Missing,
    Candidate(usize),
    AmbiguousInternalAlias,
}

#[derive(Debug)]
pub(super) struct DependencyCandidate {
    pub(super) relative_path: PathBuf,
    pub(super) entry_name: String,
    pub(super) relative_key: String,
    pub(super) basename_key: String,
    pub(super) kind: DependencyCandidateKind,
}

#[derive(Debug)]
pub(super) enum DependencyCandidateKind {
    Regular { path: PathBuf, canonical: PathBuf },
    Split { parts: Vec<DependencySplitPart> },
}

#[derive(Debug)]
pub(super) struct DependencySplitPart {
    pub(super) index: usize,
    pub(super) path: PathBuf,
    pub(super) canonical: PathBuf,
}

impl DependencyFileIndex {
    pub(super) fn build(directory: &Path, limits: Limits) -> Result<Self> {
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

    pub(super) fn find(&self, requested: &[u8]) -> Option<&DependencyCandidate> {
        self.find_index(requested)
            .and_then(|index| self.candidates.get(index))
    }

    pub(super) fn find_index(&self, requested: &[u8]) -> Option<usize> {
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

    pub(super) fn find_dependency(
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

    pub(super) fn ensure_internal_aliases(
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
    pub(super) fn new(relative_path: PathBuf, kind: DependencyCandidateKind) -> Result<Self> {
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

    pub(super) fn identity(&self) -> Option<&Path> {
        match &self.kind {
            DependencyCandidateKind::Regular { canonical, .. } => Some(canonical),
            DependencyCandidateKind::Split { parts } => {
                parts.first().map(|part| part.canonical.as_path())
            }
        }
    }

    pub(super) fn read(&self, root: &Path, limits: Limits) -> Result<Vec<u8>> {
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
                let mut expected_index = usize::from(parts[0].index == 1);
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

    pub(super) fn probe_entry_names(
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

pub(super) struct DependencySplitReader {
    pub(super) parts: Vec<DependencyReaderPart>,
    pub(super) position: u64,
    pub(super) length: u64,
    pub(super) current: Option<(usize, File)>,
}

pub(super) struct DependencyReaderPart {
    pub(super) path: PathBuf,
    pub(super) start: u64,
    pub(super) end: u64,
}

impl DependencySplitReader {
    pub(super) fn new(root: &Path, parts: &[DependencySplitPart], limits: Limits) -> Result<Self> {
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
        let first_index = usize::from(parts[0].index == 1);
        for (offset, part) in parts.iter().enumerate() {
            let expected_index = first_index
                .checked_add(offset)
                .ok_or(Error::Overflow("dependency split-file index"))?;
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

    pub(super) fn part_index(&self) -> Option<usize> {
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
    pub(super) const fn is_split(&self) -> bool {
        matches!(self, Self::Split { .. })
    }
}
