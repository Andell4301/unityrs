//! Renderer export entry points and checked OBJ, MTL, and texture output.

use super::{
    DynamicObject, Error, ExternalResolver, Limits, LocalOnlyResolver, Path, PathBuf,
    ResourceStore, Result, SerializedAssetProvider, SerializedFile, export_with_provider, fs,
    validate_relative_path, write_checked_file,
};

/// PNG output for a referenced Texture2D.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedTexture {
    pub relative_path: PathBuf,
    pub source_name: String,
    pub property: String,
    pub png_data: Vec<u8>,
}

/// In-memory files produced by a renderer export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererExport {
    pub obj_path: PathBuf,
    pub mtl_path: PathBuf,
    pub obj: String,
    pub mtl: String,
    pub textures: Vec<ExportedTexture>,
}

impl RendererExport {
    /// Writes all files below `output_dir`. Paths are validated first, and
    /// existing symlink destinations are rejected.
    pub fn write_to(&self, output_dir: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
        let output_dir = output_dir.as_ref();
        validate_relative_path(&self.obj_path)?;
        validate_relative_path(&self.mtl_path)?;
        for texture in &self.textures {
            validate_relative_path(&texture.relative_path)?;
        }

        fs::create_dir_all(output_dir)?;
        let mut paths = Vec::new();
        paths
            .try_reserve_exact(self.textures.len().saturating_add(2))
            .map_err(|_| Error::Allocation {
                kind: "renderer output paths",
                requested: self.textures.len().saturating_add(2),
            })?;
        write_checked_file(output_dir, &self.obj_path, self.obj.as_bytes(), &mut paths)?;
        write_checked_file(output_dir, &self.mtl_path, self.mtl.as_bytes(), &mut paths)?;
        for texture in &self.textures {
            write_checked_file(
                output_dir,
                &texture.relative_path,
                &texture.png_data,
                &mut paths,
            )?;
        }
        Ok(paths)
    }
}

/// Exports a renderer, resolving local and external references.
pub fn export_renderer<R>(
    renderer: &DynamicObject,
    source: &SerializedFile,
    resolver: &R,
    resources: Option<&ResourceStore>,
) -> Result<RendererExport>
where
    R: ExternalResolver + ?Sized,
{
    export_renderer_with_limits(renderer, source, resolver, resources, source.limits())
}

/// Exports a renderer under explicit output and allocation limits.
pub fn export_renderer_with_limits<R>(
    renderer: &DynamicObject,
    source: &SerializedFile,
    resolver: &R,
    resources: Option<&ResourceStore>,
    limits: Limits,
) -> Result<RendererExport>
where
    R: ExternalResolver + ?Sized,
{
    let provider = SerializedAssetProvider {
        resolver,
        resources,
        limits,
    };
    export_with_provider(renderer, source, &provider, limits)
}

/// Exports local references only. Nonzero file IDs return a stream error.
pub fn export_renderer_local(
    renderer: &DynamicObject,
    source: &SerializedFile,
    resources: Option<&ResourceStore>,
) -> Result<RendererExport> {
    export_renderer(renderer, source, &LocalOnlyResolver, resources)
}
