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
        let (name, script) = take_named_payload(self.parse_value()?, "m_Script")?;
        Ok(TextAssetData { name, script })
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
        let (name, font_data) = take_named_payload(self.parse_value()?, "m_FontData")?;
        Ok(FontData { name, font_data })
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
                Some(bundle.resolve_stream_slice(&path, offset, size)?)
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
            streamed,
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

// Typed accessors own the parsed object. The exporter still borrows it for filtering.
fn take_named_payload(mut value: Value, field: &str) -> Result<(String, Vec<u8>)> {
    ensure_object_root(&value)?;
    let name = match value.get_mut("m_Name") {
        Some(Value::String(name)) => {
            String::from_utf8(std::mem::take(name).into_bytes()).unwrap_or_default()
        }
        _ => String::new(),
    };
    let bytes = match value.get_mut(field) {
        Some(Value::Bytes(bytes)) => std::mem::take(bytes),
        Some(Value::String(script)) if field == "m_Script" => std::mem::take(script).into_bytes(),
        Some(other) => other.try_to_bytes()?.unwrap_or_default(),
        None => Vec::new(),
    };
    Ok((name, bytes))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Field;

    #[test]
    fn owned_text_assets_and_fonts_reuse_name_and_payload_buffers() {
        for (field, as_string) in [
            ("m_Script", false),
            ("m_Script", true),
            ("m_FontData", false),
        ] {
            let name = UnityString::from("asset");
            let name_ptr = name.as_bytes().as_ptr();
            let bytes = vec![0xff, 0, 42];
            let payload_ptr = bytes.as_ptr();
            let payload = if as_string {
                Value::String(bytes.into())
            } else {
                Value::Bytes(bytes)
            };
            let value = Value::Struct(vec![
                Field::new("m_Name", Value::String(name)),
                Field::new(field, Value::Bytes(vec![0])),
                Field::new(field, payload),
            ]);
            let (name, bytes) = take_named_payload(value, field).unwrap();
            assert_eq!(name, "asset");
            assert_eq!(name.as_ptr(), name_ptr);
            assert_eq!(bytes, [0xff, 0, 42]);
            assert_eq!(bytes.as_ptr(), payload_ptr);
        }
    }

    #[test]
    fn owned_payloads_preserve_byte_array_and_missing_field_behavior() {
        let mut value = Value::Object(IndexMap::new());
        value.set("m_Name", Value::String(vec![0xff].into()));
        value.set("m_FontData", Value::String("not bytes".into()));
        value.set(
            "m_Script",
            Value::Array(vec![Value::Int(0), Value::UInt(255)]),
        );
        assert_eq!(
            take_named_payload(value.clone(), "m_Script").unwrap(),
            (String::new(), vec![0, 255])
        );
        assert!(
            take_named_payload(value.clone(), "m_FontData")
                .unwrap()
                .1
                .is_empty()
        );
        value.set("m_Script", Value::Array(vec![Value::Int(256)]));
        assert!(take_named_payload(value, "m_Script").unwrap().1.is_empty());
        assert!(
            take_named_payload(Value::Struct(Vec::new()), "m_FontData")
                .unwrap()
                .1
                .is_empty()
        );
        assert!(take_named_payload(Value::Null, "m_Script").is_err());
    }
}
