//! Byte-preserving values decoded from TypeTrees.

use indexmap::IndexMap;
use serde_json as json;
use std::borrow::Cow;
use std::fmt;

use crate::error::{Error, Result};

/// A Unity string that keeps its original bytes.
///
/// Rust strings cannot represent Python's `surrogateescape` code points, so
/// this type stores bytes instead.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnityString(Vec<u8>);

impl UnityString {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn from_bytes(bytes: impl AsRef<[u8]>) -> Self {
        Self(bytes.as_ref().to_vec())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    pub fn to_string_lossy(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.0)
    }

    /// Converts to lossy UTF-8, reusing the allocation when possible.
    pub fn into_string_lossy(self) -> String {
        match String::from_utf8(self.0) {
            Ok(value) => value,
            Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
        }
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for UnityString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.as_str() {
            Some(value) => value.fmt(formatter),
            None => formatter.debug_tuple("UnityString").field(&self.0).finish(),
        }
    }
}

impl fmt::Display for UnityString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_string_lossy())
    }
}

impl AsRef<[u8]> for UnityString {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl From<Vec<u8>> for UnityString {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

impl From<String> for UnityString {
    fn from(value: String) -> Self {
        Self(value.into_bytes())
    }
}

impl From<&str> for UnityString {
    fn from(value: &str) -> Self {
        Self(value.as_bytes().to_vec())
    }
}

impl PartialEq<str> for UnityString {
    fn eq(&self, other: &str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<&str> for UnityString {
    fn eq(&self, other: &&str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<UnityString> for str {
    fn eq(&self, other: &UnityString) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

/// A named object member. TypeTrees may repeat field names, so objects store a
/// list rather than a map.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: UnityString,
    pub value: Value,
}

impl Field {
    pub fn new(name: impl Into<UnityString>, value: Value) -> Self {
        Self {
            name: name.into(),
            value,
        }
    }
}

/// A parsed Unity value from a TypeTree.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    /// A signed TypeTree scalar; the tree carries its encoded width.
    Int(i64),
    /// An unsigned TypeTree scalar, including values above `i64::MAX`.
    UInt(u64),
    /// A binary32 value kept separate to preserve NaN payloads.
    Float32(f32),
    /// A binary64 value. The old variant name remains for API compatibility.
    Float(f64),
    String(UnityString),
    /// Raw byte payloads and `UInt8`/`char` vectors.
    Bytes(Vec<u8>),
    Array(Vec<Value>),
    Pair(Box<(Value, Value)>),
    /// Ordered key/value pairs. Duplicate and non-string keys are retained.
    Map(Vec<(Value, Value)>),
    /// Ordered named members. Duplicate names are retained.
    Struct(Vec<Field>),
    /// Map form retained for API compatibility.
    Object(IndexMap<String, Value>),
}

impl Value {
    pub fn as_bool(&self) -> Option<bool> {
        if let Self::Bool(value) = self {
            Some(*value)
        } else {
            None
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            Self::UInt(value) => i64::try_from(*value).ok(),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        self.as_i64().and_then(|value| i32::try_from(value).ok())
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::UInt(value) => Some(*value),
            Self::Int(value) => u64::try_from(*value).ok(),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        self.as_u64().and_then(|value| u32::try_from(value).ok())
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float32(value) => Some(f64::from(*value)),
            Self::Float(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Float32(value) => Some(*value),
            Self::Float(value) => Some(*value as f32),
            _ => None,
        }
    }

    pub fn as_unity_string(&self) -> Option<&UnityString> {
        if let Self::String(value) = self {
            Some(value)
        } else {
            None
        }
    }

    /// Borrows the string if its bytes are valid UTF-8.
    pub fn as_str(&self) -> Option<&str> {
        self.as_unity_string()?.as_str()
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        if let Self::Bytes(value) = self {
            Some(value)
        } else {
            None
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Value>> {
        if let Self::Array(value) = self {
            Some(value)
        } else {
            None
        }
    }

    pub fn as_pair(&self) -> Option<(&Value, &Value)> {
        if let Self::Pair(value) = self {
            Some((&value.0, &value.1))
        } else {
            None
        }
    }

    pub fn as_map(&self) -> Option<&[(Value, Value)]> {
        if let Self::Map(value) = self {
            Some(value)
        } else {
            None
        }
    }

    pub fn as_fields(&self) -> Option<&[Field]> {
        if let Self::Struct(value) = self {
            Some(value)
        } else {
            None
        }
    }

    pub fn as_object(&self) -> Option<&IndexMap<String, Value>> {
        if let Self::Object(value) = self {
            Some(value)
        } else {
            None
        }
    }

    /// Returns the last field with this name.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Self::Struct(fields) => fields
                .iter()
                .rev()
                .find(|field| field.name == key)
                .map(|field| &field.value),
            Self::Object(map) => map.get(key),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        match self {
            Self::Struct(fields) => fields
                .iter_mut()
                .rev()
                .find(|field| field.name == key)
                .map(|field| &mut field.value),
            Self::Object(map) => map.get_mut(key),
            _ => None,
        }
    }

    /// Replaces the last matching member, or appends it. Returns `false` for
    /// non-object values.
    pub fn set(&mut self, key: impl Into<UnityString>, value: Value) -> bool {
        let key = key.into();
        match self {
            Self::Struct(fields) => {
                if let Some(field) = fields.iter_mut().rev().find(|field| field.name == key) {
                    field.value = value;
                } else {
                    fields.push(Field::new(key, value));
                }
                true
            }
            Self::Object(map) => {
                let Some(key) = key.as_str() else {
                    return false;
                };
                map.insert(key.to_owned(), value);
                true
            }
            _ => false,
        }
    }

    pub fn get_all<'a>(&'a self, key: &str) -> Vec<&'a Value> {
        match self {
            Self::Struct(fields) => fields
                .iter()
                .filter(|field| field.name == key)
                .map(|field| &field.value)
                .collect(),
            Self::Object(map) => map.get(key).into_iter().collect(),
            _ => Vec::new(),
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key)?.as_i64()
    }

    pub fn get_i32(&self, key: &str) -> Option<i32> {
        self.get(key)?.as_i32()
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get(key)?.as_u64()
    }

    pub fn get_u32(&self, key: &str) -> Option<u32> {
        self.get(key)?.as_u32()
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key)?.as_bool()
    }

    pub fn get_f32(&self, key: &str) -> Option<f32> {
        self.get(key)?.as_f32()
    }

    pub fn get_array(&self, key: &str) -> Option<&Vec<Value>> {
        self.get(key)?.as_array()
    }

    pub fn get_object(&self, key: &str) -> Option<&IndexMap<String, Value>> {
        self.get(key)?.as_object()
    }

    /// Extracts bytes from a byte payload or byte-sized integer array.
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        self.try_to_bytes().ok().flatten()
    }

    /// Bounded form of [`Value::to_bytes`] for untrusted input.
    pub fn try_to_bytes(&self) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Bytes(bytes) => {
                let mut output = Vec::new();
                output
                    .try_reserve_exact(bytes.len())
                    .map_err(|_| Error::Allocation {
                        kind: "dynamic byte value",
                        requested: bytes.len(),
                    })?;
                output.extend_from_slice(bytes);
                Ok(Some(output))
            }
            Self::Array(items) => {
                let mut output = Vec::new();
                output
                    .try_reserve_exact(items.len())
                    .map_err(|_| Error::Allocation {
                        kind: "dynamic byte array",
                        requested: items.len(),
                    })?;
                for value in items {
                    let Some(byte) = value.as_u64().and_then(|number| u8::try_from(number).ok())
                    else {
                        return Ok(None);
                    };
                    output.push(byte);
                }
                Ok(Some(output))
            }
            _ => Ok(None),
        }
    }

    /// Converts a struct to a map. Repeated names keep the last value.
    pub fn to_object_map(&self) -> Option<IndexMap<String, Value>> {
        match self {
            Self::Object(map) => Some(map.clone()),
            Self::Struct(fields) => {
                let mut map = IndexMap::with_capacity(fields.len());
                for field in fields {
                    map.insert(
                        field.name.to_string_lossy().into_owned(),
                        field.value.clone(),
                    );
                }
                Some(map)
            }
            _ => None,
        }
    }

    /// Moves a struct into a map. Repeated names keep the last value.
    pub fn into_object_map(self) -> Option<IndexMap<String, Value>> {
        match self {
            Self::Object(map) => Some(map),
            Self::Struct(fields) => {
                let mut map = IndexMap::with_capacity(fields.len());
                for field in fields {
                    map.insert(field.name.into_string_lossy(), field.value);
                }
                Some(map)
            }
            _ => None,
        }
    }

    /// Bounded form of [`Value::into_object_map`] for untrusted input.
    pub fn try_into_object_map(self) -> Result<Option<IndexMap<String, Value>>> {
        match self {
            Self::Object(map) => Ok(Some(map)),
            Self::Struct(fields) => {
                let mut map = IndexMap::new();
                map.try_reserve(fields.len())
                    .map_err(|_| Error::Allocation {
                        kind: "dynamic object map",
                        requested: fields.len(),
                    })?;
                for field in fields {
                    map.insert(field.name.into_string_lossy(), field.value);
                }
                Ok(Some(map))
            }
            _ => Ok(None),
        }
    }

    /// Converts to JSON. Maps remain arrays of pairs to preserve non-string and
    /// duplicate keys.
    pub fn to_json(&self) -> json::Value {
        match self {
            Self::Null => json::Value::Null,
            Self::Bool(value) => json::Value::Bool(*value),
            Self::Int(value) => json::json!(value),
            Self::UInt(value) => json::json!(value),
            Self::Float32(value) => json::Number::from_f64(f64::from(*value))
                .map(json::Value::Number)
                .unwrap_or(json::Value::Null),
            Self::Float(value) => json::Number::from_f64(*value)
                .map(json::Value::Number)
                .unwrap_or(json::Value::Null),
            Self::String(value) => json::Value::String(value.to_string_lossy().into_owned()),
            Self::Bytes(bytes) => {
                json::Value::Array(bytes.iter().map(|value| json::json!(value)).collect())
            }
            Self::Array(values) => json::Value::Array(values.iter().map(Self::to_json).collect()),
            Self::Pair(pair) => json::Value::Array(vec![pair.0.to_json(), pair.1.to_json()]),
            Self::Map(entries) => json::Value::Array(
                entries
                    .iter()
                    .map(|(key, value)| json::Value::Array(vec![key.to_json(), value.to_json()]))
                    .collect(),
            ),
            Self::Struct(fields) => {
                let mut output = json::Map::new();
                for field in fields {
                    output.insert(
                        field.name.to_string_lossy().into_owned(),
                        field.value.to_json(),
                    );
                }
                json::Value::Object(output)
            }
            Self::Object(map) => {
                let mut output = json::Map::new();
                for (key, value) in map {
                    output.insert(key.clone(), value.to_json());
                }
                json::Value::Object(output)
            }
        }
    }
}

impl From<IndexMap<String, Value>> for Value {
    fn from(value: IndexMap<String, Value>) -> Self {
        Self::Object(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unity_string_retains_non_utf8_bytes() {
        let value = UnityString::new(vec![b'a', 0x80, b'z']);
        assert_eq!(value.as_bytes(), &[b'a', 0x80, b'z']);
        assert_eq!(value.as_str(), None);
        assert_eq!(value.clone().into_bytes(), vec![b'a', 0x80, b'z']);
    }

    #[test]
    fn struct_retains_duplicates_and_lookup_uses_last() {
        let value = Value::Struct(vec![
            Field::new("x", Value::Int(1)),
            Field::new("x", Value::Int(2)),
        ]);
        assert_eq!(value.get_i64("x"), Some(2));
        assert_eq!(value.get_all("x").len(), 2);
    }

    #[test]
    fn unsigned_values_do_not_wrap() {
        let value = Value::UInt(u64::MAX);
        assert_eq!(value.as_u64(), Some(u64::MAX));
        assert_eq!(value.as_i64(), None);
    }

    #[test]
    fn owned_object_conversion_keeps_the_last_duplicate() {
        let value = Value::Struct(vec![
            Field::new("same", Value::Bytes(vec![1, 2, 3])),
            Field::new("same", Value::Bytes(vec![4, 5, 6])),
        ]);
        let map = value.into_object_map().unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map.get("same"), Some(&Value::Bytes(vec![4, 5, 6])));
    }
}
