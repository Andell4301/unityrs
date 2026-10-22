//! Portable export names, collision allocation, and checked output paths.

use super::{Component, Error, HashSet, Path, PathBuf, Result, fs};

pub(super) const MAX_EXPORT_NAME_BYTES: usize = 120;

/// Sanitizes a Unity name into one portable path component.
pub fn sanitize_export_name(name: &str, fallback: &str) -> String {
    let mut output = String::with_capacity(name.len().min(MAX_EXPORT_NAME_BYTES));
    let mut previous_was_separator = false;
    for byte in name.bytes() {
        if output.len() >= MAX_EXPORT_NAME_BYTES {
            break;
        }
        let allowed = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
        if allowed {
            output.push(char::from(byte));
            previous_was_separator = false;
        } else if !previous_was_separator && !output.is_empty() {
            output.push('_');
            previous_was_separator = true;
        }
    }
    let trimmed = output.trim_matches(|character| matches!(character, '.' | ' ' | '_'));
    let mut output = if trimmed.is_empty() {
        sanitize_fallback(fallback)
    } else {
        trimmed.to_owned()
    };
    if is_windows_reserved(&output) {
        output.insert(0, '_');
    }
    output.truncate(MAX_EXPORT_NAME_BYTES);
    if output.is_empty() {
        "asset".to_owned()
    } else {
        output
    }
}

#[derive(Default)]
pub(super) struct NameAllocator {
    pub(super) used: HashSet<String>,
}

impl NameAllocator {
    pub(super) fn allocate(&mut self, requested: &str, fallback: &str) -> Result<String> {
        let base = sanitize_export_name(requested, fallback);
        self.allocate_base(base)
    }

    pub(super) fn allocate_file(
        &mut self,
        requested: &str,
        fallback: &str,
        extension: &str,
    ) -> Result<String> {
        let base = sanitize_export_name(requested, fallback);
        self.allocate_candidate(&base, extension)
    }

    pub(super) fn allocate_base(&mut self, base: String) -> Result<String> {
        if self.used.insert(base.clone()) {
            return Ok(base);
        }
        let mut suffix = 2usize;
        loop {
            let candidate = format!("{base}_{suffix}");
            if self.used.insert(candidate.clone()) {
                return Ok(candidate);
            }
            suffix = suffix
                .checked_add(1)
                .ok_or(Error::Overflow("export filename suffix"))?;
        }
    }

    pub(super) fn allocate_candidate(&mut self, base: &str, extension: &str) -> Result<String> {
        let candidate = format!("{base}.{extension}");
        if self.used.insert(candidate.clone()) {
            return Ok(candidate);
        }
        let mut suffix = 2usize;
        loop {
            let candidate = format!("{base}_{suffix}.{extension}");
            if self.used.insert(candidate.clone()) {
                return Ok(candidate);
            }
            suffix = suffix
                .checked_add(1)
                .ok_or(Error::Overflow("export filename suffix"))?;
        }
    }
}

pub(super) fn validate_relative_path(path: &Path) -> Result<()> {
    let mut components = path.components();
    let one_normal = matches!(components.next(), Some(Component::Normal(_)));
    if !one_normal || components.next().is_some() {
        return Err(Error::InvalidPath(path.to_path_buf()));
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::InvalidPath(path.to_path_buf()))?;
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(Error::InvalidPath(path.to_path_buf()));
    }
    Ok(())
}

pub(super) fn write_checked_file(
    output_dir: &Path,
    relative_path: &Path,
    data: &[u8],
    written: &mut Vec<PathBuf>,
) -> Result<()> {
    validate_relative_path(relative_path)?;
    let destination = output_dir.join(relative_path);
    if fs::symlink_metadata(&destination).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(Error::InvalidPath(destination));
    }
    fs::write(&destination, data)?;
    written.push(destination);
    Ok(())
}

pub(super) fn sanitize_fallback(fallback: &str) -> String {
    let output: String = fallback
        .bytes()
        .filter(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        .take(MAX_EXPORT_NAME_BYTES)
        .map(char::from)
        .collect();
    if output.is_empty() {
        "asset".to_owned()
    } else {
        output
    }
}

pub(super) fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|number| {
                number.len() == 1 && matches!(number.as_bytes().first(), Some(b'1'..=b'9'))
            })
}
