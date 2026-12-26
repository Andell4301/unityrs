//! Bounded reads, fallible reservations and host path helpers.

use std::io::Read;

use super::{Error, File, Path, PathBuf, Result};

pub(super) fn clone_bytes(data: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    reserve_vec(&mut output, data.len(), kind)?;
    output.extend_from_slice(data);
    Ok(output)
}

pub(super) fn reserve_vec<T>(
    values: &mut Vec<T>,
    additional: usize,
    kind: &'static str,
) -> Result<()> {
    values
        .try_reserve_exact(additional)
        .map_err(|_| Error::Allocation {
            kind,
            requested: additional,
        })
}

pub(super) fn read_file_bounded(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    let metadata = path.metadata()?;
    let declared = usize::try_from(metadata.len()).map_err(|_| Error::Overflow("file size"))?;
    read_bounded(File::open(path)?, declared, maximum)
}

pub(super) fn read_bounded(reader: impl Read, declared: usize, maximum: usize) -> Result<Vec<u8>> {
    if declared > maximum {
        return Err(Error::limit(
            "environment input file size",
            declared,
            maximum,
        ));
    }

    let mut data = Vec::new();
    reserve_vec(&mut data, declared, "environment input file")?;
    let limit = u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1);
    reader.take(limit).read_to_end(&mut data)?;
    if data.len() > maximum {
        return Err(Error::limit(
            "environment input file size",
            data.len(),
            maximum,
        ));
    }
    Ok(data)
}

pub(super) fn split_base_and_index(path: &Path) -> Option<(PathBuf, usize)> {
    let file_name = path.file_name()?.to_str()?;
    let marker = file_name.rfind(".split")?;
    let digits = file_name.get(marker + 6..)?;
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    let index = digits.parse().ok()?;
    let base_name = file_name.get(..marker)?;
    if base_name.is_empty() {
        return None;
    }
    Some((path.with_file_name(base_name), index))
}

pub(super) fn split_part_path(base: &Path, index: usize) -> PathBuf {
    let mut value = base.as_os_str().to_os_string();
    value.push(format!(".split{index}"));
    PathBuf::from(value)
}

pub(super) fn display_file_name(path: &Path) -> Result<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| Error::InvalidPath(path.to_path_buf()))
}

pub(super) fn display_relative_path(root: &Path, path: &Path) -> Result<String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Error::InvalidPath(path.to_path_buf()))?;
    let name = relative.to_string_lossy().replace('\\', "/");
    if name.is_empty() {
        Err(Error::InvalidPath(path.to_path_buf()))
    } else {
        Ok(name)
    }
}

pub(super) fn simplify_name(name: &str) -> String {
    name.rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_lowercase()
}
