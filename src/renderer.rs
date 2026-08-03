//! MeshRenderer, SkinnedMeshRenderer, Material, and texture export.

use crate::dynamic::DynamicObject;
use crate::enums::ClassIDType;
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::mesh::Mesh;
use crate::object::Texture2DData;
use crate::reference::{ExternalResolver, PPtr};
use crate::resource::{ResourceSlice, ResourceStore};
use crate::serialized::SerializedFile;
use crate::value::Value;
use crate::version::UnityVersion;
use image::ImageEncoder;
use image::codecs::png::PngEncoder;
use indexmap::IndexMap;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

const MAX_EXPORT_NAME_BYTES: usize = 120;

/// A texture slot from a Unity Material property sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialTexture {
    pub property: String,
    pub texture: PPtr,
}

/// Material data representable in Wavefront MTL.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialData {
    pub name: String,
    pub ambient: [f32; 4],
    pub diffuse: [f32; 4],
    pub specular: [f32; 4],
    pub shininess: f32,
    pub transparency: f32,
    pub textures: Vec<MaterialTexture>,
}

impl MaterialData {
    /// Parses a Material's `m_SavedProperties` into Wavefront MTL fields.
    ///
    /// Reads `_SColor`, `_Color` and `_SpecularColor` from `m_Colors`, and
    /// `_Shininess` and `_Transparency` from `m_Floats`. Anything absent or
    /// null keeps its default: ambient `0.2, 0.2, 0.2, 1.0`, diffuse
    /// `0.8, 0.8, 0.8, 1.0`, specular `0.2, 0.2, 0.2, 1.0`, shininess `20.0`,
    /// transparency `0.0`. Non-null `m_TexEnvs` textures become
    /// [`MaterialTexture`] slots in file order.
    pub fn from_value(root: &Value) -> Result<Self> {
        Self::from_value_with_limits(root, Limits::default())
    }

    /// Parses a Material under explicit allocation limits.
    pub fn from_value_with_limits(root: &Value, limits: Limits) -> Result<Self> {
        ensure_struct(root, "Material")?;
        let name = unity_name(root, "m_Name").unwrap_or_default();
        check_limit("material name", name.len(), limits.max_string_size)?;
        let saved = root
            .get("m_SavedProperties")
            .ok_or_else(|| Error::parse("Material is missing m_SavedProperties"))?;
        ensure_struct(saved, "Material property sheet")?;

        let mut ambient = [0.2, 0.2, 0.2, 1.0];
        let mut diffuse = [0.8, 0.8, 0.8, 1.0];
        let mut specular = [0.2, 0.2, 0.2, 1.0];
        if let Some(value) = saved.get("m_Colors") {
            visit_properties(value, limits, "material colors", |key, value| {
                if !matches!(value, Value::Null) {
                    let color = parse_color(value)?;
                    match key {
                        "_SColor" => ambient = color,
                        "_Color" => diffuse = color,
                        "_SpecularColor" => specular = color,
                        _ => {}
                    }
                }
                Ok(())
            })?;
        }

        let mut shininess = 20.0;
        let mut transparency = 0.0;
        if let Some(value) = saved.get("m_Floats") {
            visit_properties(value, limits, "material floats", |key, value| {
                if !matches!(value, Value::Null) {
                    let number = required_number(value, "material float")?;
                    match key {
                        "_Shininess" => shininess = number,
                        "_Transparency" => transparency = number,
                        _ => {}
                    }
                }
                Ok(())
            })?;
        }

        let mut texture_properties = IndexMap::<String, PPtr>::new();
        if let Some(value) = saved.get("m_TexEnvs") {
            visit_properties(
                value,
                limits,
                "material texture environments",
                |key, value| {
                    if matches!(value, Value::Null) {
                        return Ok(());
                    }
                    let pointer_value = value.get("m_Texture").ok_or_else(|| {
                        Error::parse("material texture environment has no m_Texture")
                    })?;
                    let pointer = PPtr::from_value(pointer_value)?;
                    if !pointer.is_null() {
                        texture_properties.insert(key.to_owned(), pointer);
                    }
                    Ok(())
                },
            )?;
        }
        check_limit(
            "material texture slot count",
            texture_properties.len(),
            limits.max_collection_len,
        )?;

        let mut textures = Vec::new();
        textures
            .try_reserve_exact(texture_properties.len())
            .map_err(|_| Error::Allocation {
                kind: "material texture slots",
                requested: texture_properties.len(),
            })?;
        textures.extend(
            texture_properties
                .into_iter()
                .map(|(property, texture)| MaterialTexture { property, texture }),
        );

        Ok(Self {
            name,
            ambient,
            diffuse,
            specular,
            shininess,
            transparency,
            textures,
        })
    }
}

/// PNG output for a referenced Texture2D.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedTexture {
    pub relative_path: PathBuf,
    pub source_name: String,
    pub property: String,
    pub png_data: Vec<u8>,
}

/// In-memory files produced by a renderer export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererExport {
    pub obj_path: PathBuf,
    pub mtl_path: PathBuf,
    pub obj: String,
    pub mtl: String,
    pub textures: Vec<ExportedTexture>,
}

impl RendererExport {
    /// Writes all files below `output_dir`. Paths are validated first, and
    /// existing symlink destinations are rejected.
    pub fn write_to(&self, output_dir: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
        let output_dir = output_dir.as_ref();
        validate_relative_path(&self.obj_path)?;
        validate_relative_path(&self.mtl_path)?;
        for texture in &self.textures {
            validate_relative_path(&texture.relative_path)?;
        }

        fs::create_dir_all(output_dir)?;
        let mut paths = Vec::new();
        paths
            .try_reserve_exact(self.textures.len().saturating_add(2))
            .map_err(|_| Error::Allocation {
                kind: "renderer output paths",
                requested: self.textures.len().saturating_add(2),
            })?;
        write_checked_file(output_dir, &self.obj_path, self.obj.as_bytes(), &mut paths)?;
        write_checked_file(output_dir, &self.mtl_path, self.mtl.as_bytes(), &mut paths)?;
        for texture in &self.textures {
            write_checked_file(
                output_dir,
                &texture.relative_path,
                &texture.png_data,
                &mut paths,
            )?;
        }
        Ok(paths)
    }
}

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

/// Exports a renderer, resolving local and external references.
pub fn export_renderer<R>(
    renderer: &DynamicObject,
    source: &SerializedFile,
    resolver: &R,
    resources: Option<&ResourceStore>,
) -> Result<RendererExport>
where
    R: ExternalResolver + ?Sized,
{
    export_renderer_with_limits(renderer, source, resolver, resources, source.limits())
}

/// Exports a renderer under explicit output and allocation limits.
pub fn export_renderer_with_limits<R>(
    renderer: &DynamicObject,
    source: &SerializedFile,
    resolver: &R,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<RendererExport>
where
    R: ExternalResolver + ?Sized,
{
    let provider = SerializedAssetProvider {
        resolver,
        resources,
        limits,
    };
    export_with_provider(renderer, source, &provider, limits)
}

/// Exports local references only. Nonzero file IDs return a stream error.
pub fn export_renderer_local(
    renderer: &DynamicObject,
    source: &SerializedFile,
    resources: Option<&ResourceStore>,
) -> Result<RendererExport> {
    export_renderer(renderer, source, &LocalOnlyResolver, resources)
}

#[derive(Debug)]
struct ResolvedAsset<F> {
    file: F,
    class_id: i32,
    value: Value,
}

trait AssetProvider {
    type File: Copy;

    fn resolve(
        &self,
        source: Self::File,
        pointer: PPtr,
        role: &'static str,
    ) -> Result<ResolvedAsset<Self::File>>;

    fn decode_mesh(&self, asset: &ResolvedAsset<Self::File>) -> Result<Mesh>;

    fn texture_png(&self, asset: &ResolvedAsset<Self::File>) -> Result<Vec<u8>>;
}

struct SerializedAssetProvider<'a, R: ?Sized> {
    resolver: &'a R,
    resources: Option<&'a ResourceStore>,
    limits: Limits,
}

impl<'a, R> AssetProvider for SerializedAssetProvider<'a, R>
where
    R: ExternalResolver + ?Sized,
{
    type File = &'a SerializedFile;

    fn resolve(
        &self,
        source: Self::File,
        pointer: PPtr,
        role: &'static str,
    ) -> Result<ResolvedAsset<Self::File>> {
        if pointer.is_null() {
            return Err(Error::stream(format!("{role} reference is null")));
        }
        let resolved = pointer.resolve(source, self.resolver).map_err(|error| {
            Error::stream(format!(
                "failed to resolve {role} reference ({}, {}): {error}",
                pointer.file_id, pointer.path_id
            ))
        })?;
        let class_id = resolved.info.class_id;
        let file = resolved.file;
        let value = resolved.parse().map_err(|error| {
            Error::parse(format!(
                "failed to parse {role} object {}: {error}",
                pointer.path_id
            ))
        })?;
        Ok(ResolvedAsset {
            file,
            class_id,
            value,
        })
    }

    fn decode_mesh(&self, asset: &ResolvedAsset<Self::File>) -> Result<Mesh> {
        require_class(asset.class_id, ClassIDType::MESH, "mesh")?;
        let version = serialized_version(asset.file)?;
        let stream = resolve_stream_data(&asset.value, self.resources)?;
        Mesh::from_value_with_limits(
            &asset.value,
            &version,
            asset.file.byte_order,
            stream.as_ref().map(ResourceSlice::data),
            self.limits,
        )
    }

    fn texture_png(&self, asset: &ResolvedAsset<Self::File>) -> Result<Vec<u8>> {
        require_class(asset.class_id, ClassIDType::TEXTURE2_D, "texture")?;
        let texture = texture_from_value(&asset.value, self.resources, self.limits)?;
        let version = serialized_version(asset.file)?;
        let (major, minor, build, _, type_number) = version.components();
        let image = texture.decode(
            (
                u32::from(major),
                u32::from(minor),
                u32::from(build),
                u32::from(type_number),
            ),
            asset.file.target_platform,
            true,
        )?;
        let byte_count = usize::try_from(image.width())
            .ok()
            .and_then(|width| {
                usize::try_from(image.height())
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(Error::Overflow("decoded texture size"))?;
        check_limit(
            "decoded texture size",
            byte_count,
            self.limits.max_decompressed_size,
        )?;
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|error| Error::parse(format!("failed to encode texture as PNG: {error}")))?;
        check_limit(
            "PNG texture size",
            png.len(),
            self.limits.max_decompressed_size,
        )?;
        Ok(png)
    }
}

struct LocalOnlyResolver;

impl ExternalResolver for LocalOnlyResolver {
    fn resolve_external<'a>(
        &'a self,
        _source: &SerializedFile,
        _external: &crate::serialized::FileIdentifier,
    ) -> Option<&'a SerializedFile> {
        None
    }
}

fn export_with_provider<P>(
    renderer: &DynamicObject,
    source: P::File,
    provider: &P,
    limits: Limits,
) -> Result<RendererExport>
where
    P: AssetProvider,
{
    ensure_struct(&renderer.value, "renderer")?;
    let renderer_kind = renderer_kind(renderer)?;
    let mesh_asset = match renderer_kind {
        RendererKind::Skinned => {
            let pointer = required_pointer(&renderer.value, "m_Mesh", "SkinnedMeshRenderer mesh")?;
            provider.resolve(source, pointer, "mesh")?
        }
        RendererKind::MeshRenderer => {
            let game_object_pointer =
                required_pointer(&renderer.value, "m_GameObject", "MeshRenderer GameObject")?;
            let game_object = provider.resolve(source, game_object_pointer, "GameObject")?;
            require_class(
                game_object.class_id,
                ClassIDType::GAME_OBJECT,
                "MeshRenderer GameObject",
            )?;
            let mesh_filter = find_mesh_filter(&game_object, provider, limits)?;
            let mesh_pointer = required_pointer(&mesh_filter.value, "m_Mesh", "MeshFilter mesh")?;
            provider.resolve(mesh_filter.file, mesh_pointer, "mesh")?
        }
        RendererKind::MeshFilter => {
            let pointer = required_pointer(&renderer.value, "m_Mesh", "MeshFilter mesh")?;
            provider.resolve(source, pointer, "mesh")?
        }
    };
    let mut mesh = provider.decode_mesh(&mesh_asset)?;
    let stem = sanitize_export_name(&mesh.name, "mesh");
    mesh.name.clone_from(&stem);

    let mut material_names = Vec::new();
    material_names
        .try_reserve_exact(mesh.submeshes.len())
        .map_err(|_| Error::Allocation {
            kind: "renderer material assignments",
            requested: mesh.submeshes.len(),
        })?;
    material_names.resize(mesh.submeshes.len(), String::new());
    let mut material_blocks = Vec::new();
    let mut textures = Vec::new();
    let mut material_name_allocator = NameAllocator::default();
    let mut texture_name_allocator = NameAllocator::default();
    let mut material_cache = HashMap::<PPtr, String>::new();

    if renderer_kind != RendererKind::MeshFilter {
        let materials = renderer
            .value
            .get_array("m_Materials")
            .ok_or_else(|| Error::parse("renderer is missing m_Materials"))?;
        check_limit(
            "renderer material count",
            materials.len(),
            limits.max_collection_len,
        )?;
        let possible_materials = materials.len().min(mesh.submeshes.len());
        material_blocks
            .try_reserve_exact(possible_materials)
            .map_err(|_| Error::Allocation {
                kind: "MTL materials",
                requested: possible_materials,
            })?;
        let first_submesh = first_submesh(&renderer.value, limits)?;
        for (submesh_index, destination) in material_names.iter_mut().enumerate() {
            let Some(material_index) = submesh_index.checked_sub(first_submesh) else {
                continue;
            };
            let Some(pointer_value) = materials.get(material_index) else {
                continue;
            };
            let pointer = PPtr::from_value(pointer_value).map_err(|error| {
                Error::parse(format!(
                    "renderer material {material_index} has an invalid PPtr: {error}"
                ))
            })?;
            if pointer.is_null() {
                continue;
            }
            if let Some(name) = material_cache.get(&pointer) {
                destination.clone_from(name);
                continue;
            }

            let material_asset = provider.resolve(source, pointer, "material")?;
            require_material_class(material_asset.class_id)?;
            let material = MaterialData::from_value_with_limits(&material_asset.value, limits)?;
            textures
                .try_reserve(material.textures.len())
                .map_err(|_| Error::Allocation {
                    kind: "exported textures",
                    requested: textures.len().saturating_add(material.textures.len()),
                })?;
            let material_name = material_name_allocator.allocate(&material.name, "material")?;
            let mut resolved_slots = IndexMap::<String, String>::new();
            let mut texture_cache = HashMap::<PPtr, String>::new();
            for slot in &material.textures {
                let texture_file_name = if let Some(existing) = texture_cache.get(&slot.texture) {
                    existing.clone()
                } else {
                    let texture_asset =
                        provider.resolve(material_asset.file, slot.texture, "material texture")?;
                    require_class(
                        texture_asset.class_id,
                        ClassIDType::TEXTURE2_D,
                        "material texture",
                    )?;
                    let texture_name = unity_name(&texture_asset.value, "m_Name")
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| slot.property.clone());
                    let file_name = texture_name_allocator.allocate_file(
                        &texture_name,
                        &slot.property,
                        "png",
                    )?;
                    let png_data = provider.texture_png(&texture_asset)?;
                    textures.push(ExportedTexture {
                        relative_path: PathBuf::from(&file_name),
                        source_name: texture_name,
                        property: slot.property.clone(),
                        png_data,
                    });
                    texture_cache.insert(slot.texture, file_name.clone());
                    file_name
                };
                resolved_slots.insert(slot.property.clone(), texture_file_name);
            }
            let block = render_material(&material, &material_name, &resolved_slots, limits)?;
            material_blocks.push(block);
            material_cache.insert(pointer, material_name.clone());
            destination.clone_from(&material_name);
        }
    }

    let obj = mesh.export_obj(Some(&material_names))?;
    let mtl = material_blocks.join("\n");
    check_limit("MTL output size", mtl.len(), limits.max_decompressed_size)?;
    let total_texture_size = textures.iter().try_fold(0usize, |total, texture| {
        total
            .checked_add(texture.png_data.len())
            .ok_or(Error::Overflow("renderer texture output size"))
    })?;
    check_limit(
        "renderer texture output size",
        total_texture_size,
        limits.max_decompressed_size,
    )?;

    Ok(RendererExport {
        obj_path: PathBuf::from(format!("{stem}.obj")),
        mtl_path: PathBuf::from(format!("{stem}.mtl")),
        obj,
        mtl,
        textures,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RendererKind {
    MeshRenderer,
    Skinned,
    MeshFilter,
}

fn renderer_kind(renderer: &DynamicObject) -> Result<RendererKind> {
    let type_name = renderer.type_name.as_bytes();
    if renderer.class_id == ClassIDType::SKINNED_MESH_RENDERER.value()
        || type_name == b"SkinnedMeshRenderer"
    {
        Ok(RendererKind::Skinned)
    } else if renderer.class_id == ClassIDType::MESH_RENDERER.value()
        || type_name == b"MeshRenderer"
    {
        Ok(RendererKind::MeshRenderer)
    } else if renderer.class_id == ClassIDType::MESH_FILTER.value() || type_name == b"MeshFilter" {
        Ok(RendererKind::MeshFilter)
    } else {
        Err(Error::unsupported(format!(
            "renderer export for class {} ({})",
            renderer.class_id, renderer.type_name
        )))
    }
}

fn find_mesh_filter<P>(
    game_object: &ResolvedAsset<P::File>,
    provider: &P,
    limits: Limits,
) -> Result<ResolvedAsset<P::File>>
where
    P: AssetProvider,
{
    let components = game_object
        .value
        .get_array("m_Component")
        .ok_or_else(|| Error::parse("GameObject is missing m_Component"))?;
    check_limit(
        "GameObject component count",
        components.len(),
        limits.max_collection_len,
    )?;
    let mut first_resolution_error = None;
    for (index, component) in components.iter().enumerate() {
        let pointer = component_pointer(component).map_err(|error| {
            Error::parse(format!(
                "GameObject component {index} has an invalid PPtr: {error}"
            ))
        })?;
        if pointer.is_null() {
            continue;
        }
        match provider.resolve(game_object.file, pointer, "GameObject component") {
            Ok(asset) if asset.class_id == ClassIDType::MESH_FILTER.value() => return Ok(asset),
            Ok(_) => {}
            Err(error) => {
                first_resolution_error.get_or_insert(error);
            }
        }
    }
    if let Some(error) = first_resolution_error {
        Err(error)
    } else {
        Err(Error::stream("MeshRenderer GameObject has no MeshFilter"))
    }
}

fn component_pointer(value: &Value) -> Result<PPtr> {
    if let Some(pointer) = PPtr::probe(value) {
        return Ok(pointer);
    }
    if let Some((_, second)) = value.as_pair() {
        return PPtr::from_value(second);
    }
    for key in ["component", "m_Component", "second"] {
        if let Some(pointer) = value.get(key) {
            return PPtr::from_value(pointer);
        }
    }
    Err(Error::parse("component record has no PPtr"))
}

fn first_submesh(renderer: &Value, limits: Limits) -> Result<usize> {
    if let Some(batch) = renderer.get("m_StaticBatchInfo")
        && !matches!(batch, Value::Null)
    {
        let count =
            optional_usize(batch.get("subMeshCount"), "static batch submesh count")?.unwrap_or(0);
        if count > 0 {
            return optional_usize(batch.get("firstSubMesh"), "static batch first submesh")?
                .ok_or_else(|| Error::parse("StaticBatchInfo is missing firstSubMesh"));
        }
    }
    let Some(subsets) = renderer.get_array("m_SubsetIndices") else {
        return Ok(0);
    };
    check_limit(
        "renderer subset index count",
        subsets.len(),
        limits.max_collection_len,
    )?;
    let mut minimum = None;
    for value in subsets {
        let index = optional_usize(Some(value), "renderer subset index")?
            .ok_or_else(|| Error::parse("renderer subset index is null"))?;
        minimum = Some(minimum.map_or(index, |current: usize| current.min(index)));
    }
    Ok(minimum.unwrap_or(0))
}

fn render_material(
    material: &MaterialData,
    export_name: &str,
    texture_names: &IndexMap<String, String>,
    limits: Limits,
) -> Result<String> {
    let mut output = String::new();
    output.try_reserve(256).map_err(|_| Error::Allocation {
        kind: "MTL material",
        requested: 256,
    })?;
    writeln!(output, "newmtl {export_name}").map_err(format_error)?;
    let [ambient_r, ambient_g, ambient_b, _] = material.ambient;
    let [diffuse_r, diffuse_g, diffuse_b, _] = material.diffuse;
    let [specular_r, specular_g, specular_b, _] = material.specular;
    writeln!(
        output,
        "Ka {:.4} {:.4} {:.4}",
        finite_or_zero(ambient_r),
        finite_or_zero(ambient_g),
        finite_or_zero(ambient_b)
    )
    .map_err(format_error)?;
    writeln!(
        output,
        "Kd {:.4} {:.4} {:.4}",
        finite_or_zero(diffuse_r),
        finite_or_zero(diffuse_g),
        finite_or_zero(diffuse_b)
    )
    .map_err(format_error)?;
    writeln!(
        output,
        "Ks {:.4} {:.4} {:.4}",
        finite_or_zero(specular_r),
        finite_or_zero(specular_g),
        finite_or_zero(specular_b)
    )
    .map_err(format_error)?;
    writeln!(output, "Tr {:.4}", finite_or_zero(material.transparency)).map_err(format_error)?;
    write!(output, "Ns {:.4}", finite_or_zero(material.shininess)).map_err(format_error)?;
    for (property, file_name) in texture_names {
        if property == "_MainTex" {
            write!(output, "\nmap_Kd {file_name}").map_err(format_error)?;
        } else if property == "_BumpMap" {
            write!(output, "\nmap_bump {file_name}\nbump {file_name}").map_err(format_error)?;
        } else if property.contains("Specular") {
            write!(output, "\nmap_Ks {file_name}").map_err(format_error)?;
        }
    }
    check_limit(
        "MTL material size",
        output.len(),
        limits.max_decompressed_size,
    )?;
    Ok(output)
}

#[derive(Default)]
struct NameAllocator {
    used: HashSet<String>,
}

impl NameAllocator {
    fn allocate(&mut self, requested: &str, fallback: &str) -> Result<String> {
        let base = sanitize_export_name(requested, fallback);
        self.allocate_base(base)
    }

    fn allocate_file(
        &mut self,
        requested: &str,
        fallback: &str,
        extension: &str,
    ) -> Result<String> {
        let base = sanitize_export_name(requested, fallback);
        self.allocate_candidate(&base, extension)
    }

    fn allocate_base(&mut self, base: String) -> Result<String> {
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

    fn allocate_candidate(&mut self, base: &str, extension: &str) -> Result<String> {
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

fn texture_from_value(
    root: &Value,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<Texture2DData> {
    ensure_struct(root, "Texture2D")?;
    let name = unity_name(root, "m_Name").unwrap_or_default();
    check_limit("texture name", name.len(), limits.max_string_size)?;
    let width = required_i32(root, "m_Width", "texture width")?;
    let height = required_i32(root, "m_Height", "texture height")?;
    if width < 0 || height < 0 {
        return Err(Error::parse(format!(
            "negative texture dimensions {width}x{height}"
        )));
    }
    let format = required_i32(root, "m_TextureFormat", "texture format")?;
    let mut image_data = root
        .get("image_data")
        .or_else(|| root.get("image data"))
        .map(Value::try_to_bytes)
        .transpose()?
        .flatten()
        .unwrap_or_default();
    check_limit(
        "texture image data",
        image_data.len(),
        limits.max_input_size,
    )?;
    let mut stream_path = String::new();
    let mut stream_path_bytes = Vec::new();
    let mut stream_offset = 0;
    let mut stream_size = 0;
    if let Some(stream) = root.get("m_StreamData")
        && !matches!(stream, Value::Null)
    {
        if let Some(path) = stream.get("path").and_then(Value::as_unity_string) {
            check_limit("texture stream path", path.len(), limits.max_string_size)?;
            stream_path_bytes = copy_bytes(path.as_bytes(), "texture stream path")?;
            stream_path = path.to_string_lossy().into_owned();
        }
        stream_offset = stream.get_u64("offset").unwrap_or(0);
        stream_size = stream.get_u64("size").unwrap_or(0);
    }
    if image_data.is_empty() && !stream_path.is_empty() && stream_size > 0 {
        let resources = resources.ok_or_else(|| {
            Error::stream(format!(
                "texture {name:?} is streamed, but no ResourceStore was supplied"
            ))
        })?;
        let data = resources
            .resolve(&stream_path_bytes, stream_offset, stream_size)?
            .data();
        image_data = copy_bytes(data, "streamed renderer texture")?;
    }
    Ok(Texture2DData {
        name,
        width,
        height,
        format,
        image_count: root.get_i32("m_ImageCount").unwrap_or(1),
        mip_map: root.get_bool("m_MipMap"),
        mip_count: root.get_i32("m_MipCount"),
        complete_image_size: root.get_u32("m_CompleteImageSize"),
        color_space: root.get_i32("m_ColorSpace"),
        platform_blob: root
            .get("m_PlatformBlob")
            .map(Value::try_to_bytes)
            .transpose()?
            .flatten()
            .unwrap_or_default(),
        image_data,
        stream_path,
        stream_offset,
        stream_size,
    })
}

fn resolve_stream_data<'a>(
    root: &Value,
    resources: Option<&'a ResourceStore>,
) -> Result<Option<ResourceSlice<'a>>> {
    let Some(stream) = root.get("m_StreamData") else {
        return Ok(None);
    };
    if matches!(stream, Value::Null) {
        return Ok(None);
    }
    let path = stream
        .get("path")
        .and_then(Value::as_unity_string)
        .filter(|path| !path.is_empty());
    let size = stream.get_u64("size").unwrap_or(0);
    let Some(path) = path.filter(|_| size > 0) else {
        return Ok(None);
    };
    let resources = resources.ok_or_else(|| {
        Error::stream("mesh vertex data is streamed, but no ResourceStore was supplied")
    })?;
    let offset = stream.get_u64("offset").unwrap_or(0);
    resources.resolve(path.as_bytes(), offset, size).map(Some)
}

fn serialized_version(file: &SerializedFile) -> Result<UnityVersion> {
    file.parsed_unity_version.clone().map_or_else(
        || UnityVersion::parse(&file.unity_version.to_string_lossy()),
        Ok,
    )
}

fn visit_properties<F>(
    value: &Value,
    limits: Limits,
    kind: &'static str,
    mut visit: F,
) -> Result<()>
where
    F: FnMut(&str, &Value) -> Result<()>,
{
    let count = match value {
        Value::Map(entries) => entries.len(),
        Value::Array(entries) => entries.len(),
        Value::Object(entries) => entries.len(),
        Value::Null => 0,
        _ => return Err(Error::parse(format!("{kind} is not a property collection"))),
    };
    check_limit(kind, count, limits.max_collection_len)?;
    match value {
        Value::Map(entries) => {
            for (key, value) in entries {
                let key = property_key(key, limits)?;
                visit(key.as_ref(), value)?;
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                if let Some((key, value)) = entry.as_pair() {
                    let key = property_key(key, limits)?;
                    visit(key.as_ref(), value)?;
                } else {
                    let key = entry
                        .get("first")
                        .or_else(|| entry.get("key"))
                        .ok_or_else(|| Error::parse(format!("{kind} entry has no key")))?;
                    let value = entry
                        .get("second")
                        .or_else(|| entry.get("value"))
                        .ok_or_else(|| Error::parse(format!("{kind} entry has no value")))?;
                    let key = property_key(key, limits)?;
                    visit(key.as_ref(), value)?;
                }
            }
        }
        Value::Object(entries) => {
            for (key, value) in entries {
                check_limit("material property name", key.len(), limits.max_string_size)?;
                visit(key, value)?;
            }
        }
        Value::Null => {}
        _ => return Err(Error::parse(format!("{kind} is not a property collection"))),
    }
    Ok(())
}

fn property_key<'a>(value: &'a Value, limits: Limits) -> Result<Cow<'a, str>> {
    let key = value
        .as_unity_string()
        .or_else(|| value.get("name").and_then(Value::as_unity_string))
        .ok_or_else(|| Error::parse("material property key is not a string or FastPropertyName"))?
        .to_string_lossy();
    check_limit("material property name", key.len(), limits.max_string_size)?;
    Ok(key)
}

fn parse_color(value: &Value) -> Result<[f32; 4]> {
    if let Some(values) = value.as_array() {
        let get = |index| {
            values
                .get(index)
                .ok_or_else(|| Error::parse("material color has fewer than four components"))
                .and_then(|value| required_number(value, "material color component"))
        };
        return Ok([get(0)?, get(1)?, get(2)?, get(3)?]);
    }
    let component = |upper, lower| {
        value
            .get(upper)
            .or_else(|| value.get(lower))
            .ok_or_else(|| Error::parse(format!("material color is missing {upper}")))
            .and_then(|value| required_number(value, "material color component"))
    };
    Ok([
        component("R", "r")?,
        component("G", "g")?,
        component("B", "b")?,
        component("A", "a")?,
    ])
}

fn required_number(value: &Value, kind: &'static str) -> Result<f32> {
    match value {
        Value::Float32(number) => Ok(*number),
        Value::Float(number) => Ok(*number as f32),
        Value::Int(number) => Ok(*number as f32),
        Value::UInt(number) => Ok(*number as f32),
        _ => Err(Error::parse(format!("{kind} is not numeric"))),
    }
}

fn required_i32(root: &Value, field: &str, kind: &'static str) -> Result<i32> {
    root.get(field)
        .and_then(Value::as_i32)
        .ok_or_else(|| Error::parse(format!("{kind} field {field} is missing or invalid")))
}

fn required_pointer(root: &Value, field: &str, role: &'static str) -> Result<PPtr> {
    let value = root
        .get(field)
        .ok_or_else(|| Error::parse(format!("{role} field {field} is missing")))?;
    let pointer = PPtr::from_value(value)
        .map_err(|error| Error::parse(format!("{role} field {field} is invalid: {error}")))?;
    if pointer.is_null() {
        Err(Error::stream(format!("{role} reference is null")))
    } else {
        Ok(pointer)
    }
}

fn optional_usize(value: Option<&Value>, kind: &'static str) -> Result<Option<usize>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let number = value
        .as_u64()
        .ok_or_else(|| Error::parse(format!("{kind} is negative or not an integer")))?;
    usize::try_from(number)
        .map(Some)
        .map_err(|_| Error::Overflow(kind))
}

fn unity_name(root: &Value, field: &str) -> Option<String> {
    root.get(field)
        .and_then(Value::as_unity_string)
        .map(|name| name.to_string_lossy().into_owned())
}

fn require_class(actual: i32, expected: ClassIDType, role: &str) -> Result<()> {
    if actual == expected.value() {
        Ok(())
    } else {
        Err(Error::parse(format!(
            "{role} reference resolved to class {actual}, expected {}",
            expected.value()
        )))
    }
}

fn require_material_class(actual: i32) -> Result<()> {
    if actual == ClassIDType::MATERIAL.value() || actual == ClassIDType::PROCEDURAL_MATERIAL.value()
    {
        Ok(())
    } else {
        Err(Error::parse(format!(
            "material reference resolved to class {actual}, expected {}",
            ClassIDType::MATERIAL.value()
        )))
    }
}

fn ensure_struct(value: &Value, kind: &str) -> Result<()> {
    if matches!(value, Value::Struct(_) | Value::Object(_)) {
        Ok(())
    } else {
        Err(Error::parse(format!("{kind} value is not a struct")))
    }
}

fn check_limit(kind: &'static str, actual: usize, limit: usize) -> Result<()> {
    if actual > limit {
        Err(Error::limit(kind, actual, limit))
    } else {
        Ok(())
    }
}

fn validate_relative_path(path: &Path) -> Result<()> {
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

fn write_checked_file(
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

fn sanitize_fallback(fallback: &str) -> String {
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

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|number| {
                number.len() == 1 && matches!(number.as_bytes().first(), Some(b'1'..=b'9'))
            })
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

fn format_error(_: std::fmt::Error) -> Error {
    Error::parse("failed to format material output")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::ByteOrder;
    use crate::value::Field;
    use crate::value::UnityString;
    use crate::version::UnityVersionType;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MockProvider {
        objects: HashMap<(u8, PPtr), (i32, Value)>,
    }

    impl MockProvider {
        fn insert(&mut self, source: u8, pointer: PPtr, class: ClassIDType, value: Value) {
            self.objects
                .insert((source, pointer), (class.value(), value));
        }
    }

    impl AssetProvider for MockProvider {
        type File = u8;

        fn resolve(
            &self,
            source: Self::File,
            pointer: PPtr,
            role: &'static str,
        ) -> Result<ResolvedAsset<Self::File>> {
            let (class_id, value) = self.objects.get(&(source, pointer)).ok_or_else(|| {
                Error::stream(format!(
                    "missing {role} reference ({}, {})",
                    pointer.file_id, pointer.path_id
                ))
            })?;
            Ok(ResolvedAsset {
                file: source,
                class_id: *class_id,
                value: value.clone(),
            })
        }

        fn decode_mesh(&self, asset: &ResolvedAsset<Self::File>) -> Result<Mesh> {
            require_class(asset.class_id, ClassIDType::MESH, "mesh")?;
            Mesh::from_value(
                &asset.value,
                &UnityVersion::new(2, 5, 0, UnityVersionType::Final, 0),
                ByteOrder::Little,
                None,
            )
        }

        fn texture_png(&self, asset: &ResolvedAsset<Self::File>) -> Result<Vec<u8>> {
            require_class(asset.class_id, ClassIDType::TEXTURE2_D, "texture")?;
            asset
                .value
                .get("__png")
                .and_then(Value::to_bytes)
                .ok_or_else(|| Error::parse("mock texture has no PNG"))
        }
    }

    fn structure(fields: Vec<(&str, Value)>) -> Value {
        Value::Struct(
            fields
                .into_iter()
                .map(|(name, value)| Field::new(name, value))
                .collect(),
        )
    }

    fn pointer(path_id: i64) -> Value {
        PPtr::new(0, path_id).to_value()
    }

    fn vec3(x: f32, y: f32, z: f32) -> Value {
        structure(vec![
            ("x", Value::Float32(x)),
            ("y", Value::Float32(y)),
            ("z", Value::Float32(z)),
        ])
    }

    fn triangle_mesh(name: &str) -> Value {
        structure(vec![
            ("m_Name", Value::String(name.into())),
            (
                "m_SubMeshes",
                Value::Array(vec![structure(vec![
                    ("firstByte", Value::UInt(0)),
                    ("indexCount", Value::UInt(3)),
                    ("topology", Value::Int(0)),
                ])]),
            ),
            ("m_Use16BitIndices", Value::Bool(true)),
            ("m_IndexBuffer", Value::Bytes(vec![0, 0, 1, 0, 2, 0])),
            (
                "m_Vertices",
                Value::Array(vec![
                    vec3(0.0, 0.0, 0.0),
                    vec3(1.0, 0.0, 0.0),
                    vec3(0.0, 1.0, 0.0),
                ]),
            ),
        ])
    }

    fn two_submesh_mesh(name: &str) -> Value {
        let mut mesh = triangle_mesh(name);
        let submesh = |first_byte| {
            structure(vec![
                ("firstByte", Value::UInt(first_byte)),
                ("indexCount", Value::UInt(3)),
                ("topology", Value::Int(0)),
            ])
        };
        assert!(mesh.set("m_SubMeshes", Value::Array(vec![submesh(0), submesh(6)])));
        assert!(mesh.set(
            "m_IndexBuffer",
            Value::Bytes(vec![0, 0, 1, 0, 2, 0, 0, 0, 2, 0, 1, 0])
        ));
        mesh
    }

    fn empty_material(name: &str) -> Value {
        structure(vec![
            ("m_Name", Value::String(name.into())),
            (
                "m_SavedProperties",
                structure(vec![
                    ("m_Colors", Value::Map(Vec::new())),
                    ("m_Floats", Value::Map(Vec::new())),
                    ("m_TexEnvs", Value::Map(Vec::new())),
                ]),
            ),
        ])
    }

    fn color(r: f32, g: f32, b: f32, a: f32) -> Value {
        structure(vec![
            ("R", Value::Float32(r)),
            ("G", Value::Float32(g)),
            ("B", Value::Float32(b)),
            ("A", Value::Float32(a)),
        ])
    }

    #[test]
    fn saved_properties_override_material_defaults() {
        let root = structure(vec![
            ("m_Name", Value::String("Paint".into())),
            (
                "m_SavedProperties",
                structure(vec![
                    (
                        "m_Colors",
                        Value::Map(vec![(
                            Value::String("_Color".into()),
                            color(0.1, 0.2, 0.3, 0.4),
                        )]),
                    ),
                    (
                        "m_Floats",
                        Value::Map(vec![(
                            Value::String("_Shininess".into()),
                            Value::Float32(32.0),
                        )]),
                    ),
                    ("m_TexEnvs", Value::Map(Vec::new())),
                ]),
            ),
        ]);
        let material = MaterialData::from_value(&root).unwrap();
        assert_eq!(material.diffuse, [0.1, 0.2, 0.3, 0.4]);
        assert_eq!(material.ambient, [0.2, 0.2, 0.2, 1.0]);
        assert_eq!(material.specular, [0.2, 0.2, 0.2, 1.0]);
        assert_eq!(material.shininess, 32.0);
        assert_eq!(material.transparency, 0.0);
    }

    #[test]
    fn mesh_renderer_resolves_filter_material_and_texture() {
        let mut provider = MockProvider::default();
        provider.insert(
            0,
            PPtr::new(0, 10),
            ClassIDType::GAME_OBJECT,
            structure(vec![(
                "m_Component",
                Value::Array(vec![structure(vec![("component", pointer(20))])]),
            )]),
        );
        provider.insert(
            0,
            PPtr::new(0, 20),
            ClassIDType::MESH_FILTER,
            structure(vec![("m_Mesh", pointer(40))]),
        );
        provider.insert(
            0,
            PPtr::new(0, 40),
            ClassIDType::MESH,
            triangle_mesh("../Hero\nMesh"),
        );
        provider.insert(
            0,
            PPtr::new(0, 30),
            ClassIDType::MATERIAL,
            structure(vec![
                ("m_Name", Value::String("Body Material".into())),
                (
                    "m_SavedProperties",
                    structure(vec![
                        ("m_Colors", Value::Map(Vec::new())),
                        ("m_Floats", Value::Map(Vec::new())),
                        (
                            "m_TexEnvs",
                            Value::Map(vec![(
                                Value::String("_MainTex".into()),
                                structure(vec![("m_Texture", pointer(50))]),
                            )]),
                        ),
                    ]),
                ),
            ]),
        );
        provider.insert(
            0,
            PPtr::new(0, 50),
            ClassIDType::TEXTURE2_D,
            structure(vec![
                ("m_Name", Value::String("../../albedo".into())),
                ("__png", Value::Bytes(vec![137, 80, 78, 71])),
            ]),
        );
        let renderer = DynamicObject {
            path_id: 1,
            class_id: ClassIDType::MESH_RENDERER.value(),
            type_name: UnityString::from("MeshRenderer"),
            value: structure(vec![
                ("m_GameObject", pointer(10)),
                ("m_Materials", Value::Array(vec![pointer(30)])),
            ]),
        };

        let export = export_with_provider(&renderer, 0, &provider, Limits::conservative()).unwrap();
        assert_eq!(export.obj_path, PathBuf::from("Hero_Mesh.obj"));
        assert_eq!(export.mtl_path, PathBuf::from("Hero_Mesh.mtl"));
        assert!(export.obj.contains("mtllib Hero_Mesh.mtl\n"));
        assert!(export.obj.contains("usemtl Body_Material\n"));
        assert!(export.mtl.contains("newmtl Body_Material\n"));
        assert!(export.mtl.contains("map_Kd albedo.png"));
        assert_eq!(export.textures.len(), 1);
        assert_eq!(
            export.textures[0].relative_path,
            PathBuf::from("albedo.png")
        );
        assert_eq!(export.textures[0].png_data, vec![137, 80, 78, 71]);
    }

    #[test]
    fn skinned_renderer_null_mesh_is_a_stream_error() {
        let renderer = DynamicObject {
            path_id: 1,
            class_id: ClassIDType::SKINNED_MESH_RENDERER.value(),
            type_name: UnityString::from("SkinnedMeshRenderer"),
            value: structure(vec![("m_Mesh", pointer(0))]),
        };
        let error = export_with_provider(
            &renderer,
            0,
            &MockProvider::default(),
            Limits::conservative(),
        )
        .unwrap_err();
        assert!(matches!(error, Error::Stream(_)));
    }

    #[test]
    fn skinned_static_batch_offsets_submesh_materials() {
        let mut provider = MockProvider::default();
        provider.insert(
            0,
            PPtr::new(0, 40),
            ClassIDType::MESH,
            two_submesh_mesh("Skinned"),
        );
        provider.insert(
            0,
            PPtr::new(0, 30),
            ClassIDType::MATERIAL,
            empty_material("Skin"),
        );
        let renderer = DynamicObject {
            path_id: 1,
            class_id: ClassIDType::SKINNED_MESH_RENDERER.value(),
            type_name: UnityString::from("SkinnedMeshRenderer"),
            value: structure(vec![
                ("m_Mesh", pointer(40)),
                ("m_Materials", Value::Array(vec![pointer(30)])),
                (
                    "m_StaticBatchInfo",
                    structure(vec![
                        ("firstSubMesh", Value::UInt(1)),
                        ("subMeshCount", Value::UInt(1)),
                    ]),
                ),
            ]),
        };
        let export = export_with_provider(&renderer, 0, &provider, Limits::conservative()).unwrap();
        assert_eq!(export.obj.matches("usemtl Skin\n").count(), 1);
        let second_group = export.obj.find("g Skinned_1\n").unwrap();
        let material = export.obj.find("usemtl Skin\n").unwrap();
        assert!(material > second_group);
    }

    #[test]
    fn missing_material_reference_is_reported() {
        let mut provider = MockProvider::default();
        provider.insert(
            0,
            PPtr::new(0, 40),
            ClassIDType::MESH,
            triangle_mesh("Mesh"),
        );
        let renderer = DynamicObject {
            path_id: 1,
            class_id: ClassIDType::SKINNED_MESH_RENDERER.value(),
            type_name: UnityString::from("SkinnedMeshRenderer"),
            value: structure(vec![
                ("m_Mesh", pointer(40)),
                ("m_Materials", Value::Array(vec![pointer(99)])),
            ]),
        };
        let error =
            export_with_provider(&renderer, 0, &provider, Limits::conservative()).unwrap_err();
        assert!(matches!(error, Error::Stream(_)));
        assert!(error.to_string().contains("material"));
    }

    #[test]
    fn sanitization_and_path_validation_reject_traversal() {
        assert_eq!(sanitize_export_name("../../foo\\bar\n", "asset"), "foo_bar");
        assert_eq!(sanitize_export_name("CON", "asset"), "_CON");
        assert!(validate_relative_path(Path::new("safe.png")).is_ok());
        assert!(validate_relative_path(Path::new("../escape.png")).is_err());
        assert!(validate_relative_path(Path::new("nested/escape.png")).is_err());
        assert!(validate_relative_path(Path::new("/absolute.png")).is_err());
    }
}
