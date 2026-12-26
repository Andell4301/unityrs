//! GameObject traversal, built-in dependencies, and reusable export paths.

use super::{
    AssetDirectoryWriter, AssetFilter, AudioDecoder, ClassIDType, DynamicObject, Environment,
    Error, ExtractOptions, ExtractionReport, ExtractionResources, FileIdentifier, HashSet, PPtr,
    Path, PathBuf, ResolvedObject, Result, SerializedFile, asset_filter_includes, export_resolved,
    image_destination, is_exportable_class, object_export_name, object_identity, record_failure,
    with_default_extension,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn export_game_object_graph<'a>(
    environment: &'a Environment,
    source_name: &str,
    root: ResolvedObject<'a>,
    output_directory: PathBuf,
    options: ExtractOptions,
    resources: &mut ExtractionResources,
    audio_decoder: Option<&dyn AudioDecoder>,
    filter: Option<&dyn AssetFilter>,
    report: &mut ExtractionReport,
    used_paths: &mut HashSet<PathBuf>,
    exported_objects: &mut HashSet<(*const SerializedFile, i64)>,
    mut writer: Option<&mut AssetDirectoryWriter>,
) -> Result<()> {
    let root_dynamic = match DynamicObject::read_info(root.file, root.info) {
        Ok(dynamic) => dynamic,
        Err(error) => {
            record_failure(
                report,
                source_name,
                root.info.path_id,
                root.info.class_id,
                error,
                options.continue_on_error,
            )?;
            return Ok(());
        }
    };
    if !asset_filter_includes(filter, source_name, root.info, Some(&root_dynamic)) {
        return Ok(());
    }
    exported_objects.insert(object_identity(root.file, root.info.path_id));

    // References are crawled depth-first. Gather that order before exporting so
    // collisions and Sprite-owned texture suppression stay stable.
    let mut ordered = Vec::new();
    let mut stack = Vec::new();
    stack.try_reserve_exact(1).map_err(|_| Error::Allocation {
        kind: "GameObject traversal stack",
        requested: 1,
    })?;
    stack.push((root, Some(root_dynamic)));
    let mut traversed = HashSet::new();
    while let Some((current, prefetched_dynamic)) = stack.pop() {
        let identity = object_identity(current.file, current.info.path_id);
        if !traversed.insert(identity) {
            continue;
        }
        if traversed.len() > environment.limits().max_collection_len {
            return Err(Error::limit(
                "GameObject reference graph",
                traversed.len(),
                environment.limits().max_collection_len,
            ));
        }
        ordered.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "GameObject traversal order",
            requested: ordered.len().saturating_add(1),
        })?;
        ordered.push(current);

        let pointers = match prefetched_dynamic.map_or_else(
            || DynamicObject::read_info_pointers(current.file, current.info),
            |dynamic| dynamic.pointers(&current.file.limits()),
        ) {
            Ok(pointers) => pointers,
            Err(error) => {
                record_failure(
                    report,
                    source_name,
                    current.info.path_id,
                    current.info.class_id,
                    error,
                    options.continue_on_error,
                )?;
                continue;
            }
        };
        let mut children = Vec::new();
        children
            .try_reserve(pointers.len())
            .map_err(|_| Error::Allocation {
                kind: "GameObject traversal children",
                requested: pointers.len(),
            })?;
        for pointer in pointers {
            if pointer.is_null() {
                continue;
            }
            let resolved = match pointer.resolve(current.file, environment) {
                Ok(resolved) => resolved,
                Err(_) if points_to_unavailable_builtin(pointer, &current.file.externals) => {
                    continue;
                }
                Err(error) => {
                    record_failure(
                        report,
                        source_name,
                        pointer.path_id,
                        0,
                        error,
                        options.continue_on_error,
                    )?;
                    continue;
                }
            };
            let referenced_identity = object_identity(resolved.file, resolved.info.path_id);
            if traversed.contains(&referenced_identity) {
                continue;
            }
            children.push(resolved);
        }
        push_depth_first_children(&mut stack, children)?;
    }

    for resolved in ordered.into_iter().skip(1) {
        if resolved.info.class_id == ClassIDType::GAME_OBJECT.value() {
            continue;
        }
        let referenced_identity = object_identity(resolved.file, resolved.info.path_id);
        if exported_objects.contains(&referenced_identity)
            || !is_exportable_class(resolved.info.class_id, options)
        {
            continue;
        }
        if !asset_filter_includes(filter, source_name, resolved.info, None) {
            continue;
        }
        let decoded = DynamicObject::read_info(resolved.file, resolved.info).ok();
        let name = object_export_name(resolved.info.class_id, decoded.as_ref());
        export_resolved(
            environment,
            source_name,
            resolved,
            output_directory.join(name),
            ExtractOptions {
                append_path_id: true,
                ..options
            },
            resources,
            audio_decoder,
            filter,
            report,
            used_paths,
            writer.as_deref_mut(),
            decoded.as_ref(),
            Some(exported_objects),
        )?;
    }
    Ok(())
}

pub(super) fn push_depth_first_children<T>(
    stack: &mut Vec<(T, Option<DynamicObject>)>,
    children: Vec<T>,
) -> Result<()> {
    stack
        .try_reserve(children.len())
        .map_err(|_| Error::Allocation {
            kind: "GameObject traversal stack",
            requested: stack.len().saturating_add(children.len()),
        })?;
    for child in children.into_iter().rev() {
        stack.push((child, None));
    }
    Ok(())
}

pub(super) fn points_to_unavailable_builtin(pointer: PPtr, externals: &[FileIdentifier]) -> bool {
    let Some(index) = pointer
        .file_id
        .checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
    else {
        return false;
    };
    externals
        .get(index)
        .is_some_and(|external| is_unity_builtin_resource(external.path.as_bytes()))
}

pub(super) fn reusable_output_path(
    class_id: i32,
    suggested: PathBuf,
    previous: &Path,
) -> Option<PathBuf> {
    let class_id = ClassIDType(class_id);
    if class_id == ClassIDType::TEXTURE2_D || class_id == ClassIDType::SPRITE {
        // A GameObject child and its direct container entry may request
        // different formats for the same image. Only copy matching bytes.
        let (path, format) = image_destination(suggested);
        (image::ImageFormat::from_path(previous).ok()? == format).then_some(path)
    } else if class_id == ClassIDType::MESH {
        Some(with_default_extension(suggested, "obj"))
    } else {
        // Audio can produce multiple files and may invoke a caller-supplied
        // decoder. Cheap exports stay uncached so unique/text-heavy bundles
        // do not pay for metadata that cannot materially improve throughput.
        None
    }
}

pub(super) fn object_output_can_be_reused(class_id: i32) -> bool {
    let class_id = ClassIDType(class_id);
    class_id == ClassIDType::TEXTURE2_D
        || class_id == ClassIDType::SPRITE
        || class_id == ClassIDType::MESH
}

pub(super) fn is_unity_builtin_resource(path: &[u8]) -> bool {
    let name = path
        .rsplit(|byte| *byte == b'/' || *byte == b'\\')
        .next()
        .unwrap_or(path);
    name.eq_ignore_ascii_case(b"unity_builtin_extra")
        || name.eq_ignore_ascii_case(b"unity default resources")
}
