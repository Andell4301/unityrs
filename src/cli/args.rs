//! Args.

use super::{AssetBundleKey, BundlePacker, Error, OsString, PythonFmodDecoder, Result};

pub(super) type ParsedFlags = Vec<(String, Option<OsString>)>;

pub(super) fn split_arguments(arguments: &[OsString]) -> Result<(Vec<OsString>, ParsedFlags)> {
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

pub(super) fn reject_flags(flags: &ParsedFlags, allowed: &[&str]) -> Result<()> {
    for (flag, _) in flags {
        if !allowed.contains(&flag.as_str()) {
            return Err(Error::parse(format!("unknown option {flag:?}")));
        }
    }
    Ok(())
}

pub(super) fn flag_present(flags: &ParsedFlags, requested: &str) -> bool {
    flags.iter().any(|(flag, _)| flag == requested)
}

pub(super) fn optional_key(flags: &ParsedFlags) -> Result<Option<AssetBundleKey>> {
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

pub(super) fn optional_packer(flags: &ParsedFlags) -> Result<Option<BundlePacker>> {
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

pub(super) fn optional_fmod_decoder(flags: &ParsedFlags) -> Result<Option<PythonFmodDecoder>> {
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

pub(super) fn parse_hex_key(value: &OsString) -> Result<AssetBundleKey> {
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

pub(super) fn hex_digit(value: Option<u8>) -> Result<u8> {
    value
        .and_then(|value| char::from(value).to_digit(16))
        .and_then(|value| u8::try_from(value).ok())
        .ok_or_else(|| Error::parse("AssetBundle key contains a non-hexadecimal digit"))
}
