//! Named resource blobs and checked streamed ranges.

use crate::bundle::UnityBundle;
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::value::UnityString;
use std::ops::Range;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct ResourceFile {
    pub name: UnityString,
    data: Arc<Vec<u8>>,
    range: Range<usize>,
}

impl ResourceFile {
    pub fn new(name: impl Into<UnityString>, data: Vec<u8>) -> Self {
        let len = data.len();
        Self {
            name: name.into(),
            data: Arc::new(data),
            range: 0..len,
        }
    }

    fn from_shared(
        name: impl Into<UnityString>,
        data: Arc<Vec<u8>>,
        range: Range<usize>,
    ) -> Result<Self> {
        if data.get(range.clone()).is_none() {
            return Err(Error::stream(format!(
                "shared resource range {}..{} exceeds {} bytes",
                range.start,
                range.end,
                data.len()
            )));
        }
        Ok(Self {
            name: name.into(),
            data,
            range,
        })
    }

    pub fn data(&self) -> &[u8] {
        self.data.get(self.range.clone()).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.data().len()
    }

    pub fn is_empty(&self) -> bool {
        self.range.is_empty()
    }
}

/// Resources used to resolve `StreamingInfo` payloads.
#[derive(Debug, Clone)]
pub struct ResourceStore {
    entries: Vec<ResourceFile>,
    limits: Limits,
}

impl Default for ResourceStore {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

impl ResourceStore {
    pub fn new(limits: Limits) -> Self {
        Self {
            entries: Vec::new(),
            limits,
        }
    }

    pub fn entries(&self) -> &[ResourceFile] {
        &self.entries
    }

    pub fn insert(&mut self, name: impl Into<UnityString>, data: Vec<u8>) -> Result<()> {
        self.check_insert(data.len())?;
        self.entries.push(ResourceFile::new(name, data));
        Ok(())
    }

    pub(crate) fn insert_shared(
        &mut self,
        name: impl Into<UnityString>,
        data: Arc<Vec<u8>>,
        range: Range<usize>,
    ) -> Result<()> {
        let resource = ResourceFile::from_shared(name, data, range)?;
        self.check_insert(resource.len())?;
        self.entries.push(resource);
        Ok(())
    }

    fn check_insert(&mut self, data_len: usize) -> Result<()> {
        if self.entries.len() >= self.limits.max_archive_entries {
            return Err(Error::limit(
                "resource files",
                self.entries.len().saturating_add(1),
                self.limits.max_archive_entries,
            ));
        }
        if data_len > self.limits.max_input_size {
            return Err(Error::limit(
                "resource file size",
                data_len,
                self.limits.max_input_size,
            ));
        }
        let requested = self
            .entries
            .len()
            .checked_add(1)
            .ok_or(Error::Overflow("resource file count"))?;
        self.entries.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "resource files",
            requested,
        })?;
        Ok(())
    }

    pub fn extend_bundle(&mut self, bundle: &UnityBundle) -> Result<()> {
        for entry in &bundle.entries {
            if is_resource_name(entry.name_bytes()) {
                let name = copy_bytes(entry.name_bytes(), "bundle resource name")?;
                let (data, range) = entry.shared_storage();
                self.insert_shared(UnityString::new(name), data, range)?;
            }
        }
        Ok(())
    }

    /// Finds the last exact or case-insensitive basename match.
    pub fn find(&self, name: &[u8]) -> Option<&ResourceFile> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.name.as_bytes() == name)
            .or_else(|| {
                let target = basename(name);
                self.entries
                    .iter()
                    .rev()
                    .find(|entry| ascii_eq_ignore_case(basename(entry.name.as_bytes()), target))
            })
    }

    /// Tries Unity's usual filename variants and returns a borrowed range.
    pub fn resolve(&self, path: &[u8], offset: u64, size: u64) -> Result<ResourceSlice<'_>> {
        let path = strip_archive_path(path);
        let base = basename(path);
        if base.is_empty() {
            return Err(Error::stream("resource path has no filename"));
        }
        let stem = strip_extension(base);
        let suffixes = [b".resource".as_slice(), b".assets.resS", b".resS"];
        let longest_suffix = suffixes
            .iter()
            .map(|suffix| suffix.len())
            .max()
            .unwrap_or(0);
        let candidate_capacity = stem
            .len()
            .checked_add(longest_suffix)
            .ok_or(Error::Overflow("resource filename"))?;
        if candidate_capacity > self.limits.max_string_size {
            return Err(Error::limit(
                "resource filename",
                candidate_capacity,
                self.limits.max_string_size,
            ));
        }

        let mut resource = self.find(base);
        let mut candidate = Vec::new();
        if resource.is_none() {
            candidate
                .try_reserve_exact(candidate_capacity)
                .map_err(|_| Error::Allocation {
                    kind: "resource filename candidate",
                    requested: candidate_capacity,
                })?;
            for suffix in suffixes {
                candidate.clear();
                candidate.extend_from_slice(stem);
                candidate.extend_from_slice(suffix);
                if let Some(found) = self.find(&candidate) {
                    resource = Some(found);
                    break;
                }
            }
        }
        let resource = resource.ok_or_else(|| {
            Error::stream(format!(
                "resource {:?} was not found",
                String::from_utf8_lossy(base)
            ))
        })?;
        let start = usize::try_from(offset).map_err(|_| Error::Overflow("resource offset"))?;
        let length = usize::try_from(size).map_err(|_| Error::Overflow("resource size"))?;
        if length > self.limits.max_decompressed_size {
            return Err(Error::limit(
                "resource range",
                length,
                self.limits.max_decompressed_size,
            ));
        }
        let end = start
            .checked_add(length)
            .ok_or(Error::Overflow("resource range"))?;
        resource.data().get(start..end).ok_or_else(|| {
            Error::stream(format!(
                "resource {:?} range {start}..{end} exceeds {} bytes",
                resource.name.to_string_lossy(),
                resource.len()
            ))
        })?;
        Ok(ResourceSlice {
            resource,
            range: start..end,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ResourceSlice<'a> {
    pub resource: &'a ResourceFile,
    range: Range<usize>,
}

impl<'a> ResourceSlice<'a> {
    pub fn data(&self) -> &'a [u8] {
        self.resource
            .data()
            .get(self.range.clone())
            .unwrap_or_default()
    }

    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }
}

fn strip_archive_path(path: &[u8]) -> &[u8] {
    const ARCHIVE: &[u8] = b"archive:/";
    path.strip_prefix(ARCHIVE)
        .or_else(|| {
            path.get(..ARCHIVE.len())
                .filter(|prefix| ascii_eq_ignore_case(prefix, ARCHIVE))
                .and_then(|_| path.get(ARCHIVE.len()..))
        })
        .unwrap_or(path)
}

fn basename(path: &[u8]) -> &[u8] {
    path.rsplit(|byte| matches!(byte, b'/' | b'\\'))
        .next()
        .unwrap_or(path)
}

fn strip_extension(name: &[u8]) -> &[u8] {
    name.iter()
        .rposition(|byte| *byte == b'.')
        .and_then(|index| name.get(..index))
        .unwrap_or(name)
}

fn is_resource_name(name: &[u8]) -> bool {
    [
        b".ress".as_slice(),
        b".resource",
        b".config",
        b".xml",
        b".dat",
    ]
    .iter()
    .any(|suffix| ascii_ends_with(name, suffix))
}

fn ascii_ends_with(value: &[u8], suffix: &[u8]) -> bool {
    value
        .len()
        .checked_sub(suffix.len())
        .and_then(|start| value.get(start..))
        .is_some_and(|tail| ascii_eq_ignore_case(tail, suffix))
}

fn ascii_eq_ignore_case(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.eq_ignore_ascii_case(right))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_archive_paths_and_unity_suffixes() {
        let mut store = ResourceStore::default();
        store
            .insert("CAB-main.assets.resS", (0..32).collect())
            .unwrap();
        let slice = store
            .resolve(b"archive:/folder/CAB-main.resource", 7, 5)
            .unwrap();
        assert_eq!(slice.data(), &[7, 8, 9, 10, 11]);
    }

    #[test]
    fn basename_matching_is_case_insensitive_but_complete() {
        let mut store = ResourceStore::default();
        store.insert("Folder/Foo.resS", vec![1, 2, 3]).unwrap();
        assert!(store.find(b"foo.ress").is_some());
        assert!(store.find(b"oo.ress").is_none());
    }

    #[test]
    fn empty_resource_paths_do_not_resolve_suffix_only_files() {
        let mut store = ResourceStore::default();
        for name in ["", ".resource", ".assets.resS", ".resS"] {
            store.insert(name, vec![1, 2, 3]).unwrap();
        }
        for path in [
            b"".as_slice(),
            b"/",
            b"\\",
            b"archive:/",
            b"archive:/folder/",
            b"folder\\",
        ] {
            assert!(matches!(
                store.resolve(path, 0, 1),
                Err(Error::Stream(message)) if message == "resource path has no filename"
            ));
        }
    }

    #[test]
    fn ranges_are_checked() {
        let mut store = ResourceStore::default();
        store.insert("data.resource", vec![0; 4]).unwrap();
        assert!(store.resolve(b"data.resource", 3, 2).is_err());
        assert!(store.resolve(b"data.resource", u64::MAX, 1).is_err());
    }

    #[test]
    fn resource_construction_reuses_the_payload_allocation() {
        let data = vec![7; 1024];
        let original_pointer = data.as_ptr();
        let resource = ResourceFile::new("data.resource", data);
        assert_eq!(resource.data().as_ptr(), original_pointer);
    }

    #[test]
    fn shared_resource_construction_reuses_the_arc_allocation() {
        let data = Arc::new(vec![8; 1024]);
        let original_pointer = data.as_ptr();
        let resource = ResourceFile::from_shared("data.resource", data, 0..1024).unwrap();
        assert_eq!(resource.data().as_ptr(), original_pointer);
    }

    #[test]
    fn extending_from_a_bundle_shares_entry_payloads() {
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.push_entry(crate::bundle::BundleEntry::new(
            "CAB-main.resS",
            0,
            vec![9; 1024],
        ));
        let original_pointer = bundle.entries[0].data().as_ptr();
        let mut store = ResourceStore::default();
        store.extend_bundle(&bundle).unwrap();
        assert_eq!(store.entries()[0].data().as_ptr(), original_pointer);
    }
}
