//! Checked output paths, collision handling, and filename extensions.

use super::{Component, Error, ExtractionCollisionPolicy, HashSet, Path, PathBuf, Result};

/// Checks a Unity asset name or container path before joining it to an output directory.
///
/// Both slash styles separate components. Absolute paths, parent components,
/// colons (including drive letters), NULs and empty results are rejected.
/// Leading directories are discarded only after checking the entire path.
/// Pass zero to preserve the hierarchy.
///
/// This check is lexical. It cannot detect symlinks in the destination tree.
///
/// ```
/// use std::path::Path;
/// use unityrs::checked_export_path;
///
/// let path = checked_export_path("Assets/UI/button.png", 1)?;
/// assert_eq!(path, Path::new("UI/button.png"));
/// assert!(checked_export_path("../escape.png", 1).is_err());
/// # Ok::<(), unityrs::Error>(())
/// ```
pub fn checked_export_path(path: &str, ignored_directories: usize) -> Result<PathBuf> {
    if path.contains([':', '\0']) {
        return Err(Error::InvalidPath(PathBuf::from(path)));
    }
    if path.contains('\\') {
        return container_path(&path.replace('\\', "/"), ignored_directories);
    }
    container_path(path, ignored_directories)
}

pub(super) fn container_path(path: &str, ignored_directories: usize) -> Result<PathBuf> {
    let mut output = PathBuf::new();
    let mut component_count = 0usize;
    for component in Path::new(path).components() {
        match component {
            Component::Normal(value) => {
                if component_count >= ignored_directories {
                    output.push(value);
                }
                component_count = component_count
                    .checked_add(1)
                    .ok_or(Error::Overflow("container path component count"))?;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::InvalidPath(PathBuf::from(path)));
            }
        }
    }
    if ignored_directories >= component_count || output.as_os_str().is_empty() {
        return Err(Error::InvalidPath(PathBuf::from(path)));
    }
    Ok(output)
}

pub(super) fn game_object_output_directory(
    mut suggested: PathBuf,
    path_id: i64,
    append_path_id: bool,
) -> Result<PathBuf> {
    suggested.set_extension("");
    if append_path_id {
        append_stem_suffix(&suggested, &format!("_{path_id}"))
    } else {
        Ok(suggested)
    }
}

pub(super) fn allocate_output_path(
    path: PathBuf,
    path_id: i64,
    append_path_id: bool,
    collision_policy: ExtractionCollisionPolicy,
    used: &mut HashSet<PathBuf>,
) -> Result<PathBuf> {
    let path = normalize_relative_path(&path)?;
    let requested = if append_path_id {
        append_stem_suffix(&path, &format!("_{path_id}"))?
    } else {
        path
    };
    if collision_policy == ExtractionCollisionPolicy::Overwrite {
        used.insert(requested.clone());
        return Ok(requested);
    }
    if used.insert(requested.clone()) {
        return Ok(requested);
    }
    let with_id = append_stem_suffix(&requested, &format!("_{path_id}"))?;
    if used.insert(with_id.clone()) {
        return Ok(with_id);
    }
    for counter in 2usize.. {
        let candidate = append_stem_suffix(&with_id, &format!("_{counter}"))?;
        if used.insert(candidate.clone()) {
            return Ok(candidate);
        }
    }
    Err(Error::Overflow("extracted output collision counter"))
}

pub(super) fn append_stem_suffix(path: &Path, suffix: &str) -> Result<PathBuf> {
    let stem = path
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or_else(|| Error::InvalidPath(path.to_path_buf()))?;
    let extension = path.extension().and_then(std::ffi::OsStr::to_str);
    let mut name = String::new();
    name.try_reserve(stem.len().saturating_add(suffix.len()).saturating_add(8))
        .map_err(|_| Error::Allocation {
            kind: "extracted output name",
            requested: stem.len().saturating_add(suffix.len()),
        })?;
    name.push_str(stem);
    name.push_str(suffix);
    if let Some(extension) = extension {
        name.push('.');
        name.push_str(extension);
    }
    Ok(path.with_file_name(name))
}

pub(super) fn with_default_extension(mut path: PathBuf, extension: &str) -> PathBuf {
    if path.extension().is_none() {
        path.set_extension(extension);
    }
    path
}

pub(super) fn with_replaced_extension(mut path: PathBuf, extension: &str) -> PathBuf {
    path.set_extension(extension);
    path
}

pub(super) fn normalize_relative_path(path: &Path) -> Result<PathBuf> {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => output.push(value),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::InvalidPath(path.to_path_buf()));
            }
        }
    }
    if output.as_os_str().is_empty() {
        return Err(Error::InvalidPath(path.to_path_buf()));
    }
    Ok(output)
}
