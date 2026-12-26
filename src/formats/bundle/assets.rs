//! Read serialized members without copying the bundle's decompressed storage.

use super::{
    BundleEntry, Error, Limits, Result, SerializedFile, UnityBundle, UnityVersion,
    is_resource_name, reserve_exact,
};
use crate::enums::BuildTarget;
use crate::{FileKind, detect_file_kind};

const SERIALIZED_FILE_FLAG: u32 = 0x04;

/// Outcome for one directory entry in a [`PlatformRewriteReport`].
#[derive(Debug)]
#[non_exhaustive]
pub enum PlatformRewrite {
    /// The target was updated from this platform.
    Patched { previous: BuildTarget },
    /// The file already declared the requested platform.
    AlreadyTarget,
    /// A resource or other non-serialized entry.
    Skipped,
    /// Parsing or rewriting failed. The original entry was retained.
    Failed(Error),
}

/// Saved bundle and the result of each attempted platform change.
#[derive(Debug)]
pub struct PlatformRewriteReport {
    pub bytes: Vec<u8>,
    /// Names and outcomes in directory order, including duplicate names.
    pub entries: Vec<(String, PlatformRewrite)>,
}

impl BundleEntry {
    fn is_serialized(&self) -> bool {
        match detect_file_kind(self.data(), Some(&self.name)) {
            FileKind::Serialized => true,
            // A damaged header can fail detection. Surface the parse error when
            // the directory explicitly marks this as a serialized file.
            FileKind::Resource => {
                self.flags & SERIALIZED_FILE_FLAG != 0 && !is_resource_name(&self.name)
            }
            _ => false,
        }
    }

    pub(super) fn parse_serialized(&self, limits: Limits) -> Result<SerializedFile> {
        let (storage, range) = self.shared_storage();
        SerializedFile::from_shared_range(storage, range, limits)
    }

    fn rewrite_platform(&mut self, target: BuildTarget, limits: Limits) -> Result<PlatformRewrite> {
        if !self.is_serialized() {
            return Ok(PlatformRewrite::Skipped);
        }
        let mut file = self.parse_serialized(limits)?;
        if file.version < 8 {
            return Err(Error::unsupported(format!(
                "SerializedFile format {} has no target platform",
                file.version
            )));
        }
        let previous = file.target_platform;
        if previous == target {
            return Ok(PlatformRewrite::AlreadyTarget);
        }
        file.set_target_platform(target);
        self.set_data(file.save()?);
        Ok(PlatformRewrite::Patched { previous })
    }
}

impl UnityBundle {
    /// Parses direct serialized members on demand in directory order.
    ///
    /// Each file shares the bundle's decompressed bytes and inherits its limits.
    /// A valid bundle revision supplies the effective version only when the
    /// member has none. A failed parse is returned alongside its entry and
    /// leaves subsequent entries available. Resources are skipped.
    ///
    /// Use [`SerializedFile::object_refs_in`] with this bundle for streamed data.
    pub fn serialized_entries(
        &self,
    ) -> impl Iterator<Item = (&BundleEntry, Result<SerializedFile>)> + '_ {
        let revision = self.version_engine();
        let fallback = UnityVersion::parse(revision).is_ok().then_some(revision);
        self.entries
            .iter()
            .filter(|entry| entry.is_serialized())
            .map(move |entry| {
                let parsed = entry.parse_serialized(self.limits).and_then(|mut file| {
                    if let Some(version) = fallback {
                        file.set_fallback_unity_version(version)?;
                    }
                    Ok(file)
                });
                (entry, parsed)
            })
    }

    /// Updates target platform metadata in direct serialized members and saves
    /// the bundle. Each member is parsed under the bundle's limits.
    /// Platform-specific payloads retain their original encoding.
    ///
    /// Inspect [`PlatformRewriteReport::entries`] before using the bytes if all
    /// members must succeed. A failed member keeps its original bytes. Errors
    /// packing the bundle itself are returned directly.
    pub fn save_with_platform_report(
        mut self,
        platform: impl Into<BuildTarget>,
    ) -> Result<PlatformRewriteReport> {
        let target = platform.into();
        let mut entries = Vec::new();
        reserve_exact(&mut entries, self.entries.len(), "platform rewrite report")?;
        for entry in &mut self.entries {
            let status = entry
                .rewrite_platform(target, self.limits)
                .unwrap_or_else(PlatformRewrite::Failed);
            entries.push((entry.name.clone(), status));
        }
        Ok(PlatformRewriteReport {
            bytes: self.save()?,
            entries,
        })
    }
}
