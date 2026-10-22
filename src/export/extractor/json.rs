//! Borrowed TypeTree JSON serialization and typeless-data detection.

use serde::ser::{SerializeMap, SerializeSeq};

use super::{Error, IndexMap, Result};

/// Serializes a dynamic value as JSON indented with four spaces.
pub(super) fn encode_pretty_json(value: &crate::value::Value) -> Result<Vec<u8>> {
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut output = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut output, formatter);
    serde::Serialize::serialize(&BorrowedUnityJson(value), &mut serializer)
        .map_err(|error| Error::parse(format!("failed to encode TypeTree JSON: {error}")))?;
    Ok(output)
}

/// JSON view over a dynamic value that avoids materializing a second complete
/// value tree before serialization.
pub(super) struct BorrowedUnityJson<'a>(&'a crate::value::Value);

impl serde::Serialize for BorrowedUnityJson<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use crate::value::Value;

        match self.0 {
            Value::Null => serializer.serialize_unit(),
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::Int(value) => serializer.serialize_i64(*value),
            Value::UInt(value) => serializer.serialize_u64(*value),
            Value::Float32(value) if value.is_finite() => {
                serializer.serialize_f64(f64::from(*value))
            }
            Value::Float(value) if value.is_finite() => serializer.serialize_f64(*value),
            Value::Float32(_) | Value::Float(_) => serializer.serialize_unit(),
            Value::String(value) => serializer.serialize_str(&value.to_string_lossy()),
            Value::Bytes(values) => {
                let mut sequence = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    sequence.serialize_element(value)?;
                }
                sequence.end()
            }
            Value::Array(values) => {
                let mut sequence = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    sequence.serialize_element(&BorrowedUnityJson(value))?;
                }
                sequence.end()
            }
            Value::Pair(pair) => BorrowedUnityPair(&pair.0, &pair.1).serialize(serializer),
            Value::Map(entries) => {
                let mut sequence = serializer.serialize_seq(Some(entries.len()))?;
                for (key, value) in entries {
                    sequence.serialize_element(&BorrowedUnityPair(key, value))?;
                }
                sequence.end()
            }
            Value::Struct(fields) => {
                // serde_json's preserve_order map keeps the first position of
                // a duplicate key while replacing its value. Match that using
                // only a shallow key table rather than cloning every child.
                let mut unique = IndexMap::with_capacity(fields.len());
                for field in fields {
                    unique.insert(field.name.to_string_lossy(), &field.value);
                }
                let mut map = serializer.serialize_map(Some(unique.len()))?;
                for (name, value) in unique {
                    map.serialize_entry(name.as_ref(), &BorrowedUnityJson(value))?;
                }
                map.end()
            }
            Value::Object(values) => {
                let mut map = serializer.serialize_map(Some(values.len()))?;
                for (name, value) in values {
                    map.serialize_entry(name, &BorrowedUnityJson(value))?;
                }
                map.end()
            }
        }
    }
}

pub(super) struct BorrowedUnityPair<'a>(&'a crate::value::Value, &'a crate::value::Value);

impl serde::Serialize for BorrowedUnityPair<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut sequence = serializer.serialize_seq(Some(2))?;
        sequence.serialize_element(&BorrowedUnityJson(self.0))?;
        sequence.serialize_element(&BorrowedUnityJson(self.1))?;
        sequence.end()
    }
}

pub(super) fn type_tree_contains_typeless_data(tree: &crate::typetree::TypeTree) -> bool {
    tree.nodes.iter().any(node_contains_typeless_data)
}

pub(super) fn node_contains_typeless_data(node: &crate::typetree::Node) -> bool {
    node.type_is("TypelessData") || node.children.iter().any(node_contains_typeless_data)
}
