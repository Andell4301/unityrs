//! Unity asset, bundle, and resource tooling: parsing, extraction and repacking.
//!
//! # Credits
//!
//! `unityrs` began as a Rust port of [UnityPy](https://github.com/K0lb3/UnityPy)
//! and still aims to produce comparable output wherever both support a format.

#![forbid(unsafe_code)]

pub mod assets;
pub mod error;
pub mod export;
pub mod formats;
pub mod io;
pub mod limits;
pub mod runtime;
pub mod schema;

pub(crate) use assets::texture_encoder;
pub use assets::{
    audio, audio_fmod, dynamic, math, mesh, object, packed, sprite, texture, texture_array,
};
pub use export::{extractor, renderer, shader};
pub use io::{reader, writer};
pub use runtime::{container, environment, filesystem, reference, resource};

pub use formats::{bundle, compression, encryption, serialized, web};
pub use schema::{common_strings, enums, tpk, typetree, typetree_generator, value, version};

pub use audio::{AudioClip, AudioDecoder, AudioSample, Fsb5Decoder, StreamedResource};
pub use audio_fmod::{CompositeAudioDecoder, PythonFmodDecoder};
pub use bundle::{
    BundlePacker, BundlePackerFlags, PlatformRewrite, PlatformRewriteReport, UnityBundle,
};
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
    checked_export_path, extract_assets, extract_assets_to_directory,
    extract_assets_to_directory_with_filter, extract_assets_with_filter, write_extracted_assets,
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
    AnimatorData, DecodedTexture2D, FontData, GameObjectData, MonoBehaviourData, ObjectRef,
    TextAssetData, Texture2DData, TransformData,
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

mod file;
pub use file::UnityFile;
