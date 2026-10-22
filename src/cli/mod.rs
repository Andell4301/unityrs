//! Command dispatch, argument parsing and CLI operations.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::path::Path;
use unityrs::{
    AssetBundleKey, AudioDecoder, BundlePacker, Environment, EnvironmentEntry, EnvironmentFile,
    Error, ExtractOptions, ExtractionCollisionPolicy, FileKind, Limits, PythonFmodDecoder, Result,
    extract_assets, extract_assets_to_directory,
};

mod args;
mod commands;
mod help;

use args::{
    ParsedFlags, flag_present, optional_fmod_decoder, optional_key, optional_packer, reject_flags,
    split_arguments,
};
use commands::{extract_command, inspect_command, repack_command};
use help::print_help;

pub(super) fn run(arguments: Vec<OsString>) -> Result<u8> {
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

#[cfg(test)]
use args::parse_hex_key;
#[cfg(test)]
use commands::{extract_options, reconfigure_environment_packer};

#[cfg(test)]
mod tests;
