//! Transactional creation of writable streamed-resource CABs.

use super::{
    BundleEntry, DEFAULT_WRITABLE_CAB_NAME, Environment, EnvironmentEntry, EnvironmentFile, Error,
    FileIdentifier, Limits, MAX_CONTAINER_DEPTH, PathBuf, ResourceFile, Result, UnityString,
    WebFileEntry, WritableCab, clone_bytes, reserve_vec, safe_archive_name, simplify_name,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WritableCabParentKind {
    Bundle,
    Web,
}

pub(super) enum WritableCabBackingEntry {
    Bundle(BundleEntry),
    Web(WebFileEntry),
}

pub(super) struct WritableCabLocation {
    pub(super) parent_path: Vec<usize>,
    pub(super) serialized_index: usize,
}

pub(super) struct WritableCabPlan {
    pub(super) parent_path: Vec<usize>,
    pub(super) parent_kind: WritableCabParentKind,
    pub(super) serialized_index: usize,
    pub(super) resource_index: usize,
    pub(super) resource_name: String,
    pub(super) archive_path: UnityString,
    pub(super) external_index: usize,
    pub(super) file_id: i32,
    pub(super) bundle_flags: u32,
    pub(super) create_resource: bool,
    pub(super) add_external: bool,
    pub(super) committed_loaded_nodes: usize,
}

pub(super) fn plan_writable_cab(
    environment: &Environment,
    serialized_name: &str,
    requested_resource_name: &str,
) -> Result<WritableCabPlan> {
    check_writable_cab_string(
        serialized_name,
        "writable CAB SerializedFile selector",
        environment.limits,
    )?;
    validate_writable_cab_component(requested_resource_name, environment.limits)?;

    let mut location = None;
    let mut parent_path = Vec::new();
    locate_writable_cab_serialized(
        &environment.entries,
        &simplify_name(serialized_name),
        &mut parent_path,
        &mut location,
        0,
        environment.limits,
    )?;
    let location = location.ok_or_else(|| {
        Error::parse(format!(
            "SerializedFile {serialized_name:?} was not found in the environment"
        ))
    })?;
    if location.parent_path.is_empty() {
        return Err(Error::unsupported(
            "a top-level SerializedFile has no Bundle or WebFile for a writable CAB",
        ));
    }

    let parent = environment_file_at_path(&environment.entries, &location.parent_path)
        .ok_or_else(|| Error::stream("writable CAB parent could not be resolved"))?;
    let (parent_kind, entries, bundle_flags) = match parent {
        EnvironmentFile::Bundle { bundle, entries } => {
            if bundle.entries.len() != entries.len() {
                return Err(Error::stream(
                    "Bundle raw entries and parsed environment children are out of sync",
                ));
            }
            let flags = writable_cab_bundle_flags(entries, &bundle.entries);
            (WritableCabParentKind::Bundle, entries, flags)
        }
        EnvironmentFile::Web { web, entries } => {
            if web.entries.len() != entries.len() {
                return Err(Error::stream(
                    "WebFile raw entries and parsed environment children are out of sync",
                ));
            }
            (WritableCabParentKind::Web, entries, 0)
        }
        EnvironmentFile::Serialized(_)
        | EnvironmentFile::Zip { .. }
        | EnvironmentFile::Resource(_) => {
            return Err(Error::unsupported(
                "writable CAB parent must be a Bundle or WebFile",
            ));
        }
    };
    let serialized_entry = entries
        .get(location.serialized_index)
        .ok_or_else(|| Error::stream("writable CAB SerializedFile index is invalid"))?;
    let serialized = serialized_entry.file.as_serialized().ok_or_else(|| {
        Error::stream("writable CAB target changed from a SerializedFile during planning")
    })?;

    let serialized_archive_name = safe_archive_name(&serialized_entry.name)?;
    check_writable_cab_string(
        &serialized_archive_name,
        "writable CAB SerializedFile archive name",
        environment.limits,
    )?;

    let mut existing_resource_index = None;
    for (index, entry) in entries.iter().enumerate() {
        if !entry.name.eq_ignore_ascii_case(requested_resource_name) {
            continue;
        }
        if existing_resource_index.is_some() {
            return Err(Error::parse(format!(
                "multiple sibling entries match writable CAB {requested_resource_name:?}"
            )));
        }
        if entry.file.as_resource().is_none() {
            return Err(Error::parse(format!(
                "sibling entry {requested_resource_name:?} exists but is not a resource"
            )));
        }
        validate_writable_cab_component(&entry.name, environment.limits)?;
        existing_resource_index = Some(index);
    }
    let create_resource = existing_resource_index.is_none();
    if create_resource {
        let parent_limit = match parent_kind {
            WritableCabParentKind::Bundle => environment.limits.max_bundle_entries,
            WritableCabParentKind::Web => environment.limits.max_archive_entries,
        };
        check_writable_cab_count(
            entries.len(),
            parent_limit,
            match parent_kind {
                WritableCabParentKind::Bundle => "writable CAB Bundle entry count",
                WritableCabParentKind::Web => "writable CAB WebFile entry count",
            },
        )?;
        check_writable_cab_count(
            entries.len(),
            environment.limits.max_collection_len,
            "writable CAB environment child count",
        )?;
    }
    let committed_loaded_nodes = if create_resource {
        let count = environment
            .loaded_nodes
            .checked_add(1)
            .ok_or(Error::Overflow("environment file count"))?;
        if count > environment.limits.max_collection_len {
            return Err(Error::limit(
                "environment file count",
                count,
                environment.limits.max_collection_len,
            ));
        }
        count
    } else {
        environment.loaded_nodes
    };

    let resource_index = existing_resource_index.unwrap_or(entries.len());
    let actual_resource_name = existing_resource_index
        .and_then(|index| entries.get(index))
        .map(|entry| entry.name.as_str())
        .unwrap_or(requested_resource_name);
    let resource_name =
        try_clone_environment_string(actual_resource_name, "writable CAB resource name")?;
    let archive_path = make_writable_cab_archive_path(
        &serialized_archive_name,
        &resource_name,
        environment.limits,
    )?;

    let existing_external = serialized
        .externals
        .iter()
        .position(|external| external.path.as_bytes() == archive_path.as_bytes());
    let add_external = existing_external.is_none();
    if add_external {
        check_writable_cab_count(
            serialized.externals.len(),
            environment.limits.max_collection_len,
            "writable CAB external count",
        )?;
    }
    let external_index = existing_external.unwrap_or(serialized.externals.len());
    let file_id_usize = external_index
        .checked_add(1)
        .ok_or(Error::Overflow("writable CAB external file ID"))?;
    let file_id = i32::try_from(file_id_usize)
        .map_err(|_| Error::Overflow("writable CAB external file ID"))?;

    Ok(WritableCabPlan {
        parent_path: location.parent_path,
        parent_kind,
        serialized_index: location.serialized_index,
        resource_index,
        resource_name,
        archive_path,
        external_index,
        file_id,
        bundle_flags,
        create_resource,
        add_external,
        committed_loaded_nodes,
    })
}

pub(super) fn locate_writable_cab_serialized(
    entries: &[EnvironmentEntry],
    serialized_key: &str,
    parent_path: &mut Vec<usize>,
    location: &mut Option<WritableCabLocation>,
    depth: usize,
    limits: Limits,
) -> Result<()> {
    let depth_limit = limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH);
    if depth >= depth_limit {
        return Err(Error::limit(
            "writable CAB search depth",
            depth.saturating_add(1),
            depth_limit,
        ));
    }
    for (index, entry) in entries.iter().enumerate() {
        if entry.file.as_serialized().is_some() && simplify_name(&entry.name) == serialized_key {
            if location.is_some() {
                return Err(Error::parse(format!(
                    "SerializedFile selector {serialized_key:?} is ambiguous"
                )));
            }
            let mut location_path = Vec::new();
            reserve_vec(
                &mut location_path,
                parent_path.len(),
                "writable CAB parent path",
            )?;
            location_path.extend(parent_path.iter().copied());
            *location = Some(WritableCabLocation {
                parent_path: location_path,
                serialized_index: index,
            });
        }
        let children = entry.children();
        if children.is_empty() {
            continue;
        }
        reserve_vec(parent_path, 1, "writable CAB search path")?;
        parent_path.push(index);
        let result = locate_writable_cab_serialized(
            children,
            serialized_key,
            parent_path,
            location,
            depth.saturating_add(1),
            limits,
        );
        parent_path.pop();
        result?;
    }
    Ok(())
}

pub(super) fn environment_file_at_path<'a>(
    entries: &'a [EnvironmentEntry],
    path: &[usize],
) -> Option<&'a EnvironmentFile> {
    let (index, remainder) = path.split_first()?;
    let file = &entries.get(*index)?.file;
    if remainder.is_empty() {
        Some(file)
    } else {
        environment_file_at_path(file.children(), remainder)
    }
}

pub(super) fn environment_file_mut_at_path<'a>(
    entries: &'a mut [EnvironmentEntry],
    path: &[usize],
) -> Option<&'a mut EnvironmentFile> {
    let (index, remainder) = path.split_first()?;
    let file = &mut entries.get_mut(*index)?.file;
    if remainder.is_empty() {
        Some(file)
    } else {
        environment_file_mut_at_path(file.children_mut(), remainder)
    }
}

pub(super) fn writable_cab_bundle_flags(
    entries: &[EnvironmentEntry],
    raw_entries: &[BundleEntry],
) -> u32 {
    entries
        .iter()
        .enumerate()
        .find(|(_, entry)| {
            entry.file.as_resource().is_some()
                && entry
                    .name
                    .as_bytes()
                    .get(entry.name.len().saturating_sub(5)..)
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".resS"))
        })
        .or_else(|| {
            entries
                .iter()
                .enumerate()
                .find(|(_, entry)| entry.file.as_resource().is_some())
        })
        .and_then(|(index, _)| raw_entries.get(index))
        .map_or(0, |entry| entry.flags)
}

pub(super) fn reserve_writable_cab_vectors(
    entries: &mut Vec<EnvironmentEntry>,
    serialized_index: usize,
    create_resource: bool,
    add_external: bool,
) -> Result<()> {
    if create_resource {
        entries
            .try_reserve_exact(1)
            .map_err(|_| Error::Allocation {
                kind: "writable CAB environment children",
                requested: 1,
            })?;
    }
    if add_external {
        let serialized = entries
            .get_mut(serialized_index)
            .and_then(|entry| entry.file.as_serialized_mut())
            .ok_or_else(|| Error::stream("writable CAB SerializedFile disappeared"))?;
        serialized
            .externals
            .try_reserve_exact(1)
            .map_err(|_| Error::Allocation {
                kind: "writable CAB externals",
                requested: 1,
            })?;
    }
    Ok(())
}

pub(super) fn commit_writable_cab_external(
    entries: &mut [EnvironmentEntry],
    plan: &WritableCabPlan,
    external: Option<FileIdentifier>,
) -> Result<()> {
    if !plan.add_external && !plan.create_resource {
        return Ok(());
    }
    let serialized = entries
        .get_mut(plan.serialized_index)
        .and_then(|entry| entry.file.as_serialized_mut())
        .ok_or_else(|| Error::stream("writable CAB SerializedFile disappeared before commit"))?;
    if plan.add_external {
        let external =
            external.ok_or_else(|| Error::stream("writable CAB external disappeared"))?;
        serialized.externals.push(external);
    }
    serialized.mark_changed();
    Ok(())
}

pub(super) fn writable_cab_result(
    entries: &mut [EnvironmentEntry],
    plan: WritableCabPlan,
) -> Result<WritableCab<'_>> {
    let resource = entries
        .get_mut(plan.resource_index)
        .and_then(|entry| entry.file.as_resource_mut())
        .ok_or_else(|| Error::stream("writable CAB resource disappeared during commit"))?;
    Ok(WritableCab {
        resource,
        archive_path: plan.archive_path,
        external_index: plan.external_index,
        file_id: plan.file_id,
    })
}

pub(super) fn validate_writable_cab_component(name: &str, limits: Limits) -> Result<()> {
    check_writable_cab_string(name, "writable CAB resource name", limits)?;
    let safe = safe_archive_name(name)?;
    if safe != name || safe.contains('/') {
        return Err(Error::InvalidPath(PathBuf::from(name)));
    }
    Ok(())
}

pub(super) fn check_writable_cab_string(
    value: &str,
    kind: &'static str,
    limits: Limits,
) -> Result<()> {
    if value.is_empty() || value.contains('\0') {
        return Err(Error::InvalidPath(PathBuf::from(value)));
    }
    if value.len() > limits.max_string_size {
        return Err(Error::limit(kind, value.len(), limits.max_string_size));
    }
    Ok(())
}

pub(super) fn check_writable_cab_count(
    current: usize,
    maximum: usize,
    kind: &'static str,
) -> Result<()> {
    let requested = current
        .checked_add(1)
        .ok_or(Error::Overflow("writable CAB entry count"))?;
    if requested > maximum {
        return Err(Error::limit(kind, requested, maximum));
    }
    Ok(())
}

pub(super) fn make_writable_cab_archive_path(
    serialized_name: &str,
    resource_name: &str,
    limits: Limits,
) -> Result<UnityString> {
    let requested = b"archive:/"
        .len()
        .checked_add(serialized_name.len())
        .and_then(|length| length.checked_add(1))
        .and_then(|length| length.checked_add(resource_name.len()))
        .ok_or(Error::Overflow("writable CAB archive path"))?;
    if requested > limits.max_string_size {
        return Err(Error::limit(
            "writable CAB archive path length",
            requested,
            limits.max_string_size,
        ));
    }
    let mut path = Vec::new();
    reserve_vec(&mut path, requested, "writable CAB archive path")?;
    path.extend_from_slice(b"archive:/");
    path.extend_from_slice(serialized_name.as_bytes());
    path.push(b'/');
    path.extend_from_slice(resource_name.as_bytes());
    Ok(UnityString::new(path))
}

pub(super) fn try_clone_environment_string(value: &str, kind: &'static str) -> Result<String> {
    let mut output = String::new();
    output
        .try_reserve_exact(value.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: value.len(),
        })?;
    output.push_str(value);
    Ok(output)
}

impl Environment {
    /// Gets the default writable resource CAB beside `serialized_name` in its
    /// immediate Bundle or WebFile parent.
    pub fn get_writable_cab(&mut self, serialized_name: &str) -> Result<WritableCab<'_>> {
        self.get_writable_cab_named(serialized_name, DEFAULT_WRITABLE_CAB_NAME)
    }

    /// Gets a writable resource CAB beside a loaded SerializedFile and
    /// registers its external reference once.
    ///
    /// The SerializedFile must be a direct child of a Bundle or WebFile, and
    /// `resource_name` must be one safe archive component. On error, the entry
    /// and external tables are left unchanged.
    pub fn get_writable_cab_named(
        &mut self,
        serialized_name: &str,
        resource_name: &str,
    ) -> Result<WritableCab<'_>> {
        let plan = plan_writable_cab(self, serialized_name, resource_name)?;
        let external = if plan.add_external {
            Some(FileIdentifier {
                temp_empty: Some(UnityString::default()),
                guid: Some([0; 16]),
                kind: Some(0),
                path: UnityString::new(clone_bytes(
                    plan.archive_path.as_bytes(),
                    "writable CAB external path",
                )?),
            })
        } else {
            None
        };
        let child = if plan.create_resource {
            Some(EnvironmentEntry {
                name: try_clone_environment_string(
                    &plan.resource_name,
                    "writable CAB environment name",
                )?,
                file: EnvironmentFile::Resource(ResourceFile::new(Vec::new())),
            })
        } else {
            None
        };
        let backing = if plan.create_resource {
            Some(match plan.parent_kind {
                WritableCabParentKind::Bundle => WritableCabBackingEntry::Bundle(BundleEntry::new(
                    plan.resource_name.as_str(),
                    plan.bundle_flags,
                    Vec::new(),
                )),
                WritableCabParentKind::Web => WritableCabBackingEntry::Web(WebFileEntry::new(
                    plan.resource_name.as_str(),
                    Vec::new(),
                )),
            })
        } else {
            None
        };

        let loaded_nodes = &mut self.loaded_nodes;
        let parent = environment_file_mut_at_path(&mut self.entries, &plan.parent_path)
            .ok_or_else(|| Error::stream("writable CAB parent disappeared before commit"))?;
        match parent {
            EnvironmentFile::Bundle { bundle, entries } => {
                if plan.parent_kind != WritableCabParentKind::Bundle
                    || entries.len() != bundle.entries.len()
                {
                    return Err(Error::stream(
                        "writable CAB Bundle changed after transaction planning",
                    ));
                }
                reserve_writable_cab_vectors(
                    entries,
                    plan.serialized_index,
                    plan.create_resource,
                    plan.add_external,
                )?;
                if plan.create_resource {
                    bundle
                        .entries
                        .try_reserve_exact(1)
                        .map_err(|_| Error::Allocation {
                            kind: "writable CAB Bundle entries",
                            requested: 1,
                        })?;
                }
                commit_writable_cab_external(entries, &plan, external)?;
                if let (Some(WritableCabBackingEntry::Bundle(backing)), Some(child)) =
                    (backing, child)
                {
                    bundle.entries.push(backing);
                    entries.push(child);
                    *loaded_nodes = plan.committed_loaded_nodes;
                }
                writable_cab_result(entries, plan)
            }
            EnvironmentFile::Web { web, entries } => {
                if plan.parent_kind != WritableCabParentKind::Web
                    || entries.len() != web.entries.len()
                {
                    return Err(Error::stream(
                        "writable CAB WebFile changed after transaction planning",
                    ));
                }
                reserve_writable_cab_vectors(
                    entries,
                    plan.serialized_index,
                    plan.create_resource,
                    plan.add_external,
                )?;
                if plan.create_resource {
                    web.entries
                        .try_reserve_exact(1)
                        .map_err(|_| Error::Allocation {
                            kind: "writable CAB WebFile entries",
                            requested: 1,
                        })?;
                }
                commit_writable_cab_external(entries, &plan, external)?;
                if let (Some(WritableCabBackingEntry::Web(backing)), Some(child)) = (backing, child)
                {
                    web.entries.push(backing);
                    entries.push(child);
                    *loaded_nodes = plan.committed_loaded_nodes;
                }
                writable_cab_result(entries, plan)
            }
            EnvironmentFile::Serialized(_)
            | EnvironmentFile::Zip { .. }
            | EnvironmentFile::Resource(_) => Err(Error::unsupported(
                "writable CAB parent must be a Bundle or WebFile",
            )),
        }
    }
}
