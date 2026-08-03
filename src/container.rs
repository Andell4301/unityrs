//! AssetBundle container and preload-table indexing.

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reference::PPtr;
use crate::serialized::SerializedFile;
use crate::value::{UnityString, Value};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetInfo {
    pub preload_index: i32,
    pub preload_size: i32,
    pub asset: PPtr,
}

impl AssetInfo {
    pub fn from_value(value: &Value) -> Result<Self> {
        let preload_index = value
            .get_i32("preloadIndex")
            .or_else(|| value.get_i32("m_PreloadIndex"))
            .ok_or_else(|| Error::parse("AssetInfo has no preloadIndex"))?;
        let preload_size = value
            .get_i32("preloadSize")
            .or_else(|| value.get_i32("m_PreloadSize"))
            .ok_or_else(|| Error::parse("AssetInfo has no preloadSize"))?;
        let asset = value
            .get("asset")
            .or_else(|| value.get("m_Asset"))
            .ok_or_else(|| Error::parse("AssetInfo has no asset PPtr"))
            .and_then(PPtr::from_value)?;
        Ok(Self {
            preload_index,
            preload_size,
            asset,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerEntry {
    pub path: UnityString,
    pub info: AssetInfo,
}

/// AssetBundle entries with duplicate paths and path-ID reverse lookup.
#[derive(Debug, Clone, Default)]
pub struct AssetContainer {
    entries: Vec<ContainerEntry>,
    preload_table: Vec<PPtr>,
    path_by_pointer: HashMap<PPtr, usize>,
}

impl AssetContainer {
    pub fn from_asset_bundle(value: &Value) -> Result<Self> {
        Self::from_asset_bundle_with_limits(value, &Limits::default())
    }

    pub fn from_asset_bundle_with_limits(value: &Value, limits: &Limits) -> Result<Self> {
        let preload_table = value
            .get("m_PreloadTable")
            .map(|table| parse_pointer_array(table, limits))
            .transpose()?
            .unwrap_or_default();
        let raw_container = value
            .get("m_Container")
            .ok_or_else(|| Error::parse("AssetBundle has no m_Container"))?;
        let pair_count = match raw_container {
            Value::Map(entries) => entries.len(),
            Value::Array(entries) => entries.len(),
            _ => return Err(Error::parse("m_Container is not a map")),
        };
        if pair_count > limits.max_collection_len {
            return Err(Error::limit(
                "AssetBundle container",
                pair_count,
                limits.max_collection_len,
            ));
        }
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(pair_count)
            .map_err(|_| Error::Allocation {
                kind: "AssetBundle container",
                requested: pair_count,
            })?;
        let mut path_by_pointer = HashMap::new();
        path_by_pointer
            .try_reserve(pair_count)
            .map_err(|_| Error::Allocation {
                kind: "AssetBundle pointer index",
                requested: pair_count,
            })?;
        match raw_container {
            Value::Map(pairs) => {
                for (key, value) in pairs {
                    push_container_entry(&mut entries, &mut path_by_pointer, key, value)?;
                }
            }
            Value::Array(values) => {
                for value in values {
                    let (key, value) = value
                        .as_pair()
                        .ok_or_else(|| Error::parse("m_Container array item is not a pair"))?;
                    push_container_entry(&mut entries, &mut path_by_pointer, key, value)?;
                }
            }
            _ => return Err(Error::parse("m_Container is not a map")),
        }
        let mut container = Self {
            entries,
            preload_table,
            path_by_pointer,
        };
        container.index_preloads();
        Ok(container)
    }

    /// Parses the first AssetBundle object (class ID 142).
    pub fn from_serialized_file(file: &SerializedFile) -> Result<Option<Self>> {
        let Some(object) = file.objects.iter().find(|object| object.class_id == 142) else {
            return Ok(None);
        };
        let value = file.read_object_info_value(object)?;
        Self::from_asset_bundle_with_limits(&value, &file.limits()).map(Some)
    }

    pub fn entries(&self) -> &[ContainerEntry] {
        &self.entries
    }

    pub(crate) fn into_entries(self) -> Vec<ContainerEntry> {
        self.entries
    }

    pub fn preload_table(&self) -> &[PPtr] {
        &self.preload_table
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the last entry registered under this exact path, so a later
    /// duplicate shadows an earlier one.
    pub fn get(&self, path: &[u8]) -> Option<PPtr> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.path.as_bytes() == path)
            .map(|entry| entry.info.asset)
    }

    pub fn path_for(&self, pointer: PPtr) -> Option<&UnityString> {
        self.path_by_pointer
            .get(&pointer)
            .and_then(|index| self.entries.get(*index))
            .map(|entry| &entry.path)
    }

    pub fn path_for_local_id(&self, path_id: i64) -> Option<&UnityString> {
        self.path_for(PPtr::new(0, path_id))
    }

    fn index_preloads(&mut self) {
        for (entry_index, entry) in self.entries.iter().enumerate() {
            let Ok(start) = usize::try_from(entry.info.preload_index) else {
                continue;
            };
            let Ok(size) = usize::try_from(entry.info.preload_size) else {
                continue;
            };
            let Some(end) = start.checked_add(size) else {
                continue;
            };
            let Some(pointers) = self.preload_table.get(start..end) else {
                continue;
            };
            for pointer in pointers
                .iter()
                .copied()
                .filter(|pointer| !pointer.is_null())
            {
                self.path_by_pointer.entry(pointer).or_insert(entry_index);
            }
        }
    }
}

fn parse_pointer_array(value: &Value, limits: &Limits) -> Result<Vec<PPtr>> {
    let values = value
        .as_array()
        .ok_or_else(|| Error::parse("m_PreloadTable is not an array"))?;
    if values.len() > limits.max_array_len {
        return Err(Error::limit(
            "AssetBundle preload table",
            values.len(),
            limits.max_array_len,
        ));
    }
    let mut pointers = Vec::new();
    pointers
        .try_reserve_exact(values.len())
        .map_err(|_| Error::Allocation {
            kind: "AssetBundle preload table",
            requested: values.len(),
        })?;
    for value in values {
        pointers.push(PPtr::from_value(value)?);
    }
    Ok(pointers)
}

fn push_container_entry(
    entries: &mut Vec<ContainerEntry>,
    path_by_pointer: &mut HashMap<PPtr, usize>,
    key: &Value,
    value: &Value,
) -> Result<()> {
    let path = key
        .as_unity_string()
        .cloned()
        .ok_or_else(|| Error::parse("AssetBundle container key is not a string"))?;
    let info = AssetInfo::from_value(value)?;
    let index = entries.len();
    path_by_pointer.insert(info.asset, index);
    entries.push(ContainerEntry { path, info });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Field;

    fn pointer(file_id: i32, path_id: i64) -> Value {
        PPtr::new(file_id, path_id).to_value()
    }

    fn info(preload_index: i64, preload_size: i64, asset: Value) -> Value {
        Value::Struct(vec![
            Field::new("preloadIndex", Value::Int(preload_index)),
            Field::new("preloadSize", Value::Int(preload_size)),
            Field::new("asset", asset),
        ])
    }

    #[test]
    fn preserves_duplicate_paths_and_indexes_preloads() {
        let root = Value::Struct(vec![
            Field::new(
                "m_PreloadTable",
                Value::Array(vec![pointer(0, 2), pointer(1, 3)]),
            ),
            Field::new(
                "m_Container",
                Value::Map(vec![
                    (Value::String("a/path".into()), info(0, 2, pointer(0, 1))),
                    (Value::String("a/path".into()), info(-1, 4, pointer(0, 9))),
                ]),
            ),
        ]);
        let container = AssetContainer::from_asset_bundle(&root).unwrap();
        assert_eq!(container.len(), 2);
        assert_eq!(container.get(b"a/path"), Some(PPtr::new(0, 9)));
        assert_eq!(container.path_for(PPtr::new(0, 2)).unwrap(), "a/path");
        assert_eq!(container.path_for(PPtr::new(1, 3)).unwrap(), "a/path");
    }

    #[test]
    fn pointer_index_keeps_last_main_entry_and_first_preload_entry() {
        let root = Value::Struct(vec![
            Field::new(
                "m_PreloadTable",
                Value::Array(vec![pointer(0, 5), pointer(0, 5)]),
            ),
            Field::new(
                "m_Container",
                Value::Map(vec![
                    (Value::String("first".into()), info(0, 1, pointer(0, 1))),
                    (Value::String("last".into()), info(1, 1, pointer(0, 1))),
                ]),
            ),
        ]);
        let container = AssetContainer::from_asset_bundle(&root).unwrap();
        assert_eq!(container.path_for(PPtr::new(0, 1)).unwrap(), "last");
        assert_eq!(container.path_for(PPtr::new(0, 5)).unwrap(), "first");
    }
}
