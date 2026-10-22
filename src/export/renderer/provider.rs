//! Asset providers for resolving meshes, materials, and texture payloads.

use image::ImageEncoder;

use super::{
    ClassIDType, Error, ExternalResolver, Limits, Mesh, PPtr, PngEncoder, ResourceSlice,
    ResourceStore, Result, SerializedFile, Value, check_limit, require_class, resolve_stream_data,
    serialized_version, texture_from_value,
};

#[derive(Debug)]
pub(super) struct ResolvedAsset<F> {
    pub(super) file: F,
    pub(super) class_id: i32,
    pub(super) value: Value,
}

pub(super) trait AssetProvider {
    type File: Copy;

    fn resolve(
        &self,
        source: Self::File,
        pointer: PPtr,
        role: &'static str,
    ) -> Result<ResolvedAsset<Self::File>>;

    fn decode_mesh(&self, asset: &ResolvedAsset<Self::File>) -> Result<Mesh>;

    fn texture_png(&self, asset: &ResolvedAsset<Self::File>) -> Result<Vec<u8>>;
}

pub(super) struct SerializedAssetProvider<'a, R: ?Sized> {
    pub(super) resolver: &'a R,
    pub(super) resources: Option<&'a ResourceStore>,
    pub(super) limits: Limits,
}

impl<'a, R> AssetProvider for SerializedAssetProvider<'a, R>
where
    R: ExternalResolver + ?Sized,
{
    type File = &'a SerializedFile;

    fn resolve(
        &self,
        source: Self::File,
        pointer: PPtr,
        role: &'static str,
    ) -> Result<ResolvedAsset<Self::File>> {
        if pointer.is_null() {
            return Err(Error::stream(format!("{role} reference is null")));
        }
        let resolved = pointer.resolve(source, self.resolver).map_err(|error| {
            Error::stream(format!(
                "failed to resolve {role} reference ({}, {}): {error}",
                pointer.file_id, pointer.path_id
            ))
        })?;
        let class_id = resolved.info.class_id;
        let file = resolved.file;
        let value = resolved.parse().map_err(|error| {
            Error::parse(format!(
                "failed to parse {role} object {}: {error}",
                pointer.path_id
            ))
        })?;
        Ok(ResolvedAsset {
            file,
            class_id,
            value,
        })
    }

    fn decode_mesh(&self, asset: &ResolvedAsset<Self::File>) -> Result<Mesh> {
        require_class(asset.class_id, ClassIDType::MESH, "mesh")?;
        let version = serialized_version(asset.file)?;
        let stream = resolve_stream_data(&asset.value, self.resources)?;
        Mesh::from_value_with_limits(
            &asset.value,
            &version,
            asset.file.byte_order,
            stream.as_ref().map(ResourceSlice::data),
            self.limits,
        )
    }

    fn texture_png(&self, asset: &ResolvedAsset<Self::File>) -> Result<Vec<u8>> {
        require_class(asset.class_id, ClassIDType::TEXTURE2_D, "texture")?;
        let texture = texture_from_value(&asset.value, self.resources, self.limits)?;
        let version = serialized_version(asset.file)?;
        let (major, minor, build, _, type_number) = version.components();
        let image = texture.decode(
            (
                u32::from(major),
                u32::from(minor),
                u32::from(build),
                u32::from(type_number),
            ),
            asset.file.target_platform,
            true,
        )?;
        let byte_count = usize::try_from(image.width())
            .ok()
            .and_then(|width| {
                usize::try_from(image.height())
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(Error::Overflow("decoded texture size"))?;
        check_limit(
            "decoded texture size",
            byte_count,
            self.limits.max_decompressed_size,
        )?;
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|error| Error::parse(format!("failed to encode texture as PNG: {error}")))?;
        check_limit(
            "PNG texture size",
            png.len(),
            self.limits.max_decompressed_size,
        )?;
        Ok(png)
    }
}

pub(super) struct LocalOnlyResolver;

impl ExternalResolver for LocalOnlyResolver {
    fn resolve_external<'a>(
        &'a self,
        _source: &SerializedFile,
        _external: &crate::serialized::FileIdentifier,
    ) -> Option<&'a SerializedFile> {
        None
    }
}
