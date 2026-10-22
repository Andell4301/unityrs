use super::*;
use crate::value::{Field, UnityString};

fn object(fields: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Struct(
        fields
            .into_iter()
            .map(|(name, value)| Field::new(name, value))
            .collect(),
    )
}

fn uint(value: u64) -> Value {
    Value::UInt(value)
}

fn float(value: f32) -> Value {
    Value::Float32(value)
}

fn matrix4x4(rows: [[f32; 4]; 4]) -> Value {
    const FIELDS: [&str; 16] = [
        "e00", "e01", "e02", "e03", "e10", "e11", "e12", "e13", "e20", "e21", "e22", "e23", "e30",
        "e31", "e32", "e33",
    ];
    object(
        FIELDS
            .into_iter()
            .zip(rows.into_iter().flatten())
            .map(|(field, value)| (field, float(value))),
    )
}

fn version(text: &str) -> UnityVersion {
    UnityVersion::parse(text).unwrap()
}

fn submesh(topology: MeshTopology, index_count: u64) -> Value {
    object([
        ("firstByte", uint(0)),
        ("indexCount", uint(index_count)),
        ("topology", Value::Int(i64::from(topology.value()))),
        ("baseVertex", uint(0)),
        ("firstVertex", uint(0)),
        ("vertexCount", uint(3)),
    ])
}

fn empty_mesh_fields(name: &str, index_buffer: Vec<u8>, submeshes: Vec<Value>) -> Vec<Field> {
    vec![
        Field::new("m_Name", Value::String(UnityString::from(name))),
        Field::new("m_SubMeshes", Value::Array(submeshes)),
        Field::new("m_IndexBuffer", Value::Bytes(index_buffer)),
        Field::new("m_MeshCompression", uint(0)),
        Field::new("m_IndexFormat", uint(0)),
    ]
}

fn packed_value(values: &[u64], bit_size: u8, range: Option<f32>, start: Option<f32>) -> Value {
    let bit_count = values.len() * usize::from(bit_size);
    let mut data = vec![0_u8; bit_count.div_ceil(8)];
    for (item, value) in values.iter().copied().enumerate() {
        for bit in 0..usize::from(bit_size) {
            if value & (1_u64 << bit) != 0 {
                let absolute_bit = item * usize::from(bit_size) + bit;
                data[absolute_bit / 8] |= 1_u8 << (absolute_bit % 8);
            }
        }
    }
    let mut fields = vec![
        ("m_NumItems", uint(values.len() as u64)),
        ("m_BitSize", uint(u64::from(bit_size))),
        ("m_Data", Value::Bytes(data)),
    ];
    if let Some(range) = range {
        fields.push(("m_Range", float(range)));
    }
    if let Some(start) = start {
        fields.push(("m_Start", float(start)));
    }
    object(fields)
}

fn mesh_without_indices(submeshes: Vec<Value>) -> Mesh {
    let mut fields = empty_mesh_fields("Placeholder", Vec::new(), submeshes);
    fields.push(Field::new(
        "m_Vertices",
        Value::Array(vec![Value::Array(vec![float(1.0), float(2.0), float(3.0)])]),
    ));
    Mesh::from_value(
        &Value::Struct(fields),
        &version("2020.3.0f1"),
        ByteOrder::Little,
        None,
    )
    .unwrap()
}

mod vertex;

mod compressed;

mod topology;

mod obj;
