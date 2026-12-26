//! Extraction options, filters, reports, and internal output identities.

use super::{
    DynamicObject, Path, PathBuf, ResourceStore, Result, SerializedFile, SpriteTextureCache,
    write_extracted_assets,
};

pub(super) struct ExtractionResources {
    pub(super) store: ResourceStore,
    pub(super) sprite_textures: SpriteTextureCache,
}

/// How two extracted assets requesting the same output path are handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExtractionCollisionPolicy {
    /// Retain every output by giving later collisions a stable suffix.
    #[default]
    PreserveAll,
    /// Reuse the requested path for a colliding asset instead of suffixing it.
    ///
    /// The earlier file is replaced only when the report is written with
    /// overwriting enabled; writing without it fails on the second asset, and an
    /// in-memory report keeps both entries under the same path.
    Overwrite,
}

/// Naming policy for decoded [`AudioClip`](crate::audio::AudioClip) samples.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioOutputNaming {
    /// Always name the output `.wav`.
    ///
    /// This applies to pass-through Ogg and M4A payloads too, and a multi-sample
    /// name that already ends in `.wav` gains a second suffix (`bank.wav.wav`).
    /// Kept as the default so extraction trees stay diffable against
    /// long-standing tooling layouts.
    #[default]
    AlwaysWav,
    /// Preserve the extension reported by the decoder or pass-through sample.
    SampleExtension,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractOptions {
    pub use_container: bool,
    pub ignore_first_container_directories: usize,
    pub append_path_id: bool,
    pub collision_policy: ExtractionCollisionPolicy,
    pub export_unknown_as_typetree: bool,
    /// Preserve undecoded FMOD/FSB payloads instead of failing when no audio
    /// decoder was supplied.
    pub export_raw_audio_without_decoder: bool,
    pub audio_output_naming: AudioOutputNaming,
    pub continue_on_error: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            use_container: true,
            ignore_first_container_directories: 0,
            append_path_id: false,
            collision_policy: ExtractionCollisionPolicy::PreserveAll,
            export_unknown_as_typetree: false,
            export_raw_audio_without_decoder: true,
            audio_output_naming: AudioOutputNaming::AlwaysWav,
            continue_on_error: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedAsset {
    pub relative_path: PathBuf,
    pub data: Vec<u8>,
    pub source_file: String,
    pub path_id: i64,
    pub class_id: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionFailure {
    pub source_file: String,
    pub path_id: i64,
    pub class_id: i32,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractionReport {
    pub assets: Vec<ExportedAsset>,
    pub failures: Vec<ExtractionFailure>,
}

pub(super) struct ObjectExport {
    pub(super) outputs: Vec<(PathBuf, Vec<u8>)>,
    pub(super) included: bool,
}

pub(super) type ObjectIdentity = (*const SerializedFile, i64);

pub(super) const MAX_REUSABLE_OUTPUTS: usize = 512;

impl ObjectExport {
    pub(super) fn included(outputs: Vec<(PathBuf, Vec<u8>)>) -> Self {
        Self {
            outputs,
            included: true,
        }
    }

    pub(super) fn skipped() -> Self {
        Self {
            outputs: Vec::new(),
            included: false,
        }
    }
}

/// Results from incremental extraction directly to a directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WrittenExtractionReport {
    pub written: Vec<PathBuf>,
    pub failures: Vec<ExtractionFailure>,
}

/// Metadata and optionally decoded data supplied to an extraction predicate.
#[derive(Clone, Copy)]
pub struct AssetFilterContext<'a> {
    pub source_file: &'a str,
    pub object: &'a crate::serialized::ObjectInfo,
    pub decoded: Option<&'a DynamicObject>,
}

/// Filters assets before and after TypeTree decoding.
///
/// The first call has no decoded value, so a filter can reject cheaply before
/// decoding. Accepted assets are checked again once decoded data is available,
/// letting the filter refine that decision.
pub trait AssetFilter: Send + Sync {
    fn include(&self, context: AssetFilterContext<'_>) -> bool;
}

impl<F> AssetFilter for F
where
    F: for<'a> Fn(AssetFilterContext<'a>) -> bool + Send + Sync,
{
    fn include(&self, context: AssetFilterContext<'_>) -> bool {
        self(context)
    }
}

impl ExtractionReport {
    /// Writes every successful extraction under `output_directory`.
    /// Existing files are rejected unless `overwrite` is set.
    pub fn write_to(
        &self,
        output_directory: impl AsRef<Path>,
        overwrite: bool,
    ) -> Result<Vec<PathBuf>> {
        write_extracted_assets(output_directory, &self.assets, overwrite)
    }
}
