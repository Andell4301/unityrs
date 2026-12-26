//! Host file loading, split groups and streaming bundle entry points.

use super::util::read_bounded;
use super::{
    Arc, AssetBundleKey, CompressionCodecRegistry, Environment, EnvironmentEntry, Error, File,
    HashSet, Limits, LoadBudget, Path, PathBuf, Read, Result, Seek, SeekFrom, SeekableBundleParse,
    WalkDir, display_file_name, display_relative_path, parse_bundle_environment_file, parse_entry,
    parse_seekable_unityfs, read_file_bounded, reserve_vec, set_entry_dependency,
    split_base_and_index, split_part_path,
};

pub(super) fn dependency_search_directory(path: &Path) -> PathBuf {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

// Keep the streamed bundle on the stack, like SeekableBundleParse. The caller
// decides whether to parse the children or keep the top-level bundle intact.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ReaderInput {
    Bundle {
        bundle: crate::UnityBundle,
        physical_size: usize,
    },
    Buffered(Vec<u8>),
}

impl ReaderInput {
    pub(crate) fn read(name: &str, reader: impl Read + Seek, limits: Limits) -> Result<Self> {
        Self::read_inner(name, reader, limits, None)
    }

    fn read_inner(
        name: &str,
        mut reader: impl Read + Seek,
        limits: Limits,
        budget: Option<&LoadBudget<'_>>,
    ) -> Result<Self> {
        let length = usize::try_from(reader.seek(SeekFrom::End(0))?)
            .map_err(|_| Error::Overflow("file size"))?;
        if length > limits.max_input_size {
            return Err(Error::limit(
                "environment input file size",
                length,
                limits.max_input_size,
            ));
        }
        if name.len() > limits.max_string_size {
            return Err(Error::limit(
                "environment file name length",
                name.len(),
                limits.max_string_size,
            ));
        }
        let mut maximum = limits.max_input_size;
        if let Some(budget) = budget {
            budget.ensure_can_charge(length, 0)?;
            maximum = maximum.min(budget.remaining_bytes());
        }
        if length >= 8 && budget.is_none_or(|budget| budget.asset_bundle_key.is_none()) {
            let codecs = budget.and_then(|budget| budget.compression_codecs);
            match parse_seekable_unityfs(
                &mut reader,
                limits,
                codecs.unwrap_or(&CompressionCodecRegistry::default()),
            ) {
                Ok(SeekableBundleParse::Parsed {
                    bundle,
                    physical_size,
                }) => {
                    return Ok(Self::Bundle {
                        bundle,
                        physical_size,
                    });
                }
                // Retry malformed headers through the buffered parser for
                // consistent diagnostics. Never retry failed allocations.
                Err(error @ Error::Allocation { .. }) => return Err(error),
                Err(Error::Io(error)) if error.kind() != std::io::ErrorKind::UnexpectedEof => {
                    return Err(error.into());
                }
                Ok(SeekableBundleParse::BufferedFallback) | Err(_) => {}
            }
        }
        reader.rewind()?;
        read_bounded(reader, length, maximum).map(Self::Buffered)
    }
}

fn parse_reader(
    name: String,
    reader: impl Read + Seek,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentEntry> {
    match ReaderInput::read_inner(&name, reader, budget.limits, Some(budget))? {
        ReaderInput::Bundle {
            bundle,
            physical_size,
        } => {
            budget.charge(physical_size, 0)?;
            let file = parse_bundle_environment_file(bundle, physical_size, 0, budget)?;
            Ok(EnvironmentEntry { name, file })
        }
        ReaderInput::Buffered(data) => parse_entry(name, data, 0, budget),
    }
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

    /// Loads a seekable stream from byte zero. See [`Self::add_reader`].
    pub fn from_reader(reader: impl Read + Seek) -> Result<Self> {
        Self::from_reader_with_limits(reader, Limits::default())
    }

    pub fn from_reader_with_limits(reader: impl Read + Seek, limits: Limits) -> Result<Self> {
        Self::from_named_reader_with_limits("memory", reader, limits)
    }

    /// Loads a seekable stream with a name for detection and resource lookup.
    pub fn from_named_reader(name: impl Into<String>, reader: impl Read + Seek) -> Result<Self> {
        Self::from_named_reader_with_limits(name, reader, Limits::default())
    }

    pub fn from_named_reader_with_limits(
        name: impl Into<String>,
        reader: impl Read + Seek,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_limits(limits);
        environment.add_reader(name, reader)?;
        Ok(environment)
    }

    /// Adds a file from a seekable stream, starting at byte zero regardless
    /// of its current position. The reader is not retained or restored.
    ///
    /// Ordinary UnityFS bundles are decoded block by block. Other formats,
    /// keyed loads and custom codecs use a bounded in-memory buffer.
    pub fn add_reader(&mut self, name: impl Into<String>, reader: impl Read + Seek) -> Result<()> {
        let name = name.into();
        self.add_root(
            false,
            |_| Ok(()),
            |budget| parse_reader(name, reader, budget),
        )
    }

    /// Adds a file and parses any nested supported containers.
    pub fn add_bytes(&mut self, name: impl Into<String>, data: Vec<u8>) -> Result<()> {
        self.add_root(
            false,
            |_| Ok(()),
            |budget| parse_entry(name.into(), data, 0, budget),
        )
    }

    pub(super) fn add_dependency_bytes(&mut self, name: String, data: Vec<u8>) -> Result<()> {
        self.add_root(
            true,
            |_| Ok(()),
            |budget| parse_entry(name, data, 0, budget),
        )
    }

    // Keep tentative charges local until both parsing and schema generation
    // succeed, including when a stream requires buffered fallback.
    pub(super) fn add_root(
        &mut self,
        is_dependency: bool,
        validate: impl FnOnce(&Self) -> Result<()>,
        parse: impl FnOnce(&mut LoadBudget<'_>) -> Result<EnvironmentEntry>,
    ) -> Result<()> {
        let mut loaded_bytes = self.loaded_bytes;
        let mut loaded_nodes = self.loaded_nodes;
        let mut entry = parse(&mut LoadBudget {
            limits: self.limits,
            loaded_bytes: &mut loaded_bytes,
            loaded_nodes: &mut loaded_nodes,
            asset_bundle_key: self.asset_bundle_key,
            compression_codecs: self.compression_codecs.as_ref(),
        })?;
        set_entry_dependency(&mut entry, is_dependency);
        reserve_vec(&mut self.entries, 1, "environment root entries")?;
        self.entries.push(entry);
        if let Err(error) = validate(self) {
            self.entries.pop();
            return Err(error);
        }
        if let Some(generator) = self.type_tree_generator.as_ref().map(Arc::clone)
            && let Err(error) = self.populate_monobehaviour_type_trees(generator.as_ref())
        {
            self.entries.pop();
            return Err(error);
        }
        self.loaded_bytes = loaded_bytes;
        self.loaded_nodes = loaded_nodes;
        Ok(())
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
            return match self.add_reader(name.clone(), File::open(path)?) {
                // Some virtual files are reported as regular files but cannot
                // seek. Preserve the host loader's bounded sequential fallback.
                Err(Error::Io(_)) => {
                    self.add_bytes(name, read_file_bounded(path, self.limits.max_input_size)?)
                }
                result => result,
            };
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
