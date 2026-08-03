//! Dynamic Unity objects decoded from TypeTrees.

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reference::PPtr;
use crate::serialized::{ObjectInfo, SerializedFile};
use crate::typetree::{self, CodecOptions};
use crate::value::{UnityString, Value};

/// An owned object decoded from a TypeTree.
#[derive(Debug, Clone, PartialEq)]
pub struct DynamicObject {
    pub path_id: i64,
    pub class_id: i32,
    pub type_name: UnityString,
    pub value: Value,
}

impl DynamicObject {
    pub fn read(file: &SerializedFile, path_id: i64) -> Result<Self> {
        let info = file
            .object(path_id)
            .ok_or_else(|| Error::parse(format!("object path ID {path_id} does not exist")))?;
        Self::read_info(file, info)
    }

    /// Decodes an object from pre-resolved metadata.
    pub fn read_info(file: &SerializedFile, info: &ObjectInfo) -> Result<Self> {
        let tree = file.type_tree(info).ok_or_else(|| {
            Error::parse(format!(
                "object path ID {}, class {} has no TypeTree",
                info.path_id, info.class_id
            ))
        })?;
        let type_name = tree
            .root()
            .map(|node| UnityString::from_bytes(node.type_bytes()))
            .unwrap_or_default();
        Ok(Self {
            path_id: info.path_id,
            class_id: info.class_id,
            type_name,
            value: file.read_object_info_value(info)?,
        })
    }

    pub fn name(&self) -> Option<&UnityString> {
        self.value.get("m_Name").and_then(Value::as_unity_string)
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.value.get(name)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        self.value.get_mut(name)
    }

    /// Updates the last matching field without reordering duplicates.
    pub fn set(&mut self, name: impl Into<UnityString>, value: Value) -> Result<()> {
        let name = name.into();
        if self.value.set(name, value) {
            Ok(())
        } else {
            Err(Error::parse("dynamic object root is not a struct"))
        }
    }

    pub fn pointers(&self, limits: &Limits) -> Result<Vec<PPtr>> {
        collect_pptrs(&self.value, limits)
    }

    /// Reads only canonical object references from an object's TypeTree data.
    /// Falls back to the owned dynamic decoder when traversal-limit behavior
    /// requires it.
    pub(crate) fn read_info_pointers(
        file: &SerializedFile,
        info: &ObjectInfo,
    ) -> Result<Vec<PPtr>> {
        let tree = file.type_tree(info).ok_or_else(|| {
            Error::parse(format!(
                "object path ID {}, class {} has no TypeTree",
                info.path_id, info.class_id
            ))
        })?;
        let limits = file.limits();
        match typetree::scan_pptrs_with_options(
            info.raw_data()?,
            file.byte_order,
            tree,
            CodecOptions {
                limits,
                require_exact_consumption: true,
                referenced_types: Some(file),
            },
        )? {
            Some(pointers) => Ok(pointers),
            None => Self::read_info(file, info)?.pointers(&limits),
        }
    }

    pub fn write_back(&self, file: &mut SerializedFile) -> Result<()> {
        let info = file.object(self.path_id).ok_or_else(|| {
            Error::parse(format!("object path ID {} does not exist", self.path_id))
        })?;
        if info.class_id != self.class_id {
            return Err(Error::parse(format!(
                "object path ID {} changed class from {} to {}",
                self.path_id, self.class_id, info.class_id
            )));
        }
        file.write_object_value(self.path_id, &self.value)
    }
}

/// Finds canonical PPtr structs without resolving them.
pub fn collect_pptrs(value: &Value, limits: &Limits) -> Result<Vec<PPtr>> {
    let mut output = Vec::new();
    let mut stack = Vec::new();
    stack.try_reserve_exact(1).map_err(|_| Error::Allocation {
        kind: "dynamic traversal stack",
        requested: 1,
    })?;
    stack.push((value, 0usize));
    let mut visited = 0usize;
    while let Some((current, depth)) = stack.pop() {
        if depth > limits.max_type_tree_depth {
            return Err(Error::limit(
                "dynamic value depth",
                depth,
                limits.max_type_tree_depth,
            ));
        }
        visited = visited
            .checked_add(1)
            .ok_or(Error::Overflow("dynamic value count"))?;
        if visited > limits.max_array_len {
            return Err(Error::limit(
                "dynamic value count",
                visited,
                limits.max_array_len,
            ));
        }
        if let Some(pointer) = PPtr::probe(current) {
            output.try_reserve(1).map_err(|_| Error::Allocation {
                kind: "dynamic pointer result",
                requested: output.len().saturating_add(1),
            })?;
            output.push(pointer);
            continue;
        }
        let next_depth = depth
            .checked_add(1)
            .ok_or(Error::Overflow("dynamic value depth"))?;
        match current {
            Value::Array(values) => {
                reserve_traversal_stack(&mut stack, values.len(), limits)?;
                for value in values.iter().rev() {
                    stack.push((value, next_depth));
                }
            }
            Value::Pair(pair) => {
                reserve_traversal_stack(&mut stack, 2, limits)?;
                stack.push((&pair.1, next_depth));
                stack.push((&pair.0, next_depth));
            }
            Value::Map(entries) => {
                let additional = entries
                    .len()
                    .checked_mul(2)
                    .ok_or(Error::Overflow("dynamic traversal stack"))?;
                reserve_traversal_stack(&mut stack, additional, limits)?;
                for (key, value) in entries.iter().rev() {
                    stack.push((value, next_depth));
                    stack.push((key, next_depth));
                }
            }
            Value::Struct(fields) => {
                reserve_traversal_stack(&mut stack, fields.len(), limits)?;
                for field in fields.iter().rev() {
                    stack.push((&field.value, next_depth));
                }
            }
            Value::Object(fields) => {
                reserve_traversal_stack(&mut stack, fields.len(), limits)?;
                for value in fields.values().rev() {
                    stack.push((value, next_depth));
                }
            }
            _ => {}
        }
    }
    Ok(output)
}

fn reserve_traversal_stack(
    stack: &mut Vec<(&Value, usize)>,
    additional: usize,
    limits: &Limits,
) -> Result<()> {
    let requested = stack
        .len()
        .checked_add(additional)
        .ok_or(Error::Overflow("dynamic traversal stack"))?;
    if requested > limits.max_array_len {
        return Err(Error::limit(
            "dynamic traversal stack",
            requested,
            limits.max_array_len,
        ));
    }
    stack
        .try_reserve(additional)
        .map_err(|_| Error::Allocation {
            kind: "dynamic traversal stack",
            requested,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Field;

    #[test]
    fn pointer_walk_preserves_order_and_nulls() {
        let value = Value::Array(vec![
            PPtr::new(0, 1).to_value(),
            Value::Struct(vec![Field::new("nested", PPtr::new(2, 0).to_value())]),
        ]);
        assert_eq!(
            collect_pptrs(&value, &Limits::default()).unwrap(),
            vec![PPtr::new(0, 1), PPtr::new(2, 0)]
        );
    }

    #[test]
    fn malformed_near_pointer_is_traversed_normally() {
        let value = Value::Struct(vec![
            Field::new("m_FileID", Value::String("bad".into())),
            Field::new("child", PPtr::new(0, 4).to_value()),
        ]);
        assert_eq!(
            collect_pptrs(&value, &Limits::default()).unwrap(),
            vec![PPtr::new(0, 4)]
        );
    }
}
