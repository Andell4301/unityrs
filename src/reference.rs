//! Unity object references (`PPtr`) and resolution.

use crate::error::{Error, Result};
use crate::object::ObjectRef;
use crate::serialized::{FileIdentifier, ObjectInfo, SerializedFile};
use crate::value::{Field, Value};

/// Pointer to an object in the current or an external asset file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct PPtr {
    pub file_id: i32,
    pub path_id: i64,
}

impl PPtr {
    pub const fn new(file_id: i32, path_id: i64) -> Self {
        Self { file_id, path_id }
    }

    pub const fn is_null(self) -> bool {
        self.path_id == 0
    }

    /// Recognizes the canonical dynamic PPtr shape without constructing a
    /// diagnostic error for ordinary non-pointer values.
    pub(crate) fn probe(value: &Value) -> Option<Self> {
        let file_id = value
            .get("m_FileID")
            .or_else(|| value.get("fileID"))
            .and_then(Value::as_i32)?;
        let path_id = value
            .get("m_PathID")
            .or_else(|| value.get("pathID"))
            .and_then(Value::as_i64)?;
        Some(Self { file_id, path_id })
    }

    /// Extracts `m_FileID` and `m_PathID` from a typetree value.
    pub fn from_value(value: &Value) -> Result<Self> {
        let file_id = value
            .get("m_FileID")
            .or_else(|| value.get("fileID"))
            .and_then(Value::as_i32)
            .ok_or_else(|| Error::parse("PPtr has no signed m_FileID"))?;
        let path_id = value
            .get("m_PathID")
            .or_else(|| value.get("pathID"))
            .and_then(Value::as_i64)
            .ok_or_else(|| Error::parse("PPtr has no signed m_PathID"))?;
        Ok(Self { file_id, path_id })
    }

    /// Converts to the dynamic form used by the TypeTree codec.
    pub fn to_value(self) -> Value {
        Value::Struct(vec![
            Field::new("m_FileID", Value::Int(i64::from(self.file_id))),
            Field::new("m_PathID", Value::Int(self.path_id)),
        ])
    }

    pub fn resolve_local<'a>(self, source: &'a SerializedFile) -> Result<ResolvedObject<'a>> {
        if self.file_id != 0 {
            return Err(Error::stream(format!(
                "PPtr file ID {} requires an external resolver",
                self.file_id
            )));
        }
        resolve_in_file(self, source)
    }

    pub fn resolve<'a, R>(
        self,
        source: &'a SerializedFile,
        resolver: &'a R,
    ) -> Result<ResolvedObject<'a>>
    where
        R: ExternalResolver + ?Sized,
    {
        if self.is_null() {
            return Err(Error::stream("cannot dereference a null PPtr"));
        }
        if self.file_id == 0 {
            return resolve_in_file(self, source);
        }
        let external_index = self
            .file_id
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
            .ok_or_else(|| Error::stream(format!("invalid PPtr file ID {}", self.file_id)))?;
        let external = source.externals.get(external_index).ok_or_else(|| {
            Error::stream(format!(
                "PPtr file ID {} exceeds {} external files",
                self.file_id,
                source.externals.len()
            ))
        })?;
        let destination = resolver.resolve_external(source, external).ok_or_else(|| {
            Error::stream(format!(
                "external asset {:?} could not be resolved",
                external.path.to_string_lossy()
            ))
        })?;
        resolve_in_file(self, destination)
    }
}

/// Resolves files listed in an asset file's external table.
pub trait ExternalResolver {
    fn resolve_external<'a>(
        &'a self,
        source: &SerializedFile,
        external: &FileIdentifier,
    ) -> Option<&'a SerializedFile>;
}

/// A resolved pointer that has not parsed its object.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedObject<'a> {
    pub file: &'a SerializedFile,
    pub info: &'a ObjectInfo,
}

impl<'a> ResolvedObject<'a> {
    pub fn object_ref(self) -> ObjectRef<'a> {
        ObjectRef::new(self.info, self.file, None)
    }

    pub fn parse(self) -> Result<Value> {
        self.object_ref().parse_value()
    }
}

fn resolve_in_file(pointer: PPtr, file: &SerializedFile) -> Result<ResolvedObject<'_>> {
    if pointer.is_null() {
        return Err(Error::stream("cannot dereference a null PPtr"));
    }
    let info = file.object_fast(pointer.path_id).ok_or_else(|| {
        Error::stream(format!(
            "object path ID {} does not exist in the resolved serialized file",
            pointer.path_id
        ))
    })?;
    Ok(ResolvedObject { file, info })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_pointer_round_trips() {
        let pointer = PPtr::new(3, i64::MAX);
        assert_eq!(PPtr::from_value(&pointer.to_value()).unwrap(), pointer);
        assert_eq!(PPtr::probe(&pointer.to_value()), Some(pointer));
        assert_eq!(PPtr::probe(&Value::Null), None);
    }

    #[test]
    fn null_pointer_is_falsy_by_construction() {
        assert!(PPtr::new(0, 0).is_null());
        assert!(!PPtr::new(0, -1).is_null());
    }
}
