//! Renderer composition, mesh selection, and Wavefront material output.

use std::fmt::Write as _;

use super::{
    AssetProvider, ClassIDType, DynamicObject, Error, ExportedTexture, HashMap, IndexMap, Limits,
    MaterialData, NameAllocator, PPtr, PathBuf, RendererExport, ResolvedAsset, Result, Value,
    check_limit, ensure_struct, finite_or_zero, format_error, optional_usize, require_class,
    require_material_class, required_pointer, sanitize_export_name, unity_name,
};

pub(super) fn export_with_provider<P>(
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
pub(super) enum RendererKind {
    MeshRenderer,
    Skinned,
    MeshFilter,
}

pub(super) fn renderer_kind(renderer: &DynamicObject) -> Result<RendererKind> {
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

pub(super) fn find_mesh_filter<P>(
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

pub(super) fn component_pointer(value: &Value) -> Result<PPtr> {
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

pub(super) fn first_submesh(renderer: &Value, limits: Limits) -> Result<usize> {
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

pub(super) fn render_material(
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
