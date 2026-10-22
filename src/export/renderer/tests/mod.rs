use super::*;

use crate::reader::ByteOrder;

use crate::value::Field;

use crate::value::UnityString;

use crate::version::UnityVersionType;

use std::collections::HashMap;

mod material;
mod paths;
mod render;

#[derive(Default)]
struct MockProvider {
    objects: HashMap<(u8, PPtr), (i32, Value)>,
}

impl MockProvider {
    fn insert(&mut self, source: u8, pointer: PPtr, class: ClassIDType, value: Value) {
        self.objects
            .insert((source, pointer), (class.value(), value));
    }
}

impl AssetProvider for MockProvider {
    type File = u8;

    fn resolve(
        &self,
        source: Self::File,
        pointer: PPtr,
        role: &'static str,
    ) -> Result<ResolvedAsset<Self::File>> {
        let (class_id, value) = self.objects.get(&(source, pointer)).ok_or_else(|| {
            Error::stream(format!(
                "missing {role} reference ({}, {})",
                pointer.file_id, pointer.path_id
            ))
        })?;
        Ok(ResolvedAsset {
            file: source,
            class_id: *class_id,
            value: value.clone(),
        })
    }

    fn decode_mesh(&self, asset: &ResolvedAsset<Self::File>) -> Result<Mesh> {
        require_class(asset.class_id, ClassIDType::MESH, "mesh")?;
        Mesh::from_value(
            &asset.value,
            &UnityVersion::new(2, 5, 0, UnityVersionType::Final, 0),
            ByteOrder::Little,
            None,
        )
    }

    fn texture_png(&self, asset: &ResolvedAsset<Self::File>) -> Result<Vec<u8>> {
        require_class(asset.class_id, ClassIDType::TEXTURE2_D, "texture")?;
        asset
            .value
            .get("__png")
            .and_then(Value::to_bytes)
            .ok_or_else(|| Error::parse("mock texture has no PNG"))
    }
}

fn structure(fields: Vec<(&str, Value)>) -> Value {
    Value::Struct(
        fields
            .into_iter()
            .map(|(name, value)| Field::new(name, value))
            .collect(),
    )
}

fn pointer(path_id: i64) -> Value {
    PPtr::new(0, path_id).to_value()
}

fn vec3(x: f32, y: f32, z: f32) -> Value {
    structure(vec![
        ("x", Value::Float32(x)),
        ("y", Value::Float32(y)),
        ("z", Value::Float32(z)),
    ])
}

fn triangle_mesh(name: &str) -> Value {
    structure(vec![
        ("m_Name", Value::String(name.into())),
        (
            "m_SubMeshes",
            Value::Array(vec![structure(vec![
                ("firstByte", Value::UInt(0)),
                ("indexCount", Value::UInt(3)),
                ("topology", Value::Int(0)),
            ])]),
        ),
        ("m_Use16BitIndices", Value::Bool(true)),
        ("m_IndexBuffer", Value::Bytes(vec![0, 0, 1, 0, 2, 0])),
        (
            "m_Vertices",
            Value::Array(vec![
                vec3(0.0, 0.0, 0.0),
                vec3(1.0, 0.0, 0.0),
                vec3(0.0, 1.0, 0.0),
            ]),
        ),
    ])
}

fn two_submesh_mesh(name: &str) -> Value {
    let mut mesh = triangle_mesh(name);
    let submesh = |first_byte| {
        structure(vec![
            ("firstByte", Value::UInt(first_byte)),
            ("indexCount", Value::UInt(3)),
            ("topology", Value::Int(0)),
        ])
    };
    assert!(mesh.set("m_SubMeshes", Value::Array(vec![submesh(0), submesh(6)])));
    assert!(mesh.set(
        "m_IndexBuffer",
        Value::Bytes(vec![0, 0, 1, 0, 2, 0, 0, 0, 2, 0, 1, 0])
    ));
    mesh
}

fn empty_material(name: &str) -> Value {
    structure(vec![
        ("m_Name", Value::String(name.into())),
        (
            "m_SavedProperties",
            structure(vec![
                ("m_Colors", Value::Map(Vec::new())),
                ("m_Floats", Value::Map(Vec::new())),
                ("m_TexEnvs", Value::Map(Vec::new())),
            ]),
        ),
    ])
}

fn color(r: f32, g: f32, b: f32, a: f32) -> Value {
    structure(vec![
        ("R", Value::Float32(r)),
        ("G", Value::Float32(g)),
        ("B", Value::Float32(b)),
        ("A", Value::Float32(a)),
    ])
}
