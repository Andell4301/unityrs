//! TPK fallback for files built without serialized TypeTrees.
//!
//! Built-in class trees are selected by class ID and Unity version from an
//! embedded TPK type-tree package, `resources/lzma.tpk`.

use super::error::{Error, Result};
use super::limits::Limits;
use super::reader::{ByteOrder, Reader};
use super::typetree::{Node, TypeTree};
use super::version::UnityVersion;
use once_cell::sync::Lazy;
use std::collections::HashMap;

const EMBEDDED_TPK: &[u8] = include_bytes!("resources/lzma.tpk");
const TPK_MAGIC: u32 = 0x2A4B_5054; // b"TPK*" as little-endian u32
const TPK_VERSIONS: [u8; 2] = [1, 2];

static TPK_DB: Lazy<std::result::Result<TypeTreeDatabase, String>> =
    Lazy::new(|| TypeTreeDatabase::from_tpk(EMBEDDED_TPK).map_err(|e| e.to_string()));

/// A parsed TPK type-tree database.
#[derive(Debug)]
pub struct TypeTreeDatabase {
    classes: Vec<TpkClassInformation>,
    class_indices: HashMap<i32, usize>,
    common_strings: TpkCommonStrings,
    latest_common_strings: Option<HashMap<u32, u16>>,
    nodes: Vec<TpkUnityNode>,
    strings: Vec<String>,
    limits: Limits,
}

impl TypeTreeDatabase {
    pub fn from_tpk(data: &[u8]) -> Result<Self> {
        Self::from_tpk_with_limits(data, &Limits::default())
    }

    /// Parses a TPK database under the supplied resource limits.
    pub fn from_tpk_with_limits(data: &[u8], limits: &Limits) -> Result<Self> {
        if data.len() > limits.max_input_size {
            return Err(Error::limit(
                "TPK input size",
                data.len(),
                limits.max_input_size,
            ));
        }
        let (version, decompressed) = read_tpk_payload(data, limits)?;
        Self::from_payload(&decompressed, version, limits)
    }

    pub fn lookup_type_tree(
        &self,
        class_id: i32,
        unity_version: &UnityVersion,
    ) -> Result<Option<TypeTree>> {
        self.lookup_type_tree_packed(class_id, unity_version.packed())
    }

    pub fn lookup_type_tree_str(
        &self,
        class_id: i32,
        unity_version: &str,
    ) -> Result<Option<TypeTree>> {
        let Some(version) = unity_version_key(unity_version) else {
            return Ok(None);
        };
        self.lookup_type_tree_packed(class_id, version)
    }

    pub fn lookup_common_string(
        &self,
        offset: u32,
        unity_version: Option<&UnityVersion>,
    ) -> Option<&str> {
        self.lookup_common_string_packed(offset, unity_version.map(UnityVersion::packed))
    }

    pub fn available_class_ids(&self) -> Result<Vec<i32>> {
        let mut ids = Vec::new();
        try_reserve(&mut ids, self.classes.len(), "TPK class IDs")?;
        for class in &self.classes {
            ids.push(class.id);
        }
        Ok(ids)
    }
}

pub fn embedded_database() -> Result<&'static TypeTreeDatabase> {
    TPK_DB
        .as_ref()
        .map_err(|error| Error::parse(format!("failed to load embedded TPK database: {error}")))
}

pub const fn embedded_tpk_bytes() -> &'static [u8] {
    EMBEDDED_TPK
}

/// Resolves a release TypeTree from the embedded database.
pub fn lookup_type_tree(class_id: i32, unity_version: &str) -> Result<Option<TypeTree>> {
    let version = match unity_version_key(unity_version) {
        Some(v) => v,
        None => return Ok(None),
    };

    embedded_database()?.lookup_type_tree_packed(class_id, version)
}

pub fn lookup_type_tree_for_version(
    class_id: i32,
    unity_version: &UnityVersion,
) -> Result<Option<TypeTree>> {
    embedded_database()?.lookup_type_tree(class_id, unity_version)
}

/// Looks up a common string. `None` selects the newest version map.
pub fn lookup_common_string(
    offset: u32,
    unity_version: Option<&UnityVersion>,
) -> Result<Option<&'static str>> {
    Ok(embedded_database()?.lookup_common_string(offset, unity_version))
}

pub fn available_class_ids() -> Result<Vec<i32>> {
    embedded_database()?.available_class_ids()
}

impl TypeTreeDatabase {
    fn from_payload(data: &[u8], tpk_version: u8, limits: &Limits) -> Result<Self> {
        let mut r = Reader::new(data, ByteOrder::Little);

        let _creation_time = r.read_i64()?;

        let version_count = read_count(&mut r, "TPK version count", limits.max_collection_len)?;
        ensure_minimum_bytes(&r, version_count, 8, "TPK versions")?;
        r.skip(checked_mul(version_count, 8, "TPK version bytes")?)?;

        let class_count = read_count(&mut r, "TPK class count", limits.max_collection_len)?;
        ensure_minimum_bytes(&r, class_count, 8, "TPK classes")?;
        let mut classes = Vec::new();
        try_reserve(&mut classes, class_count, "TPK classes")?;
        for _ in 0..class_count {
            classes.push(TpkClassInformation::read(&mut r, limits)?);
        }
        let mut class_indices = HashMap::new();
        class_indices
            .try_reserve(classes.len())
            .map_err(|_| Error::Allocation {
                kind: "TPK class index",
                requested: classes.len(),
            })?;
        for (index, class) in classes.iter().enumerate() {
            class_indices.entry(class.id).or_insert(index);
        }

        let common_strings = TpkCommonStrings::read(&mut r, tpk_version, limits)?;

        let node_count = read_count(&mut r, "TPK node count", limits.max_type_tree_nodes)?;
        ensure_minimum_bytes(&r, node_count, 17, "TPK nodes")?;
        let mut nodes = Vec::new();
        try_reserve(&mut nodes, node_count, "TPK nodes")?;
        for _ in 0..node_count {
            nodes.push(TpkUnityNode::read(&mut r, limits)?);
        }

        let string_count = read_count(&mut r, "TPK string count", limits.max_collection_len)?;
        ensure_minimum_bytes(&r, string_count, 1, "TPK strings")?;
        let mut strings = Vec::new();
        try_reserve(&mut strings, string_count, "TPK strings")?;
        for _ in 0..string_count {
            strings.push(read_var_string(&mut r, limits)?);
        }
        let latest_common_strings = common_strings.latest_lookup(&strings)?;

        Ok(Self {
            classes,
            class_indices,
            common_strings,
            latest_common_strings,
            nodes,
            strings,
            limits: *limits,
        })
    }

    fn lookup_type_tree_packed(&self, class_id: i32, version: u64) -> Result<Option<TypeTree>> {
        let Some(class_info) = self
            .class_indices
            .get(&class_id)
            .and_then(|index| self.classes.get(*index))
        else {
            return Ok(None);
        };
        let Some(class) = class_info.for_version(version) else {
            return Ok(None);
        };
        let root = class.release_root_node.or(class.editor_root_node);
        let Some(root_index) = root else {
            return Ok(None);
        };
        let initial_path_capacity = self
            .limits
            .max_type_tree_depth
            .saturating_add(1)
            .min(self.nodes.len())
            .min(64);
        let mut path = Vec::new();
        try_reserve(
            &mut path,
            initial_path_capacity,
            "TPK TypeTree traversal path",
        )?;
        let mut output_index = 0usize;
        let root = self.build_node(usize::from(root_index), 0, &mut output_index, &mut path)?;
        let mut roots = Vec::new();
        try_reserve(&mut roots, 1, "TPK TypeTree roots")?;
        roots.push(root);
        Ok(Some(TypeTree { nodes: roots }))
    }

    fn build_node(
        &self,
        index: usize,
        level: usize,
        output_index: &mut usize,
        path: &mut Vec<usize>,
    ) -> Result<Node> {
        if level > self.limits.max_type_tree_depth {
            return Err(Error::limit(
                "TPK TypeTree depth",
                level,
                self.limits.max_type_tree_depth,
            ));
        }
        if *output_index >= self.limits.max_type_tree_nodes {
            return Err(Error::limit(
                "TPK TypeTree output nodes",
                output_index.saturating_add(1),
                self.limits.max_type_tree_nodes,
            ));
        }
        if path.contains(&index) {
            return Err(Error::parse(format!(
                "TPK node graph contains a cycle at node {index}"
            )));
        }
        path.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "TPK TypeTree traversal path",
            requested: path.len().saturating_add(1),
        })?;
        path.push(index);
        let node = self
            .nodes
            .get(index)
            .ok_or_else(|| Error::parse(format!("TPK node index {index} out of range")))?;
        let type_name = self.strings.get(node.type_name as usize).ok_or_else(|| {
            Error::parse(format!(
                "TPK type string index {} out of range",
                node.type_name
            ))
        })?;
        let type_name = try_clone_string(type_name, "TPK TypeTree type name")?;
        let name = self.strings.get(node.name as usize).ok_or_else(|| {
            Error::parse(format!("TPK name string index {} out of range", node.name))
        })?;
        let name = try_clone_string(name, "TPK TypeTree field name")?;

        let current_index =
            i32::try_from(*output_index).map_err(|_| Error::Overflow("TPK output node index"))?;
        *output_index = output_index
            .checked_add(1)
            .ok_or(Error::Overflow("TPK output node index"))?;
        let mut children = Vec::new();
        children
            .try_reserve_exact(node.sub_nodes.len())
            .map_err(|_| Error::Allocation {
                kind: "TPK child nodes",
                requested: node.sub_nodes.len(),
            })?;
        for child_index in &node.sub_nodes {
            let child_level = level
                .checked_add(1)
                .ok_or(Error::Overflow("TPK TypeTree depth"))?;
            children.push(self.build_node(
                usize::from(*child_index),
                child_level,
                output_index,
                path,
            )?);
        }
        path.pop();

        Ok(Node {
            type_name,
            name,
            byte_size: node.byte_size,
            meta_flags: node.meta_flag as i32,
            children,
            level,
            version: i32::from(node.version),
            type_flags: i32::from(node.type_flags),
            index: Some(current_index),
            meta_flags_present: true,
            ..Node::default()
        })
    }

    fn lookup_common_string_packed(&self, offset: u32, version: Option<u64>) -> Option<&str> {
        if version.is_none()
            && let Some(string_index) = self
                .latest_common_strings
                .as_ref()
                .and_then(|lookup| lookup.get(&offset))
        {
            return self
                .strings
                .get(usize::from(*string_index))
                .map(String::as_str);
        }
        match &self.common_strings {
            TpkCommonStrings::V1 {
                versions,
                string_indices,
            } => {
                let count = select_version(versions, version)
                    .map_or(string_indices.len(), |value| usize::from(*value));
                let mut current_offset = 0u32;
                for string_index in string_indices.iter().take(count) {
                    let string = self.strings.get(usize::from(*string_index))?;
                    if current_offset == offset {
                        return Some(string);
                    }
                    current_offset = current_offset
                        .checked_add(u32::try_from(string.len()).ok()?)?
                        .checked_add(1)?;
                }
                None
            }
            TpkCommonStrings::V2 { versions } => {
                let entries = select_version(versions, version)?;
                let string_index = entries
                    .iter()
                    .find(|(entry_offset, _)| u32::from(*entry_offset) == offset)
                    .map(|(_, string_index)| *string_index)?;
                self.strings
                    .get(usize::from(string_index))
                    .map(String::as_str)
            }
        }
    }
}

#[derive(Debug)]
enum TpkCommonStrings {
    V1 {
        versions: Vec<(u64, u8)>,
        string_indices: Vec<u16>,
    },
    V2 {
        versions: Vec<(u64, Vec<(u16, u16)>)>,
    },
}

impl TpkCommonStrings {
    fn read(reader: &mut Reader<'_>, tpk_version: u8, limits: &Limits) -> Result<Self> {
        let version_count = read_count(
            reader,
            "TPK common string version count",
            limits.max_collection_len,
        )?;
        match tpk_version {
            1 => {
                ensure_minimum_bytes(reader, version_count, 9, "TPK common string versions")?;
                let mut versions = Vec::new();
                try_reserve(&mut versions, version_count, "TPK common string versions")?;
                for _ in 0..version_count {
                    versions.push((reader.read_u64()?, reader.read_u8()?));
                }
                let index_count = read_count(
                    reader,
                    "TPK common string index count",
                    limits.max_collection_len,
                )?;
                ensure_minimum_bytes(reader, index_count, 2, "TPK common string indices")?;
                let mut string_indices = Vec::new();
                try_reserve(
                    &mut string_indices,
                    index_count,
                    "TPK common string indices",
                )?;
                for _ in 0..index_count {
                    string_indices.push(reader.read_u16()?);
                }
                Ok(Self::V1 {
                    versions,
                    string_indices,
                })
            }
            2 => {
                ensure_minimum_bytes(reader, version_count, 12, "TPK common string versions")?;
                let mut versions = Vec::new();
                try_reserve(&mut versions, version_count, "TPK common string versions")?;
                for _ in 0..version_count {
                    let version = reader.read_u64()?;
                    let entry_count = read_count(
                        reader,
                        "TPK common string entry count",
                        limits.max_collection_len,
                    )?;
                    ensure_minimum_bytes(reader, entry_count, 4, "TPK common string entries")?;
                    let mut entries = Vec::new();
                    try_reserve(&mut entries, entry_count, "TPK common string entries")?;
                    for _ in 0..entry_count {
                        entries.push((reader.read_u16()?, reader.read_u16()?));
                    }
                    versions.push((version, entries));
                }
                Ok(Self::V2 { versions })
            }
            other => Err(Error::unsupported(format!("TPK version {other}"))),
        }
    }

    fn latest_lookup(&self, strings: &[String]) -> Result<Option<HashMap<u32, u16>>> {
        let mut lookup = HashMap::new();
        match self {
            Self::V1 {
                versions,
                string_indices,
            } => {
                let count = versions
                    .last()
                    .map_or(string_indices.len(), |(_, count)| usize::from(*count));
                lookup.try_reserve(count).map_err(|_| Error::Allocation {
                    kind: "TPK latest common string lookup",
                    requested: count,
                })?;
                let mut offset = 0u32;
                for string_index in string_indices.iter().take(count) {
                    let Some(string) = strings.get(usize::from(*string_index)) else {
                        return Ok(None);
                    };
                    lookup.entry(offset).or_insert(*string_index);
                    offset = offset
                        .checked_add(
                            u32::try_from(string.len())
                                .map_err(|_| Error::Overflow("TPK common string length"))?,
                        )
                        .and_then(|value| value.checked_add(1))
                        .ok_or(Error::Overflow("TPK common string offset"))?;
                }
            }
            Self::V2 { versions } => {
                let Some((_, entries)) = versions.last() else {
                    return Ok(Some(lookup));
                };
                lookup
                    .try_reserve(entries.len())
                    .map_err(|_| Error::Allocation {
                        kind: "TPK latest common string lookup",
                        requested: entries.len(),
                    })?;
                for (offset, string_index) in entries {
                    lookup.entry(u32::from(*offset)).or_insert(*string_index);
                }
            }
        }
        Ok(Some(lookup))
    }
}

fn select_version<T>(entries: &[(u64, T)], requested: Option<u64>) -> Option<&T> {
    match requested {
        Some(requested) => entries
            .iter()
            .take_while(|(version, _)| *version <= requested)
            .last()
            .map(|(_, value)| value),
        None => entries.last().map(|(_, value)| value),
    }
}

#[derive(Debug)]
struct TpkClassInformation {
    id: i32,
    versions: Vec<(u64, Option<TpkUnityClass>)>,
}

impl TpkClassInformation {
    fn read(r: &mut Reader<'_>, limits: &Limits) -> Result<Self> {
        let id = r.read_i32()?;
        let count = read_count(r, "TPK class version count", limits.max_collection_len)?;
        ensure_minimum_bytes(r, count, 9, "TPK class versions")?;
        let mut versions = Vec::new();
        try_reserve(&mut versions, count, "TPK class versions")?;
        for _ in 0..count {
            let version = r.read_u64()?;
            let has_class = r.read_u8()? != 0;
            let class = if has_class {
                Some(TpkUnityClass::read(r)?)
            } else {
                None
            };
            versions.push((version, class));
        }
        Ok(Self { id, versions })
    }

    fn for_version(&self, version: u64) -> Option<&TpkUnityClass> {
        let mut selected: Option<&TpkUnityClass> = None;
        for (entry_version, class) in &self.versions {
            if version >= *entry_version {
                selected = class.as_ref();
            } else {
                break;
            }
        }
        selected
    }
}

#[derive(Debug)]
struct TpkUnityClass {
    #[allow(dead_code)]
    name: u16,
    #[allow(dead_code)]
    base: u16,
    #[allow(dead_code)]
    flags: u8,
    editor_root_node: Option<u16>,
    release_root_node: Option<u16>,
}

impl TpkUnityClass {
    const HAS_EDITOR_ROOT_NODE: u8 = 64;
    const HAS_RELEASE_ROOT_NODE: u8 = 128;

    fn read(r: &mut Reader<'_>) -> Result<Self> {
        let name = r.read_u16()?;
        let base = r.read_u16()?;
        let flags = r.read_u8()?;
        let editor_root_node = if flags & Self::HAS_EDITOR_ROOT_NODE != 0 {
            Some(r.read_u16()?)
        } else {
            None
        };
        let release_root_node = if flags & Self::HAS_RELEASE_ROOT_NODE != 0 {
            Some(r.read_u16()?)
        } else {
            None
        };
        Ok(Self {
            name,
            base,
            flags,
            editor_root_node,
            release_root_node,
        })
    }
}

#[derive(Debug)]
struct TpkUnityNode {
    type_name: u16,
    name: u16,
    byte_size: i32,
    #[allow(dead_code)]
    version: i16,
    #[allow(dead_code)]
    type_flags: u8,
    meta_flag: u32,
    sub_nodes: Vec<u16>,
}

impl TpkUnityNode {
    fn read(r: &mut Reader<'_>, limits: &Limits) -> Result<Self> {
        let type_name = r.read_u16()?;
        let name = r.read_u16()?;
        let byte_size = r.read_i32()?;
        let version = r.read_i16()?;
        let type_flags = r.read_u8()?;
        let meta_flag = r.read_u32()?;
        let sub_node_count = usize::from(r.read_u16()?);
        if sub_node_count > limits.max_type_tree_nodes {
            return Err(Error::limit(
                "TPK child node count",
                sub_node_count,
                limits.max_type_tree_nodes,
            ));
        }
        ensure_minimum_bytes(r, sub_node_count, 2, "TPK child node indices")?;
        let mut sub_nodes = Vec::new();
        try_reserve(&mut sub_nodes, sub_node_count, "TPK child node indices")?;
        for _ in 0..sub_node_count {
            sub_nodes.push(r.read_u16()?);
        }
        Ok(Self {
            type_name,
            name,
            byte_size,
            version,
            type_flags,
            meta_flag,
            sub_nodes,
        })
    }
}

fn read_tpk_payload(data: &[u8], limits: &Limits) -> Result<(u8, Vec<u8>)> {
    let mut r = Reader::new(data, ByteOrder::Little);
    let magic = r.read_u32()?;
    if magic != TPK_MAGIC {
        return Err(Error::parse("invalid TPK magic bytes"));
    }

    let version = r.read_u8()?;
    if !TPK_VERSIONS.contains(&version) {
        return Err(Error::parse(format!("unsupported TPK version {version}")));
    }

    let compression_type = r.read_u8()?;
    let data_type = r.read_u8()?;
    let _reserved_byte = r.read_u8()?;
    let _reserved_u32 = r.read_u32()?;
    let compressed_size =
        usize::try_from(r.read_u32()?).map_err(|_| Error::Overflow("TPK compressed size"))?;
    let uncompressed_size =
        usize::try_from(r.read_u32()?).map_err(|_| Error::Overflow("TPK uncompressed size"))?;
    if compressed_size > limits.max_input_size {
        return Err(Error::limit(
            "TPK compressed size",
            compressed_size,
            limits.max_input_size,
        ));
    }
    if uncompressed_size > limits.max_decompressed_size {
        return Err(Error::limit(
            "TPK uncompressed size",
            uncompressed_size,
            limits.max_decompressed_size,
        ));
    }
    let compressed = r.read_slice(compressed_size)?;

    if data_type != 0 {
        return Err(Error::parse(format!(
            "embedded TPK data type {data_type} is not TypeTreeInformation"
        )));
    }

    let payload = match compression_type {
        0 => {
            if compressed.len() != uncompressed_size {
                return Err(Error::parse(format!(
                    "uncompressed TPK payload has {} bytes; expected {uncompressed_size}",
                    compressed.len()
                )));
            }
            try_copy_bytes(compressed, "TPK uncompressed payload")
        }
        1 => crate::compression::decompress_block(
            compressed,
            uncompressed_size,
            crate::compression::Compression::Lz4,
            limits.max_decompressed_size,
        ),
        2 => decompress_lzma(compressed, uncompressed_size, limits.max_decompressed_size),
        3 => crate::compression::decompress_brotli(compressed, limits.max_decompressed_size)
            .and_then(|bytes| {
                if bytes.len() == uncompressed_size {
                    Ok(bytes)
                } else {
                    Err(Error::parse(format!(
                        "Brotli TPK payload has {} bytes; expected {uncompressed_size}",
                        bytes.len()
                    )))
                }
            }),
        other => Err(Error::unsupported(format!(
            "embedded TPK compression type {other}"
        ))),
    }?;
    Ok((version, payload))
}

fn decompress_lzma(data: &[u8], expected: usize, max_output_size: usize) -> Result<Vec<u8>> {
    if data.len() < 5 {
        return Err(Error::parse("TPK LZMA data too short"));
    }

    // TPK stores raw LZMA as properties plus compressed bytes. lzma-rs also
    // expects the unpacked size, which comes from the TPK header.
    let (properties, payload) = data
        .split_at_checked(5)
        .ok_or_else(|| Error::parse("TPK LZMA data too short"))?;
    let framed_capacity = data
        .len()
        .checked_add(8)
        .ok_or(Error::Overflow("TPK LZMA frame size"))?;
    let mut framed = Vec::new();
    framed
        .try_reserve_exact(framed_capacity)
        .map_err(|_| Error::Allocation {
            kind: "TPK LZMA frame",
            requested: framed_capacity,
        })?;
    framed.extend_from_slice(properties);
    framed.extend_from_slice(
        &u64::try_from(expected)
            .map_err(|_| Error::Overflow("TPK LZMA expected size"))?
            .to_le_bytes(),
    );
    framed.extend_from_slice(payload);

    crate::compression::decompress_unity_lzma(&framed, expected, max_output_size)
}

fn read_var_string(r: &mut Reader<'_>, limits: &Limits) -> Result<String> {
    let mut shift = 0u32;
    let mut len = 0u64;
    loop {
        let b = r.read_u8()?;
        let part = u64::from(b & 0x7f)
            .checked_shl(shift)
            .ok_or_else(|| Error::parse("TPK varint string length overflow"))?;
        len = len
            .checked_add(part)
            .ok_or_else(|| Error::parse("TPK varint string length overflow"))?;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            return Err(Error::parse("TPK varint string length too large"));
        }
    }

    let len = usize::try_from(len).map_err(|_| Error::Overflow("TPK string length"))?;
    if len > limits.max_string_size {
        return Err(Error::limit(
            "TPK string length",
            len,
            limits.max_string_size,
        ));
    }
    let bytes = r.read_bytes(len)?;
    String::from_utf8(bytes).map_err(Error::Utf8)
}

fn read_count(r: &mut Reader<'_>, field: &'static str, max: usize) -> Result<usize> {
    let value = r.read_i32()?;
    if value < 0 {
        return Err(Error::parse(format!("{field} was negative: {value}")));
    }
    let value = usize::try_from(value).map_err(|_| Error::Overflow(field))?;
    if value > max {
        return Err(Error::limit(field, value, max));
    }
    Ok(value)
}

fn checked_mul(a: usize, b: usize, field: &str) -> Result<usize> {
    a.checked_mul(b)
        .ok_or_else(|| Error::parse(format!("{field} overflow")))
}

fn ensure_minimum_bytes(
    reader: &Reader<'_>,
    count: usize,
    bytes_per_item: usize,
    field: &str,
) -> Result<()> {
    let needed = checked_mul(count, bytes_per_item, field)?;
    if needed > reader.remaining() {
        return Err(Error::NotEnoughData {
            offset: reader.pos(),
            need: needed,
            have: reader.remaining(),
        });
    }
    Ok(())
}

fn try_reserve<T>(values: &mut Vec<T>, count: usize, kind: &'static str) -> Result<()> {
    values
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation {
            kind,
            requested: count,
        })
}

fn try_copy_bytes(data: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    try_reserve(&mut bytes, data.len(), kind)?;
    bytes.extend_from_slice(data);
    Ok(bytes)
}

fn try_clone_string(value: &str, kind: &'static str) -> Result<String> {
    let mut output = String::new();
    output
        .try_reserve_exact(value.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: value.len(),
        })?;
    output.push_str(value);
    Ok(output)
}

fn unity_version_key(version: &str) -> Option<u64> {
    let version = version.trim();
    if version.is_empty() || version == "0.0.0" {
        return None;
    }

    let mut parts = version.splitn(3, '.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let rest = parts.next()?;

    let build_digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if build_digits_len == 0 {
        return None;
    }
    let build = rest[..build_digits_len].parse::<u64>().ok()?;
    let suffix = &rest[build_digits_len..];

    let (version_type, type_number) = if suffix.is_empty() {
        (3u64, 0u64) // x.y.z with no release-type suffix is treated as final (f)
    } else {
        let mut chars = suffix.chars();
        let type_char = chars.next()?;
        let version_type = match type_char.to_ascii_lowercase() {
            'a' => 0,
            'b' => 1,
            'c' => 2,
            'f' => 3,
            'p' => 4,
            'x' => 5,
            _ => 255,
        };
        let digits_len = chars
            .as_str()
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let digits = chars.as_str().get(..digits_len)?;
        let type_number = if digits.is_empty() {
            0
        } else {
            digits.parse::<u64>().ok()?
        };
        (version_type, type_number)
    };

    Some((major << 48) | (minor << 32) | (build << 16) | (version_type << 8) | type_number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uncompressed_tpk(payload: &[u8]) -> Vec<u8> {
        let payload_len = u32::try_from(payload.len()).expect("test payload fits in a TPK");
        let mut data = Vec::new();
        data.extend_from_slice(&TPK_MAGIC.to_le_bytes());
        data.extend_from_slice(&[2, 0, 0, 0]);
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&payload_len.to_le_bytes());
        data.extend_from_slice(&payload_len.to_le_bytes());
        data.extend_from_slice(payload);
        data
    }

    fn empty_payload() -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&0i64.to_le_bytes());
        payload.extend_from_slice(&0i32.to_le_bytes());
        payload.extend_from_slice(&0i32.to_le_bytes());
        payload.extend_from_slice(&0i32.to_le_bytes());
        payload.extend_from_slice(&0i32.to_le_bytes());
        payload.extend_from_slice(&0i32.to_le_bytes());
        payload
    }

    #[test]
    fn version_key_packs_components_and_defaults_to_final() {
        assert_eq!(
            unity_version_key("2022.3.62f2"),
            Some((2022u64 << 48) | (3u64 << 32) | (62u64 << 16) | (3u64 << 8) | 2u64)
        );
        assert_eq!(unity_version_key("5.0.0"), Some((5u64 << 48) | (3u64 << 8)));
    }

    #[test]
    fn embedded_tpk_has_texture2d() {
        let tree = lookup_type_tree(28, "2022.3.62f2")
            .expect("TPK loads")
            .expect("Texture2D typetree exists");
        let root = tree.root().expect("root");
        assert_eq!(root.type_name, "Texture2D");
        assert!(root.children.iter().any(|child| child.name == "m_Name"));
        assert!(root.index.is_some());
    }

    #[test]
    fn embedded_tpk_exposes_current_common_strings_and_classes() {
        assert_eq!(
            lookup_common_string(0, None).expect("TPK loads"),
            Some("AABB")
        );
        let ids = available_class_ids().expect("TPK loads");
        assert!(ids.contains(&28));
        assert!(ids.len() > 300);
    }

    #[test]
    fn embedded_tpk_builds_hot_lookup_indices() {
        let database = embedded_database().expect("TPK loads");
        assert_eq!(database.class_indices.len(), database.classes.len());
        assert!(
            database
                .latest_common_strings
                .as_ref()
                .is_some_and(|lookup| !lookup.is_empty())
        );
    }

    #[test]
    fn v1_latest_common_lookup_respects_the_latest_version_count() {
        let common = TpkCommonStrings::V1 {
            versions: vec![(1, 1)],
            string_indices: vec![0, 1],
        };
        let strings = vec!["first".to_owned(), "trailing".to_owned()];
        let lookup = common.latest_lookup(&strings).unwrap().unwrap();
        assert_eq!(lookup.len(), 1);
        assert_eq!(lookup.get(&0), Some(&0));
    }

    #[test]
    fn caller_owned_database_matches_embedded_lookup() {
        let database = TypeTreeDatabase::from_tpk(embedded_tpk_bytes()).expect("TPK parses");
        let version = UnityVersion::parse("2022.3.62f2").expect("version parses");
        let tree = database
            .lookup_type_tree(28, &version)
            .expect("lookup succeeds")
            .expect("Texture2D exists");
        assert_eq!(
            tree.root().map(|node| node.type_name.as_str()),
            Some("Texture2D")
        );
        assert_eq!(database.lookup_common_string(0, None), Some("AABB"));
    }

    #[test]
    fn caller_limits_bound_tpk_input_and_decompressed_payload() {
        let data = uncompressed_tpk(&empty_payload());
        let mut limits = Limits::conservative();
        limits.max_input_size = data.len() - 1;
        let input_error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
            .expect_err("input limit is enforced");
        assert!(matches!(input_error, Error::LimitExceeded { .. }));

        limits.max_input_size = data.len();
        limits.max_decompressed_size = empty_payload().len() - 1;
        let output_error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
            .expect_err("decompressed limit is enforced");
        assert!(matches!(output_error, Error::LimitExceeded { .. }));
    }

    #[test]
    fn collection_count_is_bounded_before_reservation() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&0i64.to_le_bytes());
        payload.extend_from_slice(&0i32.to_le_bytes());
        payload.extend_from_slice(&2i32.to_le_bytes());
        let data = uncompressed_tpk(&payload);
        let mut limits = Limits::conservative();
        limits.max_collection_len = 1;
        let error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
            .expect_err("class count limit is enforced");
        assert!(matches!(error, Error::LimitExceeded { .. }));
    }

    #[test]
    fn impossible_count_is_rejected_from_remaining_bytes() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&0i64.to_le_bytes());
        payload.extend_from_slice(&0i32.to_le_bytes());
        payload.extend_from_slice(&100i32.to_le_bytes());
        let data = uncompressed_tpk(&payload);
        let mut limits = Limits::conservative();
        limits.max_collection_len = 100;
        let error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
            .expect_err("truncated class list is rejected before reserving");
        assert!(matches!(error, Error::NotEnoughData { .. }));
    }

    #[test]
    fn varint_strings_obey_string_limit() {
        let mut payload = empty_payload();
        payload.truncate(payload.len() - 4);
        payload.extend_from_slice(&1i32.to_le_bytes());
        payload.push(5);
        payload.extend_from_slice(b"hello");
        let data = uncompressed_tpk(&payload);
        let mut limits = Limits::conservative();
        limits.max_string_size = 4;
        let error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
            .expect_err("string limit is enforced");
        assert!(matches!(error, Error::LimitExceeded { .. }));
    }
}
