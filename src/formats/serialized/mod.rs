//! Parsing and mutation of Unity SerializedFiles.

use crate::enums::BuildTarget;
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::object::ObjectRef;
use crate::reader::{ByteOrder, Reader};
use crate::tpk;
use crate::tpk::TypeTreeDatabase;
use crate::typetree::{self, TypeTree, TypeTreeNodeInfoHandler};
use crate::value::{UnityString, Value};
use crate::version::UnityVersion;
use crate::writer::Writer;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

const MIN_FORMAT_VERSION: u32 = 1;
const MAX_FORMAT_VERSION: u32 = 100;

#[derive(Debug, Clone)]
pub struct SerializedFileHeader {
    pub metadata_size: u32,
    pub file_size: u64,
    pub format_version: u32,
    pub data_offset: u64,
    pub byte_order: ByteOrder,
    pub reserved: [u8; 3],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSerializedObjectIdentifier {
    pub local_serialized_file_index: i32,
    pub local_identifier_in_file: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileIdentifier {
    pub temp_empty: Option<UnityString>,
    pub guid: Option<[u8; 16]>,
    pub kind: Option<i32>,
    pub path: UnityString,
}

impl FileIdentifier {
    pub fn name(&self) -> Option<&[u8]> {
        self.path
            .as_bytes()
            .rsplit(|byte| *byte == b'/' || *byte == b'\\')
            .next()
    }
}

#[derive(Debug, Clone)]
pub struct SerializedType {
    pub class_id: i32,
    pub is_stripped_type: Option<bool>,
    pub script_type_index: i16,
    pub script_id: Option<[u8; 16]>,
    pub old_type_hash: Option<[u8; 16]>,
    /// TypeTree stored in the file metadata, with format 26+ shared children
    /// expanded for reading. Edit shared schemas through
    /// [`SerializedFile::shared_subtrees`]; expanded children are derived and
    /// are omitted from this type's serialized blob.
    pub tree: Option<TypeTree>,
    /// Format 23+ record metadata and original tree. Saving uses `tree` for
    /// editable nodes and retains this record's hash, blob version and references.
    pub node_info_handler: Option<TypeTreeNodeInfoHandler>,
    /// Built-in TypeTree loaded from the bundled TPK.
    pub fallback_tree: Option<TypeTree>,
    pub class_name: Option<UnityString>,
    pub namespace: Option<UnityString>,
    pub assembly_name: Option<UnityString>,
    pub type_dependencies: Option<Vec<i32>>,
}

impl SerializedType {
    pub fn resolved_tree(&self) -> Option<&TypeTree> {
        self.tree.as_ref().or(self.fallback_tree.as_ref())
    }
}

#[derive(Debug, Clone)]
pub struct ObjectInfo {
    pub path_id: i64,
    /// Absolute byte offset in the source file.
    pub byte_start: u64,
    pub byte_size: u32,
    /// Unity class ID, such as 28 for Texture2D.
    pub type_id: i32,
    pub class_id: i32,
    /// Type ID stored in object metadata. In format 16 and later, this is an index.
    pub raw_type_id: i32,
    /// Resolved index into [`SerializedFile::types`], or -1 if unresolved.
    pub type_index: i32,
    pub is_destroyed: Option<u16>,
    pub script_type_index: Option<i16>,
    pub is_stripped: Option<i8>,
    source: Arc<Vec<u8>>,
    source_range: Range<usize>,
    replacement: Option<Vec<u8>>,
}

impl ObjectInfo {
    pub fn raw_data(&self) -> Result<&[u8]> {
        if let Some(data) = &self.replacement {
            return Ok(data);
        }
        self.source.get(self.source_range.clone()).ok_or_else(|| {
            Error::parse(format!(
                "object {} source range {:?} is no longer valid",
                self.path_id, self.source_range
            ))
        })
    }

    pub fn set_raw_data(&mut self, data: Vec<u8>) {
        self.replacement = Some(data);
    }

    pub fn clear_replacement(&mut self) {
        self.replacement = None;
    }

    pub fn is_changed(&self) -> bool {
        self.replacement.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct SerializedFile {
    pub header: SerializedFileHeader,
    /// Alias for [`SerializedFileHeader::format_version`].
    pub version: u32,
    pub byte_order: ByteOrder,
    pub data_offset: u64,
    pub target_platform: BuildTarget,
    pub unity_version: UnityString,
    pub parsed_unity_version: Option<UnityVersion>,
    pub enable_type_tree: bool,
    pub types: Vec<SerializedType>,
    pub objects: Vec<ObjectInfo>,
    pub script_types: Vec<LocalSerializedObjectIdentifier>,
    pub externals: Vec<FileIdentifier>,
    pub ref_types: Vec<SerializedType>,
    /// Format 26+ shared TypeTree records, retained in file order. Changes to
    /// these schemas take effect in resolved type trees after saving and loading.
    pub shared_subtrees: Vec<TypeTreeNodeInfoHandler>,
    pub user_information: Option<UnityString>,
    pub unknown: i64,
    pub big_id_enabled: bool,
    pub metadata_tail: Vec<u8>,
    pub trailing_bytes: Vec<u8>,
    /// Set when the file was loaded only to satisfy an external reference.
    ///
    /// Not written to the Unity file. [`crate::Environment`] uses it to
    /// distinguish assets the caller loaded from ones pulled in only to
    /// satisfy an external reference.
    pub is_dependency: bool,
    metadata_changed: bool,
    source: Arc<Vec<u8>>,
    source_range: Range<usize>,
    limits: Limits,
}

mod api;
mod read;
use read::{parse_serialized, parse_serialized_source};
mod schema;
use schema::{populate_fallback_trees, read_serialized_type, write_serialized_type};
mod objects;
use objects::{
    build_legacy_type_indices, build_object_order, object_in_order, read_object_info,
    write_object_metadata, write_ordered_object_data,
};
mod references;
use references::{read_external, read_script_type, write_external, write_script_type};
mod util;
use util::{
    align_up, check_output_limit, nonnegative_i64, pad_writer_to, read_count, reserve_vec,
    usize_to_i64, usize_to_u32, write_len_i32, writer_with_capacity,
};

#[cfg(test)]
pub(crate) mod tests;
