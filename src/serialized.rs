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
    source: Arc<Vec<u8>>,
    source_range: Range<usize>,
    limits: Limits,
}

impl SerializedFile {
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_bytes_with_limits(data, Limits::default())
    }

    pub fn from_bytes_with_limits(data: Vec<u8>, limits: Limits) -> Result<Self> {
        if data.len() > limits.max_input_size {
            return Err(Error::limit(
                "SerializedFile input size",
                data.len(),
                limits.max_input_size,
            ));
        }
        parse_serialized(data, limits)
    }

    pub(crate) fn from_shared_range(
        source: Arc<Vec<u8>>,
        source_range: Range<usize>,
        limits: Limits,
    ) -> Result<Self> {
        let input = source
            .get(source_range.clone())
            .ok_or_else(|| Error::parse("invalid shared SerializedFile source range"))?;
        if input.len() > limits.max_input_size {
            return Err(Error::limit(
                "SerializedFile input size",
                input.len(),
                limits.max_input_size,
            ));
        }
        parse_serialized_source(source, source_range, limits)
    }

    /// Parses an asset file, using `fallback_version` only when its metadata
    /// has no usable version. Saving retains the original version string.
    pub fn from_bytes_with_fallback_version(
        data: Vec<u8>,
        fallback_version: &str,
        limits: Limits,
    ) -> Result<Self> {
        let mut file = Self::from_bytes_with_limits(data, limits)?;
        file.set_fallback_unity_version(fallback_version)?;
        Ok(file)
    }

    pub fn raw_bytes(&self) -> &[u8] {
        self.source
            .get(self.source_range.clone())
            .unwrap_or_default()
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn object_data<'a>(&self, object: &'a ObjectInfo) -> Result<&'a [u8]> {
        object.raw_data()
    }

    pub fn object(&self, path_id: i64) -> Option<&ObjectInfo> {
        self.objects.iter().find(|object| object.path_id == path_id)
    }

    pub fn object_mut(&mut self, path_id: i64) -> Option<&mut ObjectInfo> {
        self.objects
            .iter_mut()
            .find(|object| object.path_id == path_id)
    }

    fn object_index(&self, path_id: i64) -> Option<usize> {
        self.objects
            .iter()
            .position(|object| object.path_id == path_id)
    }

    pub(crate) fn object_fast(&self, path_id: i64) -> Option<&ObjectInfo> {
        self.objects
            .binary_search_by_key(&path_id, |object| object.path_id)
            .ok()
            .and_then(|index| self.objects.get(index))
            .or_else(|| self.object(path_id))
    }

    /// Returns a lazy handle to an object in this file.
    pub fn object_ref(&self, path_id: i64) -> Option<ObjectRef<'_>> {
        self.object(path_id)
            .map(|object| ObjectRef::new(object, self, None))
    }

    /// Iterates lazy handles in object-table order.
    pub fn object_refs(&self) -> impl ExactSizeIterator<Item = ObjectRef<'_>> + '_ {
        self.objects
            .iter()
            .map(|object| ObjectRef::new(object, self, None))
    }

    /// Deserializes an object using its stored or built-in TypeTree.
    pub fn read_object_value(&self, path_id: i64) -> Result<Value> {
        let object = self
            .object(path_id)
            .ok_or_else(|| Error::parse(format!("object path ID {path_id} does not exist")))?;
        self.read_object_info_value(object)
    }

    /// Deserializes an already-located object.
    pub fn read_object_info_value(&self, object: &ObjectInfo) -> Result<Value> {
        let tree = self.type_tree(object).ok_or_else(|| {
            Error::parse(format!(
                "no TypeTree for object path ID {}, class {}",
                object.path_id, object.class_id
            ))
        })?;
        typetree::deserialize_with_options(
            object.raw_data()?,
            self.byte_order,
            tree,
            typetree::CodecOptions {
                limits: self.limits,
                require_exact_consumption: true,
                referenced_types: Some(self),
            },
        )
    }

    /// Replaces an object's payload without changing its metadata.
    pub fn write_object_value(&mut self, path_id: i64, value: &Value) -> Result<()> {
        let object_index = self
            .object_index(path_id)
            .ok_or_else(|| Error::parse(format!("object path ID {path_id} does not exist")))?;
        let object = self
            .objects
            .get(object_index)
            .ok_or_else(|| Error::parse(format!("object path ID {path_id} disappeared")))?;
        let tree = self.type_tree(object).ok_or_else(|| {
            Error::parse(format!(
                "no TypeTree for object path ID {path_id}, class {}",
                object.class_id
            ))
        })?;
        let encoded = typetree::serialize_with_options(
            value,
            self.byte_order,
            tree,
            typetree::CodecOptions {
                limits: self.limits,
                require_exact_consumption: true,
                referenced_types: Some(self),
            },
        )?;
        self.objects
            .get_mut(object_index)
            .ok_or_else(|| Error::parse(format!("object path ID {path_id} disappeared")))?
            .set_raw_data(encoded);
        Ok(())
    }

    pub fn type_tree(&self, object: &ObjectInfo) -> Option<&TypeTree> {
        let index = usize::try_from(object.type_index).ok()?;
        self.types.get(index)?.resolved_tree()
    }

    pub fn set_target_platform(&mut self, platform: impl Into<BuildTarget>) {
        self.target_platform = platform.into();
    }

    /// Sets the effective engine version when the file's own metadata carries
    /// no parsable version, so an asset written without one takes the version
    /// of the bundle that contains it.
    ///
    /// Returns `false` and changes nothing when the file already records a
    /// version that parsed. On success it also loads built-in TypeTrees for
    /// that version into any type lacking one, which changes how objects
    /// subsequently deserialize. Nothing is written to disk: saving still emits
    /// the file's original version string.
    pub fn set_fallback_unity_version(&mut self, fallback_version: &str) -> Result<bool> {
        if self.parsed_unity_version.is_some() {
            return Ok(false);
        }
        let parsed = UnityVersion::parse(fallback_version)?;
        populate_fallback_trees(&mut self.types, Some(fallback_version))?;
        populate_fallback_trees(&mut self.ref_types, Some(fallback_version))?;
        self.parsed_unity_version = Some(parsed);
        Ok(true)
    }

    pub const fn effective_unity_version(&self) -> Option<&UnityVersion> {
        self.parsed_unity_version.as_ref()
    }

    /// Loads missing built-in TypeTrees from `database`.
    pub fn populate_type_trees_from(
        &mut self,
        database: &TypeTreeDatabase,
        unity_version: &UnityVersion,
    ) -> Result<usize> {
        let mut populated = 0usize;
        for serialized_type in self.types.iter_mut().chain(self.ref_types.iter_mut()) {
            if serialized_type.tree.is_some() || serialized_type.fallback_tree.is_some() {
                continue;
            }
            if let Some(tree) =
                database.lookup_type_tree(serialized_type.class_id, unity_version)?
            {
                serialized_type.fallback_tree = Some(tree);
                populated = populated
                    .checked_add(1)
                    .ok_or(Error::Overflow("populated TypeTree count"))?;
            }
        }
        if self.parsed_unity_version.is_none() {
            self.parsed_unity_version = Some(unity_version.clone());
        }
        Ok(populated)
    }

    /// Sets the target platform and serializes the file.
    pub fn with_target_platform(mut self, platform: u32) -> Result<Vec<u8>> {
        let platform = i32::try_from(platform).map_err(|_| Error::Overflow("target platform"))?;
        self.target_platform = BuildTarget(platform);
        self.save()
    }

    pub fn is_changed(&self) -> bool {
        self.objects.iter().any(ObjectInfo::is_changed)
    }

    /// Serializes metadata and object data using the original format version.
    pub fn save(&self) -> Result<Vec<u8>> {
        let format_version = self.header.format_version;
        let mut metadata = Writer::new(self.byte_order);

        if format_version >= 7 {
            metadata.write_cstring_bytes(self.unity_version.as_bytes())?;
        }
        if format_version >= 8 {
            metadata.write_i32(self.target_platform.0)?;
        }
        if format_version >= 13 {
            metadata.write_bool(self.enable_type_tree)?;
        }

        write_len_i32(&mut metadata, self.types.len(), "serialized type count")?;
        for serialized_type in &self.types {
            write_serialized_type(
                &mut metadata,
                serialized_type,
                format_version,
                self.enable_type_tree,
                false,
                self.limits,
            )?;
        }

        if (7..14).contains(&format_version) {
            metadata.write_i32(i32::from(self.big_id_enabled))?;
        }

        write_len_i32(&mut metadata, self.objects.len(), "object count")?;
        let object_order = build_object_order(&self.objects)?;
        let mut object_data_size = 0usize;
        for position in 0..self.objects.len() {
            let object = object_in_order(&self.objects, object_order.as_deref(), position)?;
            write_object_metadata(
                &mut metadata,
                object,
                format_version,
                self.big_id_enabled,
                object_data_size,
            )?;
            object_data_size = align_up(
                object_data_size
                    .checked_add(object.raw_data()?.len())
                    .ok_or(Error::Overflow("SerializedFile object data size"))?,
                8,
                "SerializedFile object data alignment",
            )?;
        }

        if format_version >= 11 {
            write_len_i32(&mut metadata, self.script_types.len(), "script type count")?;
            for script_type in &self.script_types {
                write_script_type(&mut metadata, script_type, format_version)?;
            }
        }

        write_len_i32(&mut metadata, self.externals.len(), "external count")?;
        for external in &self.externals {
            write_external(&mut metadata, external, format_version)?;
        }

        if format_version >= 20 {
            write_len_i32(&mut metadata, self.ref_types.len(), "reference type count")?;
            for serialized_type in &self.ref_types {
                write_serialized_type(
                    &mut metadata,
                    serialized_type,
                    format_version,
                    self.enable_type_tree,
                    true,
                    self.limits,
                )?;
            }
        }

        if format_version >= 26 {
            write_len_i32(
                &mut metadata,
                self.shared_subtrees.len(),
                "shared subtree count",
            )?;
            for handler in &self.shared_subtrees {
                handler.write(&mut metadata, &self.limits)?;
            }
        }

        if format_version >= 5 {
            let user_information = self.user_information.as_ref().ok_or_else(|| {
                Error::parse("format 5+ SerializedFile is missing user information")
            })?;
            metadata.write_cstring_bytes(user_information.as_bytes())?;
        }
        metadata.write_bytes(&self.metadata_tail)?;

        let metadata_bytes = metadata.into_inner();
        if metadata_bytes.len() > self.limits.max_decompressed_size {
            return Err(Error::limit(
                "SerializedFile metadata output",
                metadata_bytes.len(),
                self.limits.max_decompressed_size,
            ));
        }

        let mut output = if format_version >= 9 {
            let header_size = if format_version >= 22 {
                48usize
            } else {
                20usize
            };
            let data_offset = align_up(
                header_size
                    .checked_add(metadata_bytes.len())
                    .ok_or(Error::Overflow("SerializedFile data offset"))?,
                16,
                "SerializedFile data offset",
            )?;
            let file_size = data_offset
                .checked_add(object_data_size)
                .ok_or(Error::Overflow("SerializedFile size"))?;
            check_output_limit(file_size, self.limits)?;
            let capacity = file_size
                .checked_add(self.trailing_bytes.len())
                .ok_or(Error::Overflow("SerializedFile output capacity"))?;
            let mut output =
                writer_with_capacity(ByteOrder::Big, capacity, "SerializedFile output buffer")?;

            if format_version < 22 {
                output.write_u32(usize_to_u32(metadata_bytes.len(), "metadata size")?)?;
                output.write_u32(usize_to_u32(file_size, "file size")?)?;
                output.write_u32(format_version)?;
                output.write_u32(usize_to_u32(data_offset, "data offset")?)?;
                output.write_bool(self.byte_order == ByteOrder::Big)?;
                output.write_bytes(&self.header.reserved)?;
            } else {
                output.write_u32(0)?;
                output.write_u32(0)?;
                output.write_u32(format_version)?;
                output.write_u32(0)?;
                output.write_bool(self.byte_order == ByteOrder::Big)?;
                output.write_bytes(&self.header.reserved)?;
                output.write_u32(usize_to_u32(metadata_bytes.len(), "metadata size")?)?;
                output.write_i64(usize_to_i64(file_size, "file size")?)?;
                output.write_i64(usize_to_i64(data_offset, "data offset")?)?;
                output.write_i64(self.unknown)?;
            }

            output.write_bytes(&metadata_bytes)?;
            pad_writer_to(&mut output, data_offset)?;
            write_ordered_object_data(&mut output, &self.objects, object_order.as_deref())?;
            output
        } else {
            let data_offset = 32usize;
            let metadata_size = metadata_bytes
                .len()
                .checked_add(1)
                .ok_or(Error::Overflow("legacy metadata size"))?;
            let file_size = data_offset
                .checked_add(object_data_size)
                .and_then(|size| size.checked_add(metadata_size))
                .ok_or(Error::Overflow("legacy SerializedFile size"))?;
            check_output_limit(file_size, self.limits)?;
            let capacity = file_size
                .checked_add(self.trailing_bytes.len())
                .ok_or(Error::Overflow("SerializedFile output capacity"))?;
            let mut output =
                writer_with_capacity(ByteOrder::Big, capacity, "SerializedFile output buffer")?;

            output.write_u32(usize_to_u32(metadata_size, "metadata size")?)?;
            output.write_u32(usize_to_u32(file_size, "file size")?)?;
            output.write_u32(format_version)?;
            output.write_u32(usize_to_u32(data_offset, "data offset")?)?;
            pad_writer_to(&mut output, data_offset)?;
            write_ordered_object_data(&mut output, &self.objects, object_order.as_deref())?;
            output.write_bool(self.byte_order == ByteOrder::Big)?;
            output.write_bytes(&metadata_bytes)?;
            output
        };

        output.write_bytes(&self.trailing_bytes)?;
        Ok(output.into_inner())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.save()
    }
}

impl typetree::ReferencedTypeResolver for SerializedFile {
    fn resolve(&self, referenced_type: &typetree::ReferencedType) -> Option<&typetree::Node> {
        self.ref_types.iter().find_map(|serialized_type| {
            let class_matches = serialized_type
                .class_name
                .as_ref()
                .is_some_and(|value| value == &referenced_type.class);
            let namespace_matches = serialized_type
                .namespace
                .as_ref()
                .is_some_and(|value| value == &referenced_type.namespace);
            let assembly_matches = serialized_type
                .assembly_name
                .as_ref()
                .is_some_and(|value| value == &referenced_type.assembly);
            (class_matches && namespace_matches && assembly_matches)
                .then(|| serialized_type.resolved_tree()?.root())
                .flatten()
        })
    }
}

fn parse_serialized(data: Vec<u8>, limits: Limits) -> Result<SerializedFile> {
    let source = Arc::new(data);
    let source_range = 0..source.len();
    parse_serialized_source(source, source_range, limits)
}

fn parse_serialized_source(
    source: Arc<Vec<u8>>,
    source_range: Range<usize>,
    limits: Limits,
) -> Result<SerializedFile> {
    let source_base = source_range.start;
    let input = source
        .get(source_range.clone())
        .ok_or_else(|| Error::parse("invalid SerializedFile source range"))?;
    let mut header_reader = Reader::new(input, ByteOrder::Big);
    let metadata_size_old = header_reader.read_u32()?;
    let file_size_old = header_reader.read_u32()? as u64;
    let format_version = header_reader.read_u32()?;
    let data_offset_old = header_reader.read_u32()? as u64;

    if !(MIN_FORMAT_VERSION..=MAX_FORMAT_VERSION).contains(&format_version) {
        return Err(Error::unsupported(format!(
            "SerializedFile format version {format_version}"
        )));
    }

    let mut reserved = [0; 3];
    let mut unknown = 0i64;
    let (metadata_size, file_size, data_offset, byte_order, metadata_start, metadata_end) =
        if format_version >= 9 {
            let endian_byte = header_reader.read_u8()?;
            reserved = header_reader.read_bytes_fixed::<3>()?;
            let (metadata_size, file_size, data_offset) = if format_version >= 22 {
                let metadata_size = header_reader.read_u32()?;
                let file_size = nonnegative_i64(header_reader.read_i64()?, "file size")?;
                let data_offset = nonnegative_i64(header_reader.read_i64()?, "data offset")?;
                unknown = header_reader.read_i64()?;
                (metadata_size, file_size, data_offset)
            } else {
                (metadata_size_old, file_size_old, data_offset_old)
            };
            let metadata_start = usize::try_from(header_reader.pos())
                .map_err(|_| Error::Overflow("metadata start"))?;
            let metadata_end = metadata_start
                .checked_add(metadata_size as usize)
                .ok_or(Error::Overflow("metadata range"))?;
            (
                metadata_size,
                file_size,
                data_offset,
                if endian_byte == 0 {
                    ByteOrder::Little
                } else {
                    ByteOrder::Big
                },
                metadata_start,
                metadata_end,
            )
        } else {
            let file_size = file_size_old;
            let metadata_size = metadata_size_old;
            let metadata_with_endian = file_size
                .checked_sub(metadata_size as u64)
                .ok_or_else(|| Error::parse("legacy metadata starts before the file"))?;
            let metadata_with_endian = usize::try_from(metadata_with_endian)
                .map_err(|_| Error::Overflow("legacy metadata start"))?;
            let endian_byte = *input.get(metadata_with_endian).ok_or_else(|| {
                Error::parse("legacy SerializedFile endian byte is outside the input")
            })?;
            let metadata_start = metadata_with_endian
                .checked_add(1)
                .ok_or(Error::Overflow("legacy metadata start"))?;
            let metadata_end =
                usize::try_from(file_size).map_err(|_| Error::Overflow("legacy metadata end"))?;
            (
                metadata_size,
                file_size,
                data_offset_old,
                if endian_byte == 0 {
                    ByteOrder::Little
                } else {
                    ByteOrder::Big
                },
                metadata_start,
                metadata_end,
            )
        };

    let declared_file_size =
        usize::try_from(file_size).map_err(|_| Error::Overflow("file size"))?;
    if declared_file_size > input.len() {
        return Err(Error::parse(format!(
            "SerializedFile declares {declared_file_size} bytes but input has {}",
            input.len()
        )));
    }
    if metadata_end > declared_file_size || metadata_start > metadata_end {
        return Err(Error::parse(format!(
            "invalid SerializedFile metadata range {metadata_start}..{metadata_end} for file size {declared_file_size}"
        )));
    }
    let data_offset_usize =
        usize::try_from(data_offset).map_err(|_| Error::Overflow("data offset"))?;
    if data_offset_usize > declared_file_size {
        return Err(Error::parse(format!(
            "SerializedFile data offset {data_offset_usize} exceeds file size {declared_file_size}"
        )));
    }
    if format_version >= 9 && metadata_end > data_offset_usize {
        return Err(Error::parse(format!(
            "SerializedFile metadata ends at {metadata_end}, after data offset {data_offset_usize}"
        )));
    }

    let metadata_bytes = input
        .get(metadata_start..metadata_end)
        .ok_or_else(|| Error::parse("invalid SerializedFile metadata range"))?;
    let mut reader = Reader::new(metadata_bytes, byte_order);

    let unity_version = if format_version >= 7 {
        UnityString::new(reader.read_cstring_bytes_limited(limits.max_string_size)?)
    } else {
        UnityString::default()
    };
    let parsed_unity_version = unity_version
        .as_str()
        .and_then(|version| UnityVersion::parse(version).ok());
    let target_platform = if format_version >= 8 {
        BuildTarget(reader.read_i32()?)
    } else {
        BuildTarget(0)
    };
    let enable_type_tree = if format_version >= 13 {
        reader.read_bool()?
    } else {
        true
    };

    let type_count = read_count(
        &mut reader,
        "serialized type count",
        limits.max_collection_len,
        4,
    )?;
    let mut types = reserve_vec(type_count, "serialized types")?;
    for _ in 0..type_count {
        types.push(read_serialized_type(
            &mut reader,
            format_version,
            enable_type_tree,
            false,
            limits,
        )?);
    }
    populate_fallback_trees(&mut types, unity_version.as_str())?;
    let legacy_type_indices = if format_version < 16 {
        Some(build_legacy_type_indices(&types)?)
    } else {
        None
    };

    let big_id_enabled = if (7..14).contains(&format_version) {
        reader.read_i32()? != 0
    } else {
        false
    };

    let minimum_object_size = if format_version >= 22 { 24 } else { 16 };
    let object_count = read_count(
        &mut reader,
        "object count",
        limits.max_collection_len,
        minimum_object_size,
    )?;
    let mut objects = reserve_vec(object_count, "objects")?;
    for _ in 0..object_count {
        objects.push(read_object_info(
            &mut reader,
            format_version,
            big_id_enabled,
            data_offset,
            &types,
            legacy_type_indices.as_ref(),
            Arc::clone(&source),
            source_base,
            declared_file_size,
        )?);
    }

    let script_types = if format_version >= 11 {
        let script_count = read_count(
            &mut reader,
            "script type count",
            limits.max_collection_len,
            8,
        )?;
        let mut scripts = reserve_vec(script_count, "script types")?;
        for _ in 0..script_count {
            scripts.push(read_script_type(&mut reader, format_version)?);
        }
        scripts
    } else {
        Vec::new()
    };

    let external_count = read_count(&mut reader, "external count", limits.max_collection_len, 1)?;
    let mut externals = reserve_vec(external_count, "externals")?;
    for _ in 0..external_count {
        externals.push(read_external(&mut reader, format_version, limits)?);
    }

    let mut ref_types = if format_version >= 20 {
        let ref_count = read_count(
            &mut reader,
            "reference type count",
            limits.max_collection_len,
            4,
        )?;
        let mut refs = reserve_vec(ref_count, "reference types")?;
        for _ in 0..ref_count {
            refs.push(read_serialized_type(
                &mut reader,
                format_version,
                enable_type_tree,
                true,
                limits,
            )?);
        }
        refs
    } else {
        Vec::new()
    };

    let shared_subtrees = if format_version >= 26 {
        let count = read_count(
            &mut reader,
            "shared subtree count",
            limits.max_collection_len,
            20,
        )?;
        let mut subtrees = reserve_vec(count, "shared TypeTrees")?;
        for _ in 0..count {
            subtrees.push(TypeTreeNodeInfoHandler::read(&mut reader, &limits)?);
        }
        let mut by_hash = HashMap::new();
        by_hash.try_reserve(count).map_err(|_| Error::Allocation {
            kind: "shared TypeTree index",
            requested: count,
        })?;
        for subtree in &subtrees {
            if by_hash.insert(subtree.hash, subtree).is_some() {
                return Err(Error::parse("duplicate shared TypeTree hash"));
            }
        }
        for serialized_type in types.iter_mut().chain(ref_types.iter_mut()) {
            if let Some(info) = serialized_type
                .node_info_handler
                .as_ref()
                .and_then(|handler| handler.info.as_ref())
            {
                serialized_type.tree = Some(typetree::resolve_shared_tree(
                    &info.tree,
                    &info.ref_hashes,
                    &by_hash,
                    &limits,
                )?);
            }
        }
        subtrees
    } else {
        Vec::new()
    };

    let user_information = if format_version >= 5 {
        Some(UnityString::new(
            reader.read_cstring_bytes_limited(limits.max_string_size)?,
        ))
    } else {
        None
    };
    let metadata_tail = reader.read_bytes(reader.remaining())?;
    let trailing_bytes = copy_bytes(
        input
            .get(declared_file_size..)
            .ok_or_else(|| Error::parse("invalid trailing byte range"))?,
        "SerializedFile trailing bytes",
    )?;

    Ok(SerializedFile {
        header: SerializedFileHeader {
            metadata_size,
            file_size,
            format_version,
            data_offset,
            byte_order,
            reserved,
        },
        version: format_version,
        byte_order,
        data_offset,
        target_platform,
        unity_version,
        parsed_unity_version,
        enable_type_tree,
        types,
        objects,
        script_types,
        externals,
        ref_types,
        shared_subtrees,
        user_information,
        unknown,
        big_id_enabled,
        metadata_tail,
        trailing_bytes,
        is_dependency: false,
        source,
        source_range,
        limits,
    })
}

fn read_serialized_type(
    reader: &mut Reader<'_>,
    format_version: u32,
    enable_type_tree: bool,
    is_reference_type: bool,
    limits: Limits,
) -> Result<SerializedType> {
    let class_id = reader.read_i32()?;
    let is_stripped_type = (format_version >= 16)
        .then(|| reader.read_bool())
        .transpose()?;
    let script_type_index = if format_version >= 17 {
        reader.read_i16()?
    } else {
        -1
    };

    let mut script_id = None;
    let mut old_type_hash = None;
    if format_version >= 13 {
        let has_script_id = (is_reference_type && script_type_index >= 0)
            || (format_version < 16 && class_id < 0)
            || (format_version >= 16 && class_id == 114);
        if has_script_id {
            script_id = Some(reader.read_bytes_fixed::<16>()?);
        }
        old_type_hash = Some(reader.read_bytes_fixed::<16>()?);
    }

    let mut class_name = None;
    let mut namespace = None;
    let mut assembly_name = None;
    let mut type_dependencies = None;
    let mut node_info_handler = None;
    let tree = if enable_type_tree {
        let tree = if format_version >= 23 {
            let handler = TypeTreeNodeInfoHandler::read(reader, &limits)?;
            let tree = handler
                .info
                .as_ref()
                .map(|info| typetree::clone_tree_with_limits(&info.tree, &limits))
                .transpose()?;
            node_info_handler = Some(handler);
            tree
        } else if format_version >= 12 || format_version == 10 {
            Some(typetree::read_blob(reader, format_version, &limits)?)
        } else {
            Some(typetree::read_old(reader, format_version, &limits)?)
        };

        if format_version >= 21 {
            if is_reference_type {
                class_name = Some(UnityString::new(
                    reader.read_cstring_bytes_limited(limits.max_string_size)?,
                ));
                namespace = Some(UnityString::new(
                    reader.read_cstring_bytes_limited(limits.max_string_size)?,
                ));
                assembly_name = Some(UnityString::new(
                    reader.read_cstring_bytes_limited(limits.max_string_size)?,
                ));
            } else {
                let dependency_count = read_count(
                    reader,
                    "type dependency count",
                    limits.max_collection_len,
                    4,
                )?;
                let mut dependencies = reserve_vec(dependency_count, "type dependencies")?;
                for _ in 0..dependency_count {
                    dependencies.push(reader.read_i32()?);
                }
                type_dependencies = Some(dependencies);
            }
        }
        tree
    } else {
        None
    };

    Ok(SerializedType {
        class_id,
        is_stripped_type,
        script_type_index,
        script_id,
        old_type_hash,
        tree,
        node_info_handler,
        fallback_tree: None,
        class_name,
        namespace,
        assembly_name,
        type_dependencies,
    })
}

fn write_serialized_type(
    writer: &mut Writer,
    serialized_type: &SerializedType,
    format_version: u32,
    enable_type_tree: bool,
    is_reference_type: bool,
    limits: Limits,
) -> Result<()> {
    writer.write_i32(serialized_type.class_id)?;
    if format_version >= 16 {
        writer.write_bool(serialized_type.is_stripped_type.ok_or_else(|| {
            Error::parse("format 16+ serialized type is missing is_stripped_type")
        })?)?;
    }
    if format_version >= 17 {
        writer.write_i16(serialized_type.script_type_index)?;
    }

    if format_version >= 13 {
        let has_script_id = (is_reference_type && serialized_type.script_type_index >= 0)
            || (format_version < 16 && serialized_type.class_id < 0)
            || (format_version >= 16 && serialized_type.class_id == 114);
        if has_script_id {
            writer.write_bytes(
                &serialized_type
                    .script_id
                    .ok_or_else(|| Error::parse("serialized type is missing its script ID"))?,
            )?;
        }
        writer.write_bytes(&serialized_type.old_type_hash.ok_or_else(|| {
            Error::parse("format 13+ serialized type is missing its old type hash")
        })?)?;
    }

    if enable_type_tree {
        if format_version >= 23 {
            let handler = serialized_type.node_info_handler.as_ref().ok_or_else(|| {
                Error::parse("format 23+ serialized type is missing its TypeTree record")
            })?;
            if handler.info.is_some() != serialized_type.tree.is_some() {
                return Err(Error::parse(
                    "TypeTree record payload and editable tree disagree about whether a tree is present",
                ));
            }
            handler.write_with_tree(writer, serialized_type.tree.as_ref(), &limits)?;
        } else {
            let tree = serialized_type.tree.as_ref().ok_or_else(|| {
                Error::parse("TypeTree-enabled SerializedFile has a type without an embedded tree")
            })?;
            if format_version >= 12 || format_version == 10 {
                typetree::write_blob(writer, tree, format_version, &limits)?;
            } else {
                typetree::write_old(writer, tree, format_version, &limits)?;
            }
        }

        if format_version >= 21 {
            if is_reference_type {
                writer.write_cstring_bytes(
                    serialized_type
                        .class_name
                        .as_ref()
                        .ok_or_else(|| Error::parse("reference type is missing class name"))?
                        .as_bytes(),
                )?;
                writer.write_cstring_bytes(
                    serialized_type
                        .namespace
                        .as_ref()
                        .ok_or_else(|| Error::parse("reference type is missing namespace"))?
                        .as_bytes(),
                )?;
                writer.write_cstring_bytes(
                    serialized_type
                        .assembly_name
                        .as_ref()
                        .ok_or_else(|| Error::parse("reference type is missing assembly name"))?
                        .as_bytes(),
                )?;
            } else {
                let dependencies = serialized_type.type_dependencies.as_ref().ok_or_else(|| {
                    Error::parse("format 21+ serialized type is missing dependencies")
                })?;
                write_len_i32(writer, dependencies.len(), "type dependency count")?;
                for dependency in dependencies {
                    writer.write_i32(*dependency)?;
                }
            }
        }
    }
    Ok(())
}

fn populate_fallback_trees(
    types: &mut [SerializedType],
    unity_version: Option<&str>,
) -> Result<()> {
    let Some(unity_version) = unity_version else {
        return Ok(());
    };
    if unity_version.is_empty() || unity_version == "0.0.0" {
        return Ok(());
    }
    for serialized_type in types.iter_mut().filter(|item| item.tree.is_none()) {
        serialized_type.fallback_tree =
            tpk::lookup_type_tree(serialized_type.class_id, unity_version)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn read_object_info(
    reader: &mut Reader<'_>,
    format_version: u32,
    big_id_enabled: bool,
    data_offset: u64,
    types: &[SerializedType],
    legacy_type_indices: Option<&HashMap<i32, i32>>,
    source: Arc<Vec<u8>>,
    source_base: usize,
    declared_file_size: usize,
) -> Result<ObjectInfo> {
    let path_id = if big_id_enabled {
        reader.read_i64()?
    } else if format_version < 14 {
        reader.read_i32()? as i64
    } else {
        reader.align4()?;
        reader.read_i64()?
    };

    let relative_start = if format_version >= 22 {
        nonnegative_i64(reader.read_i64()?, "object byte start")?
    } else {
        reader.read_u32()? as u64
    };
    let byte_start = relative_start
        .checked_add(data_offset)
        .ok_or(Error::Overflow("object byte start"))?;
    let byte_size = reader.read_u32()?;
    let raw_type_id = reader.read_i32()?;

    let (class_id, type_index) = if format_version < 16 {
        let class_id = reader.read_u16()? as i32;
        let type_index = legacy_type_indices
            .and_then(|indices| indices.get(&raw_type_id))
            .copied()
            .unwrap_or(-1);
        (class_id, type_index)
    } else {
        let index = usize::try_from(raw_type_id)
            .map_err(|_| Error::parse(format!("negative serialized type index {raw_type_id}")))?;
        let class_id = types
            .get(index)
            .ok_or_else(|| {
                Error::parse(format!(
                    "serialized type index {index} is outside {} types",
                    types.len()
                ))
            })?
            .class_id;
        (class_id, raw_type_id)
    };

    let is_destroyed = (format_version < 11)
        .then(|| reader.read_u16())
        .transpose()?;
    let script_type_index = ((11..17).contains(&format_version))
        .then(|| reader.read_i16())
        .transpose()?;
    let is_stripped = ((format_version == 15) || (format_version == 16))
        .then(|| reader.read_i8())
        .transpose()?;

    let start = usize::try_from(byte_start).map_err(|_| Error::Overflow("object byte start"))?;
    let size = usize::try_from(byte_size).map_err(|_| Error::Overflow("object byte size"))?;
    let end = start
        .checked_add(size)
        .ok_or(Error::Overflow("object byte range"))?;
    let source_start = source_base
        .checked_add(start)
        .ok_or(Error::Overflow("object source range"))?;
    let source_end = source_base
        .checked_add(end)
        .ok_or(Error::Overflow("object source range"))?;
    if end > declared_file_size || source.get(source_start..source_end).is_none() {
        return Err(Error::parse(format!(
            "object {path_id} range {start}..{end} exceeds file size {declared_file_size}"
        )));
    }

    Ok(ObjectInfo {
        path_id,
        byte_start,
        byte_size,
        type_id: class_id,
        class_id,
        raw_type_id,
        type_index,
        is_destroyed,
        script_type_index,
        is_stripped,
        source,
        source_range: source_start..source_end,
        replacement: None,
    })
}

fn write_object_metadata(
    metadata: &mut Writer,
    object: &ObjectInfo,
    format_version: u32,
    big_id_enabled: bool,
    data_position: usize,
) -> Result<()> {
    if big_id_enabled {
        metadata.write_i64(object.path_id)?;
    } else if format_version < 14 {
        metadata.write_i32(
            i32::try_from(object.path_id).map_err(|_| Error::Overflow("object path ID"))?,
        )?;
    } else {
        metadata.align(4)?;
        metadata.write_i64(object.path_id)?;
    }

    let bytes = object.raw_data()?;
    if format_version >= 22 {
        metadata.write_i64(usize_to_i64(data_position, "object data offset")?)?;
    } else {
        metadata.write_u32(usize_to_u32(data_position, "object data offset")?)?;
    }
    metadata.write_u32(usize_to_u32(bytes.len(), "object byte size")?)?;

    metadata.write_i32(object.raw_type_id)?;
    if format_version < 16 {
        metadata.write_u16(
            u16::try_from(object.class_id).map_err(|_| Error::Overflow("object class ID"))?,
        )?;
    }
    if format_version < 11 {
        metadata.write_u16(
            object
                .is_destroyed
                .ok_or_else(|| Error::parse("legacy object is missing is_destroyed"))?,
        )?;
    }
    if (11..17).contains(&format_version) {
        metadata.write_i16(
            object
                .script_type_index
                .ok_or_else(|| Error::parse("object is missing script type index"))?,
        )?;
    }
    if format_version == 15 || format_version == 16 {
        metadata.write_i8(
            object
                .is_stripped
                .ok_or_else(|| Error::parse("object is missing stripped flag"))?,
        )?;
    }
    Ok(())
}

fn read_script_type(
    reader: &mut Reader<'_>,
    format_version: u32,
) -> Result<LocalSerializedObjectIdentifier> {
    let local_serialized_file_index = reader.read_i32()?;
    let local_identifier_in_file = if format_version < 14 {
        reader.read_i32()? as i64
    } else {
        reader.align4()?;
        reader.read_i64()?
    };
    Ok(LocalSerializedObjectIdentifier {
        local_serialized_file_index,
        local_identifier_in_file,
    })
}

fn write_script_type(
    writer: &mut Writer,
    script_type: &LocalSerializedObjectIdentifier,
    format_version: u32,
) -> Result<()> {
    writer.write_i32(script_type.local_serialized_file_index)?;
    if format_version < 14 {
        writer.write_i32(
            i32::try_from(script_type.local_identifier_in_file)
                .map_err(|_| Error::Overflow("local script identifier"))?,
        )
    } else {
        writer.align(4)?;
        writer.write_i64(script_type.local_identifier_in_file)
    }
}

fn read_external(
    reader: &mut Reader<'_>,
    format_version: u32,
    limits: Limits,
) -> Result<FileIdentifier> {
    let temp_empty = if format_version >= 6 {
        Some(UnityString::new(
            reader.read_cstring_bytes_limited(limits.max_string_size)?,
        ))
    } else {
        None
    };
    let (guid, kind) = if format_version >= 5 {
        (
            Some(reader.read_bytes_fixed::<16>()?),
            Some(reader.read_i32()?),
        )
    } else {
        (None, None)
    };
    let path = UnityString::new(reader.read_cstring_bytes_limited(limits.max_string_size)?);
    Ok(FileIdentifier {
        temp_empty,
        guid,
        kind,
        path,
    })
}

fn write_external(
    writer: &mut Writer,
    external: &FileIdentifier,
    format_version: u32,
) -> Result<()> {
    if format_version >= 6 {
        writer.write_cstring_bytes(
            external
                .temp_empty
                .as_ref()
                .ok_or_else(|| Error::parse("external is missing its temporary path"))?
                .as_bytes(),
        )?;
    }
    if format_version >= 5 {
        writer.write_bytes(
            &external
                .guid
                .ok_or_else(|| Error::parse("external is missing its GUID"))?,
        )?;
        writer.write_i32(
            external
                .kind
                .ok_or_else(|| Error::parse("external is missing its type"))?,
        )?;
    }
    writer.write_cstring_bytes(external.path.as_bytes())
}

fn read_count(
    reader: &mut Reader<'_>,
    kind: &'static str,
    limit: usize,
    minimum_entry_size: usize,
) -> Result<usize> {
    let value = reader.read_i32()?;
    let count =
        usize::try_from(value).map_err(|_| Error::parse(format!("negative {kind}: {value}")))?;
    if count > limit {
        return Err(Error::limit(kind, count, limit));
    }
    let minimum_size = count
        .checked_mul(minimum_entry_size)
        .ok_or(Error::Overflow(kind))?;
    if minimum_size > reader.remaining() {
        return Err(Error::parse(format!(
            "{kind} {count} requires at least {minimum_size} bytes; metadata has {}",
            reader.remaining()
        )));
    }
    Ok(count)
}

fn reserve_vec<T>(count: usize, kind: &'static str) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation {
            kind,
            requested: count,
        })?;
    Ok(values)
}

fn build_legacy_type_indices(types: &[SerializedType]) -> Result<HashMap<i32, i32>> {
    let mut indices = HashMap::new();
    indices
        .try_reserve(types.len())
        .map_err(|_| Error::Allocation {
            kind: "legacy serialized type index",
            requested: types.len(),
        })?;
    for (index, serialized_type) in types.iter().enumerate() {
        let index = i32::try_from(index).map_err(|_| Error::Overflow("serialized type index"))?;
        indices.entry(serialized_type.class_id).or_insert(index);
    }
    Ok(indices)
}

fn build_object_order(objects: &[ObjectInfo]) -> Result<Option<Vec<usize>>> {
    if objects
        .windows(2)
        .all(|pair| matches!(pair, [first, second] if first.path_id <= second.path_id))
    {
        return Ok(None);
    }
    let mut order = Vec::new();
    order
        .try_reserve_exact(objects.len())
        .map_err(|_| Error::Allocation {
            kind: "SerializedFile object order",
            requested: objects.len(),
        })?;
    order.extend(0..objects.len());
    order.sort_unstable_by_key(|index| (objects.get(*index).map(|object| object.path_id), *index));
    Ok(Some(order))
}

fn object_in_order<'a>(
    objects: &'a [ObjectInfo],
    order: Option<&[usize]>,
    position: usize,
) -> Result<&'a ObjectInfo> {
    let index = match order {
        Some(order) => *order
            .get(position)
            .ok_or_else(|| Error::parse("SerializedFile object order is incomplete"))?,
        None => position,
    };
    objects
        .get(index)
        .ok_or_else(|| Error::parse("SerializedFile object order contains an invalid index"))
}

fn write_ordered_object_data(
    writer: &mut Writer,
    objects: &[ObjectInfo],
    order: Option<&[usize]>,
) -> Result<()> {
    for position in 0..objects.len() {
        let object = object_in_order(objects, order, position)?;
        writer.write_bytes(object.raw_data()?)?;
        writer.align(8)?;
    }
    Ok(())
}

fn writer_with_capacity(order: ByteOrder, capacity: usize, kind: &'static str) -> Result<Writer> {
    let mut data = Vec::new();
    data.try_reserve_exact(capacity)
        .map_err(|_| Error::Allocation {
            kind,
            requested: capacity,
        })?;
    Ok(Writer::with_bytes(data, order))
}

fn write_len_i32(writer: &mut Writer, len: usize, kind: &'static str) -> Result<()> {
    writer.write_i32(i32::try_from(len).map_err(|_| Error::Overflow(kind))?)
}

fn nonnegative_i64(value: i64, kind: &'static str) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::parse(format!("negative {kind}: {value}")))
}

fn usize_to_u32(value: usize, kind: &'static str) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::Overflow(kind))
}

fn usize_to_i64(value: usize, kind: &'static str) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::Overflow(kind))
}

fn align_up(value: usize, alignment: usize, kind: &'static str) -> Result<usize> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return Err(Error::parse(format!("invalid alignment {alignment}")));
    }
    Ok(value
        .checked_add(alignment - 1)
        .ok_or(Error::Overflow(kind))?
        & !(alignment - 1))
}

fn pad_writer_to(writer: &mut Writer, position: usize) -> Result<()> {
    if writer.position() > position {
        return Err(Error::parse(format!(
            "writer position {} exceeds requested position {position}",
            writer.position()
        )));
    }
    let padding = position - writer.position();
    if padding != 0 {
        writer.write_zeros(padding)?;
    }
    Ok(())
}

fn check_output_limit(file_size: usize, limits: Limits) -> Result<()> {
    if file_size > limits.max_decompressed_size {
        Err(Error::limit(
            "SerializedFile output size",
            file_size,
            limits.max_decompressed_size,
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup_object(path_id: i64) -> ObjectInfo {
        let source = Arc::new(vec![u8::try_from(path_id).unwrap_or(0)]);
        ObjectInfo {
            path_id,
            byte_start: 0,
            byte_size: 1,
            type_id: 0,
            class_id: 0,
            raw_type_id: 0,
            type_index: -1,
            is_destroyed: None,
            script_type_index: None,
            is_stripped: None,
            source,
            source_range: 0..1,
            replacement: None,
        }
    }

    fn minimal_v22() -> Vec<u8> {
        let mut metadata = Writer::new(ByteOrder::Little);
        metadata.write_cstring("2022.3.62f2").unwrap();
        metadata.write_i32(13).unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_cstring("").unwrap();
        let metadata = metadata.into_inner();
        let data_offset = align_up(48 + metadata.len(), 16, "test").unwrap();

        let mut file = Writer::new(ByteOrder::Big);
        file.write_u32(0).unwrap();
        file.write_u32(0).unwrap();
        file.write_u32(22).unwrap();
        file.write_u32(0).unwrap();
        file.write_bool(false).unwrap();
        file.write_bytes(&[0; 3]).unwrap();
        file.write_u32(metadata.len() as u32).unwrap();
        file.write_i64(data_offset as i64).unwrap();
        file.write_i64(data_offset as i64).unwrap();
        file.write_i64(0).unwrap();
        file.write_bytes(&metadata).unwrap();
        pad_writer_to(&mut file, data_offset).unwrap();
        file.into_inner()
    }

    fn minimal_v22_with_object() -> Vec<u8> {
        let mut file = SerializedFile::from_bytes(minimal_v22()).unwrap();
        file.types.push(SerializedType {
            class_id: 49,
            is_stripped_type: Some(false),
            script_type_index: -1,
            script_id: None,
            old_type_hash: Some([0; 16]),
            tree: None,
            node_info_handler: None,
            fallback_tree: None,
            class_name: None,
            namespace: None,
            assembly_name: None,
            type_dependencies: None,
        });
        let mut object = lookup_object(42);
        object.type_id = 49;
        object.class_id = 49;
        object.raw_type_id = 0;
        object.type_index = 0;
        file.objects.push(object);
        file.save().unwrap()
    }

    // These fixtures write the upstream wire layout directly, without calling
    // the TypeTree/SerializedFile serializers being exercised.
    fn raw_tree_record(
        order: ByteOrder,
        hash: u8,
        blob_version: u32,
        nodes: &[(u8, u8, u64)],
        refs: &[[u8; 16]],
    ) -> Vec<u8> {
        let strings = b"Root\0Base\0int\0value\0";
        let mut record = Writer::new(order);
        record.write_bytes(b"mhtt").unwrap();
        record.write_u32(blob_version).unwrap();
        record.write_i32(nodes.len() as i32).unwrap();
        record.write_i32(strings.len() as i32).unwrap();
        for (index, &(level, flags, reference)) in nodes.iter().enumerate() {
            record.write_i16(1).unwrap();
            record.write_u8(level).unwrap();
            record.write_u8(flags).unwrap();
            record.write_u32(if index == 0 { 0 } else { 10 }).unwrap();
            record.write_u32(if index == 0 { 5 } else { 14 }).unwrap();
            record.write_i32(if index == 0 { -1 } else { 4 }).unwrap();
            record.write_i32(index as i32).unwrap();
            record.write_i32(0).unwrap();
            if blob_version >= 19 {
                record.write_u64(reference).unwrap();
            }
        }
        record.write_bytes(strings).unwrap();
        record.write_u32(refs.len() as u32).unwrap();
        for hash in refs {
            record.write_bytes(hash).unwrap();
        }
        let mut handler = Writer::new(order);
        handler.write_bytes(&[hash; 16]).unwrap();
        handler.write_u32(record.len() as u32).unwrap();
        handler.write_bytes(record.as_slice()).unwrap();
        handler.into_inner()
    }

    fn raw_empty_tree_record(order: ByteOrder, hash: u8) -> Vec<u8> {
        let mut handler = Writer::new(order);
        handler.write_bytes(&[hash; 16]).unwrap();
        handler.write_u32(0).unwrap();
        handler.into_inner()
    }

    fn raw_modern_file(
        version: u32,
        order: ByteOrder,
        tree_record: &[u8],
        reference_record: Option<&[u8]>,
        shared_records: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut metadata = Writer::new(order);
        metadata.write_cstring("6000.5.0a1").unwrap();
        metadata.write_i32(13).unwrap();
        metadata.write_bool(true).unwrap();
        metadata.write_i32(1).unwrap();
        metadata.write_i32(49).unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i16(-1).unwrap();
        metadata.write_bytes(&[0; 16]).unwrap();
        metadata.write_bytes(tree_record).unwrap();
        metadata.write_i32(0).unwrap(); // type dependencies
        metadata.write_i32(1).unwrap(); // object count
        metadata.align(4).unwrap();
        metadata.write_i64(42).unwrap();
        metadata.write_i64(0).unwrap();
        metadata.write_u32(4).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_i32(0).unwrap(); // scripts
        metadata.write_i32(0).unwrap(); // externals
        metadata
            .write_i32(i32::from(reference_record.is_some()))
            .unwrap();
        if let Some(reference_record) = reference_record {
            metadata.write_i32(49).unwrap();
            metadata.write_bool(false).unwrap();
            metadata.write_i16(-1).unwrap();
            metadata.write_bytes(&[0; 16]).unwrap();
            metadata.write_bytes(reference_record).unwrap();
            metadata.write_cstring("Thing").unwrap();
            metadata.write_cstring("Example").unwrap();
            metadata.write_cstring("Assembly").unwrap();
        }
        if version >= 26 {
            metadata.write_i32(shared_records.len() as i32).unwrap();
            for record in shared_records {
                metadata.write_bytes(record).unwrap();
            }
        }
        metadata.write_cstring("record-boundary").unwrap();
        let data_offset = align_up(48 + metadata.len(), 16, "test").unwrap();
        let mut file = Writer::new(ByteOrder::Big);
        file.write_u32(0).unwrap();
        file.write_u32(0).unwrap();
        file.write_u32(version).unwrap();
        file.write_u32(0).unwrap();
        file.write_bool(order == ByteOrder::Big).unwrap();
        file.write_bytes(&[0; 3]).unwrap();
        file.write_u32(metadata.len() as u32).unwrap();
        file.write_i64((data_offset + 4) as i64).unwrap();
        file.write_i64(data_offset as i64).unwrap();
        file.write_i64(0).unwrap();
        file.write_bytes(metadata.as_slice()).unwrap();
        pad_writer_to(&mut file, data_offset).unwrap();
        file.order = order;
        file.write_i32(7).unwrap();
        file.into_inner()
    }

    #[test]
    fn format_23_versioned_records_parse_and_edit_in_both_byte_orders() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            // The inner blob uses version 18's 24-byte nodes, independently of
            // the outer file version 23's versioned record layout.
            let record = raw_tree_record(order, 10, 18, &[(0, 0, 0), (1, 0, 0)], &[]);
            let empty = raw_empty_tree_record(order, 11);
            let mut file =
                SerializedFile::from_bytes(raw_modern_file(23, order, &record, Some(&empty), &[]))
                    .unwrap();
            assert_eq!(
                file.types[0]
                    .node_info_handler
                    .as_ref()
                    .unwrap()
                    .info
                    .as_ref()
                    .unwrap()
                    .version,
                18
            );
            assert!(file.ref_types[0].tree.is_none());
            assert!(
                file.ref_types[0]
                    .node_info_handler
                    .as_ref()
                    .unwrap()
                    .info
                    .is_none()
            );
            assert_eq!(file.ref_types[0].class_name.as_ref().unwrap(), "Thing");
            assert_eq!(file.user_information.as_ref().unwrap(), "record-boundary");
            assert_eq!(
                file.read_object_value(42).unwrap().get("value"),
                Some(&Value::Int(7))
            );
            file.types[0].tree.as_mut().unwrap().nodes[0].children[0].set_name("answer");
            let reparsed = SerializedFile::from_bytes(file.save().unwrap()).unwrap();
            assert_eq!(
                reparsed.read_object_value(42).unwrap().get("answer"),
                Some(&Value::Int(7))
            );
            assert_eq!(
                reparsed.types[0].node_info_handler.as_ref().unwrap().hash,
                [10; 16]
            );
            assert!(
                reparsed.ref_types[0]
                    .node_info_handler
                    .as_ref()
                    .unwrap()
                    .info
                    .is_none()
            );
            file.ref_types[0].tree = Some(TypeTree::default());
            assert!(file.save().unwrap_err().to_string().contains("disagree"));
        }
    }

    #[test]
    fn format_26_nested_shared_trees_resolve_and_round_trip_in_both_byte_orders() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let record = raw_tree_record(order, 10, 19, &[(0, 32, 0)], &[[1; 16]]);
            let shared = vec![
                raw_tree_record(order, 1, 19, &[(0, 32, 0)], &[[2; 16]]),
                raw_tree_record(order, 2, 19, &[(0, 0, 0), (1, 0, 0)], &[]),
            ];
            let mut file = SerializedFile::from_bytes(raw_modern_file(
                26,
                order,
                &record,
                Some(&record),
                &shared,
            ))
            .unwrap();
            assert_eq!(
                file.read_object_value(42).unwrap().get("value"),
                Some(&Value::Int(7))
            );
            assert_eq!(
                file.ref_types[0].tree.as_ref().unwrap().nodes[0]
                    .children
                    .len(),
                1
            );
            let saved = file.save().unwrap();
            let reparsed = SerializedFile::from_bytes(saved.clone()).unwrap();
            assert_eq!(reparsed.save().unwrap(), saved);
            assert_eq!(
                reparsed.types[0].tree.as_ref().unwrap().nodes[0]
                    .children
                    .len(),
                1
            );
            // Resolved children must not be duplicated into a shared reference's
            // wire blob. The original node-info tree still contains only the root.
            assert!(
                reparsed.types[0]
                    .node_info_handler
                    .as_ref()
                    .unwrap()
                    .info
                    .as_ref()
                    .unwrap()
                    .tree
                    .nodes[0]
                    .children
                    .is_empty()
            );
            file.shared_subtrees[1].info.as_mut().unwrap().tree.nodes[0].children[0]
                .set_name("shared_answer");
            let edited = SerializedFile::from_bytes(file.save().unwrap()).unwrap();
            assert_eq!(
                edited.read_object_value(42).unwrap().get("shared_answer"),
                Some(&Value::Int(7))
            );
        }
    }

    #[test]
    fn malformed_shared_tree_references_and_expansion_limits_are_rejected() {
        let order = ByteOrder::Little;
        let root = raw_tree_record(order, 10, 19, &[(0, 32, 0)], &[[1; 16]]);
        let cycle = vec![
            raw_tree_record(order, 1, 19, &[(0, 32, 0)], &[[2; 16]]),
            raw_tree_record(order, 2, 19, &[(0, 32, 0)], &[[1; 16]]),
        ];
        let cases = [
            (root.clone(), Vec::new(), "hash is missing"),
            (
                raw_tree_record(order, 10, 19, &[(0, 32, 1)], &[[1; 16]]),
                Vec::new(),
                "index 1 is out of range",
            ),
            (
                raw_tree_record(order, 10, 18, &[(0, 32, 0)], &[[1; 16]]),
                Vec::new(),
                "no reference index",
            ),
            (root.clone(), cycle, "cyclic"),
        ];
        for (record, shared, expected) in cases {
            let error =
                SerializedFile::from_bytes(raw_modern_file(26, order, &record, None, &shared))
                    .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
        let shared = vec![raw_tree_record(order, 1, 19, &[(0, 0, 0), (1, 0, 0)], &[])];
        let duplicate = vec![shared[0].clone(), shared[0].clone()];
        assert!(
            SerializedFile::from_bytes(raw_modern_file(26, order, &root, None, &duplicate))
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
        let branching = raw_tree_record(
            order,
            10,
            19,
            &[(0, 0, 0), (1, 32, 0), (1, 32, 0)],
            &[[1; 16]],
        );
        let limits = Limits {
            max_type_tree_nodes: 4,
            ..Limits::default()
        };
        let bytes = raw_modern_file(26, order, &branching, None, &shared);
        assert!(matches!(
            SerializedFile::from_bytes_with_limits(bytes, limits),
            Err(Error::LimitExceeded { .. })
        ));
        let depth_limited = Limits {
            max_type_tree_depth: 1,
            ..Limits::default()
        };
        let bytes = raw_modern_file(26, order, &branching, None, &shared);
        assert!(matches!(
            SerializedFile::from_bytes_with_limits(bytes, depth_limited),
            Err(Error::LimitExceeded { .. })
        ));
        let bytes = raw_modern_file(26, order, &root, None, &shared);
        let shallow = SerializedFile::from_bytes_with_limits(bytes, depth_limited).unwrap();
        assert_eq!(
            shallow.types[0].tree.as_ref().unwrap().nodes[0].children[0].level,
            1
        );
        let empty = vec![raw_empty_tree_record(order, 1)];
        let limits = Limits {
            max_type_tree_depth: 0,
            ..Limits::default()
        };
        let file = SerializedFile::from_bytes_with_limits(
            raw_modern_file(26, order, &root, None, &empty),
            limits,
        )
        .unwrap();
        assert!(
            file.types[0].tree.as_ref().unwrap().nodes[0]
                .children
                .is_empty()
        );
    }

    #[test]
    fn shared_tree_alias_chains_have_an_independent_recursion_bound() {
        let order = ByteOrder::Little;
        let record = raw_tree_record(order, 10, 19, &[(0, 32, 0)], &[1u128.to_le_bytes()]);
        let shared: Vec<_> = (1u128..=514)
            .map(|index| {
                let mut record =
                    raw_tree_record(order, 0, 19, &[(0, 32, 0)], &[(index + 1).to_le_bytes()]);
                record[..16].copy_from_slice(&index.to_le_bytes());
                record
            })
            .collect();
        let limits = Limits {
            max_type_tree_depth: 0,
            ..Limits::default()
        };
        let error = SerializedFile::from_bytes_with_limits(
            raw_modern_file(26, order, &record, None, &shared),
            limits,
        )
        .unwrap_err();
        assert!(matches!(error, Error::LimitExceeded { .. }));
        assert!(error.to_string().contains("recursion"));
    }

    #[test]
    fn type_tree_record_sizes_and_hash_counts_are_bounded() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let record = raw_tree_record(order, 10, 19, &[(0, 0, 0), (1, 0, 0)], &[]);
            let actual_size = u32::try_from(record.len() - 20).unwrap();
            for bad_size in [1, 7, actual_size - 4, actual_size + 4] {
                let mut damaged = record.clone();
                let bytes = match order {
                    ByteOrder::Little => bad_size.to_le_bytes(),
                    ByteOrder::Big => bad_size.to_be_bytes(),
                };
                damaged[16..20].copy_from_slice(&bytes);
                // Extra bytes mimic a following valid record. A short length may
                // never borrow its data to complete this record's reference count.
                damaged.extend_from_slice(&[0; 24]);
                let mut reader = Reader::new(&damaged, order);
                assert!(TypeTreeNodeInfoHandler::read(&mut reader, &Limits::default()).is_err());
                assert_eq!(reader.pos(), u64::from(bad_size) + 20);
            }
            let refs = raw_tree_record(order, 10, 19, &[(0, 0, 0)], &[[1; 16], [2; 16]]);
            let limits = Limits {
                max_collection_len: 1,
                ..Limits::default()
            };
            assert!(matches!(
                TypeTreeNodeInfoHandler::read(&mut Reader::new(&refs, order), &limits),
                Err(Error::LimitExceeded { .. })
            ));
            let limits = Limits {
                max_input_size: 8,
                ..Limits::default()
            };
            assert!(matches!(
                TypeTreeNodeInfoHandler::read(&mut Reader::new(&record, order), &limits),
                Err(Error::LimitExceeded { .. })
            ));
            let mut damaged = record.clone();
            damaged[20] ^= 1;
            assert!(
                TypeTreeNodeInfoHandler::read(
                    &mut Reader::new(&damaged, order),
                    &Limits::default()
                )
                .unwrap_err()
                .to_string()
                .contains("magic")
            );
        }
    }

    #[test]
    fn parses_and_rebuilds_minimal_v22() {
        let bytes = minimal_v22();
        let file = SerializedFile::from_bytes(bytes).unwrap();
        assert_eq!(file.version, 22);
        assert_eq!(file.unity_version, "2022.3.62f2");
        assert_eq!(file.target_platform, BuildTarget::ANDROID);
        assert!(!file.enable_type_tree);
        assert!(file.objects.is_empty());

        let saved = file.save().unwrap();
        let reparsed = SerializedFile::from_bytes(saved).unwrap();
        assert_eq!(reparsed.version, 22);
        assert_eq!(reparsed.unity_version, "2022.3.62f2");
        assert_eq!(
            reparsed.header.file_size as usize,
            reparsed.raw_bytes().len()
        );
    }

    #[test]
    fn rejects_truncated_object_table() {
        let mut bytes = minimal_v22();
        let metadata_start = 48;
        let mut reader = Reader::new(&bytes[metadata_start..], ByteOrder::Little);
        reader.read_cstring().unwrap();
        reader.skip(5).unwrap();
        reader.skip(4).unwrap();
        let object_count_offset = metadata_start + reader.pos() as usize;
        bytes[object_count_offset..object_count_offset + 4].copy_from_slice(&1i32.to_le_bytes());
        assert!(SerializedFile::from_bytes(bytes).is_err());
    }

    #[test]
    fn platform_update_round_trips_through_rebuild() {
        let file = SerializedFile::from_bytes(minimal_v22()).unwrap();
        let saved = file.with_target_platform(20).unwrap();
        let reparsed = SerializedFile::from_bytes(saved).unwrap();
        assert_eq!(reparsed.target_platform, BuildTarget::WEB_GL);
    }

    #[test]
    fn object_lookup_handles_sorted_and_publicly_reordered_tables() {
        let mut file = SerializedFile::from_bytes(minimal_v22()).unwrap();
        file.objects = vec![lookup_object(1), lookup_object(2), lookup_object(3)];
        assert_eq!(file.object(2).map(|object| object.path_id), Some(2));

        file.objects.swap(0, 2);
        assert_eq!(file.object(1).map(|object| object.path_id), Some(1));
        file.object_mut(2).unwrap().class_id = 28;
        assert_eq!(file.object(2).map(|object| object.class_id), Some(28));

        file.objects = vec![lookup_object(2), lookup_object(1), lookup_object(2)];
        file.objects.get_mut(2).unwrap().class_id = 99;
        assert_eq!(file.object(2).map(|object| object.class_id), Some(0));
        file.object_mut(2).unwrap().class_id = 28;
        assert_eq!(file.objects.first().map(|object| object.class_id), Some(28));
    }

    #[test]
    fn parsing_reuses_the_input_allocation() {
        let bytes = minimal_v22();
        let source_pointer = bytes.as_ptr();
        let file = SerializedFile::from_bytes(bytes).unwrap();
        assert_eq!(file.raw_bytes().as_ptr(), source_pointer);
    }

    #[test]
    fn parsing_can_share_a_range_of_parent_storage() {
        let bytes = minimal_v22_with_object();
        let start = 7usize;
        let mut storage = vec![0xa5; start];
        storage.extend_from_slice(&bytes);
        storage.extend_from_slice(&[0x5a; 3]);
        let storage = Arc::new(storage);
        let expected_pointer = storage.as_ptr().wrapping_add(start);
        let file = SerializedFile::from_shared_range(
            Arc::clone(&storage),
            start..start + bytes.len(),
            Limits::default(),
        )
        .unwrap();
        assert_eq!(file.raw_bytes(), bytes);
        assert_eq!(file.raw_bytes().as_ptr(), expected_pointer);
        let object = file.objects.first().unwrap();
        assert_eq!(object.path_id, 42);
        assert_eq!(object.raw_data().unwrap(), &[42]);

        let saved = file.save().unwrap();
        let reparsed = SerializedFile::from_bytes(saved).unwrap();
        assert_eq!(reparsed.objects.first().unwrap().raw_data().unwrap(), &[42]);
    }

    #[test]
    fn object_order_avoids_an_index_for_sorted_tables_and_stabilizes_duplicates() {
        let sorted = vec![lookup_object(1), lookup_object(2), lookup_object(3)];
        assert!(build_object_order(&sorted).unwrap().is_none());

        let reordered = vec![
            lookup_object(3),
            lookup_object(1),
            lookup_object(1),
            lookup_object(2),
        ];
        assert_eq!(
            build_object_order(&reordered).unwrap().unwrap(),
            vec![1, 2, 3, 0]
        );
    }
}
