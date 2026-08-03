//! Asset extraction with checked output paths.

use crate::audio::{AudioClip, AudioDecoder};
use crate::container::AssetContainer;
use crate::dynamic::DynamicObject;
use crate::enums::ClassIDType;
use crate::environment::Environment;
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::object::ObjectRef;
use crate::reference::{PPtr, ResolvedObject};
use crate::renderer::sanitize_export_name;
use crate::serialized::{FileIdentifier, SerializedFile};
use crate::sprite::extract_dynamic_sprite_image;
use image::ImageEncoder;
use image::codecs::png::PngEncoder;
use indexmap::IndexMap;
use serde::ser::{SerializeMap, SerializeSeq};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

/// How two extracted assets requesting the same output path are handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExtractionCollisionPolicy {
    /// Retain every output by giving later collisions a stable suffix.
    #[default]
    PreserveAll,
    /// Reuse the requested path for a colliding asset instead of suffixing it.
    ///
    /// The earlier file is replaced only when the report is written with
    /// overwriting enabled; writing without it fails on the second asset, and an
    /// in-memory report keeps both entries under the same path.
    Overwrite,
}

/// Naming policy for decoded [`AudioClip`] samples.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioOutputNaming {
    /// Always name the output `.wav`.
    ///
    /// This applies to pass-through Ogg and M4A payloads too, and a multi-sample
    /// name that already ends in `.wav` gains a second suffix (`bank.wav.wav`).
    /// Kept as the default so extraction trees stay diffable against
    /// long-standing tooling layouts.
    #[default]
    AlwaysWav,
    /// Preserve the extension reported by the decoder or pass-through sample.
    SampleExtension,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractOptions {
    pub use_container: bool,
    pub ignore_first_container_directories: usize,
    pub append_path_id: bool,
    pub collision_policy: ExtractionCollisionPolicy,
    pub export_unknown_as_typetree: bool,
    /// Preserve undecoded FMOD/FSB payloads instead of failing when no audio
    /// decoder was supplied.
    pub export_raw_audio_without_decoder: bool,
    pub audio_output_naming: AudioOutputNaming,
    pub continue_on_error: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            use_container: true,
            ignore_first_container_directories: 0,
            append_path_id: false,
            collision_policy: ExtractionCollisionPolicy::PreserveAll,
            export_unknown_as_typetree: false,
            export_raw_audio_without_decoder: true,
            audio_output_naming: AudioOutputNaming::AlwaysWav,
            continue_on_error: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedAsset {
    pub relative_path: PathBuf,
    pub data: Vec<u8>,
    pub source_file: String,
    pub path_id: i64,
    pub class_id: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionFailure {
    pub source_file: String,
    pub path_id: i64,
    pub class_id: i32,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractionReport {
    pub assets: Vec<ExportedAsset>,
    pub failures: Vec<ExtractionFailure>,
}

struct ObjectExport {
    outputs: Vec<(PathBuf, Vec<u8>)>,
    included: bool,
}

type ObjectIdentity = (*const SerializedFile, i64);

// Keep optional disk-reuse metadata negligible even for unusually large or
// highly connected containers. Missing entries simply take the normal export
// path, so reaching this bound affects only performance.
const MAX_REUSABLE_OUTPUTS: usize = 512;

impl ObjectExport {
    fn included(outputs: Vec<(PathBuf, Vec<u8>)>) -> Self {
        Self {
            outputs,
            included: true,
        }
    }

    fn skipped() -> Self {
        Self {
            outputs: Vec::new(),
            included: false,
        }
    }
}

/// Results from incremental extraction directly to a directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WrittenExtractionReport {
    pub written: Vec<PathBuf>,
    pub failures: Vec<ExtractionFailure>,
}

/// Metadata and optionally decoded data supplied to an extraction predicate.
#[derive(Clone, Copy)]
pub struct AssetFilterContext<'a> {
    pub source_file: &'a str,
    pub object: &'a crate::serialized::ObjectInfo,
    pub decoded: Option<&'a DynamicObject>,
}

/// Filters assets before and after TypeTree decoding.
///
/// The first call has no decoded value, so a filter can reject cheaply before
/// decoding. Accepted assets are checked again once decoded data is available,
/// letting the filter refine that decision.
pub trait AssetFilter: Send + Sync {
    fn include(&self, context: AssetFilterContext<'_>) -> bool;
}

impl<F> AssetFilter for F
where
    F: for<'a> Fn(AssetFilterContext<'a>) -> bool + Send + Sync,
{
    fn include(&self, context: AssetFilterContext<'_>) -> bool {
        self(context)
    }
}

impl ExtractionReport {
    /// Writes every successful extraction under `output_directory`.
    /// Existing files are rejected unless `overwrite` is set.
    pub fn write_to(
        &self,
        output_directory: impl AsRef<Path>,
        overwrite: bool,
    ) -> Result<Vec<PathBuf>> {
        write_extracted_assets(output_directory, &self.assets, overwrite)
    }
}

/// Extracts the supported asset families - GameObject, Sprite, AudioClip, Font,
/// Mesh, MonoBehaviour, Shader, TextAsset and Texture2D - recording per-object
/// failures instead of aborting when `continue_on_error` is set.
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

fn extract_assets_internal(
    environment: &Environment,
    options: ExtractOptions,
    audio_decoder: Option<&dyn AudioDecoder>,
    filter: Option<&dyn AssetFilter>,
    mut writer: Option<&mut AssetDirectoryWriter>,
) -> Result<ExtractionReport> {
    let resources = environment.resource_store()?;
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
                    &resources,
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
                &resources,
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
                    &resources,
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
                &resources,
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

fn handle_container_result(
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
fn export_game_object_graph<'a>(
    environment: &'a Environment,
    source_name: &str,
    root: ResolvedObject<'a>,
    output_directory: PathBuf,
    options: ExtractOptions,
    resources: &crate::resource::ResourceStore,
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

fn push_depth_first_children<T>(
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

fn points_to_unavailable_builtin(pointer: PPtr, externals: &[FileIdentifier]) -> bool {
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

fn reusable_output_path(class_id: i32, suggested: PathBuf) -> Option<PathBuf> {
    let class_id = ClassIDType(class_id);
    if class_id == ClassIDType::TEXTURE2_D || class_id == ClassIDType::SPRITE {
        Some(with_default_extension(suggested, "png"))
    } else if class_id == ClassIDType::MESH {
        Some(with_default_extension(suggested, "obj"))
    } else {
        // Audio can produce multiple files and may invoke a caller-supplied
        // decoder. Cheap exports stay uncached so unique/text-heavy bundles
        // do not pay for metadata that cannot materially improve throughput.
        None
    }
}

fn object_output_can_be_reused(class_id: i32) -> bool {
    let class_id = ClassIDType(class_id);
    class_id == ClassIDType::TEXTURE2_D
        || class_id == ClassIDType::SPRITE
        || class_id == ClassIDType::MESH
}

fn is_unity_builtin_resource(path: &[u8]) -> bool {
    let name = path
        .rsplit(|byte| *byte == b'/' || *byte == b'\\')
        .next()
        .unwrap_or(path);
    name.eq_ignore_ascii_case(b"unity_builtin_extra")
        || name.eq_ignore_ascii_case(b"unity default resources")
}

#[allow(clippy::too_many_arguments)]
fn export_resolved(
    environment: &Environment,
    source_name: &str,
    resolved: ResolvedObject<'_>,
    suggested: PathBuf,
    options: ExtractOptions,
    resources: &crate::resource::ResourceStore,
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
            let output_path = reusable_output_path(resolved.info.class_id, suggested.clone())?;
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

#[allow(clippy::too_many_arguments)]
fn export_object(
    environment: &Environment,
    resolved: ResolvedObject<'_>,
    suggested: PathBuf,
    options: ExtractOptions,
    resources: &crate::resource::ResourceStore,
    audio_decoder: Option<&dyn AudioDecoder>,
    filter: Option<&dyn AssetFilter>,
    source_name: &str,
    decoded: Option<&DynamicObject>,
) -> Result<ObjectExport> {
    let object = ObjectRef::new(resolved.info, resolved.file, None);
    let class_id = ClassIDType(resolved.info.class_id);
    let limits = resolved.file.limits();

    if class_id == ClassIDType::GAME_OBJECT {
        // GameObjects organize exports; their components are exported separately.
        return Ok(ObjectExport::skipped());
    }

    if !is_known_export_class(class_id) {
        if !options.export_unknown_as_typetree {
            return Ok(ObjectExport::skipped());
        }
        let owned;
        let dynamic = match decoded {
            Some(dynamic) => Some(dynamic),
            None => {
                owned = DynamicObject::read_info(resolved.file, resolved.info);
                owned.as_ref().ok()
            }
        };
        return match dynamic {
            Some(dynamic) => {
                if !asset_filter_includes(filter, source_name, resolved.info, Some(dynamic)) {
                    return Ok(ObjectExport::skipped());
                }
                let json_exportable = resolved
                    .file
                    .type_tree(resolved.info)
                    .is_some_and(|tree| !type_tree_contains_typeless_data(tree));
                mono_behaviour_output(
                    Some(dynamic),
                    suggested,
                    object.raw_data()?,
                    json_exportable,
                )
            }
            None => Ok(ObjectExport::included(vec![(
                with_replaced_extension(suggested, "bin"),
                copy_bytes(object.raw_data()?, "unknown object extraction")?,
            )])),
        };
    }

    if class_id == ClassIDType::MONO_BEHAVIOUR {
        let owned;
        let dynamic = match decoded {
            Some(dynamic) => Some(dynamic),
            None => {
                owned = DynamicObject::read_info(resolved.file, resolved.info).ok();
                owned.as_ref()
            }
        };
        if dynamic.is_some_and(|dynamic| {
            !asset_filter_includes(filter, source_name, resolved.info, Some(dynamic))
        }) {
            return Ok(ObjectExport::skipped());
        }
        let json_exportable = resolved
            .file
            .type_tree(resolved.info)
            .is_some_and(|tree| !type_tree_contains_typeless_data(tree));
        return mono_behaviour_output(dynamic, suggested, object.raw_data()?, json_exportable);
    }

    let owned;
    let dynamic = match decoded {
        Some(dynamic) => dynamic,
        None => {
            owned = DynamicObject::read_info(resolved.file, resolved.info)?;
            &owned
        }
    };
    if !asset_filter_includes(filter, source_name, resolved.info, Some(dynamic)) {
        return Ok(ObjectExport::skipped());
    }
    let value = &dynamic.value;

    let output = if class_id == ClassIDType::TEXT_ASSET {
        let asset = object.text_asset_from_value(value)?;
        vec![(with_default_extension(suggested, "txt"), asset.script)]
    } else if class_id == ClassIDType::FONT {
        let font = object.font_from_value(value)?;
        if font.font_data.is_empty() {
            Vec::new()
        } else {
            vec![(
                with_replaced_extension(suggested, font.extension()),
                font.font_data,
            )]
        }
    } else if class_id == ClassIDType::TEXTURE2_D {
        if texture2d_has_zero_width(value) {
            Vec::new()
        } else {
            let image = object.decode_texture2d_from_value(value, Some(resources), true)?;
            vec![(
                with_default_extension(suggested, "png"),
                encode_png(&image, limits)?,
            )]
        }
    } else if class_id == ClassIDType::SPRITE {
        let image = extract_dynamic_sprite_image(
            dynamic,
            resolved.file,
            Some(environment),
            Some(resources),
            limits,
        )?;
        vec![(
            with_default_extension(suggested, "png"),
            encode_png(&image, limits)?,
        )]
    } else if class_id == ClassIDType::MESH {
        let mesh = object.mesh_from_value_with_resources(value, resources)?;
        vec![(
            with_default_extension(suggested, "obj"),
            mesh.export_obj(None)?.into_bytes(),
        )]
    } else if class_id == ClassIDType::SHADER {
        vec![(
            with_default_extension(suggested, "txt"),
            object.export_shader_from_value(value)?.into_bytes(),
        )]
    } else if class_id == ClassIDType::AUDIO_CLIP {
        let clip = AudioClip::from_value(value)?;
        match clip.samples(Some(resources), audio_decoder, true, resolved.file.limits()) {
            Ok(samples) => audio_outputs(suggested, samples, options.audio_output_naming)?,
            Err(Error::Unsupported(_))
                if audio_decoder.is_none() && options.export_raw_audio_without_decoder =>
            {
                let payload = clip.payload(Some(resources))?;
                let mut data = Vec::new();
                data.try_reserve_exact(payload.len())
                    .map_err(|_| Error::Allocation {
                        kind: "raw AudioClip extraction",
                        requested: payload.len(),
                    })?;
                data.extend_from_slice(payload);
                vec![(
                    with_replaced_extension(suggested, clip.extension().trim_start_matches('.')),
                    data,
                )]
            }
            Err(error) => return Err(error),
        }
    } else {
        Vec::new()
    };
    Ok(ObjectExport::included(output))
}

fn mono_behaviour_output(
    dynamic: Option<&DynamicObject>,
    suggested: PathBuf,
    raw_data: &[u8],
    json_exportable: bool,
) -> Result<ObjectExport> {
    if json_exportable
        && let Some(dynamic) = dynamic
        && let Ok(json) = encode_pretty_json(&dynamic.value)
    {
        return Ok(ObjectExport::included(vec![(
            with_replaced_extension(suggested, "json"),
            json,
        )]));
    }
    Ok(ObjectExport::included(vec![(
        with_replaced_extension(suggested, "bin"),
        copy_bytes(raw_data, "MonoBehaviour raw extraction")?,
    )]))
}

/// Serializes a dynamic value as JSON indented with four spaces.
fn encode_pretty_json(value: &crate::value::Value) -> Result<Vec<u8>> {
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut output = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut output, formatter);
    serde::Serialize::serialize(&BorrowedUnityJson(value), &mut serializer)
        .map_err(|error| Error::parse(format!("failed to encode TypeTree JSON: {error}")))?;
    Ok(output)
}

/// JSON view over a dynamic value that avoids materializing a second complete
/// value tree before serialization.
struct BorrowedUnityJson<'a>(&'a crate::value::Value);

impl serde::Serialize for BorrowedUnityJson<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use crate::value::Value;

        match self.0 {
            Value::Null => serializer.serialize_unit(),
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::Int(value) => serializer.serialize_i64(*value),
            Value::UInt(value) => serializer.serialize_u64(*value),
            Value::Float32(value) if value.is_finite() => {
                serializer.serialize_f64(f64::from(*value))
            }
            Value::Float(value) if value.is_finite() => serializer.serialize_f64(*value),
            Value::Float32(_) | Value::Float(_) => serializer.serialize_unit(),
            Value::String(value) => serializer.serialize_str(&value.to_string_lossy()),
            Value::Bytes(values) => {
                let mut sequence = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    sequence.serialize_element(value)?;
                }
                sequence.end()
            }
            Value::Array(values) => {
                let mut sequence = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    sequence.serialize_element(&BorrowedUnityJson(value))?;
                }
                sequence.end()
            }
            Value::Pair(pair) => BorrowedUnityPair(&pair.0, &pair.1).serialize(serializer),
            Value::Map(entries) => {
                let mut sequence = serializer.serialize_seq(Some(entries.len()))?;
                for (key, value) in entries {
                    sequence.serialize_element(&BorrowedUnityPair(key, value))?;
                }
                sequence.end()
            }
            Value::Struct(fields) => {
                // serde_json's preserve_order map keeps the first position of
                // a duplicate key while replacing its value. Match that using
                // only a shallow key table rather than cloning every child.
                let mut unique = IndexMap::with_capacity(fields.len());
                for field in fields {
                    unique.insert(field.name.to_string_lossy(), &field.value);
                }
                let mut map = serializer.serialize_map(Some(unique.len()))?;
                for (name, value) in unique {
                    map.serialize_entry(name.as_ref(), &BorrowedUnityJson(value))?;
                }
                map.end()
            }
            Value::Object(values) => {
                let mut map = serializer.serialize_map(Some(values.len()))?;
                for (name, value) in values {
                    map.serialize_entry(name, &BorrowedUnityJson(value))?;
                }
                map.end()
            }
        }
    }
}

struct BorrowedUnityPair<'a>(&'a crate::value::Value, &'a crate::value::Value);

impl serde::Serialize for BorrowedUnityPair<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut sequence = serializer.serialize_seq(Some(2))?;
        sequence.serialize_element(&BorrowedUnityJson(self.0))?;
        sequence.serialize_element(&BorrowedUnityJson(self.1))?;
        sequence.end()
    }
}

fn type_tree_contains_typeless_data(tree: &crate::typetree::TypeTree) -> bool {
    tree.nodes.iter().any(node_contains_typeless_data)
}

fn node_contains_typeless_data(node: &crate::typetree::Node) -> bool {
    node.type_is("TypelessData") || node.children.iter().any(node_contains_typeless_data)
}

fn texture2d_has_zero_width(value: &crate::value::Value) -> bool {
    value.get("m_Width").and_then(crate::value::Value::as_i64) == Some(0)
}

fn audio_outputs(
    suggested: PathBuf,
    samples: Vec<crate::audio::AudioSample>,
    naming: AudioOutputNaming,
) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    if samples.len() == 1 {
        let mut samples = samples.into_iter();
        let sample = samples
            .next()
            .ok_or_else(|| Error::parse("AudioClip sample disappeared"))?;
        let extension = match naming {
            AudioOutputNaming::AlwaysWav => "wav".to_owned(),
            AudioOutputNaming::SampleExtension => Path::new(sample.name.to_string_lossy().as_ref())
                .extension()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or("wav")
                .to_owned(),
        };
        return Ok(vec![(
            with_replaced_extension(suggested, &extension),
            sample.data,
        )]);
    }
    let mut directory = suggested;
    directory.set_extension("");
    let mut output = Vec::new();
    output
        .try_reserve_exact(samples.len())
        .map_err(|_| Error::Allocation {
            kind: "AudioClip extracted samples",
            requested: samples.len(),
        })?;
    for (index, sample) in samples.into_iter().enumerate() {
        let fallback = format!("sample_{index}.wav");
        let sample_name = sample.name.to_string_lossy();
        let wav_name;
        let requested = match naming {
            AudioOutputNaming::AlwaysWav => {
                wav_name = format!("{sample_name}.wav");
                wav_name.as_str()
            }
            AudioOutputNaming::SampleExtension => sample_name.as_ref(),
        };
        let name = sanitize_export_name(requested, &fallback);
        output.push((directory.join(name), sample.data));
    }
    Ok(output)
}

fn object_export_name(class_id: i32, dynamic: Option<&DynamicObject>) -> String {
    let fallback = ClassIDType(class_id).name().unwrap_or("UnknownObject");
    dynamic
        .and_then(|object| {
            object
                .name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .filter(|name| !name.is_empty())
        .map(|name| sanitize_export_name(&name, fallback))
        .unwrap_or_else(|| sanitize_export_name(fallback, "UnknownObject"))
}

fn asset_filter_includes(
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

fn object_identity(target: &SerializedFile, path_id: i64) -> ObjectIdentity {
    (std::ptr::from_ref(target), path_id)
}

fn mark_exported_object_and_sprite_dependencies(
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

fn sprite_dependency_pointers(sprite: &DynamicObject) -> [Option<PPtr>; 2] {
    if sprite.class_id != ClassIDType::SPRITE.value() {
        return [None, None];
    }
    let Some(render_data) = sprite.value.get("m_RD") else {
        return [None, None];
    };
    let pointer = |name| render_data.get(name).and_then(PPtr::probe);
    [pointer("texture"), pointer("alphaTexture")]
}

fn is_exportable_class(class_id: i32, options: ExtractOptions) -> bool {
    let class_id = ClassIDType(class_id);
    is_known_export_class(class_id)
        || (options.export_unknown_as_typetree && class_id != ClassIDType::GAME_OBJECT)
}

fn export_type_priority(class_id: i32) -> usize {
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

fn is_known_export_class(class_id: ClassIDType) -> bool {
    class_id == ClassIDType::TEXT_ASSET
        || class_id == ClassIDType::FONT
        || class_id == ClassIDType::TEXTURE2_D
        || class_id == ClassIDType::SPRITE
        || class_id == ClassIDType::MESH
        || class_id == ClassIDType::SHADER
        || class_id == ClassIDType::AUDIO_CLIP
        || class_id == ClassIDType::MONO_BEHAVIOUR
}

fn container_path(path: &str, ignored_directories: usize) -> Result<PathBuf> {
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

fn game_object_output_directory(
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

fn allocate_output_path(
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

fn append_stem_suffix(path: &Path, suffix: &str) -> Result<PathBuf> {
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

fn with_default_extension(mut path: PathBuf, extension: &str) -> PathBuf {
    if path.extension().is_none() {
        path.set_extension(extension);
    }
    path
}

fn with_replaced_extension(mut path: PathBuf, extension: &str) -> PathBuf {
    path.set_extension(extension);
    path
}

fn normalize_relative_path(path: &Path) -> Result<PathBuf> {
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

/// A contiguous PNG sink that requests only the bytes needed for each encoder
/// write. `Vec<u8>`'s amortized growth can otherwise retain almost twice the
/// encoded payload beside the decoded RGBA image.
struct ExactPngOutput(Vec<u8>);

impl Write for ExactPngOutput {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.reserve_exact(buffer.len());
        self.0.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_png(image: &image::RgbaImage, limits: Limits) -> Result<Vec<u8>> {
    let byte_count = usize::try_from(image.width())
        .ok()
        .and_then(|width| {
            usize::try_from(image.height())
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(Error::Overflow("extracted image size"))?;
    if byte_count > limits.max_decompressed_size {
        return Err(Error::limit(
            "extracted image size",
            byte_count,
            limits.max_decompressed_size,
        ));
    }
    let mut png = ExactPngOutput(Vec::new());
    PngEncoder::new(&mut png)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|error| Error::parse(format!("failed to encode PNG: {error}")))?;
    if png.0.len() > limits.max_decompressed_size {
        return Err(Error::limit(
            "extracted PNG size",
            png.0.len(),
            limits.max_decompressed_size,
        ));
    }
    Ok(png.0)
}

fn record_failure(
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

struct AssetDirectoryWriter {
    output_directory: PathBuf,
    overwrite: bool,
    sync_files: bool,
    written: Vec<PathBuf>,
    reusable_outputs: HashMap<ObjectIdentity, usize>,
}

impl AssetDirectoryWriter {
    fn new(output_directory: &Path, overwrite: bool, sync_files: bool) -> Result<Self> {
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

    fn write(&mut self, asset: &ExportedAsset) -> Result<()> {
        self.write_data(&asset.relative_path, &asset.data)
            .map(|_| ())
    }

    fn write_data(&mut self, relative_path: &Path, data: &[u8]) -> Result<usize> {
        let (mut file, destination) = self.open_destination(relative_path)?;
        file.write_all(data)?;
        if self.sync_files {
            file.sync_all()?;
        }
        self.record_written(destination)
    }

    fn reusable_output(&self, identity: ObjectIdentity) -> Option<usize> {
        if self.overwrite {
            return None;
        }
        self.reusable_outputs.get(&identity).copied()
    }

    fn open_reusable_output(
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

    fn remember_reusable_output(&mut self, identity: ObjectIdentity, written_index: usize) {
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

    fn copy_opened(&mut self, relative_path: &Path, mut source: File) -> Result<usize> {
        let (mut destination_file, destination) = self.open_destination(relative_path)?;
        io::copy(&mut source, &mut destination_file)?;
        if self.sync_files {
            destination_file.sync_all()?;
        }
        self.record_written(destination)
    }

    fn open_destination(&self, relative_path: &Path) -> Result<(File, PathBuf)> {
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

    fn record_written(&mut self, destination: PathBuf) -> Result<usize> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::ByteOrder;
    use crate::value::{Field, UnityString, Value};
    use crate::writer::Writer;

    fn asset(path: &str, data: &[u8]) -> ExportedAsset {
        ExportedAsset {
            relative_path: PathBuf::from(path),
            data: data.to_vec(),
            source_file: "memory".to_owned(),
            path_id: 1,
            class_id: 49,
        }
    }

    fn minimal_serialized_file() -> SerializedFile {
        let mut metadata = Writer::new(ByteOrder::Little);
        metadata.write_cstring("2022.3.62f2").unwrap();
        metadata.write_i32(13).unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_cstring("").unwrap();
        let metadata = metadata.into_inner();
        let unaligned_offset = 48 + metadata.len();
        let data_offset = (unaligned_offset + 15) & !15;

        let mut file = Writer::new(ByteOrder::Big);
        file.write_u32(0).unwrap();
        file.write_u32(0).unwrap();
        file.write_u32(22).unwrap();
        file.write_u32(0).unwrap();
        file.write_bool(false).unwrap();
        file.write_bytes(&[0; 3]).unwrap();
        file.write_u32(metadata.len() as u32).unwrap();
        file.write_i64(data_offset as i64).unwrap();
        file.write_i64(data_offset as i64).unwrap();
        file.write_i64(0).unwrap();
        file.write_bytes(&metadata).unwrap();
        file.write_bytes(&vec![0; data_offset - unaligned_offset])
            .unwrap();
        SerializedFile::from_bytes(file.into_inner()).unwrap()
    }

    #[test]
    fn paths_reject_parent_absolute_and_empty_components() {
        assert!(normalize_relative_path(Path::new("safe/file.txt")).is_ok());
        assert!(normalize_relative_path(Path::new("../escape")).is_err());
        assert!(normalize_relative_path(Path::new("/absolute")).is_err());
        assert!(container_path("a/b/c.png", 2).is_ok());
        assert!(container_path("a", 1).is_err());
    }

    #[test]
    fn duplicate_names_gain_stable_path_ids() {
        let mut used = HashSet::new();
        let first = allocate_output_path(
            PathBuf::from("x.png"),
            7,
            false,
            ExtractionCollisionPolicy::PreserveAll,
            &mut used,
        )
        .unwrap();
        let second = allocate_output_path(
            PathBuf::from("x.png"),
            8,
            false,
            ExtractionCollisionPolicy::PreserveAll,
            &mut used,
        )
        .unwrap();
        assert_eq!(first, PathBuf::from("x.png"));
        assert_eq!(second, PathBuf::from("x_8.png"));
    }

    #[test]
    fn overwrite_collision_policy_reuses_the_requested_path() {
        let mut used = HashSet::new();
        let first = allocate_output_path(
            PathBuf::from("x.png"),
            7,
            false,
            ExtractionCollisionPolicy::Overwrite,
            &mut used,
        )
        .unwrap();
        let second = allocate_output_path(
            PathBuf::from("x.png"),
            8,
            false,
            ExtractionCollisionPolicy::Overwrite,
            &mut used,
        )
        .unwrap();
        assert_eq!(first, PathBuf::from("x.png"));
        assert_eq!(second, first);
    }

    #[test]
    fn predecoded_object_name_preserves_sanitizing_and_fallbacks() {
        let decoded = DynamicObject {
            path_id: 7,
            class_id: ClassIDType::TEXT_ASSET.value(),
            type_name: UnityString::from("TextAsset"),
            value: Value::Struct(vec![Field::new(
                "m_Name",
                Value::String(UnityString::from("leaf/name")),
            )]),
        };
        assert_eq!(
            object_export_name(ClassIDType::TEXT_ASSET.value(), Some(&decoded)),
            "leaf_name"
        );
        assert_eq!(object_export_name(ClassIDType::FONT.value(), None), "Font");
    }

    #[test]
    fn default_extraction_skips_non_output_classes_before_decoding() {
        let defaults = ExtractOptions::default();
        assert!(is_exportable_class(
            ClassIDType::TEXTURE2_D.value(),
            defaults
        ));
        assert!(is_exportable_class(
            ClassIDType::MONO_BEHAVIOUR.value(),
            defaults
        ));
        assert!(!is_exportable_class(
            ClassIDType::TRANSFORM.value(),
            defaults
        ));
        assert!(!is_exportable_class(
            ClassIDType::GAME_OBJECT.value(),
            ExtractOptions {
                export_unknown_as_typetree: true,
                ..defaults
            }
        ));
        assert!(is_exportable_class(
            ClassIDType::TRANSFORM.value(),
            ExtractOptions {
                export_unknown_as_typetree: true,
                ..defaults
            }
        ));
    }

    #[test]
    fn export_priority_orders_owners_before_owned_assets() {
        let classes = [
            ClassIDType::TEXTURE2_D.value(),
            ClassIDType::MONO_BEHAVIOUR.value(),
            ClassIDType::SPRITE.value(),
            ClassIDType::GAME_OBJECT.value(),
            ClassIDType::AUDIO_CLIP.value(),
        ];
        let mut ordered = classes;
        ordered.sort_by_key(|class_id| export_type_priority(*class_id));
        assert_eq!(
            ordered,
            [
                ClassIDType::GAME_OBJECT.value(),
                ClassIDType::SPRITE.value(),
                ClassIDType::AUDIO_CLIP.value(),
                ClassIDType::MONO_BEHAVIOUR.value(),
                ClassIDType::TEXTURE2_D.value(),
            ]
        );
    }

    #[test]
    fn audio_output_naming_selects_wav_or_sample_extension() {
        let sample = |name: &str, data: u8| crate::audio::AudioSample {
            name: UnityString::from(name),
            data: vec![data],
        };

        let forced_wav = audio_outputs(
            PathBuf::from("voice/source.asset"),
            vec![sample("source.ogg", 1)],
            AudioOutputNaming::AlwaysWav,
        )
        .unwrap();
        assert_eq!(
            forced_wav,
            vec![(PathBuf::from("voice/source.wav"), vec![1])]
        );

        let extension_preserving = audio_outputs(
            PathBuf::from("voice/source.asset"),
            vec![sample("source.ogg", 2)],
            AudioOutputNaming::SampleExtension,
        )
        .unwrap();
        assert_eq!(
            extension_preserving,
            vec![(PathBuf::from("voice/source.ogg"), vec![2])]
        );

        let multiple = audio_outputs(
            PathBuf::from("voice/bank.asset"),
            vec![sample("bank.wav", 3), sample("second", 4)],
            AudioOutputNaming::AlwaysWav,
        )
        .unwrap();
        assert_eq!(
            multiple,
            vec![
                (PathBuf::from("voice/bank/bank.wav.wav"), vec![3]),
                (PathBuf::from("voice/bank/second.wav"), vec![4]),
            ]
        );
    }

    #[test]
    fn sprite_dependencies_include_main_and_alpha_textures() {
        let texture = PPtr::new(0, 17);
        let alpha = PPtr::new(2, 23);
        let sprite = DynamicObject {
            path_id: 5,
            class_id: ClassIDType::SPRITE.value(),
            type_name: UnityString::from("Sprite"),
            value: Value::Struct(vec![Field::new(
                "m_RD",
                Value::Struct(vec![
                    Field::new("texture", texture.to_value()),
                    Field::new("alphaTexture", alpha.to_value()),
                ]),
            )]),
        };

        assert_eq!(
            sprite_dependency_pointers(&sprite),
            [Some(texture), Some(alpha)]
        );
    }

    #[test]
    fn mono_behaviour_parse_failure_falls_back_to_raw_bin() {
        let output =
            mono_behaviour_output(None, PathBuf::from("script.json"), b"raw payload", true)
                .unwrap();

        assert!(output.included);
        assert_eq!(
            output.outputs,
            vec![(PathBuf::from("script.bin"), b"raw payload".to_vec())]
        );
    }

    #[test]
    fn monobehaviour_with_typeless_data_falls_back_to_raw_bin() {
        let tree = crate::typetree::TypeTree {
            nodes: vec![crate::typetree::Node {
                type_name: "MonoBehaviour".to_owned(),
                name: "Base".to_owned(),
                children: vec![crate::typetree::Node {
                    type_name: "TypelessData".to_owned(),
                    name: "payload".to_owned(),
                    ..crate::typetree::Node::default()
                }],
                ..crate::typetree::Node::default()
            }],
        };
        assert!(type_tree_contains_typeless_data(&tree));

        let dynamic = DynamicObject {
            path_id: 7,
            class_id: ClassIDType::MONO_BEHAVIOUR.value(),
            type_name: UnityString::from("MonoBehaviour"),
            value: Value::Struct(vec![Field::new("payload", Value::Bytes(vec![1, 2, 3]))]),
        };
        let output = mono_behaviour_output(
            Some(&dynamic),
            PathBuf::from("script.asset"),
            b"raw payload",
            false,
        )
        .unwrap();
        assert_eq!(
            output.outputs,
            vec![(PathBuf::from("script.bin"), b"raw payload".to_vec())]
        );
    }

    #[test]
    fn monobehaviour_json_uses_four_space_indentation() {
        let dynamic = DynamicObject {
            path_id: 8,
            class_id: ClassIDType::MONO_BEHAVIOUR.value(),
            type_name: UnityString::from("MonoBehaviour"),
            value: Value::Struct(vec![
                Field::new("z_first", Value::Int(42)),
                Field::new("a_second", Value::Bool(true)),
            ]),
        };
        let output = mono_behaviour_output(
            Some(&dynamic),
            PathBuf::from("script.asset"),
            b"raw payload",
            true,
        )
        .unwrap();
        assert_eq!(
            output.outputs,
            vec![(
                PathBuf::from("script.json"),
                b"{\n    \"z_first\": 42,\n    \"a_second\": true\n}".to_vec(),
            )]
        );
    }

    #[test]
    fn borrowed_json_matches_materialized_unity_value_conversion() {
        let mut object = IndexMap::new();
        object.insert("nested".to_owned(), Value::UInt(u64::MAX));
        let value = Value::Struct(vec![
            Field::new("duplicate", Value::Int(1)),
            Field::new("bytes", Value::Bytes(vec![0, 127, 255])),
            Field::new(
                "map",
                Value::Map(vec![(
                    Value::String(UnityString::from("key")),
                    Value::Pair(Box::new((Value::Bool(true), Value::Float(1.25)))),
                )]),
            ),
            Field::new(UnityString::new(vec![b'n', 0x80]), Value::Object(object)),
            Field::new("non_finite", Value::Float32(f32::NAN)),
            Field::new("duplicate", Value::Int(2)),
        ]);

        let materialized = value.to_json();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
        let mut expected = Vec::new();
        let mut serializer = serde_json::Serializer::with_formatter(&mut expected, formatter);
        serde::Serialize::serialize(&materialized, &mut serializer).unwrap();

        assert_eq!(encode_pretty_json(&value).unwrap(), expected);
    }

    #[test]
    fn exact_capacity_png_output_is_byte_identical_to_standard_encoding() {
        let image = image::RgbaImage::from_fn(257, 129, |x, y| {
            image::Rgba([
                x.wrapping_mul(17) as u8,
                y.wrapping_mul(29) as u8,
                x.wrapping_add(y) as u8,
                x.wrapping_mul(y).wrapping_add(1) as u8,
            ])
        });
        let mut expected = Vec::new();
        PngEncoder::new(&mut expected)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();

        assert_eq!(encode_png(&image, Limits::default()).unwrap(), expected);
    }

    #[test]
    fn zero_width_texture_is_a_successful_empty_export() {
        let empty = Value::Struct(vec![Field::new("m_Width", Value::Int(0))]);
        let populated = Value::Struct(vec![Field::new("m_Width", Value::Int(1))]);

        assert!(texture2d_has_zero_width(&empty));
        assert!(!texture2d_has_zero_width(&populated));
    }

    #[test]
    fn game_object_directory_appends_path_id_when_requested() {
        assert_eq!(
            game_object_output_directory(PathBuf::from("nested/root.prefab"), 42, false).unwrap(),
            PathBuf::from("nested/root")
        );
        assert_eq!(
            game_object_output_directory(PathBuf::from("nested/root.prefab"), 42, true).unwrap(),
            PathBuf::from("nested/root_42")
        );
    }

    #[test]
    fn graph_children_are_pushed_in_depth_first_visit_order() {
        let mut stack: Vec<(i32, Option<DynamicObject>)> = vec![(99, None)];
        push_depth_first_children(&mut stack, vec![1, 2, 3]).unwrap();

        assert_eq!(stack.pop().unwrap().0, 1);
        assert_eq!(stack.pop().unwrap().0, 2);
        assert_eq!(stack.pop().unwrap().0, 3);
        assert_eq!(stack.pop().unwrap().0, 99);
    }

    #[test]
    fn graph_identity_remains_file_scoped_for_external_references() {
        let first = minimal_serialized_file();
        let second = minimal_serialized_file();

        // Equal path IDs in different SerializedFiles are distinct objects.
        assert_ne!(object_identity(&first, 7), object_identity(&second, 7));
    }

    #[test]
    fn reusable_output_paths_preserve_each_exporters_extension_policy() {
        assert_eq!(
            reusable_output_path(
                ClassIDType::TEXTURE2_D.value(),
                PathBuf::from("new/texture"),
            ),
            Some(PathBuf::from("new/texture.png"))
        );
        assert_eq!(
            reusable_output_path(
                ClassIDType::TEXTURE2_D.value(),
                PathBuf::from("new/texture.ktx"),
            ),
            Some(PathBuf::from("new/texture.ktx"))
        );
        assert_eq!(
            reusable_output_path(ClassIDType::MESH.value(), PathBuf::from("new/mesh.fbx"),),
            Some(PathBuf::from("new/mesh.fbx"))
        );
        assert!(
            reusable_output_path(ClassIDType::AUDIO_CLIP.value(), PathBuf::from("new/audio"),)
                .is_none()
        );
        assert!(!object_output_can_be_reused(ClassIDType::SHADER.value()));
    }

    #[test]
    fn malformed_container_respects_continuation_mode() {
        let mut report = ExtractionReport::default();
        let container = handle_container_result(
            Err(Error::parse("broken container")),
            &mut report,
            "bad.assets",
            42,
            true,
        )
        .unwrap();
        assert!(container.is_none());
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].path_id, 42);
        assert_eq!(
            report.failures[0].class_id,
            ClassIDType::ASSET_BUNDLE.value()
        );

        let strict = handle_container_result(
            Err(Error::parse("broken container")),
            &mut ExtractionReport::default(),
            "bad.assets",
            42,
            false,
        );
        assert!(strict.is_err());
    }

    #[test]
    fn missing_unity_builtin_graph_leaves_are_recognized() {
        let external = |path: &[u8]| FileIdentifier {
            temp_empty: Some(UnityString::default()),
            guid: Some([0; 16]),
            kind: Some(0),
            path: UnityString::from_bytes(path),
        };
        let externals = vec![
            external(b"Resources/unity_builtin_extra"),
            external(b"Library/UNITY DEFAULT RESOURCES"),
            external(b"other.assets"),
        ];

        assert!(points_to_unavailable_builtin(PPtr::new(1, 6), &externals));
        assert!(points_to_unavailable_builtin(PPtr::new(2, 1), &externals));
        assert!(!points_to_unavailable_builtin(PPtr::new(0, 6), &externals));
        assert!(!points_to_unavailable_builtin(PPtr::new(3, 6), &externals));
        assert!(!points_to_unavailable_builtin(PPtr::new(4, 6), &externals));
    }

    #[test]
    fn directory_writer_preserves_payloads_and_overwrite_rules() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "unityrs-extractor-write-{}-{nonce}",
            std::process::id()
        ));
        let assets = [asset("nested/one.bin", b"one"), asset("two.bin", b"two")];
        let written = write_extracted_assets(&root, &assets, false).unwrap();
        assert_eq!(written.len(), 2);
        assert_eq!(fs::read(root.join("nested/one.bin")).unwrap(), b"one");
        assert_eq!(fs::read(root.join("two.bin")).unwrap(), b"two");
        assert!(write_extracted_assets(&root, &assets, false).is_err());

        let replacement = [asset("two.bin", b"replacement")];
        assert_eq!(
            write_extracted_assets(&root, &replacement, true)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(fs::read(root.join("two.bin")).unwrap(), b"replacement");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn directory_writer_reuses_opened_files_and_discards_stale_entries() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "unityrs-extractor-reuse-{}-{nonce}",
            std::process::id()
        ));
        let mut writer = AssetDirectoryWriter::new(&root, false, false).unwrap();
        let file = minimal_serialized_file();
        let identity = object_identity(&file, 42);
        let index = writer.write_data(Path::new("one.bin"), b"payload").unwrap();
        writer.remember_reusable_output(identity, index);

        let cached_index = writer.reusable_output(identity).unwrap();
        assert_eq!(cached_index, index);
        let source = writer.open_reusable_output(identity, cached_index).unwrap();
        writer
            .copy_opened(Path::new("nested/two.bin"), source)
            .unwrap();
        assert_eq!(fs::read(root.join("nested/two.bin")).unwrap(), b"payload");

        fs::remove_file(root.join("one.bin")).unwrap();
        assert!(
            writer
                .open_reusable_output(identity, cached_index)
                .is_none()
        );
        assert!(writer.reusable_output(identity).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn directory_writer_bounds_optional_reuse_metadata() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "unityrs-extractor-reuse-bound-{}-{nonce}",
            std::process::id()
        ));
        let mut writer = AssetDirectoryWriter::new(&root, false, false).unwrap();
        let file = minimal_serialized_file();
        let bound = i64::try_from(MAX_REUSABLE_OUTPUTS).unwrap();

        for path_id in 0..bound {
            writer.remember_reusable_output(object_identity(&file, path_id), 0);
        }
        assert_eq!(writer.reusable_outputs.len(), MAX_REUSABLE_OUTPUTS);
        writer.remember_reusable_output(object_identity(&file, bound), 0);
        assert_eq!(writer.reusable_outputs.len(), MAX_REUSABLE_OUTPUTS);
        assert!(
            writer
                .reusable_output(object_identity(&file, bound))
                .is_none()
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn overwrite_writer_never_exposes_a_reusable_source() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "unityrs-extractor-overwrite-reuse-{}-{nonce}",
            std::process::id()
        ));
        let mut writer = AssetDirectoryWriter::new(&root, true, false).unwrap();
        let file = minimal_serialized_file();
        let identity = object_identity(&file, 42);
        let index = writer
            .write_data(Path::new("source.bin"), b"payload")
            .unwrap();

        #[cfg(unix)]
        fs::hard_link(root.join("source.bin"), root.join("destination.bin")).unwrap();

        // An overwrite destination may already be a hard link to this file.
        // Refusing to expose the source prevents opening that alias with
        // truncate from emptying both the destination and the source.
        writer.remember_reusable_output(identity, index);
        assert!(writer.reusable_output(identity).is_none());
        assert!(writer.open_reusable_output(identity, index).is_none());
        assert_eq!(fs::read(root.join("source.bin")).unwrap(), b"payload");
        #[cfg(unix)]
        assert_eq!(fs::read(root.join("destination.bin")).unwrap(), b"payload");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_rejects_unsafe_paths_before_opening_them() {
        let root = std::env::temp_dir().join(format!(
            "unityrs-extractor-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let bad = asset("../escape.txt", b"bad");
        assert!(write_extracted_assets(&root, &[bad], false).is_err());
    }
}
