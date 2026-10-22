//! Inspect, extract and repack command implementations.

use std::io::Write;

use super::{
    AssetBundleKey, AudioDecoder, BTreeMap, BundlePacker, Environment, EnvironmentEntry,
    EnvironmentFile, Error, ExtractOptions, ExtractionCollisionPolicy, FileKind, Limits,
    OpenOptions, OsString, ParsedFlags, Path, Result, extract_assets, extract_assets_to_directory,
    flag_present, optional_fmod_decoder, optional_key, optional_packer, reject_flags,
    split_arguments,
};

pub(super) fn inspect_command(arguments: &[OsString]) -> Result<u8> {
    let (positional, flags) = split_arguments(arguments)?;
    let [source] = positional.as_slice() else {
        return Err(Error::parse("inspect requires exactly one SOURCE path"));
    };
    reject_flags(&flags, &["--key"])?;
    let key = optional_key(&flags)?;
    let environment = load_environment(Path::new(source), key)?;
    let mut classes = BTreeMap::<i32, usize>::new();
    let mut node_count = 0usize;
    let mut asset_count = 0usize;
    let mut resource_count = 0usize;
    let mut object_count = 0usize;
    for entry in environment.files() {
        node_count = node_count
            .checked_add(1)
            .ok_or(Error::Overflow("inspect node count"))?;
        match entry.kind() {
            FileKind::Serialized => {
                asset_count = asset_count
                    .checked_add(1)
                    .ok_or(Error::Overflow("inspect asset file count"))?;
                let serialized = entry.file.as_serialized().ok_or_else(|| {
                    Error::parse("serialized environment entry changed its file kind")
                })?;
                object_count = object_count
                    .checked_add(serialized.objects.len())
                    .ok_or(Error::Overflow("inspect object count"))?;
                for object in &serialized.objects {
                    let count = classes.entry(object.class_id).or_default();
                    *count = count
                        .checked_add(1)
                        .ok_or(Error::Overflow("inspect class count"))?;
                }
            }
            FileKind::Resource => {
                resource_count = resource_count
                    .checked_add(1)
                    .ok_or(Error::Overflow("inspect resource count"))?;
            }
            FileKind::Bundle | FileKind::Web | FileKind::Zip => {}
        }
    }
    println!("roots: {}", environment.entries.len());
    println!("nodes: {node_count}");
    println!("asset files: {asset_count}");
    println!("resources: {resource_count}");
    println!("objects: {object_count}");
    let mut classes = classes
        .into_iter()
        .map(|(class_id, count)| {
            let class = unityrs::enums::ClassIDType(class_id)
                .name()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("ClassID({class_id})"));
            (class, count)
        })
        .collect::<Vec<_>>();
    classes.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    for (class, count) in classes {
        println!("  {class}: {count}");
    }
    Ok(0)
}

pub(super) fn extract_command(arguments: &[OsString]) -> Result<u8> {
    let (positional, flags) = split_arguments(arguments)?;
    let [source, output_directory] = positional.as_slice() else {
        return Err(Error::parse(
            "extract requires SOURCE and OUTPUT_DIRECTORY paths",
        ));
    };
    reject_flags(
        &flags,
        &[
            "--key",
            "--no-container",
            "--path-id",
            "--unknown",
            "--strict",
            "--overwrite",
            "--fmod-python",
        ],
    )?;
    let key = optional_key(&flags)?;
    let fmod_decoder = optional_fmod_decoder(&flags)?;
    let audio_decoder = fmod_decoder
        .as_ref()
        .map(|decoder| decoder as &dyn AudioDecoder);
    let environment = load_environment(Path::new(source), key)?;
    let overwrite = flag_present(&flags, "--overwrite");
    let options = extract_options(&flags);
    let strict = !options.continue_on_error;
    let output_directory = Path::new(output_directory);
    let (written_count, failures) = if strict {
        let report = extract_assets(&environment, options, audio_decoder)?;
        let written = report.write_to(output_directory, overwrite)?;
        (written.len(), report.failures)
    } else {
        let report = extract_assets_to_directory(
            &environment,
            options,
            audio_decoder,
            output_directory,
            overwrite,
        )?;
        (report.written.len(), report.failures)
    };
    println!("wrote {written_count} files");
    for failure in &failures {
        eprintln!(
            "{}:{} (class {}): {}",
            failure.source_file, failure.path_id, failure.class_id, failure.message
        );
    }
    if failures.is_empty() {
        Ok(0)
    } else {
        eprintln!("{} objects could not be exported", failures.len());
        Ok(2)
    }
}

pub(super) fn extract_options(flags: &ParsedFlags) -> ExtractOptions {
    ExtractOptions {
        use_container: !flag_present(flags, "--no-container"),
        append_path_id: flag_present(flags, "--path-id"),
        collision_policy: if flag_present(flags, "--overwrite") {
            ExtractionCollisionPolicy::Overwrite
        } else {
            ExtractionCollisionPolicy::PreserveAll
        },
        export_unknown_as_typetree: flag_present(flags, "--unknown"),
        continue_on_error: !flag_present(flags, "--strict"),
        ..ExtractOptions::default()
    }
}

pub(super) fn repack_command(arguments: &[OsString]) -> Result<u8> {
    let (positional, flags) = split_arguments(arguments)?;
    let [source, output] = positional.as_slice() else {
        return Err(Error::parse("repack requires SOURCE and OUTPUT paths"));
    };
    reject_flags(&flags, &["--key", "--overwrite", "--packer"])?;
    let key = optional_key(&flags)?;
    let packer = optional_packer(&flags)?;
    let mut environment = load_environment_for_repack(Path::new(source), key)?;
    if let Some(packer) = packer {
        reconfigure_environment_packer(&mut environment, packer)?;
    }
    let data = environment.save()?;
    let output = Path::new(output);
    if output.is_dir() {
        return Err(Error::InvalidPath(output.to_path_buf()));
    }
    let mut options = OpenOptions::new();
    options.write(true);
    if flag_present(&flags, "--overwrite") {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    let mut file = options.open(output)?;
    file.write_all(&data)?;
    file.sync_all()?;
    println!("wrote {} bytes to {}", data.len(), output.display());
    Ok(0)
}

pub(super) fn load_environment(path: &Path, key: Option<AssetBundleKey>) -> Result<Environment> {
    match key {
        Some(key) => Environment::load_eager_with_key(path, key, Limits::default()),
        None => Environment::load_eager(path),
    }
}

pub(super) fn load_environment_for_repack(
    path: &Path,
    key: Option<AssetBundleKey>,
) -> Result<Environment> {
    match key {
        Some(key) => Environment::load_with_key(path, key, Limits::default()),
        None => Environment::load(path),
    }
}

pub(super) fn reconfigure_environment_packer(
    environment: &mut Environment,
    packer: BundlePacker,
) -> Result<()> {
    for entry in &mut environment.entries {
        reconfigure_entry_packer(entry, packer)?;
    }
    Ok(())
}

pub(super) fn reconfigure_entry_packer(
    entry: &mut EnvironmentEntry,
    packer: BundlePacker,
) -> Result<()> {
    match &mut entry.file {
        EnvironmentFile::Bundle { bundle, entries } => {
            bundle.reconfigure_packer(packer)?;
            for child in entries {
                reconfigure_entry_packer(child, packer)?;
            }
        }
        EnvironmentFile::Web { entries, .. } | EnvironmentFile::Zip { entries } => {
            for child in entries {
                reconfigure_entry_packer(child, packer)?;
            }
        }
        EnvironmentFile::Serialized(_) | EnvironmentFile::Resource(_) => {}
    }
    Ok(())
}
