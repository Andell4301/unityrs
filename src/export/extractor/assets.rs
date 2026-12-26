//! Per-asset exporters, output naming, and audio sample conversion.

use super::{
    AssetFilter, AudioClip, AudioDecoder, AudioOutputNaming, ClassIDType, DynamicObject,
    Environment, Error, ExtractOptions, ExtractionResources, ObjectExport, ObjectRef, Path,
    PathBuf, ResolvedObject, Result, asset_filter_includes, copy_bytes, encode_image,
    encode_pretty_json, is_known_export_class, sanitize_export_name,
    type_tree_contains_typeless_data, with_default_extension, with_replaced_extension,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn export_object(
    environment: &Environment,
    resolved: ResolvedObject<'_>,
    suggested: PathBuf,
    options: ExtractOptions,
    resources: &mut ExtractionResources,
    audio_decoder: Option<&dyn AudioDecoder>,
    filter: Option<&dyn AssetFilter>,
    source_name: &str,
    decoded: Option<&DynamicObject>,
) -> Result<ObjectExport> {
    let object = ObjectRef::new(resolved.info, resolved.file, None);
    let class_id = ClassIDType(resolved.info.class_id);
    let mut limits = resolved.file.limits();
    limits.max_decompressed_size = limits
        .max_decompressed_size
        .min(environment.limits().max_decompressed_size);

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
            let image = object.decode_texture2d_from_value(value, Some(&resources.store), true)?;
            vec![encode_image(suggested, image, limits)?]
        }
    } else if class_id == ClassIDType::SPRITE {
        let image = resources.sprite_textures.extract(
            value,
            resolved.file,
            Some(environment),
            Some(&resources.store),
            limits,
        )?;
        vec![encode_image(suggested, image, limits)?]
    } else if class_id == ClassIDType::MESH {
        let mesh = object.mesh_from_value_with_resources(value, &resources.store)?;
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
        match clip.samples(
            Some(&resources.store),
            audio_decoder,
            true,
            resolved.file.limits(),
        ) {
            Ok(samples) => audio_outputs(suggested, samples, options.audio_output_naming)?,
            Err(Error::Unsupported(_))
                if audio_decoder.is_none() && options.export_raw_audio_without_decoder =>
            {
                let payload = clip.payload(Some(&resources.store))?;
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

pub(super) fn mono_behaviour_output(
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

pub(super) fn texture2d_has_zero_width(value: &crate::value::Value) -> bool {
    value.get("m_Width").and_then(crate::value::Value::as_i64) == Some(0)
}

pub(super) fn audio_outputs(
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

pub(super) fn object_export_name(class_id: i32, dynamic: Option<&DynamicObject>) -> String {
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
