//! Unity asset, bundle, and resource tooling: parsing, extraction and repacking.
//!
//! # Credits
//!
//! `unityrs` began as a Rust port of [UnityPy](https://github.com/K0lb3/UnityPy)
//! and still aims to produce comparable output wherever both support a format.

#![forbid(unsafe_code)]

pub mod audio;
pub mod audio_fmod;
pub mod bundle;
pub mod common_strings;
pub mod compression;
pub mod container;
pub mod dynamic;
pub mod encryption;
pub mod enums;
pub mod environment;
pub mod error;
pub mod extractor;
pub mod filesystem;
pub mod limits;
pub mod math;
pub mod mesh;
pub mod object;
pub mod packed;
pub mod reader;
pub mod reference;
pub mod renderer;
pub mod resource;
pub mod serialized;
pub mod shader;
pub mod sprite;
pub mod texture;
pub mod texture_array;
mod texture_encoder;
pub mod tpk;
pub mod typetree;
pub mod typetree_generator;
pub mod value;
pub mod version;
pub mod web;
pub mod writer;

pub use audio::{AudioClip, AudioDecoder, AudioSample, Fsb5Decoder, StreamedResource};
pub use audio_fmod::{CompositeAudioDecoder, PythonFmodDecoder};
pub use bundle::{BundlePacker, BundlePackerFlags, UnityBundle};
pub use compression::{
    BundleCompressionCodec, Compression, CompressionCodecRegistry, compress_block_with_codecs,
    compression_chunk_size_with_codecs, decompress_block_with_codecs,
};
pub use container::{AssetContainer, AssetInfo, ContainerEntry};
pub use dynamic::{DynamicObject, collect_pptrs};
pub use encryption::{
    ArchiveStorageDecryptor, ArchiveStorageHeader, AssetBundleKey, brute_force_assetbundle_key,
    brute_force_assetbundle_key_with_limit, derive_aes_xor_vector, find_assetbundle_key,
};
pub use environment::{
    DEFAULT_WRITABLE_CAB_NAME, DependencyLoadReport, Environment, EnvironmentEntry,
    EnvironmentFile, EnvironmentFiles, FileKind, LoadedDependency,
    ResourceFile as EnvironmentResourceFile, SourceRefreshReport, UnresolvedDependency,
    WritableCab, detect_file_kind,
};
pub use error::{Error, Result};
pub use extractor::{
    AssetFilter, AssetFilterContext, AudioOutputNaming, ExportedAsset, ExtractOptions,
    ExtractionCollisionPolicy, ExtractionFailure, ExtractionReport, WrittenExtractionReport,
    extract_assets, extract_assets_to_directory, extract_assets_to_directory_with_filter,
    extract_assets_with_filter, write_extracted_assets,
};
pub use filesystem::{AssetFileSystem, LocalFileSystem, MemoryFileSystem};
pub use limits::Limits;
pub use math::{
    ColorRgba, Float3, Float4, Matrix3x4f, Matrix4x4f, Quaternionf, Vector2f, Vector3f, Vector4f,
};
pub use mesh::{
    ChannelInfo as MeshChannelInfo, Mesh, StreamInfo as MeshStreamInfo, SubMesh, VertexAttribute,
    export_mesh_obj, parse_mesh,
};
pub use object::{
    FontData, GameObjectData, MonoBehaviourData, ObjectRef, TextAssetData, Texture2DData,
};
pub use packed::PackedBitVector;
pub use reference::{ExternalResolver, PPtr, ResolvedObject};
pub use renderer::{
    ExportedTexture, MaterialData, MaterialTexture, RendererExport, export_renderer,
    export_renderer_local, export_renderer_with_limits, sanitize_export_name,
};
pub use resource::{ResourceFile, ResourceSlice, ResourceStore};
pub use serialized::SerializedFile;
pub use shader::{
    ShaderPlayerSubProgram, ShaderProgram, ShaderProgramEntry, ShaderProgramStage,
    ShaderSubProgram, export_shader, extract_compressed_programs, extract_player_subprograms,
    parse_shader_program, render_parsed_shader,
};
pub use sprite::{
    SpriteSettings, extract_dynamic_sprite_image, extract_sprite_image, extract_sprite_image_local,
    extract_sprite_object_image, find_sprite_atlas_render_data, render_sprite_image,
};
pub use texture::{
    BuiltinTextureEncoder, TextureEncoder, TextureSwizzler, encode_raw_image,
    expected_level_data_size, get_compressed_image_size, image_to_texture2d,
    image_to_texture2d_with_encoder, image_to_texture2d_with_limits_and_encoder, parse_image_data,
};
pub use texture_array::{Texture2DArray, graphics_format_to_texture_format};
pub use tpk::TypeTreeDatabase;
pub use typetree_generator::{
    GeneratedMonoBehaviourTypeTree, MonoScriptIdentity, PythonGeneratorSource,
    PythonTypeTreeGenerator, StaticTypeTreeGenerator, TypeTreeGenerationFailure,
    TypeTreeGenerationReport, TypeTreeGenerator,
};
pub use value::Value;
pub use version::{UnityVersion, UnityVersionType};
pub use web::{WebCompression, WebFile, WebFileEntry};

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
        match detect_file_kind(&data, Some(name)) {
            FileKind::Bundle => Ok(Self::Bundle(UnityBundle::from_bytes(data)?)),
            FileKind::Serialized => Ok(Self::Serialized(SerializedFile::from_bytes(data)?)),
            FileKind::Web => match WebFile::from_bytes(data.clone()) {
                Ok(web) => Ok(Self::Web(web)),
                Err(_) => Ok(Self::Resource(data)),
            },
            FileKind::Zip => Ok(Self::Archive(Environment::from_named_bytes(name, data)?)),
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
