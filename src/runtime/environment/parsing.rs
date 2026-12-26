//! Recursive container parsing under a shared load budget.

use std::io::Read;

use super::{
    Arc, AssetBundleKey, CompressionCodecRegistry, Cursor, EnvironmentEntry, EnvironmentFile,
    Error, FileKind, HashMap, Limits, MAX_CONTAINER_DEPTH, PathBuf, Range, ResourceFile, Result,
    SerializedFile, UnityBundle, WebFile, ZipArchive, clone_bytes, detect_file_kind,
    has_resource_suffix, has_web_signature, logical_split_base_and_index, reserve_vec,
    safe_archive_name, zip_declared_entry_count,
};

pub(super) struct LoadBudget<'a> {
    pub(super) limits: Limits,
    pub(super) loaded_bytes: &'a mut usize,
    pub(super) loaded_nodes: &'a mut usize,
    pub(super) asset_bundle_key: Option<AssetBundleKey>,
    pub(super) compression_codecs: Option<&'a CompressionCodecRegistry>,
}

impl LoadBudget<'_> {
    pub(super) fn ensure_can_charge(&self, byte_count: usize, depth: usize) -> Result<()> {
        let depth_limit = self.limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH);
        if depth >= depth_limit {
            return Err(Error::limit(
                "environment nesting depth",
                depth.saturating_add(1),
                depth_limit,
            ));
        }
        if byte_count > self.limits.max_input_size {
            return Err(Error::limit(
                "environment file size",
                byte_count,
                self.limits.max_input_size,
            ));
        }
        if *self.loaded_nodes >= self.limits.max_collection_len {
            return Err(Error::limit(
                "environment file count",
                self.loaded_nodes.saturating_add(1),
                self.limits.max_collection_len,
            ));
        }
        let total = self
            .loaded_bytes
            .checked_add(byte_count)
            .ok_or(Error::Overflow("environment expanded byte count"))?;
        if total > self.limits.max_decompressed_size {
            return Err(Error::limit(
                "environment expanded byte count",
                total,
                self.limits.max_decompressed_size,
            ));
        }
        Ok(())
    }

    pub(super) fn charge(&mut self, byte_count: usize, depth: usize) -> Result<()> {
        self.ensure_can_charge(byte_count, depth)?;
        *self.loaded_bytes = self
            .loaded_bytes
            .checked_add(byte_count)
            .ok_or(Error::Overflow("environment expanded byte count"))?;
        *self.loaded_nodes += 1;
        Ok(())
    }

    pub(super) fn charge_expansion(&mut self, byte_count: usize) -> Result<()> {
        let total = self
            .loaded_bytes
            .checked_add(byte_count)
            .ok_or(Error::Overflow("environment expanded byte count"))?;
        if total > self.limits.max_decompressed_size {
            return Err(Error::limit(
                "environment expanded byte count",
                total,
                self.limits.max_decompressed_size,
            ));
        }
        *self.loaded_bytes = total;
        Ok(())
    }

    pub(super) fn ensure_child_slots(&self, count: usize, kind: &'static str) -> Result<()> {
        let total = self
            .loaded_nodes
            .checked_add(count)
            .ok_or(Error::Overflow("environment file count"))?;
        if total > self.limits.max_collection_len {
            return Err(Error::limit(kind, total, self.limits.max_collection_len));
        }
        Ok(())
    }

    pub(super) fn remaining_bytes(&self) -> usize {
        self.limits
            .max_decompressed_size
            .saturating_sub(*self.loaded_bytes)
    }
}

pub(super) fn parse_entry(
    name: String,
    data: Vec<u8>,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentEntry> {
    if name.len() > budget.limits.max_string_size {
        return Err(Error::limit(
            "environment file name length",
            name.len(),
            budget.limits.max_string_size,
        ));
    }
    budget.charge(data.len(), depth)?;
    let kind = detect_file_kind(&data, Some(&name));
    let file = match kind {
        FileKind::Serialized => EnvironmentFile::Serialized(
            SerializedFile::from_bytes_with_limits(data, budget.limits)?,
        ),
        FileKind::Bundle => {
            if data.starts_with(&[0xfa; 8]) {
                return Err(Error::unsupported("encrypted Unity bundles"));
            }
            let encoded_len = data.len();
            let bundle = match (budget.asset_bundle_key, budget.compression_codecs) {
                (Some(key), Some(codecs)) => UnityBundle::from_bytes_with_key_codecs_and_limits(
                    data,
                    key.into_bytes(),
                    codecs,
                    budget.limits,
                )?,
                (Some(key), None) => UnityBundle::from_bytes_with_key_and_limits(
                    data,
                    key.into_bytes(),
                    budget.limits,
                )?,
                (None, Some(codecs)) => {
                    UnityBundle::from_bytes_with_codecs_and_limits(data, codecs, budget.limits)?
                }
                (None, None) => UnityBundle::from_bytes_with_limits(data, budget.limits)?,
            };
            parse_bundle_environment_file(bundle, encoded_len, depth, budget)?
        }
        FileKind::Web => {
            let certain = has_web_signature(&data);
            if certain {
                let encoded_len = data.len();
                let web = WebFile::from_bytes_with_limits(data, budget.limits)?;
                parse_web_file(web, encoded_len, depth, budget)?
            } else {
                let parsed = WebFile::from_bytes_with_limits(
                    clone_bytes(&data, "compressed WebFile probe")?,
                    budget.limits,
                );
                match parsed {
                    Ok(web) => parse_web_file(web, data.len(), depth, budget)?,
                    Err(_) => EnvironmentFile::Resource(ResourceFile::new(data)),
                }
            }
        }
        FileKind::Zip => parse_zip(data, depth, budget)?,
        FileKind::Resource => {
            let parsed = if data.len() >= 20 && !has_resource_suffix(Some(&name)) {
                WebFile::from_bytes_with_limits(
                    clone_bytes(&data, "Brotli WebFile probe")?,
                    budget.limits,
                )
                .ok()
            } else {
                None
            };
            match parsed {
                Some(web) => parse_web_file(web, data.len(), depth, budget)?,
                None => EnvironmentFile::Resource(ResourceFile::new(data)),
            }
        }
    };
    Ok(EnvironmentEntry { name, file })
}

pub(super) fn parse_bundle_environment_file(
    bundle: UnityBundle,
    encoded_len: usize,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentFile> {
    let decoded_len = bundle.blocks.iter().try_fold(0usize, |total, block| {
        total
            .checked_add(block.uncompressed_size as usize)
            .ok_or(Error::Overflow("bundle decoded size"))
    })?;
    budget.charge_expansion(decoded_len.saturating_sub(encoded_len))?;
    budget.ensure_child_slots(bundle.entries.len(), "environment bundle child count")?;
    let mut entries = Vec::new();
    reserve_vec(
        &mut entries,
        bundle.entries.len(),
        "environment bundle children",
    )?;
    for entry in &bundle.entries {
        let child_depth = depth.saturating_add(1);
        budget.ensure_can_charge(entry.len(), child_depth)?;
        let kind = detect_file_kind(entry.data(), Some(&entry.name));
        let mut child = match kind {
            FileKind::Resource if has_resource_suffix(Some(&entry.name)) => {
                let (storage, range) = entry.shared_storage();
                parse_shared_resource_entry(
                    entry.name.clone(),
                    storage,
                    range,
                    child_depth,
                    budget,
                )?
            }
            FileKind::Serialized => {
                let (storage, range) = entry.shared_storage();
                parse_shared_serialized_entry(
                    entry.name.clone(),
                    storage,
                    range,
                    child_depth,
                    budget,
                )?
            }
            _ => {
                let child_data = clone_bytes(entry.data(), "bundle entry data")?;
                parse_entry(entry.name.clone(), child_data, child_depth, budget)?
            }
        };
        let mut ignored_count = 0;
        if crate::version::UnityVersion::parse(&bundle.unity_revision).is_ok() {
            apply_fallback_version(&mut child, &bundle.unity_revision, &mut ignored_count)?;
        }
        entries.push(child);
    }
    Ok(EnvironmentFile::Bundle { bundle, entries })
}

pub(super) fn set_entry_dependency(entry: &mut EnvironmentEntry, is_dependency: bool) {
    match &mut entry.file {
        EnvironmentFile::Serialized(file) => file.is_dependency = is_dependency,
        EnvironmentFile::Bundle { entries, .. }
        | EnvironmentFile::Web { entries, .. }
        | EnvironmentFile::Zip { entries } => {
            for child in entries {
                set_entry_dependency(child, is_dependency);
            }
        }
        EnvironmentFile::Resource(_) => {}
    }
}

pub(super) fn apply_fallback_version(
    entry: &mut EnvironmentEntry,
    version: &str,
    updated: &mut usize,
) -> Result<()> {
    match &mut entry.file {
        EnvironmentFile::Serialized(file) => {
            if file.set_fallback_unity_version(version)? {
                *updated = updated
                    .checked_add(1)
                    .ok_or(Error::Overflow("fallback-version asset count"))?;
            }
        }
        EnvironmentFile::Bundle { entries, .. }
        | EnvironmentFile::Web { entries, .. }
        | EnvironmentFile::Zip { entries } => {
            for child in entries {
                apply_fallback_version(child, version, updated)?;
            }
        }
        EnvironmentFile::Resource(_) => {}
    }
    Ok(())
}

pub(super) fn parse_web_file(
    web: WebFile,
    encoded_len: usize,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentFile> {
    let decoded_len = web.entries.iter().try_fold(
        web.signature
            .len()
            .checked_add(5)
            .ok_or(Error::Overflow("WebFile decoded size"))?,
        |maximum, entry| {
            let end = entry
                .source_offset
                .checked_add(entry.len())
                .ok_or(Error::Overflow("WebFile decoded size"))?;
            Ok::<usize, Error>(maximum.max(end))
        },
    )?;
    budget.charge_expansion(decoded_len.saturating_sub(encoded_len))?;
    budget.ensure_child_slots(web.entries.len(), "environment WebFile child count")?;
    let mut entries = Vec::new();
    reserve_vec(
        &mut entries,
        web.entries.len(),
        "environment WebFile children",
    )?;
    for entry in &web.entries {
        let child_depth = depth.saturating_add(1);
        budget.ensure_can_charge(entry.len(), child_depth)?;
        let kind = detect_file_kind(entry.data(), Some(&entry.path));
        let child = match kind {
            FileKind::Resource if has_resource_suffix(Some(&entry.path)) => {
                let (storage, range) = entry.shared_storage();
                parse_shared_resource_entry(
                    entry.path.clone(),
                    storage,
                    range,
                    child_depth,
                    budget,
                )?
            }
            FileKind::Serialized => {
                let (storage, range) = entry.shared_storage();
                parse_shared_serialized_entry(
                    entry.path.clone(),
                    storage,
                    range,
                    child_depth,
                    budget,
                )?
            }
            _ => {
                let child_data = clone_bytes(entry.data(), "WebFile entry data")?;
                parse_entry(entry.path.clone(), child_data, child_depth, budget)?
            }
        };
        entries.push(child);
    }
    Ok(EnvironmentFile::Web { web, entries })
}

pub(super) fn parse_shared_resource_entry(
    name: String,
    data: Arc<Vec<u8>>,
    range: Range<usize>,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentEntry> {
    if name.len() > budget.limits.max_string_size {
        return Err(Error::limit(
            "environment file name length",
            name.len(),
            budget.limits.max_string_size,
        ));
    }
    let size = range
        .end
        .checked_sub(range.start)
        .ok_or(Error::Overflow("environment resource range"))?;
    budget.charge(size, depth)?;
    Ok(EnvironmentEntry {
        name,
        file: EnvironmentFile::Resource(ResourceFile::from_shared(data, range)?),
    })
}

pub(super) fn parse_shared_serialized_entry(
    name: String,
    data: Arc<Vec<u8>>,
    range: Range<usize>,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentEntry> {
    if name.len() > budget.limits.max_string_size {
        return Err(Error::limit(
            "environment file name length",
            name.len(),
            budget.limits.max_string_size,
        ));
    }
    let size = range
        .end
        .checked_sub(range.start)
        .ok_or(Error::Overflow("environment serialized range"))?;
    budget.charge(size, depth)?;
    Ok(EnvironmentEntry {
        name,
        file: EnvironmentFile::Serialized(SerializedFile::from_shared_range(
            data,
            range,
            budget.limits,
        )?),
    })
}

pub(super) fn parse_zip(
    data: Vec<u8>,
    depth: usize,
    budget: &mut LoadBudget<'_>,
) -> Result<EnvironmentFile> {
    if let Some(count) = zip_declared_entry_count(&data)?
        && count > budget.limits.max_archive_entries
    {
        return Err(Error::limit(
            "ZIP entry count",
            count,
            budget.limits.max_archive_entries,
        ));
    }

    let cursor = Cursor::new(data.as_slice());
    let mut archive = ZipArchive::new(cursor)?;
    if archive.len() > budget.limits.max_archive_entries {
        return Err(Error::limit(
            "ZIP entry count",
            archive.len(),
            budget.limits.max_archive_entries,
        ));
    }
    let mut members = Vec::<(String, Vec<(usize, usize)>)>::new();
    let mut split_groups = HashMap::<String, usize>::new();
    for index in 0..archive.len() {
        let mut file = archive.by_index_raw(index)?;
        if file.name().len() > budget.limits.max_string_size {
            return Err(Error::limit(
                "ZIP member name length",
                file.name().len(),
                budget.limits.max_string_size,
            ));
        }
        let name = safe_archive_name(file.name())?;
        if file.is_symlink() {
            return Err(Error::InvalidPath(PathBuf::from(file.name())));
        }
        if let Some(mode) = file.unix_mode() {
            let file_type = mode & 0o170000;
            if file_type != 0 && file_type != 0o040000 && file_type != 0o100000 {
                return Err(Error::InvalidPath(PathBuf::from(file.name())));
            }
        }
        if file.is_dir() {
            continue;
        }
        if file.compression() == zip::CompressionMethod::Lzma {
            // Check the dictionary before zip initializes its LZMA decoder.
            // Method 14 stores a two-byte version, a two-byte properties
            // length, then the same five LZMA properties used by bundles.
            let mut header = [0; 9];
            file.read_exact(&mut header)?;
            let [_, _, 5, 0, _, a, b, c, d] = header else {
                return Err(Error::parse("invalid ZIP LZMA properties size"));
            };
            crate::compression::check_lzma_dictionary_size(u32::from_le_bytes([a, b, c, d]))?;
        }

        if let Some((base, part_index)) = logical_split_base_and_index(&name) {
            let member_index = if let Some(member_index) = split_groups.get(&base) {
                *member_index
            } else {
                budget.ensure_child_slots(
                    members.len().saturating_add(1),
                    "environment ZIP child count",
                )?;
                reserve_vec(&mut members, 1, "environment ZIP members")?;
                split_groups.try_reserve(1).map_err(|_| Error::Allocation {
                    kind: "environment ZIP split groups",
                    requested: split_groups.len().saturating_add(1),
                })?;
                let member_index = members.len();
                split_groups.insert(base.clone(), member_index);
                members.push((base, Vec::new()));
                member_index
            };
            let (_, parts) = &mut members[member_index];
            reserve_vec(parts, 1, "environment ZIP split parts")?;
            parts.push((part_index, index));
        } else {
            budget.ensure_child_slots(
                members.len().saturating_add(1),
                "environment ZIP child count",
            )?;
            reserve_vec(&mut members, 1, "environment ZIP members")?;
            let mut parts = Vec::new();
            reserve_vec(&mut parts, 1, "environment ZIP member parts")?;
            parts.push((0, index));
            members.push((name, parts));
        }
    }
    budget.ensure_child_slots(members.len(), "environment ZIP child count")?;
    let mut entries = Vec::new();
    reserve_vec(&mut entries, members.len(), "environment ZIP children")?;
    for (name, mut parts) in members {
        parts.sort_unstable();
        let first_index = usize::from(parts[0].0 == 1);
        let mut payload = Vec::new();
        for (offset, (part_index, archive_index)) in parts.into_iter().enumerate() {
            let expected_index = first_index
                .checked_add(offset)
                .ok_or(Error::Overflow("ZIP split-file index"))?;
            if part_index != expected_index {
                return Err(Error::parse(format!(
                    "ZIP split file {name:?} is missing .split{expected_index}"
                )));
            }
            let mut file = archive.by_index(archive_index)?;
            let declared =
                usize::try_from(file.size()).map_err(|_| Error::Overflow("ZIP member size"))?;
            let joined_size = payload
                .len()
                .checked_add(declared)
                .ok_or(Error::Overflow("ZIP member size"))?;
            if joined_size > budget.limits.max_input_size {
                return Err(Error::limit(
                    "ZIP member size",
                    joined_size,
                    budget.limits.max_input_size,
                ));
            }
            let remaining = budget.remaining_bytes();
            if joined_size > remaining {
                return Err(Error::limit(
                    "environment expanded byte count",
                    joined_size,
                    remaining,
                ));
            }
            budget.ensure_can_charge(joined_size, depth.saturating_add(1))?;

            reserve_vec(&mut payload, declared, "ZIP member data")?;
            let read_limit = u64::try_from(declared)
                .unwrap_or(u64::MAX)
                .saturating_add(1);
            let start = payload.len();
            (&mut file).take(read_limit).read_to_end(&mut payload)?;
            let produced = payload.len().saturating_sub(start);
            if produced > declared {
                return Err(Error::limit("ZIP member size", produced, declared));
            }
            if produced != declared {
                return Err(Error::parse(format!(
                    "ZIP member {name:?} produced {} bytes; its directory declares {declared}",
                    produced
                )));
            }
        }
        entries.push(parse_entry(name, payload, depth.saturating_add(1), budget)?);
    }
    Ok(EnvironmentFile::Zip { entries })
}
