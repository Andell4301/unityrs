//! Retained logical filesystems, source refresh and split reads.

use super::{
    Arc, AssetBundleKey, AssetFileSystem, CompressionCodecRegistry, Environment, Error, HashSet,
    Limits, LogicalDependencyFileIndex, PathBuf, Result, RetainedAssetSource, SourceRefreshReport,
    logical_basename, logical_parent, normalize_logical_path, reserve_vec, strip_split_suffix,
};

pub(super) fn logical_relative_path(root: &str, path: &str) -> Result<String> {
    if path.is_empty() {
        return Err(Error::InvalidPath(PathBuf::from(path)));
    }
    if root.is_empty() {
        return Ok(path.to_owned());
    }
    let relative = path
        .strip_prefix(root)
        .and_then(|suffix| suffix.strip_prefix('/'))
        .filter(|suffix| !suffix.is_empty())
        .ok_or_else(|| Error::InvalidPath(PathBuf::from(path)))?;
    Ok(relative.to_owned())
}

pub(super) fn logical_split_base_and_index(path: &str) -> Option<(String, usize)> {
    let basename_start = path.rfind('/').map_or(0, |index| index.saturating_add(1));
    let basename = path.get(basename_start..)?;
    let base_name = strip_split_suffix(basename)?;
    if base_name.len() == basename.len() {
        return None;
    }
    let digits = basename.get(base_name.len().checked_add(6)?..)?;
    let index = digits.parse().ok()?;
    let mut base = String::new();
    base.try_reserve_exact(basename_start.checked_add(base_name.len())?)
        .ok()?;
    base.push_str(path.get(..basename_start)?);
    base.push_str(base_name);
    Some((base, index))
}

pub(super) fn logical_split_part_path(base: &str, index: usize, limits: Limits) -> Result<String> {
    let suffix = format!(".split{index}");
    let length = base
        .len()
        .checked_add(suffix.len())
        .ok_or(Error::Overflow("asset source split-file path"))?;
    if length > limits.max_string_size {
        return Err(Error::limit(
            "asset source split-file path",
            length,
            limits.max_string_size,
        ));
    }
    let mut path = String::new();
    path.try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind: "asset source split-file path",
            requested: length,
        })?;
    path.push_str(base);
    path.push_str(&suffix);
    Ok(path)
}

pub(super) fn read_asset_source_bounded(
    filesystem: &dyn AssetFileSystem,
    path: &str,
    maximum: usize,
) -> Result<Option<Vec<u8>>> {
    let data = filesystem.read(path, maximum)?;
    if let Some(data) = &data
        && data.len() > maximum
    {
        return Err(Error::limit("asset source file size", data.len(), maximum));
    }
    Ok(data)
}

pub(super) fn read_logical_split(
    filesystem: &dyn AssetFileSystem,
    base: &str,
    limits: Limits,
) -> Result<Option<Vec<u8>>> {
    let maximum_parts = limits.max_archive_entries;
    if maximum_parts == 0 {
        return Err(Error::limit("asset source split-file part count", 1, 0));
    }
    let first_path = logical_split_part_path(base, 0, limits)?;
    let (first_index, first) =
        match read_asset_source_bounded(filesystem, &first_path, limits.max_input_size)? {
            Some(data) => (0usize, data),
            None => {
                let first_path = logical_split_part_path(base, 1, limits)?;
                let Some(data) =
                    read_asset_source_bounded(filesystem, &first_path, limits.max_input_size)?
                else {
                    return Ok(None);
                };
                (1usize, data)
            }
        };
    let mut data = first;
    for offset in 1..maximum_parts {
        let index = first_index
            .checked_add(offset)
            .ok_or(Error::Overflow("asset source split-file index"))?;
        let path = logical_split_part_path(base, index, limits)?;
        let remaining = limits.max_input_size.saturating_sub(data.len());
        let Some(bytes) = read_asset_source_bounded(filesystem, &path, remaining)? else {
            return Ok(Some(data));
        };
        reserve_vec(&mut data, bytes.len(), "asset source split-file data")?;
        data.extend_from_slice(&bytes);
    }

    let next_index = first_index
        .checked_add(maximum_parts)
        .ok_or(Error::Overflow("asset source split-file index"))?;
    let next = logical_split_part_path(base, next_index, limits)?;
    match read_asset_source_bounded(filesystem, &next, 0) {
        Ok(None) => Ok(Some(data)),
        Ok(Some(_)) | Err(Error::LimitExceeded { .. }) => Err(Error::limit(
            "asset source split-file part count",
            maximum_parts.saturating_add(1),
            maximum_parts,
        )),
        Err(error) => Err(error),
    }
}

pub(super) fn read_logical_primary(
    filesystem: &dyn AssetFileSystem,
    requested_path: &str,
    limits: Limits,
) -> Result<(String, Vec<u8>)> {
    if requested_path.is_empty() {
        return Err(Error::InvalidPath(PathBuf::new()));
    }
    if let Some((base, _)) = logical_split_base_and_index(requested_path) {
        let data = read_logical_split(filesystem, &base, limits)?
            .ok_or_else(|| Error::InvalidPath(PathBuf::from(requested_path)))?;
        return Ok((base, data));
    }
    if let Some(data) =
        read_asset_source_bounded(filesystem, requested_path, limits.max_input_size)?
    {
        return Ok((requested_path.to_owned(), data));
    }
    let data = read_logical_split(filesystem, requested_path, limits)?
        .ok_or_else(|| Error::InvalidPath(PathBuf::from(requested_path)))?;
    Ok((requested_path.to_owned(), data))
}

impl Environment {
    /// Loads one logical file and retains its source for later dependency and
    /// streamed-resource refreshes.
    ///
    /// Reads only the requested file or split group. Its parent directory
    /// becomes the source root.
    pub fn from_filesystem(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
    ) -> Result<Self> {
        Self::from_filesystem_with_limits(filesystem, logical_path, Limits::default())
    }

    pub fn from_filesystem_with_limits(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_limits(limits);
        environment.load_from_filesystem(filesystem, logical_path)?;
        Ok(environment)
    }

    /// Loads one logical file and retains an explicit root for dependency and
    /// resource discovery.
    pub fn from_filesystem_at_root(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
    ) -> Result<Self> {
        Self::from_filesystem_at_root_with_limits(
            filesystem,
            logical_root,
            logical_path,
            Limits::default(),
        )
    }

    pub fn from_filesystem_at_root_with_limits(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_limits(limits);
        environment.load_from_filesystem_at_root(filesystem, logical_root, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_at_root_with_codecs(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        codecs: CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::from_filesystem_at_root_with_codecs_and_limits(
            filesystem,
            logical_root,
            logical_path,
            codecs,
            Limits::default(),
        )
    }

    pub fn from_filesystem_at_root_with_codecs_and_limits(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_compression_codecs(limits, codecs);
        environment.load_from_filesystem_at_root(filesystem, logical_root, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_at_root_with_key(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        key: impl Into<AssetBundleKey>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key(limits, key.into());
        environment.load_from_filesystem_at_root(filesystem, logical_root, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_at_root_with_key_and_codecs(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
        key: impl Into<AssetBundleKey>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key_and_compression_codecs(limits, key.into(), codecs);
        environment.load_from_filesystem_at_root(filesystem, logical_root, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_with_codecs(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        codecs: CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::from_filesystem_with_codecs_and_limits(
            filesystem,
            logical_path,
            codecs,
            Limits::default(),
        )
    }

    pub fn from_filesystem_with_codecs_and_limits(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_compression_codecs(limits, codecs);
        environment.load_from_filesystem(filesystem, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_with_key(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        key: impl Into<AssetBundleKey>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key(limits, key.into());
        environment.load_from_filesystem(filesystem, logical_path)?;
        Ok(environment)
    }

    pub fn from_filesystem_with_key_and_codecs(
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
        key: impl Into<AssetBundleKey>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key_and_compression_codecs(limits, key.into(), codecs);
        environment.load_from_filesystem(filesystem, logical_path)?;
        Ok(environment)
    }

    /// Returns the source retained for [`Self::refresh_source`].
    pub fn asset_filesystem(&self) -> Option<&dyn AssetFileSystem> {
        self.asset_source
            .as_ref()
            .map(|source| source.filesystem.as_ref())
    }

    pub fn source_root(&self) -> Option<&str> {
        self.asset_source
            .as_ref()
            .map(|source| source.root.as_str())
    }

    pub fn source_path(&self) -> Option<&str> {
        self.asset_source
            .as_ref()
            .map(|source| source.primary_path.as_str())
    }

    /// Loads one logical file and retains its source. Call
    /// [`Self::refresh_source`] to resolve dependencies and resources.
    pub fn load_from_filesystem(
        &mut self,
        filesystem: Arc<dyn AssetFileSystem>,
        logical_path: impl AsRef<str>,
    ) -> Result<()> {
        let logical_path = normalize_logical_path(logical_path.as_ref())?;
        let logical_root = logical_parent(&logical_path)?;
        self.load_from_filesystem_at_root(filesystem, logical_root, logical_path)
    }

    /// Loads one logical file and retains an explicit search root.
    pub fn load_from_filesystem_at_root(
        &mut self,
        filesystem: Arc<dyn AssetFileSystem>,
        logical_root: impl AsRef<str>,
        logical_path: impl AsRef<str>,
    ) -> Result<()> {
        if self.asset_source.is_some() {
            return Err(Error::unsupported(
                "environment already has a retained AssetFileSystem source",
            ));
        }
        let root = normalize_logical_path(logical_root.as_ref())?;
        let requested_path = normalize_logical_path(logical_path.as_ref())?;
        if root.len() > self.limits.max_string_size {
            return Err(Error::limit(
                "asset source root path",
                root.len(),
                self.limits.max_string_size,
            ));
        }
        if requested_path.len() > self.limits.max_string_size {
            return Err(Error::limit(
                "asset source primary path",
                requested_path.len(),
                self.limits.max_string_size,
            ));
        }
        logical_relative_path(&root, &requested_path)?;

        let (primary_path, data) =
            read_logical_primary(filesystem.as_ref(), &requested_path, self.limits)?;
        logical_relative_path(&root, &primary_path)?;
        let entry_name = logical_basename(&primary_path)?.to_owned();

        let mut loaded_paths = HashSet::new();
        loaded_paths.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "retained asset source paths",
            requested: 1,
        })?;
        loaded_paths.insert(primary_path.clone());
        let primary_entry_index = self.entries.len();
        let previous_loaded_bytes = self.loaded_bytes;
        let previous_loaded_nodes = self.loaded_nodes;
        if let Err(error) = self.add_bytes(entry_name, data) {
            self.entries.truncate(primary_entry_index);
            self.loaded_bytes = previous_loaded_bytes;
            self.loaded_nodes = previous_loaded_nodes;
            return Err(error);
        }
        self.asset_source = Some(RetainedAssetSource {
            filesystem,
            root,
            primary_path,
            primary_entry_index,
            loaded_paths,
        });
        Ok(())
    }

    /// Reindexes the retained source and loads missing referenced assets and
    /// streamed resources.
    ///
    /// Call this after changing external tables or stream paths. Listing is
    /// bounded, and payloads are fetched only after a matching reference is
    /// found.
    pub fn refresh_source(&mut self) -> Result<SourceRefreshReport> {
        let (filesystem, root) = self
            .asset_source
            .as_ref()
            .map(|source| (Arc::clone(&source.filesystem), source.root.clone()))
            .ok_or_else(|| {
                Error::unsupported("environment has no retained AssetFileSystem source")
            })?;
        let index = LogicalDependencyFileIndex::build(filesystem.as_ref(), &root, self.limits)?;
        let dependencies = self.load_dependencies_from_source_index(filesystem.as_ref(), &index)?;
        let loaded_resources =
            self.load_streamed_resources_from_source_index(filesystem.as_ref(), &index)?;
        Ok(SourceRefreshReport {
            dependencies,
            loaded_resources,
        })
    }

    /// Alias for [`Self::refresh_source`].
    pub fn load_missing_from_source(&mut self) -> Result<SourceRefreshReport> {
        self.refresh_source()
    }
}
