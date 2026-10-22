//! Typed object conversions and streamed mesh resolution.

use super::*;

impl<'a> ObjectRef<'a> {
    pub fn as_texture2d(&self) -> Result<Texture2DData> {
        let value = self.parse_value()?;
        self.texture2d_from_value(&value)
    }

    pub fn as_texture2d_with_resources(&self, resources: &ResourceStore) -> Result<Texture2DData> {
        let value = self.parse_value()?;
        self.texture2d_from_value_with_resources(&value, resources)
    }

    pub fn as_text_asset(&self) -> Result<TextAssetData> {
        let value = self.parse_value()?;
        self.text_asset_from_value(&value)
    }

    pub(crate) fn text_asset_from_value(&self, value: &Value) -> Result<TextAssetData> {
        ensure_object_root(value)?;
        let script = match value.get("m_Script") {
            Some(value @ (Value::Bytes(_) | Value::Array(_))) => {
                value.try_to_bytes()?.unwrap_or_default()
            }
            Some(Value::String(s)) => copy_bytes(s.as_bytes(), "TextAsset script")?,
            _ => Vec::new(),
        };
        Ok(TextAssetData {
            name: value
                .get("m_Name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            script,
        })
    }

    pub fn as_mono_behaviour(&self) -> Result<MonoBehaviourData> {
        let props = self.parse()?;
        Ok(MonoBehaviourData { props })
    }

    pub fn as_game_object(&self) -> Result<GameObjectData> {
        let props = self.parse()?;
        let name = props
            .get("m_Name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut component_path_ids = Vec::new();
        if let Some(v) = props.get("m_Component") {
            collect_path_ids(v, &mut component_path_ids);
        }
        Ok(GameObjectData {
            name,
            component_path_ids,
        })
    }

    pub fn as_font(&self) -> Result<FontData> {
        let value = self.parse_value()?;
        self.font_from_value(&value)
    }

    pub(crate) fn font_from_value(&self, value: &Value) -> Result<FontData> {
        ensure_object_root(value)?;
        Ok(FontData {
            name: value
                .get("m_Name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            font_data: value
                .get("m_FontData")
                .map(Value::try_to_bytes)
                .transpose()?
                .flatten()
                .unwrap_or_default(),
        })
    }

    pub fn as_audio_clip(&self) -> Result<AudioClip> {
        AudioClip::from_value(&self.parse_value()?)
    }

    pub fn as_asset_container(&self) -> Result<AssetContainer> {
        AssetContainer::from_asset_bundle_with_limits(&self.parse_value()?, &self.file.limits())
    }

    /// Decodes a Mesh and resolves streamed vertex data from its bundle.
    pub fn as_mesh(&self) -> Result<Mesh> {
        let value = self.parse_value()?;
        let streamed = match (mesh_stream_info(&value)?, self.bundle) {
            (Some((path, offset, size)), Some(bundle)) => {
                let offset =
                    usize::try_from(offset).map_err(|_| Error::Overflow("mesh stream offset"))?;
                let size =
                    usize::try_from(size).map_err(|_| Error::Overflow("mesh stream size"))?;
                Some(bundle.resolve_stream(&path, offset, size)?)
            }
            (Some(_), None) => {
                return Err(Error::stream(
                    "Mesh uses streamed vertex data but no bundle or ResourceStore was supplied",
                ));
            }
            (None, _) => None,
        };
        Mesh::from_value_with_limits(
            &value,
            self.unity_version()?,
            self.file.byte_order,
            streamed.as_deref(),
            self.file.limits(),
        )
    }

    /// Decodes a Mesh using the supplied resource store.
    pub fn as_mesh_with_resources(&self, resources: &ResourceStore) -> Result<Mesh> {
        let value = self.parse_value()?;
        self.mesh_from_value_with_resources(&value, resources)
    }

    pub(crate) fn mesh_from_value_with_resources(
        &self,
        value: &Value,
        resources: &ResourceStore,
    ) -> Result<Mesh> {
        let stream = mesh_stream_info(value)?
            .map(|(path, offset, size)| resources.resolve(path.as_bytes(), offset, size))
            .transpose()?;
        Mesh::from_value_with_limits(
            value,
            self.unity_version()?,
            self.file.byte_order,
            stream.as_ref().map(|slice| slice.data()),
            self.file.limits(),
        )
    }

    pub fn export_shader(&self) -> Result<String> {
        let value = self.parse_value()?;
        self.export_shader_from_value(&value)
    }

    pub(crate) fn export_shader_from_value(&self, value: &Value) -> Result<String> {
        export_shader(value, self.unity_version()?, &self.file.limits())
    }
}
fn mesh_stream_info(root: &Value) -> Result<Option<(String, u64, u64)>> {
    let Some(stream) = root.get("m_StreamData") else {
        return Ok(None);
    };
    let path = stream
        .get("path")
        .or_else(|| stream.get("m_Source"))
        .and_then(Value::as_unity_string)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let offset = stream
        .get("offset")
        .or_else(|| stream.get("m_Offset"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let size = stream
        .get("size")
        .or_else(|| stream.get("m_Size"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if path.is_empty() || size == 0 {
        Ok(None)
    } else {
        Ok(Some((path, offset, size)))
    }
}
