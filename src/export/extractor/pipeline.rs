//! Asset ordering, filtering, extraction, and per-object failure reporting.

use super::{
    AssetContainer, AssetDirectoryWriter, AssetFilter, AssetFilterContext, AudioDecoder,
    ClassIDType, DynamicObject, Environment, Error, ExportedAsset, ExtractOptions,
    ExtractionCollisionPolicy, ExtractionFailure, ExtractionReport, ExtractionResources, HashSet,
    ObjectExport, ObjectIdentity, PPtr, Path, PathBuf, ResolvedObject, Result, SerializedFile,
    SpriteTextureCache, WrittenExtractionReport, allocate_output_path, container_path,
    export_game_object_graph, export_object, game_object_output_directory, object_export_name,
    object_output_can_be_reused, reusable_output_path,
};

/// Extracts the supported asset families - GameObject, Sprite, Font,
/// Mesh, MonoBehaviour, Shader, TextAsset and Texture2D - recording per-object
/// failures instead of aborting when `continue_on_error` is set.
///
/// Sprites and textures use the requested PNG, JPEG, GIF, WebP, BMP, TGA,
/// TIFF or QOI extension. Other or missing extensions become `.png`. JPEG
/// discards alpha and GIF quantizes colors and transparency.
pub fn extract_assets(
    environment: &Environment,
    options: ExtractOptions,
    audio_decoder: Option<&dyn AudioDecoder>,
) -> Result<ExtractionReport> {
    extract_assets_internal(environment, options, audio_decoder, None, None)
}

pub fn extract_assets_with_filter(
    environment: &Environment,
    options: ExtractOptions,
    audio_decoder: Option<&dyn AudioDecoder>,
    filter: &dyn AssetFilter,
) -> Result<ExtractionReport> {
    extract_assets_internal(environment, options, audio_decoder, Some(filter), None)
}

/// Extracts assets directly to disk and releases each encoded payload after it
/// is written. Files completed before a later fatal error remain on disk.
pub fn extract_assets_to_directory(
    environment: &Environment,
    options: ExtractOptions,
    audio_decoder: Option<&dyn AudioDecoder>,
    output_directory: impl AsRef<Path>,
    overwrite: bool,
) -> Result<WrittenExtractionReport> {
    let mut writer = AssetDirectoryWriter::new(output_directory.as_ref(), overwrite, false)?;
    let report =
        extract_assets_internal(environment, options, audio_decoder, None, Some(&mut writer))?;
    Ok(WrittenExtractionReport {
        written: writer.written,
        failures: report.failures,
    })
}

pub fn extract_assets_to_directory_with_filter(
    environment: &Environment,
    options: ExtractOptions,
    audio_decoder: Option<&dyn AudioDecoder>,
    filter: &dyn AssetFilter,
    output_directory: impl AsRef<Path>,
    overwrite: bool,
) -> Result<WrittenExtractionReport> {
    let mut writer = AssetDirectoryWriter::new(output_directory.as_ref(), overwrite, false)?;
    let report = extract_assets_internal(
        environment,
        options,
        audio_decoder,
        Some(filter),
        Some(&mut writer),
    )?;
    Ok(WrittenExtractionReport {
        written: writer.written,
        failures: report.failures,
    })
}

pub(super) fn extract_assets_internal(
    environment: &Environment,
    options: ExtractOptions,
    audio_decoder: Option<&dyn AudioDecoder>,
    filter: Option<&dyn AssetFilter>,
    mut writer: Option<&mut AssetDirectoryWriter>,
) -> Result<ExtractionReport> {
    let mut resources = ExtractionResources {
        store: environment.resource_store()?,
        sprite_textures: SpriteTextureCache::new(environment.limits()),
    };
    let mut report = ExtractionReport::default();
    let mut used_paths = HashSet::new();

    if options.use_container {
        let mut entries = Vec::new();
        for (environment_entry, file) in environment.assets() {
            let asset_bundle = file
                .objects
                .iter()
                .find(|object| object.class_id == ClassIDType::ASSET_BUNDLE.value());
            let Some(container) = handle_container_result(
                AssetContainer::from_serialized_file(file),
                &mut report,
                environment_entry.name.as_str(),
                asset_bundle.map_or(0, |object| object.path_id),
                options.continue_on_error,
            )?
            else {
                continue;
            };
            let entry_count = container.len();
            let requested = entries
                .len()
                .checked_add(entry_count)
                .ok_or(Error::Overflow("AssetBundle extraction entries"))?;
            if requested > environment.limits().max_collection_len {
                return Err(Error::limit(
                    "AssetBundle extraction entries",
                    requested,
                    environment.limits().max_collection_len,
                ));
            }
            entries
                .try_reserve(entry_count)
                .map_err(|_| Error::Allocation {
                    kind: "AssetBundle extraction entries",
                    requested,
                })?;
            entries.extend(container.into_entries().into_iter().map(|entry| {
                let priority = entry
                    .info
                    .asset
                    .resolve(file, environment)
                    .as_ref()
                    .map_or(usize::MAX, |resolved| {
                        export_type_priority(resolved.info.class_id)
                    });
                (priority, environment_entry, file, entry)
            }));
        }
        entries.sort_by_key(|(priority, _, _, _)| *priority);
        for (_, environment_entry, file, entry) in entries {
            if entry.info.asset.is_null() {
                continue;
            }
            let resolved = match entry.info.asset.resolve(file, environment) {
                Ok(resolved) => resolved,
                Err(error) => {
                    record_failure(
                        &mut report,
                        environment_entry.name.as_str(),
                        entry.info.asset.path_id,
                        0,
                        error,
                        options.continue_on_error,
                    )?;
                    continue;
                }
            };
            if !asset_filter_includes(filter, environment_entry.name.as_str(), resolved.info, None)
            {
                continue;
            }
            let suggested = container_path(
                entry.path.to_string_lossy().as_ref(),
                options.ignore_first_container_directories,
            )?;
            if resolved.info.class_id == ClassIDType::GAME_OBJECT.value() {
                let mut exported_objects = HashSet::new();
                export_game_object_graph(
                    environment,
                    environment_entry.name.as_str(),
                    resolved,
                    game_object_output_directory(
                        suggested,
                        resolved.info.path_id,
                        options.append_path_id,
                    )?,
                    options,
                    &mut resources,
                    audio_decoder,
                    filter,
                    &mut report,
                    &mut used_paths,
                    &mut exported_objects,
                    writer.as_deref_mut(),
                )?;
                continue;
            }
            if !is_exportable_class(resolved.info.class_id, options) {
                continue;
            }
            export_resolved(
                environment,
                environment_entry.name.as_str(),
                resolved,
                suggested,
                options,
                &mut resources,
                audio_decoder,
                filter,
                &mut report,
                &mut used_paths,
                writer.as_deref_mut(),
                None,
                None,
            )?;
        }
    } else {
        let mut objects = environment
            .objects()
            .filter(|(_, _, info)| {
                info.class_id == ClassIDType::GAME_OBJECT.value()
                    || is_exportable_class(info.class_id, options)
            })
            .collect::<Vec<_>>();
        objects.sort_by_key(|(_, _, info)| export_type_priority(info.class_id));
        let expected_outputs = objects.len();
        used_paths
            .try_reserve(expected_outputs)
            .map_err(|_| Error::Allocation {
                kind: "extracted output paths",
                requested: expected_outputs,
            })?;
        if writer.is_none() {
            report
                .assets
                .try_reserve(expected_outputs)
                .map_err(|_| Error::Allocation {
                    kind: "extracted asset report",
                    requested: expected_outputs,
                })?;
        }
        let mut exported_objects = HashSet::new();
        for (environment_entry, file, info) in objects {
            let is_game_object = info.class_id == ClassIDType::GAME_OBJECT.value();
            if !asset_filter_includes(filter, environment_entry.name.as_str(), info, None) {
                continue;
            }
            let identity = object_identity(file, info.path_id);
            if exported_objects.contains(&identity) {
                continue;
            }
            let decoded = DynamicObject::read_info(file, info).ok();
            let name = object_export_name(info.class_id, decoded.as_ref());
            if is_game_object {
                export_game_object_graph(
                    environment,
                    environment_entry.name.as_str(),
                    ResolvedObject { file, info },
                    game_object_output_directory(
                        PathBuf::from(name),
                        info.path_id,
                        options.append_path_id,
                    )?,
                    options,
                    &mut resources,
                    audio_decoder,
                    filter,
                    &mut report,
                    &mut used_paths,
                    &mut exported_objects,
                    writer.as_deref_mut(),
                )?;
                continue;
            }
            export_resolved(
                environment,
                environment_entry.name.as_str(),
                ResolvedObject { file, info },
                PathBuf::from(name),
                options,
                &mut resources,
                audio_decoder,
                filter,
                &mut report,
                &mut used_paths,
                writer.as_deref_mut(),
                decoded.as_ref(),
                Some(&mut exported_objects),
            )?;
        }
    }

    Ok(report)
}

pub(super) fn handle_container_result(
    result: Result<Option<AssetContainer>>,
    report: &mut ExtractionReport,
    source_file: &str,
    path_id: i64,
    continue_on_error: bool,
) -> Result<Option<AssetContainer>> {
    match result {
        Ok(container) => Ok(container),
        Err(error) => {
            record_failure(
                report,
                source_file,
                path_id,
                ClassIDType::ASSET_BUNDLE.value(),
                error,
                continue_on_error,
            )?;
            Ok(None)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn export_resolved(
    environment: &Environment,
    source_name: &str,
    resolved: ResolvedObject<'_>,
    suggested: PathBuf,
    options: ExtractOptions,
    resources: &mut ExtractionResources,
    audio_decoder: Option<&dyn AudioDecoder>,
    filter: Option<&dyn AssetFilter>,
    report: &mut ExtractionReport,
    used_paths: &mut HashSet<PathBuf>,
    mut writer: Option<&mut AssetDirectoryWriter>,
    decoded: Option<&DynamicObject>,
    mut exported_objects: Option<&mut HashSet<(*const SerializedFile, i64)>>,
) -> Result<()> {
    let identity = object_identity(resolved.file, resolved.info.path_id);
    let reusable = writer.as_deref().is_some_and(|writer| !writer.overwrite)
        && options.use_container
        && filter.is_none()
        && options.collision_policy == ExtractionCollisionPolicy::PreserveAll
        && object_output_can_be_reused(resolved.info.class_id);
    if reusable {
        let cached = writer.as_deref().and_then(|writer| {
            let written_index = writer.reusable_output(identity)?;
            let output_path = reusable_output_path(
                resolved.info.class_id,
                suggested.clone(),
                writer.written.get(written_index)?,
            )?;
            Some((written_index, output_path))
        });
        if let Some((written_index, output_path)) = cached
            && let Some(writer) = writer.as_deref_mut()
            && let Some(source) = writer.open_reusable_output(identity, written_index)
        {
            let relative_path = allocate_output_path(
                output_path,
                resolved.info.path_id,
                options.append_path_id,
                options.collision_policy,
                used_paths,
            )?;
            writer.copy_opened(&relative_path, source)?;
            if let Some(exported_objects) = exported_objects.as_deref_mut() {
                mark_exported_object_and_sprite_dependencies(
                    environment,
                    resolved,
                    decoded,
                    exported_objects,
                );
            }
            return Ok(());
        }
    }

    let result = export_object(
        environment,
        resolved,
        suggested,
        options,
        resources,
        audio_decoder,
        filter,
        source_name,
        decoded,
    );
    match result {
        Ok(ObjectExport { outputs, included }) => {
            // Container GameObjects are processed before direct asset entries.
            // Remember only their expensive child exports, avoiding a cache
            // allocation for ordinary direct-only containers.
            let reusable = reusable && exported_objects.is_some() && outputs.len() == 1;
            for (path, data) in outputs {
                if data.len() > environment.limits().max_decompressed_size {
                    let error = Error::limit(
                        "extracted asset size",
                        data.len(),
                        environment.limits().max_decompressed_size,
                    );
                    record_failure(
                        report,
                        source_name,
                        resolved.info.path_id,
                        resolved.info.class_id,
                        error,
                        options.continue_on_error,
                    )?;
                    continue;
                }
                let relative_path = allocate_output_path(
                    path,
                    resolved.info.path_id,
                    options.append_path_id,
                    options.collision_policy,
                    used_paths,
                )?;
                if let Some(writer) = writer.as_deref_mut() {
                    let written_index = writer.write_data(&relative_path, &data)?;
                    drop(data);
                    if reusable {
                        writer.remember_reusable_output(identity, written_index);
                    }
                } else {
                    let asset = ExportedAsset {
                        relative_path,
                        data,
                        source_file: source_name.to_owned(),
                        path_id: resolved.info.path_id,
                        class_id: resolved.info.class_id,
                    };
                    if options.collision_policy == ExtractionCollisionPolicy::Overwrite
                        && let Some(existing) = report
                            .assets
                            .iter_mut()
                            .find(|existing| existing.relative_path == asset.relative_path)
                    {
                        *existing = asset;
                    } else {
                        report
                            .assets
                            .try_reserve(1)
                            .map_err(|_| Error::Allocation {
                                kind: "extracted asset report",
                                requested: report.assets.len().saturating_add(1),
                            })?;
                        report.assets.push(asset);
                    }
                }
            }
            if included && let Some(exported_objects) = exported_objects {
                mark_exported_object_and_sprite_dependencies(
                    environment,
                    resolved,
                    decoded,
                    exported_objects,
                );
            }
        }
        Err(error) => record_failure(
            report,
            source_name,
            resolved.info.path_id,
            resolved.info.class_id,
            error,
            options.continue_on_error,
        )?,
    }
    Ok(())
}

pub(super) fn asset_filter_includes(
    filter: Option<&dyn AssetFilter>,
    source_file: &str,
    object: &crate::serialized::ObjectInfo,
    decoded: Option<&DynamicObject>,
) -> bool {
    filter.is_none_or(|filter| {
        filter.include(AssetFilterContext {
            source_file,
            object,
            decoded,
        })
    })
}

pub(super) fn object_identity(target: &SerializedFile, path_id: i64) -> ObjectIdentity {
    (std::ptr::from_ref(target), path_id)
}

pub(super) fn mark_exported_object_and_sprite_dependencies(
    environment: &Environment,
    resolved: ResolvedObject<'_>,
    decoded: Option<&DynamicObject>,
    exported_objects: &mut HashSet<(*const SerializedFile, i64)>,
) {
    exported_objects.insert(object_identity(resolved.file, resolved.info.path_id));
    if resolved.info.class_id != ClassIDType::SPRITE.value() {
        return;
    }

    let owned;
    let dynamic = match decoded {
        Some(dynamic) => dynamic,
        None => {
            owned = DynamicObject::read_info(resolved.file, resolved.info).ok();
            let Some(dynamic) = owned.as_ref() else {
                return;
            };
            dynamic
        }
    };
    for pointer in sprite_dependency_pointers(dynamic).into_iter().flatten() {
        if pointer.is_null() {
            continue;
        }
        // Path IDs are only unique within a SerializedFile.
        if let Ok(dependency) = pointer.resolve(resolved.file, environment) {
            exported_objects.insert(object_identity(dependency.file, dependency.info.path_id));
        }
    }
}

pub(super) fn sprite_dependency_pointers(sprite: &DynamicObject) -> [Option<PPtr>; 2] {
    if sprite.class_id != ClassIDType::SPRITE.value() {
        return [None, None];
    }
    let Some(render_data) = sprite.value.get("m_RD") else {
        return [None, None];
    };
    let pointer = |name| render_data.get(name).and_then(PPtr::probe);
    [pointer("texture"), pointer("alphaTexture")]
}

pub(super) fn is_exportable_class(class_id: i32, options: ExtractOptions) -> bool {
    let class_id = ClassIDType(class_id);
    is_known_export_class(class_id)
        || (options.export_unknown_as_typetree && class_id != ClassIDType::GAME_OBJECT)
}

pub(super) fn export_type_priority(class_id: i32) -> usize {
    if class_id == ClassIDType::GAME_OBJECT.value() {
        0
    } else if class_id == ClassIDType::SPRITE.value() {
        1
    } else if class_id == ClassIDType::AUDIO_CLIP.value() {
        2
    } else if class_id == ClassIDType::FONT.value() {
        3
    } else if class_id == ClassIDType::MESH.value() {
        4
    } else if class_id == ClassIDType::MONO_BEHAVIOUR.value() {
        5
    } else if class_id == ClassIDType::SHADER.value() {
        6
    } else if class_id == ClassIDType::TEXT_ASSET.value() {
        7
    } else if class_id == ClassIDType::TEXTURE2_D.value() {
        8
    } else {
        usize::MAX
    }
}

pub(super) fn is_known_export_class(class_id: ClassIDType) -> bool {
    class_id == ClassIDType::TEXT_ASSET
        || class_id == ClassIDType::FONT
        || class_id == ClassIDType::TEXTURE2_D
        || class_id == ClassIDType::SPRITE
        || class_id == ClassIDType::MESH
        || class_id == ClassIDType::SHADER
        || class_id == ClassIDType::AUDIO_CLIP
        || class_id == ClassIDType::MONO_BEHAVIOUR
}

pub(super) fn record_failure(
    report: &mut ExtractionReport,
    source_file: &str,
    path_id: i64,
    class_id: i32,
    error: Error,
    continue_on_error: bool,
) -> Result<()> {
    if !continue_on_error {
        return Err(error);
    }
    report
        .failures
        .try_reserve(1)
        .map_err(|_| Error::Allocation {
            kind: "extraction failures",
            requested: 1,
        })?;
    report.failures.push(ExtractionFailure {
        source_file: source_file.to_owned(),
        path_id,
        class_id,
        message: error.to_string(),
    });
    Ok(())
}
