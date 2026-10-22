//! Directory output, safe filesystem access, and reusable extracted files.

use std::io::Write;

use super::{
    Component, Error, ExportedAsset, File, HashMap, MAX_REUSABLE_OUTPUTS, ObjectIdentity,
    OpenOptions, Path, PathBuf, Result, fs, io, normalize_relative_path,
};

pub fn write_extracted_assets(
    output_directory: impl AsRef<Path>,
    assets: &[ExportedAsset],
    overwrite: bool,
) -> Result<Vec<PathBuf>> {
    let mut writer = AssetDirectoryWriter::new(output_directory.as_ref(), overwrite, true)?;
    writer
        .written
        .try_reserve_exact(assets.len())
        .map_err(|_| Error::Allocation {
            kind: "written extraction paths",
            requested: assets.len(),
        })?;
    for asset in assets {
        writer.write(asset)?;
    }
    Ok(writer.written)
}

pub(super) struct AssetDirectoryWriter {
    pub(super) output_directory: PathBuf,
    pub(super) overwrite: bool,
    pub(super) sync_files: bool,
    pub(super) written: Vec<PathBuf>,
    pub(super) reusable_outputs: HashMap<ObjectIdentity, usize>,
}

impl AssetDirectoryWriter {
    pub(super) fn new(output_directory: &Path, overwrite: bool, sync_files: bool) -> Result<Self> {
        if let Ok(metadata) = fs::symlink_metadata(output_directory)
            && metadata.file_type().is_symlink()
        {
            return Err(Error::InvalidPath(output_directory.to_path_buf()));
        }
        fs::create_dir_all(output_directory)?;
        Ok(Self {
            output_directory: output_directory.to_path_buf(),
            overwrite,
            sync_files,
            written: Vec::new(),
            reusable_outputs: HashMap::new(),
        })
    }

    pub(super) fn write(&mut self, asset: &ExportedAsset) -> Result<()> {
        self.write_data(&asset.relative_path, &asset.data)
            .map(|_| ())
    }

    pub(super) fn write_data(&mut self, relative_path: &Path, data: &[u8]) -> Result<usize> {
        let (mut file, destination) = self.open_destination(relative_path)?;
        file.write_all(data)?;
        if self.sync_files {
            file.sync_all()?;
        }
        self.record_written(destination)
    }

    pub(super) fn reusable_output(&self, identity: ObjectIdentity) -> Option<usize> {
        if self.overwrite {
            return None;
        }
        self.reusable_outputs.get(&identity).copied()
    }

    pub(super) fn open_reusable_output(
        &mut self,
        identity: ObjectIdentity,
        written_index: usize,
    ) -> Option<File> {
        if self.overwrite {
            self.reusable_outputs.remove(&identity);
            return None;
        }
        let path = self.written.get(written_index)?;
        // A missing or non-regular source takes the normal export path. As
        // with destination validation, concurrent directory mutation after
        // this check is outside the writer's guarantees.
        let reusable = fs::symlink_metadata(path)
            .ok()
            .is_some_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink());
        let file = reusable
            .then(|| OpenOptions::new().read(true).open(path).ok())
            .flatten();
        if file.is_none() {
            self.reusable_outputs.remove(&identity);
        }
        file
    }

    pub(super) fn remember_reusable_output(
        &mut self,
        identity: ObjectIdentity,
        written_index: usize,
    ) {
        if self.overwrite
            || self.reusable_outputs.len() >= MAX_REUSABLE_OUTPUTS
            || self.reusable_outputs.contains_key(&identity)
        {
            return;
        }
        // Reuse is optional. An allocation failure must not turn a successful
        // extraction into a failure or a process abort.
        if self.reusable_outputs.try_reserve(1).is_ok() {
            self.reusable_outputs.insert(identity, written_index);
        }
    }

    pub(super) fn copy_opened(&mut self, relative_path: &Path, mut source: File) -> Result<usize> {
        let (mut destination_file, destination) = self.open_destination(relative_path)?;
        io::copy(&mut source, &mut destination_file)?;
        if self.sync_files {
            destination_file.sync_all()?;
        }
        self.record_written(destination)
    }

    pub(super) fn open_destination(&self, relative_path: &Path) -> Result<(File, PathBuf)> {
        let relative = normalize_relative_path(relative_path)?;
        let parent = relative
            .parent()
            .ok_or_else(|| Error::InvalidPath(relative.clone()))?;
        let mut checked_parent = self.output_directory.clone();
        for component in parent.components() {
            let Component::Normal(component) = component else {
                return Err(Error::InvalidPath(relative.clone()));
            };
            checked_parent.push(component);
            match fs::symlink_metadata(&checked_parent) {
                Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                    return Err(Error::InvalidPath(checked_parent));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&checked_parent)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        let destination = self.output_directory.join(&relative);
        if let Ok(metadata) = fs::symlink_metadata(&destination)
            && (metadata.file_type().is_symlink() || metadata.is_dir() || !self.overwrite)
        {
            return Err(Error::InvalidPath(destination));
        }
        let mut options = OpenOptions::new();
        options.write(true);
        if self.overwrite {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        Ok((options.open(&destination)?, destination))
    }

    pub(super) fn record_written(&mut self, destination: PathBuf) -> Result<usize> {
        if let Some(index) = self
            .written
            .iter()
            .position(|written| *written == destination)
        {
            return Ok(index);
        }
        let index = self.written.len();
        self.written.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "written extraction paths",
            requested: self.written.len().saturating_add(1),
        })?;
        self.written.push(destination);
        Ok(index)
    }
}
