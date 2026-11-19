//! Host file loading, split groups and streaming bundle entry points.

use super::{
    Arc, AssetBundleKey, CompressionCodecRegistry, Environment, EnvironmentEntry, EnvironmentFile,
    Error, File, HashSet, Limits, LoadBudget, Path, PathBuf, Result, SeekableBundleParse, WalkDir,
    display_file_name, display_relative_path, fs, parse_bundle_environment_file, parse_entry,
    parse_seekable_unityfs, read_file_bounded, reserve_vec, set_entry_dependency,
    split_base_and_index, split_part_path,
};

pub(super) fn dependency_search_directory(path: &Path) -> PathBuf {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

impl Environment {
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

    pub const fn loaded_bytes(&self) -> usize {
        self.loaded_bytes
    }

    pub const fn loaded_nodes(&self) -> usize {
        self.loaded_nodes
    }

    /// Adds a file and parses any nested supported containers.
    pub fn add_bytes(&mut self, name: impl Into<String>, data: Vec<u8>) -> Result<()> {
        self.add_bytes_with_dependency(name.into(), data, false)
    }

    pub(super) fn add_dependency_bytes(&mut self, name: String, data: Vec<u8>) -> Result<()> {
        self.add_bytes_with_dependency(name, data, true)
    }

    pub(super) fn add_bytes_with_dependency(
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

        if split_part_path(path, 0).is_file() || split_part_path(path, 1).is_file() {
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

    pub(super) fn load_split_base(&mut self, base: &Path, name: String) -> Result<()> {
        let maximum_parts = self.limits.max_archive_entries;
        if maximum_parts == 0 {
            return Err(Error::limit("split-file part count", 1, 0));
        }

        let first_index = usize::from(!split_part_path(base, 0).is_file());
        let first = split_part_path(base, first_index);
        if !first.is_file() {
            return Err(Error::InvalidPath(first));
        }

        let mut data = Vec::new();
        for offset in 0..maximum_parts {
            let index = first_index
                .checked_add(offset)
                .ok_or(Error::Overflow("split-file index"))?;
            let part = split_part_path(base, index);
            if !part.is_file() {
                return self.add_bytes(name, data);
            }
            let remaining = self.limits.max_input_size.saturating_sub(data.len());
            let bytes = read_file_bounded(&part, remaining)?;
            reserve_vec(&mut data, bytes.len(), "split-file data")?;
            data.extend_from_slice(&bytes);
        }

        let next_index = first_index
            .checked_add(maximum_parts)
            .ok_or(Error::Overflow("split-file index"))?;
        let next = split_part_path(base, next_index);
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
