use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use unityrs::{
    AssetBundleKey, AudioDecoder, BundlePacker, Environment, EnvironmentEntry, EnvironmentFile,
    Error, ExtractOptions, ExtractionCollisionPolicy, FileKind, Limits, PythonFmodDecoder, Result,
    extract_assets, extract_assets_to_directory,
};

fn main() -> ExitCode {
    match run(std::env::args_os().skip(1).collect()) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("unityrs: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: Vec<OsString>) -> Result<u8> {
    let Some(command) = arguments.first().and_then(|value| value.to_str()) else {
        print_help();
        return Ok(0);
    };
    let command_arguments = arguments.get(1..).unwrap_or_default();
    match command {
        "help" | "--help" | "-h" => {
            print_help();
            Ok(0)
        }
        "--version" | "version" => {
            println!("unityrs {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "inspect" => inspect_command(command_arguments),
        "extract" => extract_command(command_arguments),
        "repack" => repack_command(command_arguments),
        other => Err(Error::parse(format!("unknown command {other:?}"))),
    }
}

fn inspect_command(arguments: &[OsString]) -> Result<u8> {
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

fn extract_command(arguments: &[OsString]) -> Result<u8> {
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

fn extract_options(flags: &ParsedFlags) -> ExtractOptions {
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

fn repack_command(arguments: &[OsString]) -> Result<u8> {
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

fn load_environment(path: &Path, key: Option<AssetBundleKey>) -> Result<Environment> {
    match key {
        Some(key) => Environment::load_eager_with_key(path, key, Limits::default()),
        None => Environment::load_eager(path),
    }
}

fn load_environment_for_repack(path: &Path, key: Option<AssetBundleKey>) -> Result<Environment> {
    match key {
        Some(key) => Environment::load_with_key(path, key, Limits::default()),
        None => Environment::load(path),
    }
}

fn reconfigure_environment_packer(
    environment: &mut Environment,
    packer: BundlePacker,
) -> Result<()> {
    for entry in &mut environment.entries {
        reconfigure_entry_packer(entry, packer)?;
    }
    Ok(())
}

fn reconfigure_entry_packer(entry: &mut EnvironmentEntry, packer: BundlePacker) -> Result<()> {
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

type ParsedFlags = Vec<(String, Option<OsString>)>;

fn split_arguments(arguments: &[OsString]) -> Result<(Vec<OsString>, ParsedFlags)> {
    let mut positional = Vec::new();
    let mut flags = Vec::new();
    let mut index = 0usize;
    while let Some(argument) = arguments.get(index) {
        let text = argument.to_str();
        if matches!(text, Some("--key" | "--packer" | "--fmod-python")) {
            let flag = text.unwrap_or_default();
            let value = arguments
                .get(index.saturating_add(1))
                .ok_or_else(|| Error::parse(format!("{flag} requires a value")))?;
            flags.push((flag.to_owned(), Some(value.clone())));
            index = index
                .checked_add(2)
                .ok_or(Error::Overflow("command argument index"))?;
        } else if text.is_some_and(|value| value.starts_with('-')) {
            flags.push((text.unwrap_or_default().to_owned(), None));
            index = index
                .checked_add(1)
                .ok_or(Error::Overflow("command argument index"))?;
        } else {
            positional.push(argument.clone());
            index = index
                .checked_add(1)
                .ok_or(Error::Overflow("command argument index"))?;
        }
    }
    Ok((positional, flags))
}

fn reject_flags(flags: &ParsedFlags, allowed: &[&str]) -> Result<()> {
    for (flag, _) in flags {
        if !allowed.contains(&flag.as_str()) {
            return Err(Error::parse(format!("unknown option {flag:?}")));
        }
    }
    Ok(())
}

fn flag_present(flags: &ParsedFlags, requested: &str) -> bool {
    flags.iter().any(|(flag, _)| flag == requested)
}

fn optional_key(flags: &ParsedFlags) -> Result<Option<AssetBundleKey>> {
    let values: Vec<_> = flags.iter().filter(|(flag, _)| flag == "--key").collect();
    if values.len() > 1 {
        return Err(Error::parse("--key may only be supplied once"));
    }
    values
        .first()
        .map(|(_, value)| {
            value
                .as_ref()
                .ok_or_else(|| Error::parse("--key requires a value"))
                .and_then(parse_hex_key)
        })
        .transpose()
}

fn optional_packer(flags: &ParsedFlags) -> Result<Option<BundlePacker>> {
    let values: Vec<_> = flags
        .iter()
        .filter(|(flag, _)| flag == "--packer")
        .collect();
    if values.len() > 1 {
        return Err(Error::parse("--packer may only be supplied once"));
    }
    values
        .first()
        .map(|(_, value)| {
            let value = value
                .as_ref()
                .and_then(|value| value.to_str())
                .ok_or_else(|| Error::parse("--packer requires a UTF-8 value"))?;
            match value {
                "original" => Ok(BundlePacker::Original),
                "none" => Ok(BundlePacker::None),
                "lz4" => Ok(BundlePacker::Lz4),
                "lz4hc" => Ok(BundlePacker::Lz4Hc),
                "lzma" => Ok(BundlePacker::Lzma),
                _ => Err(Error::parse(format!(
                    "unknown packer {value:?}; expected original, none, lz4, lz4hc, or lzma"
                ))),
            }
        })
        .transpose()
}

fn optional_fmod_decoder(flags: &ParsedFlags) -> Result<Option<PythonFmodDecoder>> {
    let values: Vec<_> = flags
        .iter()
        .filter(|(flag, _)| flag == "--fmod-python")
        .collect();
    if values.len() > 1 {
        return Err(Error::parse("--fmod-python may only be supplied once"));
    }
    values
        .first()
        .map(|(_, value)| {
            value
                .as_ref()
                .cloned()
                .map(|executable| PythonFmodDecoder::new().with_python_executable(executable))
                .ok_or_else(|| Error::parse("--fmod-python requires an executable path"))
        })
        .transpose()
}

fn parse_hex_key(value: &OsString) -> Result<AssetBundleKey> {
    let text = value
        .to_str()
        .ok_or_else(|| Error::parse("AssetBundle key is not valid UTF-8"))?;
    if text.len() != 32 || !text.is_ascii() {
        return Err(Error::parse(
            "AssetBundle key must contain exactly 32 hexadecimal digits",
        ));
    }
    let mut key = [0u8; 16];
    for (destination, digits) in key.iter_mut().zip(text.as_bytes().chunks_exact(2)) {
        let high = hex_digit(digits.first().copied())?;
        let low = hex_digit(digits.get(1).copied())?;
        *destination = (high << 4) | low;
    }
    Ok(AssetBundleKey::new(key))
}

fn hex_digit(value: Option<u8>) -> Result<u8> {
    value
        .and_then(|value| char::from(value).to_digit(16))
        .and_then(|value| u8::try_from(value).ok())
        .ok_or_else(|| Error::parse("AssetBundle key contains a non-hexadecimal digit"))
}

fn print_help() {
    println!(
        "unityrs {version}\n\n\
         Usage:\n  \
         unityrs inspect SOURCE [--key HEX]\n  \
         unityrs extract SOURCE OUTPUT_DIRECTORY [OPTIONS]\n  \
         unityrs repack SOURCE OUTPUT [--packer MODE] [--key HEX] [--overwrite]\n\n\
         Extract options:\n  \
         --no-container  Export objects by name instead of AssetBundle paths\n  \
         --path-id       Append each Unity path ID to its filename\n  \
         --unknown       Export other TypeTrees as JSON (or raw .bin)\n  \
         --strict        Stop on the first object export error\n  \
         --fmod-python EXE  Decode FSB audio with fmod_toolkit via EXE\n  \
         --overwrite     Replace files and reuse paths for colliding assets\n\n\
         Repack options:\n  \
         --packer MODE   original, none, lz4, lz4hc, or lzma (default: parsed settings)\n  \
         --overwrite     Replace an existing output file\n\n\
         Shared options:\n  \
         --key HEX       128-bit Unity China AssetBundle key (32 hex digits)",
        version = env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use unityrs::bundle::{ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED, BundleEntry};
    use unityrs::{Compression, UnityBundle};

    #[test]
    fn parses_redaction_safe_hex_keys() {
        let key = parse_hex_key(&OsString::from("00112233445566778899aabbccddeeff")).unwrap();
        assert_eq!(
            key.into_bytes(),
            [
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff,
            ]
        );
        assert!(parse_hex_key(&OsString::from("secret")).is_err());
    }

    #[test]
    fn command_parser_keeps_non_utf8_paths_positional() {
        let arguments = vec![
            OsString::from("source"),
            OsString::from("--path-id"),
            OsString::from("output"),
        ];
        let (positional, flags) = split_arguments(&arguments).unwrap();
        assert_eq!(positional.len(), 2);
        assert!(flag_present(&flags, "--path-id"));
    }

    #[test]
    fn command_parser_consumes_and_validates_packer_choices() {
        let arguments = vec![
            OsString::from("source"),
            OsString::from("--packer"),
            OsString::from("lz4"),
            OsString::from("output"),
            OsString::from("--overwrite"),
        ];
        let (positional, flags) = split_arguments(&arguments).unwrap();
        assert_eq!(
            positional,
            [OsString::from("source"), OsString::from("output")]
        );
        assert_eq!(optional_packer(&flags).unwrap(), Some(BundlePacker::Lz4));
        assert!(flag_present(&flags, "--overwrite"));

        for (name, expected) in [
            ("original", BundlePacker::Original),
            ("none", BundlePacker::None),
            ("lz4", BundlePacker::Lz4),
            ("lz4hc", BundlePacker::Lz4Hc),
            ("lzma", BundlePacker::Lzma),
        ] {
            let flags = vec![("--packer".to_owned(), Some(OsString::from(name)))];
            assert_eq!(optional_packer(&flags).unwrap(), Some(expected));
        }
        assert_eq!(optional_packer(&Vec::new()).unwrap(), None);
        assert!(
            optional_packer(&vec![
                ("--packer".to_owned(), Some(OsString::from("none"))),
                ("--packer".to_owned(), Some(OsString::from("lz4"))),
            ])
            .is_err()
        );
        assert!(
            optional_packer(&vec![(
                "--packer".to_owned(),
                Some(OsString::from("brotli")),
            )])
            .is_err()
        );
        assert!(split_arguments(&[OsString::from("--packer")]).is_err());
    }

    #[test]
    fn command_parser_consumes_and_validates_fmod_python() {
        let arguments = vec![
            OsString::from("source"),
            OsString::from("--fmod-python"),
            OsString::from("/opt/fmod/bin/python"),
            OsString::from("output"),
            OsString::from("--strict"),
        ];
        let (positional, flags) = split_arguments(&arguments).unwrap();
        assert_eq!(
            positional,
            [OsString::from("source"), OsString::from("output")]
        );
        let decoder = optional_fmod_decoder(&flags).unwrap().unwrap();
        assert_eq!(
            decoder.python_executable(),
            Path::new("/opt/fmod/bin/python")
        );
        assert!(flag_present(&flags, "--strict"));

        assert!(optional_fmod_decoder(&Vec::new()).unwrap().is_none());
        assert!(
            optional_fmod_decoder(&vec![
                ("--fmod-python".to_owned(), Some(OsString::from("python3")),),
                ("--fmod-python".to_owned(), Some(OsString::from("python")),),
            ])
            .is_err()
        );
        assert!(split_arguments(&[OsString::from("--fmod-python")]).is_err());
    }

    #[test]
    fn overwrite_flag_selects_the_overwrite_collision_policy() {
        let default_options = extract_options(&Vec::new());
        assert_eq!(
            default_options.collision_policy,
            ExtractionCollisionPolicy::PreserveAll
        );
        let overwrite = vec![("--overwrite".to_owned(), None)];
        assert_eq!(
            extract_options(&overwrite).collision_policy,
            ExtractionCollisionPolicy::Overwrite
        );
    }

    #[test]
    fn cli_packer_reconfigures_loaded_bundle_roots() {
        let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
        bundle.entries = vec![BundleEntry::new("payload.resource", 0, vec![7; 512])];
        let bytes = bundle.save().unwrap();
        let mut environment = Environment::from_named_bytes("input.bundle", bytes).unwrap();

        reconfigure_environment_packer(&mut environment, BundlePacker::Lzma).unwrap();
        let EnvironmentFile::Bundle { bundle, .. } = &environment.entries[0].file else {
            panic!("bundle root was not retained");
        };
        assert_eq!(
            bundle.archive_flags,
            ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED | Compression::Lzma as u32
        );
        assert_eq!(bundle.blocks.len(), 1);
        assert_eq!(bundle.blocks[0].flags, Compression::Lzma as u16);

        let saved = environment.save().unwrap();
        let parsed = UnityBundle::from_bytes(saved).unwrap();
        assert_eq!(parsed.blocks[0].flags, Compression::Lzma as u16);
        assert_eq!(parsed.extract("payload.resource"), Some(&vec![7; 512][..]));
    }
}
