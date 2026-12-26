//! Unified entry point for supported Unity files and enclosing archives.

use crate::{
    AssetBundleKey, CompressionCodecRegistry, Environment, Error, FileKind, Limits, Result,
    SerializedFile, UnityBundle, WebFile, detect_file_kind, environment::ReaderInput,
    limits::copy_bytes,
};
use std::io::{Read, Seek};

/// Parsed Unity data or a supported enclosing archive.
#[derive(Debug, Clone)]
pub enum UnityFile {
    Bundle(UnityBundle),
    Serialized(SerializedFile),
    Web(WebFile),
    Archive(Environment),
    Resource(Vec<u8>),
}

impl UnityFile {
    /// Loads a file from disk and detects its format.
    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        let name = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("memory");
        Self::from_named_bytes(name, data)
    }

    /// Loads a file with custom bundle compression hooks.
    pub fn load_with_codecs(
        path: impl AsRef<std::path::Path>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        let name = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("memory");
        Self::from_named_bytes_with_codecs(name, data, codecs)
    }

    /// Loads a file using a Unity China AssetBundle key.
    pub fn load_with_key(
        path: impl AsRef<std::path::Path>,
        key: impl Into<AssetBundleKey>,
    ) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        let name = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("memory");
        Self::from_named_bytes_with_key(name, data, key)
    }

    /// Loads a keyed file with custom bundle compression hooks.
    pub fn load_with_key_and_codecs(
        path: impl AsRef<std::path::Path>,
        key: impl Into<AssetBundleKey>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        let name = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("memory");
        Self::from_named_bytes_with_key_and_codecs(name, data, key, codecs)
    }

    /// Reads one file from byte zero of a seekable stream.
    ///
    /// Ordinary UnityFS bundles are decoded block by block. Their entries
    /// remain unparsed, just as with [`Self::from_bytes`]. Other formats use a
    /// bounded input buffer. The reader is not retained or restored.
    pub fn from_reader(reader: impl Read + Seek) -> Result<Self> {
        Self::from_reader_with_limits(reader, Limits::default())
    }

    /// Reads a seekable stream with custom resource limits.
    pub fn from_reader_with_limits(reader: impl Read + Seek, limits: Limits) -> Result<Self> {
        Self::from_named_reader_with_limits("memory", reader, limits)
    }

    /// Reads a seekable stream using a filename hint for resource detection.
    pub fn from_named_reader(name: impl AsRef<str>, reader: impl Read + Seek) -> Result<Self> {
        Self::from_named_reader_with_limits(name, reader, Limits::default())
    }

    /// Combines [`Self::from_named_reader`] with custom resource limits.
    pub fn from_named_reader_with_limits(
        name: impl AsRef<str>,
        reader: impl Read + Seek,
        limits: Limits,
    ) -> Result<Self> {
        let name = name.as_ref();
        match ReaderInput::read(name, reader, limits)? {
            ReaderInput::Bundle { bundle, .. } => Ok(Self::Bundle(bundle)),
            ReaderInput::Buffered(data) => Self::parse_named_bytes(name, data, limits),
        }
    }

    /// Detects and parses owned bytes.
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_named_bytes("memory", data)
    }

    /// Parses owned bytes with custom bundle compression hooks.
    pub fn from_bytes_with_codecs(
        data: Vec<u8>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::from_named_bytes_with_codecs("memory", data, codecs)
    }

    /// Parses owned bytes using a Unity China AssetBundle key.
    pub fn from_bytes_with_key(data: Vec<u8>, key: impl Into<AssetBundleKey>) -> Result<Self> {
        Self::from_named_bytes_with_key("memory", data, key)
    }

    /// Parses keyed owned bytes with custom compression hooks.
    pub fn from_bytes_with_key_and_codecs(
        data: Vec<u8>,
        key: impl Into<AssetBundleKey>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::from_named_bytes_with_key_and_codecs("memory", data, key, codecs)
    }

    /// Uses a filename hint to distinguish resources from asset files with
    /// metadata-like prefixes.
    pub fn from_named_bytes(name: &str, data: Vec<u8>) -> Result<Self> {
        Self::parse_named_bytes(name, data, Limits::default())
    }

    fn parse_named_bytes(name: &str, data: Vec<u8>, limits: Limits) -> Result<Self> {
        match detect_file_kind(&data, Some(name)) {
            FileKind::Bundle => Ok(Self::Bundle(UnityBundle::from_bytes_with_limits(
                data, limits,
            )?)),
            FileKind::Serialized => Ok(Self::Serialized(SerializedFile::from_bytes_with_limits(
                data, limits,
            )?)),
            FileKind::Web => {
                match WebFile::from_bytes_with_limits(copy_bytes(&data, "WebFile probe")?, limits) {
                    Ok(web) => Ok(Self::Web(web)),
                    Err(_) => Ok(Self::Resource(data)),
                }
            }
            FileKind::Zip => Ok(Self::Archive(Environment::from_named_bytes_with_limits(
                name, data, limits,
            )?)),
            FileKind::Resource => Ok(Self::Resource(data)),
        }
    }

    /// Detects with a filename hint and custom compression hooks.
    pub fn from_named_bytes_with_codecs(
        name: &str,
        data: Vec<u8>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<Self> {
        match detect_file_kind(&data, Some(name)) {
            FileKind::Bundle => Ok(Self::Bundle(UnityBundle::from_bytes_with_codecs(
                data, codecs,
            )?)),
            FileKind::Serialized => Ok(Self::Serialized(SerializedFile::from_bytes(data)?)),
            FileKind::Web => match WebFile::from_bytes(data.clone()) {
                Ok(web) => Ok(Self::Web(web)),
                Err(_) => Ok(Self::Resource(data)),
            },
            FileKind::Zip => Ok(Self::Archive(Environment::from_named_bytes_with_codecs(
                name,
                data,
                codecs.clone(),
            )?)),
            FileKind::Resource => Ok(Self::Resource(data)),
        }
    }

    /// Detects with a filename hint and China AssetBundle key.
    pub fn from_named_bytes_with_key(
        name: &str,
        data: Vec<u8>,
        key: impl Into<AssetBundleKey>,
    ) -> Result<Self> {
        let key = key.into();
        match detect_file_kind(&data, Some(name)) {
            FileKind::Bundle => Ok(Self::Bundle(UnityBundle::from_bytes_with_key(
                data,
                key.into_bytes(),
            )?)),
            FileKind::Serialized => Ok(Self::Serialized(SerializedFile::from_bytes(data)?)),
            FileKind::Web => match WebFile::from_bytes(data.clone()) {
                Ok(web) => Ok(Self::Web(web)),
                Err(_) => Ok(Self::Resource(data)),
            },
            FileKind::Zip => Ok(Self::Archive(Environment::from_named_bytes_with_key(
                name, data, key,
            )?)),
            FileKind::Resource => Ok(Self::Resource(data)),
        }
    }

    /// Detects with a filename hint, key, and custom compression hooks.
    pub fn from_named_bytes_with_key_and_codecs(
        name: &str,
        data: Vec<u8>,
        key: impl Into<AssetBundleKey>,
        codecs: &CompressionCodecRegistry,
    ) -> Result<Self> {
        let key = key.into();
        match detect_file_kind(&data, Some(name)) {
            FileKind::Bundle => Ok(Self::Bundle(
                UnityBundle::from_bytes_with_key_codecs_and_limits(
                    data,
                    key.into_bytes(),
                    codecs,
                    Limits::default(),
                )?,
            )),
            FileKind::Serialized => Ok(Self::Serialized(SerializedFile::from_bytes(data)?)),
            FileKind::Web => match WebFile::from_bytes(data.clone()) {
                Ok(web) => Ok(Self::Web(web)),
                Err(_) => Ok(Self::Resource(data)),
            },
            FileKind::Zip => Ok(Self::Archive(
                Environment::from_named_bytes_with_key_and_codecs(
                    name,
                    data,
                    key,
                    codecs.clone(),
                    Limits::default(),
                )?,
            )),
            FileKind::Resource => Ok(Self::Resource(data)),
        }
    }

    pub const fn kind(&self) -> FileKind {
        match self {
            Self::Bundle(_) => FileKind::Bundle,
            Self::Serialized(_) => FileKind::Serialized,
            Self::Web(_) => FileKind::Web,
            Self::Archive(_) => FileKind::Zip,
            Self::Resource(_) => FileKind::Resource,
        }
    }

    /// Rebuilds the file with its parsed format and compression settings.
    pub fn save(&self) -> Result<Vec<u8>> {
        match self {
            Self::Bundle(bundle) => bundle.save(),
            Self::Serialized(serialized) => serialized.save(),
            Self::Web(web) => web.save(),
            Self::Archive(environment) => environment.save(),
            Self::Resource(data) => {
                let mut output = Vec::new();
                output
                    .try_reserve_exact(data.len())
                    .map_err(|_| Error::Allocation {
                        kind: "UnityFile resource output",
                        requested: data.len(),
                    })?;
                output.extend_from_slice(data);
                Ok(output)
            }
        }
    }
}
