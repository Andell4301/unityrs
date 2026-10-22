//! TypeTree metadata and lossless dynamic object codecs.

use crate::common_strings;
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::reader::{ByteOrder, Reader};
use crate::reference::PPtr;
use crate::value::{Field, UnityString, Value};
use crate::writer::Writer;
use indexmap::IndexMap;
use std::collections::HashMap;

const ALIGN_BYTES: i32 = 0x4000;
const MAX_CODEC_RECURSION_DEPTH: usize = 512;
const SHARED_SUBTREE: i32 = 0x20;

/// One TypeTree node.
///
/// Raw type and name bytes are authoritative when present, so invalid UTF-8
/// round-trips unchanged. The `String` fields remain for API compatibility.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Node {
    pub type_name: String,
    pub name: String,
    pub byte_size: i32,
    pub meta_flags: i32,
    pub children: Vec<Node>,
    pub level: usize,
    pub version: i32,
    pub type_flags: i32,
    pub variable_count: Option<i32>,
    pub index: Option<i32>,
    pub meta_flags_present: bool,
    pub ref_type_hash: Option<u64>,
    pub type_name_bytes: Option<Vec<u8>>,
    pub name_bytes: Option<Vec<u8>>,
    pub type_string_offset: Option<u32>,
    pub name_string_offset: Option<u32>,
}

impl Node {
    pub fn new(type_name: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            type_name: type_name.into(),
            name: name.into(),
            ..Self::default()
        }
    }

    pub fn is_aligned(&self) -> bool {
        self.meta_flags & ALIGN_BYTES != 0
    }

    pub fn type_bytes(&self) -> &[u8] {
        self.type_name_bytes
            .as_deref()
            .unwrap_or(self.type_name.as_bytes())
    }

    pub fn name_bytes(&self) -> &[u8] {
        self.name_bytes.as_deref().unwrap_or(self.name.as_bytes())
    }

    pub fn type_is(&self, name: &str) -> bool {
        self.type_bytes() == name.as_bytes()
    }

    pub fn name_is(&self, name: &str) -> bool {
        self.name_bytes() == name.as_bytes()
    }

    pub fn set_type_name(&mut self, value: impl Into<UnityString>) {
        let (text, original) = split_unity_string(value.into());
        self.type_name = text;
        self.type_name_bytes = Some(original);
        self.type_string_offset = None;
    }

    pub fn set_name(&mut self, value: impl Into<UnityString>) {
        let (text, original) = split_unity_string(value.into());
        self.name = text;
        self.name_bytes = Some(original);
        self.name_string_offset = None;
    }

    /// Renders this node and its descendants as indented text, one line per
    /// node, indented two spaces per level and starting at two spaces for this
    /// node.
    ///
    /// Each line reads `<type> <name> // ByteSize{..}, Index{..}, Version{..},
    /// TypeFlags{..}, MetaFlag{..}`, with the byte size in hexadecimal and
    /// `None` in place of an absent index or meta flag.
    pub fn dump_structure(&self) -> String {
        let mut output = String::new();
        dump_node_structure(self, "  ", &mut output);
        output
    }

    /// Converts this node to a single JSON object carrying `m_Level`, `m_Type`,
    /// `m_Name`, `m_ByteSize`, `m_Version` and `m_TypeFlags`, with its
    /// descendants nested under `m_Children`. `m_VariableCount`, `m_Index`,
    /// `m_MetaFlag` and `m_RefTypeHash` are emitted only when this node carries
    /// them.
    ///
    /// `m_Level` counts up from this node's own cached level, whereas
    /// [`TypeTree::to_json_value`] recomputes it from position, starting at 0
    /// for every root.
    pub fn to_json_value(&self) -> serde_json::Value {
        node_to_json_value(self, self.level)
    }
}

fn split_unity_string(value: UnityString) -> (String, Vec<u8>) {
    let original = value.into_bytes();
    let text = String::from_utf8_lossy(&original).into_owned();
    (text, original)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeTree {
    pub nodes: Vec<Node>,
}

/// A versioned `mhtt` TypeTree record used by SerializedFile format 23+.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTreeNodeInfo {
    /// Blob layout version, independent of the enclosing SerializedFile version.
    pub version: u32,
    pub tree: TypeTree,
    pub ref_hashes: Vec<[u8; 16]>,
}

/// A hashed, optionally empty TypeTree record from SerializedFile format 23+.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTreeNodeInfoHandler {
    pub hash: [u8; 16],
    pub info: Option<TypeTreeNodeInfo>,
}

impl TypeTreeNodeInfoHandler {
    /// Reads one size-delimited record without consuming a following record.
    pub fn read(reader: &mut Reader<'_>, limits: &Limits) -> Result<Self> {
        let hash = reader.read_bytes_fixed::<16>()?;
        let size = usize::try_from(reader.read_u32()?)
            .map_err(|_| Error::Overflow("TypeTree record size"))?;
        if size == 0 {
            return Ok(Self { hash, info: None });
        }
        if size > limits.max_input_size {
            return Err(Error::limit(
                "TypeTree record size",
                size,
                limits.max_input_size,
            ));
        }
        let mut record = Reader::new(reader.read_slice(size)?, reader.order);
        if record.read_bytes_fixed::<4>()? != *b"mhtt" {
            return Err(Error::parse("invalid TypeTree record magic"));
        }
        let version = u32::try_from(record.read_i32()?)
            .map_err(|_| Error::parse("negative TypeTree record version"))?;
        let tree = read_blob(&mut record, version, limits)?;
        let count = usize::try_from(record.read_u32()?)
            .map_err(|_| Error::Overflow("TypeTree reference hash count"))?;
        if count > limits.max_collection_len {
            return Err(Error::limit(
                "TypeTree reference hashes",
                count,
                limits.max_collection_len,
            ));
        }
        let bytes = count
            .checked_mul(16)
            .ok_or(Error::Overflow("TypeTree reference hashes"))?;
        if bytes > record.remaining() {
            return Err(Error::NotEnoughData {
                offset: record.pos(),
                need: bytes,
                have: record.remaining(),
            });
        }
        let mut ref_hashes = Vec::new();
        ref_hashes
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation {
                kind: "TypeTree reference hashes",
                requested: count,
            })?;
        for _ in 0..count {
            ref_hashes.push(record.read_bytes_fixed::<16>()?);
        }
        require_consumed(&record, "TypeTree record")?;
        Ok(Self {
            hash,
            info: Some(TypeTreeNodeInfo {
                version,
                tree,
                ref_hashes,
            }),
        })
    }

    pub fn write(&self, writer: &mut Writer, limits: &Limits) -> Result<()> {
        self.write_with_tree(writer, None, limits)
    }

    pub(crate) fn write_with_tree(
        &self,
        writer: &mut Writer,
        tree: Option<&TypeTree>,
        limits: &Limits,
    ) -> Result<()> {
        writer.write_bytes(&self.hash)?;
        let size_offset = writer.position();
        writer.write_u32(0)?;
        let Some(info) = &self.info else {
            return Ok(());
        };
        let start = writer.position();
        writer.write_bytes(b"mhtt")?;
        writer.write_i32(
            i32::try_from(info.version).map_err(|_| Error::Overflow("TypeTree record version"))?,
        )?;
        write_blob(writer, tree.unwrap_or(&info.tree), info.version, limits)?;
        if info.ref_hashes.len() > limits.max_collection_len {
            return Err(Error::limit(
                "TypeTree reference hashes",
                info.ref_hashes.len(),
                limits.max_collection_len,
            ));
        }
        writer.write_u32(
            u32::try_from(info.ref_hashes.len())
                .map_err(|_| Error::Overflow("TypeTree reference hash count"))?,
        )?;
        for hash in &info.ref_hashes {
            writer.write_bytes(hash)?;
        }
        let end = writer.position();
        let size = end
            .checked_sub(start)
            .ok_or(Error::Overflow("TypeTree record size"))?;
        if size > limits.max_input_size {
            return Err(Error::limit(
                "TypeTree record size",
                size,
                limits.max_input_size,
            ));
        }
        writer.seek(size_offset)?;
        writer
            .write_u32(u32::try_from(size).map_err(|_| Error::Overflow("TypeTree record size"))?)?;
        writer.seek(end)
    }
}

impl TypeTree {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn root(&self) -> Option<&Node> {
        self.nodes.first()
    }

    /// Imports TypeTree node JSON in either shape: a flat array where depth is
    /// carried by `m_Level`, or nested nodes linked by `m_Children`. A
    /// top-level object is read as a single nested root, and an outer `nodes`
    /// (or `Nodes`) member is unwrapped first.
    ///
    /// Unity's `m_`-prefixed field names work, as do their snake_case and
    /// camelCase aliases, so dumps written by UnityPy or TypeTreeGeneratorAPI
    /// load unchanged.
    pub fn from_json(data: &str) -> Result<Self> {
        Self::from_json_with_limits(data, &Limits::default())
    }

    /// Imports TypeTree node JSON as [`Self::from_json`] does, under
    /// caller-supplied [`Limits`] instead of the defaults.
    pub fn from_json_with_limits(data: &str, limits: &Limits) -> Result<Self> {
        if data.len() > limits.max_input_size {
            return Err(Error::limit(
                "TypeTree JSON input",
                data.len(),
                limits.max_input_size,
            ));
        }
        let value: serde_json::Value = serde_json::from_str(data)
            .map_err(|error| Error::parse(format!("invalid TypeTree JSON: {error}")))?;
        type_tree_from_json_value(&value, limits)
    }

    /// Renders every root with the [`Node::dump_structure`] layout, separating
    /// consecutive roots with a blank line.
    pub fn dump_structure(&self) -> String {
        let mut output = String::new();
        for (index, root) in self.nodes.iter().enumerate() {
            if index != 0 {
                output.push('\n');
            }
            dump_node_structure(root, "  ", &mut output);
        }
        output
    }

    /// Serializes the nested node objects accepted by [`Self::from_json`] to a
    /// JSON string.
    pub fn to_json_string(&self) -> Result<String> {
        serde_json::to_string(&self.to_json_value())
            .map_err(|error| Error::parse(format!("failed to encode TypeTree JSON: {error}")))
    }

    /// Pretty-printed variant of [`Self::to_json_string`].
    pub fn to_json_string_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(&self.to_json_value())
            .map_err(|error| Error::parse(format!("failed to encode TypeTree JSON: {error}")))
    }

    /// Returns the roots as nested node objects, each node's descendants
    /// hanging from its `m_Children` array.
    ///
    /// `m_Level` is recomputed from the current hierarchy, starting at 0 for
    /// every root, rather than taken from the cached level; see
    /// [`Self::to_flat_json_value`] for the flat form.
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.nodes
                .iter()
                .map(|node| node_to_json_value(node, 0))
                .collect(),
        )
    }

    /// Returns every node in depth-first order as one flat array, with depth
    /// carried by `m_Level` and counted from 0 at each root.
    ///
    /// Each entry still embeds its own recursive `m_Children` array, so a
    /// subtree appears both inside its parent's entry and again as entries of
    /// its own later in the list.
    pub fn to_flat_json_value(&self) -> serde_json::Value {
        let mut output = Vec::new();
        for root in &self.nodes {
            append_flat_node_json(root, 0, &mut output);
        }
        serde_json::Value::Array(output)
    }
}

fn dump_node_structure(node: &Node, indent: &str, output: &mut String) {
    if !output.is_empty() {
        output.push('\n');
    }
    let byte_size = if node.byte_size < 0 {
        format!("-{:X}", node.byte_size.unsigned_abs())
    } else {
        format!("{:X}", node.byte_size)
    };
    let index = node
        .index
        .map_or_else(|| "None".to_owned(), |value| value.to_string());
    let meta_flags = if node.meta_flags_present {
        node.meta_flags.to_string()
    } else {
        "None".to_owned()
    };
    output.push_str(indent);
    output.push_str(&node.type_name);
    output.push(' ');
    output.push_str(&node.name);
    output.push_str(" // ByteSize{");
    output.push_str(&byte_size);
    output.push_str("}, Index{");
    output.push_str(&index);
    output.push_str("}, Version{");
    output.push_str(&node.version.to_string());
    output.push_str("}, TypeFlags{");
    output.push_str(&node.type_flags.to_string());
    output.push_str("}, MetaFlag{");
    output.push_str(&meta_flags);
    output.push('}');

    let mut child_indent = String::with_capacity(indent.len().saturating_add(2));
    child_indent.push_str(indent);
    child_indent.push_str("  ");
    for child in &node.children {
        dump_node_structure(child, &child_indent, output);
    }
}

fn node_to_json_value(node: &Node, level: usize) -> serde_json::Value {
    let mut value = serde_json::Map::new();
    value.insert("m_Level".to_owned(), serde_json::Value::from(level));
    value.insert(
        "m_Type".to_owned(),
        serde_json::Value::String(String::from_utf8_lossy(node.type_bytes()).into_owned()),
    );
    value.insert(
        "m_Name".to_owned(),
        serde_json::Value::String(String::from_utf8_lossy(node.name_bytes()).into_owned()),
    );
    value.insert(
        "m_ByteSize".to_owned(),
        serde_json::Value::from(node.byte_size),
    );
    value.insert(
        "m_Version".to_owned(),
        serde_json::Value::from(node.version),
    );
    value.insert(
        "m_Children".to_owned(),
        serde_json::Value::Array(
            node.children
                .iter()
                .map(|child| node_to_json_value(child, level.saturating_add(1)))
                .collect(),
        ),
    );
    value.insert(
        "m_TypeFlags".to_owned(),
        serde_json::Value::from(node.type_flags),
    );
    if let Some(variable_count) = node.variable_count {
        value.insert(
            "m_VariableCount".to_owned(),
            serde_json::Value::from(variable_count),
        );
    }
    if let Some(index) = node.index {
        value.insert("m_Index".to_owned(), serde_json::Value::from(index));
    }
    if node.meta_flags_present {
        value.insert(
            "m_MetaFlag".to_owned(),
            serde_json::Value::from(node.meta_flags),
        );
    }
    if let Some(hash) = node.ref_type_hash {
        value.insert("m_RefTypeHash".to_owned(), serde_json::Value::from(hash));
    }
    serde_json::Value::Object(value)
}

fn append_flat_node_json(node: &Node, level: usize, output: &mut Vec<serde_json::Value>) {
    output.push(node_to_json_value(node, level));
    for child in &node.children {
        append_flat_node_json(child, level.saturating_add(1), output);
    }
}

fn type_tree_from_json_value(value: &serde_json::Value, limits: &Limits) -> Result<TypeTree> {
    let value = value
        .get("nodes")
        .or_else(|| value.get("Nodes"))
        .unwrap_or(value);
    match value {
        serde_json::Value::Array(nodes) => {
            if nodes.len() > limits.max_type_tree_nodes {
                return Err(Error::limit(
                    "TypeTree JSON node",
                    nodes.len(),
                    limits.max_type_tree_nodes,
                ));
            }
            if nodes.is_empty() {
                return Ok(TypeTree::default());
            }
            let has_recursive_children = nodes.iter().any(|node| {
                json_member(node, &["m_Children", "children"])
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|children| !children.is_empty())
            });
            if has_recursive_children {
                let mut roots = Vec::new();
                roots
                    .try_reserve_exact(nodes.len())
                    .map_err(|_| Error::Allocation {
                        kind: "TypeTree JSON roots",
                        requested: nodes.len(),
                    })?;
                let mut count = 0usize;
                for node in nodes {
                    roots.push(parse_nested_json_node(node, 0, &mut count, limits)?);
                }
                Ok(TypeTree { nodes: roots })
            } else {
                let mut flat = Vec::new();
                flat.try_reserve_exact(nodes.len())
                    .map_err(|_| Error::Allocation {
                        kind: "TypeTree JSON nodes",
                        requested: nodes.len(),
                    })?;
                let mut previous_level = 0usize;
                for (position, value) in nodes.iter().enumerate() {
                    let level =
                        json_usize_member(value, &["m_Level", "level"])?.unwrap_or(position.min(1));
                    validate_blob_level(position, level, previous_level, limits)?;
                    previous_level = level;
                    flat.push((level, parse_json_node(value, level, limits)?));
                }
                build_tree(flat)
            }
        }
        serde_json::Value::Object(_) => {
            let mut count = 0usize;
            Ok(TypeTree {
                nodes: vec![parse_nested_json_node(value, 0, &mut count, limits)?],
            })
        }
        _ => Err(Error::parse(
            "TypeTree JSON must be a node object or node array",
        )),
    }
}

fn parse_nested_json_node(
    value: &serde_json::Value,
    depth: usize,
    count: &mut usize,
    limits: &Limits,
) -> Result<Node> {
    if depth > limits.max_type_tree_depth {
        return Err(Error::limit(
            "TypeTree JSON depth",
            depth,
            limits.max_type_tree_depth,
        ));
    }
    *count = count
        .checked_add(1)
        .ok_or(Error::Overflow("TypeTree JSON node count"))?;
    if *count > limits.max_type_tree_nodes {
        return Err(Error::limit(
            "TypeTree JSON node",
            *count,
            limits.max_type_tree_nodes,
        ));
    }
    let mut node = parse_json_node(value, depth, limits)?;
    let children = json_member(value, &["m_Children", "children"])
        .map(|children| {
            children
                .as_array()
                .ok_or_else(|| Error::parse("TypeTree JSON m_Children is not an array"))
        })
        .transpose()?
        .map(Vec::as_slice)
        .unwrap_or_default();
    node.children
        .try_reserve_exact(children.len())
        .map_err(|_| Error::Allocation {
            kind: "TypeTree JSON child nodes",
            requested: children.len(),
        })?;
    let child_depth = depth
        .checked_add(1)
        .ok_or(Error::Overflow("TypeTree JSON depth"))?;
    for child in children {
        node.children
            .push(parse_nested_json_node(child, child_depth, count, limits)?);
    }
    Ok(node)
}

fn parse_json_node(
    value: &serde_json::Value,
    fallback_level: usize,
    limits: &Limits,
) -> Result<Node> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::parse("TypeTree JSON node is not an object"))?;
    let type_name = json_string_member(value, &["m_Type", "type", "type_name"])?
        .ok_or_else(|| Error::parse("TypeTree JSON node has no m_Type"))?;
    let name = json_string_member(value, &["m_Name", "name"])?
        .ok_or_else(|| Error::parse("TypeTree JSON node has no m_Name"))?;
    if type_name.len() > limits.max_string_size {
        return Err(Error::limit(
            "TypeTree JSON type name",
            type_name.len(),
            limits.max_string_size,
        ));
    }
    if name.len() > limits.max_string_size {
        return Err(Error::limit(
            "TypeTree JSON field name",
            name.len(),
            limits.max_string_size,
        ));
    }
    let level = json_usize_member(value, &["m_Level", "level"])?.unwrap_or(fallback_level);
    if level > limits.max_type_tree_depth {
        return Err(Error::limit(
            "TypeTree JSON depth",
            level,
            limits.max_type_tree_depth,
        ));
    }
    let meta_flags_present = object.contains_key("m_MetaFlag")
        || object.contains_key("meta_flags")
        || object.contains_key("metaFlags");
    Ok(Node {
        type_name: try_clone_string(type_name, "TypeTree JSON type name")?,
        name: try_clone_string(name, "TypeTree JSON field name")?,
        byte_size: json_i32_member(value, &["m_ByteSize", "byte_size", "byteSize"])?.unwrap_or(0),
        meta_flags: json_i32_member(value, &["m_MetaFlag", "meta_flags", "metaFlags"])?
            .unwrap_or(0),
        children: Vec::new(),
        level,
        version: json_i32_member(value, &["m_Version", "version"])?.unwrap_or(0),
        type_flags: json_i32_member(value, &["m_TypeFlags", "type_flags", "typeFlags"])?
            .unwrap_or(0),
        variable_count: json_i32_member(
            value,
            &["m_VariableCount", "variable_count", "variableCount"],
        )?,
        index: json_i32_member(value, &["m_Index", "index"])?,
        meta_flags_present,
        ref_type_hash: json_u64_member(value, &["m_RefTypeHash", "ref_type_hash", "refTypeHash"])?,
        type_name_bytes: None,
        name_bytes: None,
        type_string_offset: None,
        name_string_offset: None,
    })
}

fn json_member<'a>(value: &'a serde_json::Value, names: &[&str]) -> Option<&'a serde_json::Value> {
    names.iter().find_map(|name| value.get(*name))
}

fn json_string_member<'a>(value: &'a serde_json::Value, names: &[&str]) -> Result<Option<&'a str>> {
    json_member(value, names)
        .map(|item| {
            item.as_str()
                .ok_or_else(|| Error::parse(format!("TypeTree JSON {} is not a string", names[0])))
        })
        .transpose()
}

fn json_i32_member(value: &serde_json::Value, names: &[&str]) -> Result<Option<i32>> {
    let Some(item) = json_member(value, names) else {
        return Ok(None);
    };
    let number = item
        .as_i64()
        .ok_or_else(|| Error::parse(format!("TypeTree JSON {} is not an integer", names[0])))?;
    i32::try_from(number)
        .map(Some)
        .map_err(|_| Error::Overflow("TypeTree JSON signed field"))
}

fn json_usize_member(value: &serde_json::Value, names: &[&str]) -> Result<Option<usize>> {
    let Some(item) = json_member(value, names) else {
        return Ok(None);
    };
    let number = item.as_u64().ok_or_else(|| {
        Error::parse(format!(
            "TypeTree JSON {} is not an unsigned integer",
            names[0]
        ))
    })?;
    usize::try_from(number)
        .map(Some)
        .map_err(|_| Error::Overflow("TypeTree JSON level"))
}

fn json_u64_member(value: &serde_json::Value, names: &[&str]) -> Result<Option<u64>> {
    let Some(item) = json_member(value, names) else {
        return Ok(None);
    };
    if let Some(number) = item.as_u64() {
        return Ok(Some(number));
    }
    let Some(number) = item.as_str() else {
        return Err(Error::parse(format!(
            "TypeTree JSON {} is not an unsigned integer",
            names[0]
        )));
    };
    number
        .parse::<u64>()
        .map(Some)
        .map_err(|error| Error::parse(format!("invalid TypeTree JSON {}: {error}", names[0])))
}

#[derive(Debug)]
struct BlobNode {
    version: i32,
    level: usize,
    type_flags: i32,
    type_offset: u32,
    name_offset: u32,
    byte_size: i32,
    index: i32,
    meta_flags: i32,
    ref_type_hash: Option<u64>,
}

/// Reads a modern blob TypeTree from the reader's current position.
pub fn read_blob(
    reader: &mut Reader<'_>,
    format_version: u32,
    limits: &Limits,
) -> Result<TypeTree> {
    let node_count = reader.read_count("TypeTree node", limits.max_type_tree_nodes)?;
    let string_buffer_size = reader.read_count("TypeTree string buffer", limits.max_string_size)?;
    let node_size = if format_version >= 19 {
        32usize
    } else {
        24usize
    };
    let node_bytes = node_count
        .checked_mul(node_size)
        .ok_or(Error::Overflow("TypeTree blob node bytes"))?;
    let required = node_bytes
        .checked_add(string_buffer_size)
        .ok_or(Error::Overflow("TypeTree blob size"))?;
    if reader.remaining() < required {
        return Err(Error::NotEnoughData {
            offset: reader.pos(),
            need: required,
            have: reader.remaining(),
        });
    }

    let mut raw_nodes = Vec::new();
    raw_nodes
        .try_reserve_exact(node_count)
        .map_err(|error| Error::parse(format!("unable to allocate TypeTree nodes: {error}")))?;
    let mut previous_level = 0usize;
    for position in 0..node_count {
        let version = i32::from(reader.read_i16()?);
        let level = usize::from(reader.read_u8()?);
        let raw = BlobNode {
            version,
            level,
            type_flags: i32::from(reader.read_u8()?),
            type_offset: reader.read_u32()?,
            name_offset: reader.read_u32()?,
            byte_size: reader.read_i32()?,
            index: reader.read_i32()?,
            meta_flags: reader.read_i32()?,
            ref_type_hash: if format_version >= 19 {
                Some(reader.read_u64()?)
            } else {
                None
            },
        };
        validate_blob_level(position, raw.level, previous_level, limits)?;
        previous_level = raw.level;
        raw_nodes.push(raw);
    }

    let string_buffer = reader.read_slice(string_buffer_size)?;
    let mut flat = Vec::new();
    flat.try_reserve_exact(node_count)
        .map_err(|error| Error::parse(format!("unable to allocate TypeTree nodes: {error}")))?;
    for raw in raw_nodes {
        let (type_name, type_name_bytes) =
            resolve_blob_string(raw.type_offset, string_buffer, limits)?;
        let (name, name_bytes) = resolve_blob_string(raw.name_offset, string_buffer, limits)?;
        let level = raw.level;
        flat.push((
            level,
            Node {
                type_name,
                name,
                byte_size: raw.byte_size,
                meta_flags: raw.meta_flags,
                children: Vec::new(),
                level,
                version: raw.version,
                type_flags: raw.type_flags,
                variable_count: None,
                index: Some(raw.index),
                meta_flags_present: true,
                ref_type_hash: raw.ref_type_hash,
                type_name_bytes: Some(type_name_bytes),
                name_bytes: Some(name_bytes),
                type_string_offset: Some(raw.type_offset),
                name_string_offset: Some(raw.name_offset),
            },
        ));
    }
    build_tree(flat)
}

fn validate_blob_level(
    position: usize,
    level: usize,
    previous_level: usize,
    limits: &Limits,
) -> Result<()> {
    if level > limits.max_type_tree_depth {
        return Err(Error::limit(
            "TypeTree depth",
            level,
            limits.max_type_tree_depth,
        ));
    }
    if position == 0 {
        if level != 0 {
            return Err(Error::parse(format!(
                "first TypeTree blob node has level {level}, expected 0"
            )));
        }
    } else if level > previous_level.saturating_add(1) {
        return Err(Error::parse(format!(
            "TypeTree blob level jumps from {previous_level} to {level}"
        )));
    }
    Ok(())
}

fn resolve_blob_string(
    offset: u32,
    string_buffer: &[u8],
    limits: &Limits,
) -> Result<(String, Vec<u8>)> {
    if offset & 0x8000_0000 != 0 {
        let common_offset = offset & 0x7fff_ffff;
        return match common_strings::lookup(common_offset) {
            Some(value) => Ok((
                try_clone_string(value, "TypeTree common string")?,
                copy_bytes(value.as_bytes(), "TypeTree common string bytes")?,
            )),
            None => {
                let value = common_offset.to_string();
                let bytes = copy_bytes(value.as_bytes(), "TypeTree common string bytes")?;
                Ok((value, bytes))
            }
        };
    }

    let start = usize::try_from(offset).map_err(|_| Error::Overflow("TypeTree string offset"))?;
    let tail = string_buffer.get(start..).ok_or_else(|| {
        Error::parse(format!(
            "TypeTree string offset {start} exceeds buffer size {}",
            string_buffer.len()
        ))
    })?;
    let length = tail
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| Error::parse(format!("unterminated TypeTree string at offset {start}")))?;
    if length > limits.max_string_size {
        return Err(Error::limit(
            "TypeTree string",
            length,
            limits.max_string_size,
        ));
    }
    let bytes = tail
        .get(..length)
        .ok_or_else(|| Error::parse("invalid TypeTree string range"))?;
    decode_lossless_string(bytes, "TypeTree string")
}

fn decode_lossless_string(bytes: &[u8], kind: &'static str) -> Result<(String, Vec<u8>)> {
    let original = copy_bytes(bytes, kind)?;
    let lossy = String::from_utf8_lossy(bytes);
    Ok((try_clone_string(&lossy, kind)?, original))
}

fn decode_lossless_string_owned(bytes: Vec<u8>, kind: &'static str) -> Result<(String, Vec<u8>)> {
    let text = String::from_utf8_lossy(&bytes);
    Ok((try_clone_string(&text, kind)?, bytes))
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

pub(crate) fn clone_tree_with_limits(tree: &TypeTree, limits: &Limits) -> Result<TypeTree> {
    let mut state = TreeExpansion {
        shared: None,
        active: Vec::new(),
        nodes: 0,
        limits,
    };
    Ok(TypeTree {
        nodes: state.children(&tree.nodes, &[], 0)?,
    })
}

pub(crate) fn resolve_shared_tree(
    tree: &TypeTree,
    hashes: &[[u8; 16]],
    shared: &HashMap<[u8; 16], &TypeTreeNodeInfoHandler>,
    limits: &Limits,
) -> Result<TypeTree> {
    let mut state = TreeExpansion {
        shared: Some(shared),
        active: Vec::new(),
        nodes: 0,
        limits,
    };
    Ok(TypeTree {
        nodes: state.children(&tree.nodes, hashes, 0)?,
    })
}

struct TreeExpansion<'a> {
    shared: Option<&'a HashMap<[u8; 16], &'a TypeTreeNodeInfoHandler>>,
    active: Vec<[u8; 16]>,
    nodes: usize,
    limits: &'a Limits,
}

impl TreeExpansion<'_> {
    fn check_depth(&self, depth: usize) -> Result<()> {
        if depth > self.limits.max_type_tree_depth {
            return Err(Error::limit(
                "shared TypeTree depth",
                depth,
                self.limits.max_type_tree_depth,
            ));
        }
        // Alias roots do not add levels to the expanded tree, but still use
        // stack frames while resolving. Bound that separately from tree depth.
        let stack_depth = depth
            .checked_add(self.active.len())
            .ok_or(Error::Overflow("shared TypeTree recursion"))?;
        if stack_depth > MAX_CODEC_RECURSION_DEPTH {
            return Err(Error::limit(
                "shared TypeTree recursion",
                stack_depth,
                MAX_CODEC_RECURSION_DEPTH,
            ));
        }
        Ok(())
    }

    fn children(&mut self, nodes: &[Node], hashes: &[[u8; 16]], depth: usize) -> Result<Vec<Node>> {
        self.check_depth(depth)?;
        let minimum_count = self
            .nodes
            .checked_add(nodes.len())
            .ok_or(Error::Overflow("expanded TypeTree nodes"))?;
        if minimum_count > self.limits.max_type_tree_nodes {
            return Err(Error::limit(
                "expanded TypeTree nodes",
                minimum_count,
                self.limits.max_type_tree_nodes,
            ));
        }
        let mut result = Vec::new();
        result
            .try_reserve_exact(nodes.len())
            .map_err(|_| Error::Allocation {
                kind: "expanded TypeTree nodes",
                requested: nodes.len(),
            })?;
        for node in nodes {
            self.nodes = self
                .nodes
                .checked_add(1)
                .ok_or(Error::Overflow("expanded TypeTree nodes"))?;
            if self.nodes > self.limits.max_type_tree_nodes {
                return Err(Error::limit(
                    "expanded TypeTree nodes",
                    self.nodes,
                    self.limits.max_type_tree_nodes,
                ));
            }
            let children = if self.shared.is_some() && node.type_flags & SHARED_SUBTREE != 0 {
                self.shared_children(node, hashes, depth)?
            } else if node.children.is_empty() {
                Vec::new()
            } else {
                self.children(
                    &node.children,
                    hashes,
                    depth
                        .checked_add(1)
                        .ok_or(Error::Overflow("TypeTree depth"))?,
                )?
            };
            result.push(Node {
                type_name: try_clone_string(&node.type_name, "TypeTree type name")?,
                name: try_clone_string(&node.name, "TypeTree node name")?,
                byte_size: node.byte_size,
                meta_flags: node.meta_flags,
                children,
                level: depth,
                version: node.version,
                type_flags: node.type_flags,
                variable_count: node.variable_count,
                index: node.index,
                meta_flags_present: node.meta_flags_present,
                ref_type_hash: node.ref_type_hash,
                type_name_bytes: node
                    .type_name_bytes
                    .as_deref()
                    .map(|bytes| copy_bytes(bytes, "TypeTree type bytes"))
                    .transpose()?,
                name_bytes: node
                    .name_bytes
                    .as_deref()
                    .map(|bytes| copy_bytes(bytes, "TypeTree name bytes"))
                    .transpose()?,
                type_string_offset: node.type_string_offset,
                name_string_offset: node.name_string_offset,
            });
        }
        Ok(result)
    }

    fn shared_children(
        &mut self,
        node: &Node,
        hashes: &[[u8; 16]],
        depth: usize,
    ) -> Result<Vec<Node>> {
        let index = node
            .ref_type_hash
            .ok_or_else(|| Error::parse("shared TypeTree node has no reference index"))?;
        let index = usize::try_from(index)
            .map_err(|_| Error::Overflow("shared TypeTree reference index"))?;
        let hash = *hashes.get(index).ok_or_else(|| {
            Error::parse(format!(
                "shared TypeTree reference index {index} is out of range"
            ))
        })?;
        if self.active.contains(&hash) {
            return Err(Error::parse("cyclic shared TypeTree reference"));
        }
        let handler = self
            .shared
            .and_then(|shared| shared.get(&hash))
            .copied()
            .ok_or_else(|| Error::parse("shared TypeTree reference hash is missing"))?;
        let Some(info) = &handler.info else {
            return Ok(Vec::new());
        };
        let [root] = info.tree.nodes.as_slice() else {
            return Err(Error::parse(
                "shared TypeTree requires exactly one root node",
            ));
        };
        self.active.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "shared TypeTree reference stack",
            requested: self.active.len().saturating_add(1),
        })?;
        self.active.push(hash);
        self.check_depth(depth)?;
        let result = if root.type_flags & SHARED_SUBTREE != 0 {
            self.shared_children(root, &info.ref_hashes, depth)
        } else if root.children.is_empty() {
            Ok(Vec::new())
        } else {
            self.children(
                &root.children,
                &info.ref_hashes,
                depth
                    .checked_add(1)
                    .ok_or(Error::Overflow("TypeTree depth"))?,
            )
        };
        self.active.pop();
        result
    }
}

fn build_tree(flat: Vec<(usize, Node)>) -> Result<TypeTree> {
    let mut roots = Vec::new();
    let mut stack: Vec<Node> = Vec::new();
    let root_count = flat.iter().filter(|(level, _)| *level == 0).count();
    roots
        .try_reserve_exact(root_count)
        .map_err(|_| Error::Allocation {
            kind: "TypeTree roots",
            requested: root_count,
        })?;
    let stack_capacity = flat
        .iter()
        .map(|(level, _)| level.saturating_add(1))
        .max()
        .unwrap_or(0);
    stack
        .try_reserve_exact(stack_capacity)
        .map_err(|_| Error::Allocation {
            kind: "TypeTree hierarchy stack",
            requested: stack_capacity,
        })?;
    for (level, node) in flat {
        while stack.len() > level {
            let completed = stack
                .pop()
                .ok_or_else(|| Error::parse("invalid TypeTree hierarchy"))?;
            if let Some(parent) = stack.last_mut() {
                parent
                    .children
                    .try_reserve(1)
                    .map_err(|_| Error::Allocation {
                        kind: "TypeTree child nodes",
                        requested: parent.children.len().saturating_add(1),
                    })?;
                parent.children.push(completed);
            } else {
                roots.push(completed);
            }
        }
        if stack.len() != level {
            return Err(Error::parse(format!(
                "TypeTree node at level {level} has no parent"
            )));
        }
        stack.push(node);
    }
    while let Some(completed) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent
                .children
                .try_reserve(1)
                .map_err(|_| Error::Allocation {
                    kind: "TypeTree child nodes",
                    requested: parent.children.len().saturating_add(1),
                })?;
            parent.children.push(completed);
        } else {
            roots.push(completed);
        }
    }
    Ok(TypeTree { nodes: roots })
}

pub fn parse_blob(data: &[u8], format_version: u32) -> Result<TypeTree> {
    parse_blob_endian(data, format_version, ByteOrder::Little)
}

pub fn parse_blob_endian(
    data: &[u8],
    format_version: u32,
    byte_order: ByteOrder,
) -> Result<TypeTree> {
    parse_blob_with_limits(data, format_version, byte_order, &Limits::default())
}

pub fn parse_blob_with_limits(
    data: &[u8],
    format_version: u32,
    byte_order: ByteOrder,
    limits: &Limits,
) -> Result<TypeTree> {
    check_input_size(data, limits)?;
    let mut reader = Reader::new(data, byte_order);
    let tree = read_blob(&mut reader, format_version, limits)?;
    require_consumed(&reader, "TypeTree blob")?;
    Ok(tree)
}

/// Writes a modern blob TypeTree at the writer's current position.
pub fn write_blob(
    writer: &mut Writer,
    tree: &TypeTree,
    format_version: u32,
    limits: &Limits,
) -> Result<()> {
    let flat = flatten_tree(tree, limits, true)?;
    let mut string_buffer = Vec::new();
    let mut occupied_string_bytes = Vec::new();
    let mut string_offsets: HashMap<&[u8], u32> = HashMap::new();
    let mut offsets = Vec::new();
    offsets
        .try_reserve_exact(flat.len())
        .map_err(|error| Error::parse(format!("unable to allocate string offsets: {error}")))?;
    for (node, _) in &flat {
        let type_offset = allocate_blob_string(
            node.type_bytes(),
            node.type_string_offset,
            &mut string_buffer,
            &mut occupied_string_bytes,
            &mut string_offsets,
            limits,
        )?;
        let name_offset = allocate_blob_string(
            node.name_bytes(),
            node.name_string_offset,
            &mut string_buffer,
            &mut occupied_string_bytes,
            &mut string_offsets,
            limits,
        )?;
        offsets.push((type_offset, name_offset));
    }

    writer.write_i32(
        i32::try_from(flat.len()).map_err(|_| Error::Overflow("TypeTree node count"))?,
    )?;
    writer.write_i32(
        i32::try_from(string_buffer.len())
            .map_err(|_| Error::Overflow("TypeTree string buffer size"))?,
    )?;
    for ((node, level), (type_offset, name_offset)) in flat.iter().zip(offsets) {
        writer.write_i16(i16::try_from(node.version).map_err(|_| {
            Error::parse(format!("node version {} does not fit i16", node.version))
        })?)?;
        writer.write_u8(
            u8::try_from(*level)
                .map_err(|_| Error::parse(format!("TypeTree level {level} does not fit u8")))?,
        )?;
        writer.write_u8(u8::try_from(node.type_flags).map_err(|_| {
            Error::parse(format!("node type flags {} do not fit u8", node.type_flags))
        })?)?;
        writer.write_u32(type_offset)?;
        writer.write_u32(name_offset)?;
        writer.write_i32(node.byte_size)?;
        writer.write_i32(node.index.unwrap_or(0))?;
        writer.write_i32(node.meta_flags)?;
        if format_version >= 19 {
            writer.write_u64(node.ref_type_hash.unwrap_or(0))?;
        }
    }
    writer.write_bytes(&string_buffer)
}

pub fn dump_blob(tree: &TypeTree, format_version: u32, byte_order: ByteOrder) -> Result<Vec<u8>> {
    dump_blob_with_limits(tree, format_version, byte_order, &Limits::default())
}

pub fn dump_blob_with_limits(
    tree: &TypeTree,
    format_version: u32,
    byte_order: ByteOrder,
    limits: &Limits,
) -> Result<Vec<u8>> {
    let mut writer = Writer::new(byte_order);
    write_blob(&mut writer, tree, format_version, limits)?;
    if writer.len() > limits.max_input_size {
        return Err(Error::limit(
            "TypeTree blob",
            writer.len(),
            limits.max_input_size,
        ));
    }
    Ok(writer.into_inner())
}

fn allocate_blob_string<'a>(
    bytes: &'a [u8],
    preferred_offset: Option<u32>,
    string_buffer: &mut Vec<u8>,
    occupied: &mut Vec<bool>,
    string_offsets: &mut HashMap<&'a [u8], u32>,
    limits: &Limits,
) -> Result<u32> {
    if bytes.contains(&0) {
        return Err(Error::parse(
            "TypeTree string contains an interior null byte",
        ));
    }
    if bytes.len() > limits.max_string_size {
        return Err(Error::limit(
            "TypeTree string",
            bytes.len(),
            limits.max_string_size,
        ));
    }
    if let Some(offset) = preferred_offset.filter(|offset| offset & 0x8000_0000 != 0) {
        let common_offset = offset & 0x7fff_ffff;
        let resolved_matches = common_strings::lookup(common_offset).map_or_else(
            || common_offset.to_string().as_bytes() == bytes,
            |value| value.as_bytes() == bytes,
        );
        if resolved_matches {
            return Ok(offset);
        }
    }
    if let Some(offset) = preferred_offset.filter(|offset| offset & 0x8000_0000 == 0) {
        let start =
            usize::try_from(offset).map_err(|_| Error::Overflow("TypeTree string offset"))?;
        let end = start
            .checked_add(bytes.len())
            .and_then(|value| value.checked_add(1))
            .ok_or(Error::Overflow("TypeTree string buffer"))?;
        if end > limits.max_string_size {
            return Err(Error::limit(
                "TypeTree string buffer",
                end,
                limits.max_string_size,
            ));
        }
        let string_additional = end.saturating_sub(string_buffer.len());
        string_buffer
            .try_reserve_exact(string_additional)
            .map_err(|_| Error::Allocation {
                kind: "TypeTree string buffer",
                requested: string_additional,
            })?;
        let occupied_additional = end.saturating_sub(occupied.len());
        occupied
            .try_reserve_exact(occupied_additional)
            .map_err(|_| Error::Allocation {
                kind: "TypeTree string occupancy",
                requested: occupied_additional,
            })?;
        string_buffer.resize(end.max(string_buffer.len()), 0);
        occupied.resize(end.max(occupied.len()), false);
        let encoded = bytes.iter().copied().chain(std::iter::once(0));
        let target_bytes = string_buffer
            .get(start..end)
            .ok_or_else(|| Error::parse("TypeTree string buffer range disappeared"))?;
        let target_occupied = occupied
            .get(start..end)
            .ok_or_else(|| Error::parse("TypeTree string occupancy range disappeared"))?;
        let compatible = encoded
            .clone()
            .zip(target_occupied)
            .zip(target_bytes)
            .all(|((byte, &is_occupied), &stored)| !is_occupied || stored == byte);
        if compatible {
            let target_bytes = string_buffer
                .get_mut(start..end)
                .ok_or_else(|| Error::parse("TypeTree string buffer range disappeared"))?;
            let target_occupied = occupied
                .get_mut(start..end)
                .ok_or_else(|| Error::parse("TypeTree string occupancy range disappeared"))?;
            for ((stored, is_occupied), byte) in
                target_bytes.iter_mut().zip(target_occupied).zip(encoded)
            {
                *stored = byte;
                *is_occupied = true;
            }
            string_offsets
                .try_reserve(1)
                .map_err(|_| Error::Allocation {
                    kind: "TypeTree string offsets",
                    requested: string_offsets.len().saturating_add(1),
                })?;
            string_offsets.entry(bytes).or_insert(offset);
            return Ok(offset);
        }
    }
    if let Some(offset) = string_offsets.get(bytes) {
        return Ok(*offset);
    }
    let required = string_buffer
        .len()
        .checked_add(bytes.len())
        .and_then(|value| value.checked_add(1))
        .ok_or(Error::Overflow("TypeTree string buffer"))?;
    if required > limits.max_string_size {
        return Err(Error::limit(
            "TypeTree string buffer",
            required,
            limits.max_string_size,
        ));
    }
    let offset = u32::try_from(string_buffer.len())
        .map_err(|_| Error::Overflow("TypeTree string offset"))?;
    string_buffer
        .try_reserve(bytes.len().saturating_add(1))
        .map_err(|error| Error::parse(format!("unable to allocate TypeTree strings: {error}")))?;
    string_buffer.extend_from_slice(bytes);
    string_buffer.push(0);
    let occupied_additional = string_buffer.len().saturating_sub(occupied.len());
    occupied
        .try_reserve_exact(occupied_additional)
        .map_err(|_| Error::Allocation {
            kind: "TypeTree string occupancy",
            requested: occupied_additional,
        })?;
    occupied.resize(string_buffer.len(), true);
    string_offsets
        .try_reserve(1)
        .map_err(|_| Error::Allocation {
            kind: "TypeTree string offsets",
            requested: string_offsets.len().saturating_add(1),
        })?;
    string_offsets.insert(bytes, offset);
    Ok(offset)
}

fn flatten_tree<'a>(
    tree: &'a TypeTree,
    limits: &Limits,
    ignore_shared_children: bool,
) -> Result<Vec<(&'a Node, usize)>> {
    let mut flat = Vec::new();
    let mut stack = Vec::new();
    stack
        .try_reserve_exact(tree.nodes.len())
        .map_err(|_| Error::Allocation {
            kind: "TypeTree traversal stack",
            requested: tree.nodes.len(),
        })?;
    for root in tree.nodes.iter().rev() {
        stack.push((root, 0usize));
    }
    while let Some((node, depth)) = stack.pop() {
        if depth > limits.max_type_tree_depth {
            return Err(Error::limit(
                "TypeTree depth",
                depth,
                limits.max_type_tree_depth,
            ));
        }
        if flat.len() >= limits.max_type_tree_nodes {
            return Err(Error::limit(
                "TypeTree node",
                flat.len().saturating_add(1),
                limits.max_type_tree_nodes,
            ));
        }
        flat.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "flattened TypeTree nodes",
            requested: flat.len().saturating_add(1),
        })?;
        flat.push((node, depth));
        if ignore_shared_children && node.type_flags & SHARED_SUBTREE != 0 {
            continue;
        }
        stack
            .try_reserve(node.children.len())
            .map_err(|_| Error::Allocation {
                kind: "TypeTree traversal stack",
                requested: stack.len().saturating_add(node.children.len()),
            })?;
        for child in node.children.iter().rev() {
            stack.push((child, depth.saturating_add(1)));
        }
    }
    Ok(flat)
}

/// Reads the recursive TypeTree encoding used by old serialized-file versions.
pub fn read_old(reader: &mut Reader<'_>, format_version: u32, limits: &Limits) -> Result<TypeTree> {
    let mut flat = Vec::new();
    let mut remaining_at_depth = vec![1usize];
    while !remaining_at_depth.is_empty() {
        while remaining_at_depth.last() == Some(&0) {
            remaining_at_depth.pop();
        }
        if remaining_at_depth.is_empty() {
            break;
        }
        let depth = remaining_at_depth.len().saturating_sub(1);
        if depth > limits.max_type_tree_depth {
            return Err(Error::limit(
                "TypeTree depth",
                depth,
                limits.max_type_tree_depth,
            ));
        }
        if flat.len() >= limits.max_type_tree_nodes {
            return Err(Error::limit(
                "TypeTree node",
                flat.len().saturating_add(1),
                limits.max_type_tree_nodes,
            ));
        }
        let last = remaining_at_depth
            .last_mut()
            .ok_or_else(|| Error::parse("invalid legacy TypeTree traversal"))?;
        *last = last.saturating_sub(1);

        let type_name_bytes = read_cstring_bytes(reader, limits.max_string_size)?;
        let name_bytes = read_cstring_bytes(reader, limits.max_string_size)?;
        let byte_size = reader.read_i32()?;
        let variable_count = if format_version == 2 {
            Some(reader.read_i32()?)
        } else {
            None
        };
        let index = if format_version != 3 {
            Some(reader.read_i32()?)
        } else {
            None
        };
        let type_flags = reader.read_i32()?;
        let version = reader.read_i32()?;
        let (meta_flags, meta_flags_present) = if format_version != 3 {
            (reader.read_i32()?, true)
        } else {
            (0, false)
        };
        let child_count = reader.read_count("TypeTree child", limits.max_type_tree_nodes)?;
        let projected = flat
            .len()
            .checked_add(child_count)
            .ok_or(Error::Overflow("TypeTree child count"))?;
        if projected > limits.max_type_tree_nodes {
            return Err(Error::limit(
                "TypeTree node",
                projected,
                limits.max_type_tree_nodes,
            ));
        }

        let (type_name, type_name_bytes) =
            decode_lossless_string_owned(type_name_bytes, "legacy TypeTree type name")?;
        let (name, name_bytes) =
            decode_lossless_string_owned(name_bytes, "legacy TypeTree field name")?;
        flat.push((
            depth,
            Node {
                type_name,
                name,
                byte_size,
                meta_flags,
                children: Vec::new(),
                level: depth,
                version,
                type_flags,
                variable_count,
                index,
                meta_flags_present,
                ref_type_hash: None,
                type_name_bytes: Some(type_name_bytes),
                name_bytes: Some(name_bytes),
                type_string_offset: None,
                name_string_offset: None,
            },
        ));
        if child_count != 0 {
            remaining_at_depth.push(child_count);
        }
    }
    build_tree(flat)
}

pub fn parse_old(data: &[u8], format_version: u32) -> Result<TypeTree> {
    parse_old_endian(data, format_version, ByteOrder::Little)
}

pub fn parse_old_endian(
    data: &[u8],
    format_version: u32,
    byte_order: ByteOrder,
) -> Result<TypeTree> {
    parse_old_with_limits(data, format_version, byte_order, &Limits::default())
}

pub fn parse_old_with_limits(
    data: &[u8],
    format_version: u32,
    byte_order: ByteOrder,
    limits: &Limits,
) -> Result<TypeTree> {
    check_input_size(data, limits)?;
    let mut reader = Reader::new(data, byte_order);
    let tree = read_old(&mut reader, format_version, limits)?;
    require_consumed(&reader, "legacy TypeTree")?;
    Ok(tree)
}

pub fn write_old(
    writer: &mut Writer,
    tree: &TypeTree,
    format_version: u32,
    limits: &Limits,
) -> Result<()> {
    let flat = flatten_tree(tree, limits, false)?;
    if tree.nodes.len() != 1 {
        return Err(Error::parse(
            "legacy TypeTree encoding requires exactly one root node",
        ));
    }
    for (node, _) in flat {
        write_cstring_bytes(writer, node.type_bytes(), limits.max_string_size)?;
        write_cstring_bytes(writer, node.name_bytes(), limits.max_string_size)?;
        writer.write_i32(node.byte_size)?;
        if format_version == 2 {
            writer.write_i32(node.variable_count.unwrap_or(0))?;
        }
        if format_version != 3 {
            writer.write_i32(node.index.unwrap_or(0))?;
        }
        writer.write_i32(node.type_flags)?;
        writer.write_i32(node.version)?;
        if format_version != 3 {
            writer.write_i32(node.meta_flags)?;
        }
        writer.write_i32(
            i32::try_from(node.children.len())
                .map_err(|_| Error::Overflow("TypeTree child count"))?,
        )?;
    }
    Ok(())
}

pub fn dump_old(tree: &TypeTree, format_version: u32, byte_order: ByteOrder) -> Result<Vec<u8>> {
    dump_old_with_limits(tree, format_version, byte_order, &Limits::default())
}

pub fn dump_old_with_limits(
    tree: &TypeTree,
    format_version: u32,
    byte_order: ByteOrder,
    limits: &Limits,
) -> Result<Vec<u8>> {
    let mut writer = Writer::new(byte_order);
    write_old(&mut writer, tree, format_version, limits)?;
    if writer.len() > limits.max_input_size {
        return Err(Error::limit(
            "legacy TypeTree",
            writer.len(),
            limits.max_input_size,
        ));
    }
    Ok(writer.into_inner())
}

fn read_cstring_bytes(reader: &mut Reader<'_>, max_size: usize) -> Result<Vec<u8>> {
    reader.read_cstring_bytes_limited(max_size)
}

fn write_cstring_bytes(writer: &mut Writer, bytes: &[u8], max_size: usize) -> Result<()> {
    if bytes.len() > max_size {
        return Err(Error::limit("string", bytes.len(), max_size));
    }
    if bytes.contains(&0) {
        return Err(Error::parse(
            "null-terminated string contains an interior null byte",
        ));
    }
    writer.write_bytes(bytes)?;
    writer.write_u8(0)
}

fn check_input_size(data: &[u8], limits: &Limits) -> Result<()> {
    if data.len() > limits.max_input_size {
        return Err(Error::limit("input", data.len(), limits.max_input_size));
    }
    Ok(())
}

fn require_consumed(reader: &Reader<'_>, kind: &str) -> Result<()> {
    if reader.remaining() != 0 {
        return Err(Error::parse(format!(
            "{kind} left {} trailing bytes",
            reader.remaining()
        )));
    }
    Ok(())
}

/// The managed-reference type descriptor embedded in a `ReferencedObject`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ReferencedType {
    pub class: UnityString,
    pub namespace: UnityString,
    pub assembly: UnityString,
}

/// Resolves a managed-reference descriptor to its TypeTree.
pub trait ReferencedTypeResolver {
    fn resolve(&self, referenced_type: &ReferencedType) -> Option<&Node>;
}

/// Options shared by the dynamic TypeTree reader and writer.
#[derive(Clone, Copy)]
pub struct CodecOptions<'a> {
    pub limits: Limits,
    pub require_exact_consumption: bool,
    pub referenced_types: Option<&'a dyn ReferencedTypeResolver>,
}

impl Default for CodecOptions<'_> {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            require_exact_consumption: true,
            referenced_types: None,
        }
    }
}

struct ReadState<'a> {
    options: CodecOptions<'a>,
}

/// Deserializes one complete object using the root node of `tree`.
pub fn deserialize(data: &[u8], byte_order: ByteOrder, tree: &TypeTree) -> Result<Value> {
    deserialize_with_options(data, byte_order, tree, CodecOptions::default())
}

pub fn deserialize_with_limits(
    data: &[u8],
    byte_order: ByteOrder,
    tree: &TypeTree,
    limits: &Limits,
) -> Result<Value> {
    deserialize_with_options(
        data,
        byte_order,
        tree,
        CodecOptions {
            limits: *limits,
            ..CodecOptions::default()
        },
    )
}

pub fn deserialize_with_options(
    data: &[u8],
    byte_order: ByteOrder,
    tree: &TypeTree,
    options: CodecOptions<'_>,
) -> Result<Value> {
    check_input_size(data, &options.limits)?;
    if tree.nodes.len() != 1 {
        return Err(Error::parse(format!(
            "object TypeTree has {} root nodes, expected one",
            tree.nodes.len()
        )));
    }
    let root = tree
        .root()
        .ok_or_else(|| Error::parse("empty object TypeTree"))?;
    let mut reader = Reader::new(data, byte_order);
    let mut state = ReadState { options };
    let value = read_value(&mut reader, root, 0, &mut state, false, true)?;
    if options.require_exact_consumption {
        require_consumed(&reader, "TypeTree object")?;
    }
    Ok(value)
}

/// Legacy map-returning adapter.
pub fn deserialize_map(
    data: &[u8],
    byte_order: ByteOrder,
    tree: &TypeTree,
) -> Result<IndexMap<String, Value>> {
    deserialize(data, byte_order, tree)?
        .try_into_object_map()?
        .ok_or_else(|| Error::parse("object TypeTree root did not deserialize to a struct"))
}

/// Scans one complete TypeTree object for canonical `PPtr` values without
/// materializing its dynamic value tree.
///
/// `None` asks the caller to use the regular decoder. This happens when the
/// later dynamic-value traversal would hit one of its own limits; falling back
/// preserves that traversal's exact error ordering and diagnostics.
pub(crate) fn scan_pptrs_with_options(
    data: &[u8],
    byte_order: ByteOrder,
    tree: &TypeTree,
    options: CodecOptions<'_>,
) -> Result<Option<Vec<PPtr>>> {
    check_input_size(data, &options.limits)?;
    if tree.nodes.len() != 1 {
        return Err(Error::parse(format!(
            "object TypeTree has {} root nodes, expected one",
            tree.nodes.len()
        )));
    }
    let root = tree
        .root()
        .ok_or_else(|| Error::parse("empty object TypeTree"))?;
    let mut reader = Reader::new(data, byte_order);
    let mut state = PPtrScanState {
        options,
        pointers: Vec::new(),
        pointer_limit_exceeded: false,
    };
    let scanned = scan_value(&mut reader, root, 0, &mut state, false, true)?;
    if options.require_exact_consumption {
        require_consumed(&reader, "TypeTree object")?;
    }
    if state.pointer_limit_exceeded
        || scanned.stats.count > options.limits.max_array_len
        || scanned.stats.max_depth > options.limits.max_type_tree_depth
    {
        return Ok(None);
    }
    Ok(Some(state.pointers))
}

struct PPtrScanState<'a> {
    options: CodecOptions<'a>,
    pointers: Vec<PPtr>,
    pointer_limit_exceeded: bool,
}

#[derive(Clone, Copy)]
enum ScannedAtom<'data> {
    Other,
    Int(i64),
    UInt(u64),
    String(&'data [u8]),
}

impl ScannedAtom<'_> {
    fn as_i32(self) -> Option<i32> {
        match self {
            Self::Int(value) => i32::try_from(value).ok(),
            Self::UInt(value) => i32::try_from(value).ok(),
            _ => None,
        }
    }

    fn as_i64(self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(value),
            Self::UInt(value) => i64::try_from(value).ok(),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)] // Indirection would allocate for every decoded struct.
enum ScannedValue<'data> {
    Atom(ScannedAtom<'data>),
    Struct(ScannedStruct<'data>),
}

#[derive(Clone, Copy, Default)]
struct ScannedStruct<'data> {
    m_file_id: Option<ScannedAtom<'data>>,
    file_id: Option<ScannedAtom<'data>>,
    m_path_id: Option<ScannedAtom<'data>>,
    path_id: Option<ScannedAtom<'data>>,
    class: Option<ScannedAtom<'data>>,
    m_class_name: Option<ScannedAtom<'data>>,
    namespace_short: Option<ScannedAtom<'data>>,
    namespace: Option<ScannedAtom<'data>>,
    m_namespace: Option<ScannedAtom<'data>>,
    assembly_short: Option<ScannedAtom<'data>>,
    assembly: Option<ScannedAtom<'data>>,
    m_assembly_name: Option<ScannedAtom<'data>>,
}

impl<'data> ScannedStruct<'data> {
    fn observe(&mut self, name: &[u8], value: ScannedValue<'data>) {
        let atom = match value {
            ScannedValue::Atom(atom) => atom,
            ScannedValue::Struct(_) => ScannedAtom::Other,
        };
        match name {
            b"m_FileID" => self.m_file_id = Some(atom),
            b"fileID" => self.file_id = Some(atom),
            b"m_PathID" => self.m_path_id = Some(atom),
            b"pathID" => self.path_id = Some(atom),
            b"class" => self.class = Some(atom),
            b"m_ClassName" => self.m_class_name = Some(atom),
            b"ns" => self.namespace_short = Some(atom),
            b"namespace" => self.namespace = Some(atom),
            b"m_NameSpace" => self.m_namespace = Some(atom),
            b"asm" => self.assembly_short = Some(atom),
            b"assembly" => self.assembly = Some(atom),
            b"m_AssemblyName" => self.m_assembly_name = Some(atom),
            _ => {}
        }
    }

    fn pointer(self) -> Option<PPtr> {
        let file_id = self.m_file_id.or(self.file_id)?.as_i32()?;
        let path_id = self.m_path_id.or(self.path_id)?.as_i64()?;
        Some(PPtr::new(file_id, path_id))
    }

    fn string(
        primary: Option<ScannedAtom<'data>>,
        aliases: &[Option<ScannedAtom<'data>>],
    ) -> Option<&'data [u8]> {
        std::iter::once(primary)
            .chain(aliases.iter().copied())
            .flatten()
            .find_map(|value| match value {
                ScannedAtom::String(value) => Some(value),
                _ => None,
            })
    }

    fn class(self) -> Option<&'data [u8]> {
        Self::string(self.class, &[self.m_class_name])
    }

    fn namespace(self) -> Option<&'data [u8]> {
        Self::string(self.namespace_short, &[self.namespace, self.m_namespace])
    }

    fn assembly(self) -> Option<&'data [u8]> {
        Self::string(self.assembly_short, &[self.assembly, self.m_assembly_name])
    }
}

#[derive(Clone, Copy)]
struct ScanStats {
    count: usize,
    max_depth: usize,
}

impl ScanStats {
    const fn one() -> Self {
        Self {
            count: 1,
            max_depth: 0,
        }
    }

    fn include_child(&mut self, child: Self) -> Result<()> {
        self.count = self
            .count
            .checked_add(child.count)
            .ok_or(Error::Overflow("dynamic value count"))?;
        let child_depth = child
            .max_depth
            .checked_add(1)
            .ok_or(Error::Overflow("dynamic value depth"))?;
        self.max_depth = self.max_depth.max(child_depth);
        Ok(())
    }
}

struct Scanned<'data> {
    value: ScannedValue<'data>,
    stats: ScanStats,
}

impl<'data> Scanned<'data> {
    fn atom(value: ScannedAtom<'data>) -> Self {
        Self {
            value: ScannedValue::Atom(value),
            stats: ScanStats::one(),
        }
    }
}

fn scan_value<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
    apply_node_alignment: bool,
) -> Result<Scanned<'data>> {
    check_codec_depth(depth, &state.options.limits)?;
    let node_type = std::str::from_utf8(node.type_bytes()).unwrap_or("");
    let mut array_alignment = false;
    let scanned = match node_type {
        "SInt8" => Scanned::atom(ScannedAtom::Int(i64::from(reader.read_i8()?))),
        "UInt8" | "char" => Scanned::atom(ScannedAtom::UInt(u64::from(reader.read_u8()?))),
        "short" | "SInt16" => Scanned::atom(ScannedAtom::Int(i64::from(reader.read_i16()?))),
        "unsigned short" | "UInt16" => {
            Scanned::atom(ScannedAtom::UInt(u64::from(reader.read_u16()?)))
        }
        "int" | "SInt32" => Scanned::atom(ScannedAtom::Int(i64::from(reader.read_i32()?))),
        "unsigned int" | "UInt32" | "Type*" => {
            Scanned::atom(ScannedAtom::UInt(u64::from(reader.read_u32()?)))
        }
        "long long" | "SInt64" => Scanned::atom(ScannedAtom::Int(reader.read_i64()?)),
        "unsigned long long" | "UInt64" | "FileSize" => {
            Scanned::atom(ScannedAtom::UInt(reader.read_u64()?))
        }
        "float" => {
            reader.read_f32()?;
            Scanned::atom(ScannedAtom::Other)
        }
        "double" => {
            reader.read_f64()?;
            Scanned::atom(ScannedAtom::Other)
        }
        "bool" => {
            reader.read_bool()?;
            Scanned::atom(ScannedAtom::Other)
        }
        "string" => Scanned::atom(ScannedAtom::String(scan_aligned_unity_string(
            reader,
            state.options.limits.max_string_size,
        )?)),
        "TypelessData" => {
            let length = reader.read_count("TypelessData", state.options.limits.max_array_len)?;
            reader.read_slice(length)?;
            Scanned::atom(ScannedAtom::Other)
        }
        "pair" => scan_pair(reader, node, depth, state, has_managed_registry)?,
        "ReferencedObject" => {
            scan_referenced_object(reader, node, depth, state, has_managed_registry)?
        }
        _ if is_vector_node(node) => {
            let (value, needs_alignment) =
                scan_vector(reader, node, depth, state, has_managed_registry)?;
            array_alignment = needs_alignment;
            value
        }
        _ if !node.children.is_empty() => {
            scan_struct(reader, node, depth, state, has_managed_registry)?
        }
        _ if node.byte_size > 0 => {
            let length = usize::try_from(node.byte_size)
                .map_err(|_| Error::Overflow("unknown TypeTree leaf size"))?;
            if length > state.options.limits.max_array_len {
                return Err(Error::limit(
                    "unknown TypeTree leaf",
                    length,
                    state.options.limits.max_array_len,
                ));
            }
            reader.read_slice(length)?;
            Scanned::atom(ScannedAtom::Other)
        }
        _ if node.byte_size == 0 => Scanned::atom(ScannedAtom::Other),
        _ => {
            return Err(Error::unsupported(format!(
                "cannot determine encoded size of TypeTree leaf '{}'",
                node.type_name
            )));
        }
    };

    if (apply_node_alignment && node.is_aligned()) || array_alignment {
        reader.align4()?;
    }
    Ok(scanned)
}

fn push_scanned_pointer(state: &mut PPtrScanState<'_>, pointer: PPtr) -> Result<()> {
    if state.pointers.len() >= state.options.limits.max_array_len {
        state.pointer_limit_exceeded = true;
        return Ok(());
    }
    state
        .pointers
        .try_reserve(1)
        .map_err(|_| Error::Allocation {
            kind: "dynamic pointer result",
            requested: state.pointers.len().saturating_add(1),
        })?;
    state.pointers.push(pointer);
    Ok(())
}

fn finish_scanned_struct<'data>(
    state: &mut PPtrScanState<'_>,
    pointer_start: usize,
    summary: ScannedStruct<'data>,
    stats: ScanStats,
) -> Result<Scanned<'data>> {
    let stats = if let Some(pointer) = summary.pointer() {
        state.pointers.truncate(pointer_start);
        push_scanned_pointer(state, pointer)?;
        ScanStats::one()
    } else {
        stats
    };
    Ok(Scanned {
        value: ScannedValue::Struct(summary),
        stats,
    })
}

fn scan_pair<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<Scanned<'data>> {
    let (first, second) = scan_pair_parts(reader, node, depth, state, has_managed_registry)?;
    let mut stats = ScanStats::one();
    stats.include_child(first.stats)?;
    stats.include_child(second.stats)?;
    Ok(Scanned {
        value: ScannedValue::Atom(ScannedAtom::Other),
        stats,
    })
}

fn scan_pair_parts<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<(Scanned<'data>, Scanned<'data>)> {
    check_codec_depth(depth, &state.options.limits)?;
    let [first_node, second_node] = node.children.as_slice() else {
        return Err(Error::parse(format!(
            "pair node has {} children, expected two",
            node.children.len()
        )));
    };
    let first = scan_value(
        reader,
        first_node,
        depth.saturating_add(1),
        state,
        has_managed_registry,
        true,
    )?;
    let second = scan_value(
        reader,
        second_node,
        depth.saturating_add(1),
        state,
        has_managed_registry,
        true,
    )?;
    Ok((first, second))
}

fn scan_struct<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<Scanned<'data>> {
    if node.children.len() > state.options.limits.max_collection_len {
        return Err(Error::limit(
            "TypeTree struct field",
            node.children.len(),
            state.options.limits.max_collection_len,
        ));
    }
    let pointer_start = state.pointers.len();
    let mut summary = ScannedStruct::default();
    let mut stats = ScanStats::one();
    let mut has_managed_registry = has_managed_registry;
    for child in &node.children {
        if child.type_is("ManagedReferencesRegistry") {
            if has_managed_registry {
                continue;
            }
            has_managed_registry = true;
        }
        let scanned = scan_value(
            reader,
            child,
            depth.saturating_add(1),
            state,
            has_managed_registry,
            true,
        )?;
        stats.include_child(scanned.stats)?;
        summary.observe(child.name_bytes(), scanned.value);
    }
    finish_scanned_struct(state, pointer_start, summary, stats)
}

#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)] // Managed descriptors are uncommon; keep scanning heap-free.
enum ScannedTypeContainer<'data> {
    Missing,
    Invalid,
    Struct(ScannedStruct<'data>),
}

fn scan_referenced_object<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<Scanned<'data>> {
    if node.children.len() > state.options.limits.max_collection_len {
        return Err(Error::limit(
            "ReferencedObject field",
            node.children.len(),
            state.options.limits.max_collection_len,
        ));
    }
    let pointer_start = state.pointers.len();
    let mut summary = ScannedStruct::default();
    let mut stats = ScanStats::one();
    let mut type_container = ScannedTypeContainer::Missing;
    for child in &node.children {
        let scanned = if child.type_is("ReferencedObjectData") {
            let referenced_type = scanned_referenced_type(type_container)?;
            if referenced_type.class.is_empty() {
                Scanned::atom(ScannedAtom::Other)
            } else if let Some(resolved) = state
                .options
                .referenced_types
                .and_then(|resolver| resolver.resolve(&referenced_type))
            {
                scan_value(
                    reader,
                    resolved,
                    depth.saturating_add(1),
                    state,
                    has_managed_registry,
                    true,
                )?
            } else if !child.children.is_empty() {
                scan_value(
                    reader,
                    child,
                    depth.saturating_add(1),
                    state,
                    has_managed_registry,
                    true,
                )?
            } else {
                return Err(Error::unsupported(format!(
                    "no TypeTree for managed reference '{}:{}:{}'",
                    referenced_type.assembly, referenced_type.namespace, referenced_type.class
                )));
            }
        } else {
            scan_value(
                reader,
                child,
                depth.saturating_add(1),
                state,
                has_managed_registry,
                true,
            )?
        };
        stats.include_child(scanned.stats)?;
        if child.name_is("type") || child.name_is("m_Type") {
            type_container = match scanned.value {
                ScannedValue::Struct(value) => ScannedTypeContainer::Struct(value),
                ScannedValue::Atom(_) => ScannedTypeContainer::Invalid,
            };
        }
        summary.observe(child.name_bytes(), scanned.value);
    }
    finish_scanned_struct(state, pointer_start, summary, stats)
}

fn scanned_referenced_type(container: ScannedTypeContainer<'_>) -> Result<ReferencedType> {
    let summary = match container {
        ScannedTypeContainer::Missing => {
            return Err(Error::parse(
                "ReferencedObjectData appeared before its type descriptor",
            ));
        }
        ScannedTypeContainer::Invalid => ScannedStruct::default(),
        ScannedTypeContainer::Struct(summary) => summary,
    };
    let class = summary
        .class()
        .ok_or_else(|| Error::parse("managed reference type has no class field"))?;
    Ok(ReferencedType {
        class: UnityString::from_bytes(class),
        namespace: UnityString::from_bytes(summary.namespace().unwrap_or_default()),
        assembly: UnityString::from_bytes(summary.assembly().unwrap_or_default()),
    })
}

fn scan_vector<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<(Scanned<'data>, bool)> {
    let (array_node, data_node) = vector_nodes(node)?;
    let length = reader.read_count("TypeTree array", state.options.limits.max_array_len)?;
    let suppress_element_alignment = data_node.is_aligned();
    let mut stats = ScanStats::one();

    if data_node.type_is("UInt8") || data_node.type_is("char") {
        reader.read_slice(length)?;
    } else if data_node.type_is("pair") {
        for _ in 0..length {
            let (first, second) = scan_pair_parts(
                reader,
                data_node,
                depth.saturating_add(1),
                state,
                has_managed_registry,
            )?;
            stats.include_child(first.stats)?;
            stats.include_child(second.stats)?;
        }
    } else {
        for _ in 0..length {
            let value = scan_value(
                reader,
                data_node,
                depth.saturating_add(1),
                state,
                has_managed_registry,
                !suppress_element_alignment,
            )?;
            stats.include_child(value.stats)?;
        }
    }
    if suppress_element_alignment {
        reader.align4()?;
    }
    Ok((
        Scanned {
            value: ScannedValue::Atom(ScannedAtom::Other),
            stats,
        },
        array_node.is_aligned(),
    ))
}

fn scan_aligned_unity_string<'data>(
    reader: &mut Reader<'data>,
    max_size: usize,
) -> Result<&'data [u8]> {
    let length = reader.read_count("string", max_size)?;
    let bytes = reader.read_slice(length)?;
    reader.align4()?;
    Ok(bytes)
}

fn read_value(
    reader: &mut Reader<'_>,
    node: &Node,
    depth: usize,
    state: &mut ReadState<'_>,
    has_managed_registry: bool,
    apply_node_alignment: bool,
) -> Result<Value> {
    check_codec_depth(depth, &state.options.limits)?;
    let node_type = std::str::from_utf8(node.type_bytes()).unwrap_or("");
    let mut array_alignment = false;
    let value = match node_type {
        "SInt8" => Value::Int(i64::from(reader.read_i8()?)),
        "UInt8" | "char" => Value::UInt(u64::from(reader.read_u8()?)),
        "short" | "SInt16" => Value::Int(i64::from(reader.read_i16()?)),
        "unsigned short" | "UInt16" => Value::UInt(u64::from(reader.read_u16()?)),
        "int" | "SInt32" => Value::Int(i64::from(reader.read_i32()?)),
        "unsigned int" | "UInt32" | "Type*" => Value::UInt(u64::from(reader.read_u32()?)),
        "long long" | "SInt64" => Value::Int(reader.read_i64()?),
        "unsigned long long" | "UInt64" | "FileSize" => Value::UInt(reader.read_u64()?),
        "float" => Value::Float32(reader.read_f32()?),
        "double" => Value::Float(reader.read_f64()?),
        "bool" => Value::Bool(reader.read_bool()?),
        "string" => Value::String(read_aligned_unity_string(
            reader,
            state.options.limits.max_string_size,
        )?),
        "TypelessData" => {
            let length = reader.read_count("TypelessData", state.options.limits.max_array_len)?;
            Value::Bytes(reader.read_bytes(length)?)
        }
        "pair" => read_pair(reader, node, depth, state, has_managed_registry)?,
        "ReferencedObject" => {
            read_referenced_object(reader, node, depth, state, has_managed_registry)?
        }
        _ if is_vector_node(node) => {
            let (value, needs_alignment) =
                read_vector(reader, node, depth, state, has_managed_registry)?;
            array_alignment = needs_alignment;
            value
        }
        _ if !node.children.is_empty() => {
            read_struct(reader, node, depth, state, has_managed_registry)?
        }
        _ if node.byte_size > 0 => {
            let length = usize::try_from(node.byte_size)
                .map_err(|_| Error::Overflow("unknown TypeTree leaf size"))?;
            if length > state.options.limits.max_array_len {
                return Err(Error::limit(
                    "unknown TypeTree leaf",
                    length,
                    state.options.limits.max_array_len,
                ));
            }
            Value::Bytes(reader.read_bytes(length)?)
        }
        _ if node.byte_size == 0 => Value::Null,
        _ => {
            return Err(Error::unsupported(format!(
                "cannot determine encoded size of TypeTree leaf '{}'",
                node.type_name
            )));
        }
    };

    if (apply_node_alignment && node.is_aligned()) || array_alignment {
        reader.align4()?;
    }
    Ok(value)
}

fn read_pair(
    reader: &mut Reader<'_>,
    node: &Node,
    depth: usize,
    state: &mut ReadState<'_>,
    has_managed_registry: bool,
) -> Result<Value> {
    let pair = read_pair_parts(reader, node, depth, state, has_managed_registry)?;
    Ok(Value::Pair(Box::new(pair)))
}

fn read_pair_parts(
    reader: &mut Reader<'_>,
    node: &Node,
    depth: usize,
    state: &mut ReadState<'_>,
    has_managed_registry: bool,
) -> Result<(Value, Value)> {
    check_codec_depth(depth, &state.options.limits)?;
    let [first_node, second_node] = node.children.as_slice() else {
        return Err(Error::parse(format!(
            "pair node has {} children, expected two",
            node.children.len()
        )));
    };
    let first = read_value(
        reader,
        first_node,
        depth.saturating_add(1),
        state,
        has_managed_registry,
        true,
    )?;
    let second = read_value(
        reader,
        second_node,
        depth.saturating_add(1),
        state,
        has_managed_registry,
        true,
    )?;
    Ok((first, second))
}

fn read_struct(
    reader: &mut Reader<'_>,
    node: &Node,
    depth: usize,
    state: &mut ReadState<'_>,
    has_managed_registry: bool,
) -> Result<Value> {
    if node.children.len() > state.options.limits.max_collection_len {
        return Err(Error::limit(
            "TypeTree struct field",
            node.children.len(),
            state.options.limits.max_collection_len,
        ));
    }
    let mut fields = Vec::new();
    fields
        .try_reserve_exact(node.children.len())
        .map_err(|error| Error::parse(format!("unable to allocate struct fields: {error}")))?;
    let mut has_managed_registry = has_managed_registry;
    for child in &node.children {
        if child.type_is("ManagedReferencesRegistry") {
            if has_managed_registry {
                continue;
            }
            has_managed_registry = true;
        }
        let value = read_value(
            reader,
            child,
            depth.saturating_add(1),
            state,
            has_managed_registry,
            true,
        )?;
        fields.push(Field::new(
            UnityString::from_bytes(child.name_bytes()),
            value,
        ));
    }
    Ok(Value::Struct(fields))
}

fn read_referenced_object(
    reader: &mut Reader<'_>,
    node: &Node,
    depth: usize,
    state: &mut ReadState<'_>,
    has_managed_registry: bool,
) -> Result<Value> {
    if node.children.len() > state.options.limits.max_collection_len {
        return Err(Error::limit(
            "ReferencedObject field",
            node.children.len(),
            state.options.limits.max_collection_len,
        ));
    }
    let mut fields = Vec::new();
    fields
        .try_reserve_exact(node.children.len())
        .map_err(|error| Error::parse(format!("unable to allocate referenced fields: {error}")))?;
    for child in &node.children {
        let value = if child.type_is("ReferencedObjectData") {
            let referenced_type = referenced_type_from_fields(&fields)?;
            if referenced_type.class.is_empty() {
                Value::Null
            } else if let Some(resolved) = state
                .options
                .referenced_types
                .and_then(|resolver| resolver.resolve(&referenced_type))
            {
                read_value(
                    reader,
                    resolved,
                    depth.saturating_add(1),
                    state,
                    has_managed_registry,
                    true,
                )?
            } else if !child.children.is_empty() {
                read_value(
                    reader,
                    child,
                    depth.saturating_add(1),
                    state,
                    has_managed_registry,
                    true,
                )?
            } else {
                return Err(Error::unsupported(format!(
                    "no TypeTree for managed reference '{}:{}:{}'",
                    referenced_type.assembly, referenced_type.namespace, referenced_type.class
                )));
            }
        } else {
            read_value(
                reader,
                child,
                depth.saturating_add(1),
                state,
                has_managed_registry,
                true,
            )?
        };
        fields.push(Field::new(
            UnityString::from_bytes(child.name_bytes()),
            value,
        ));
    }
    Ok(Value::Struct(fields))
}

fn is_vector_node(node: &Node) -> bool {
    node.children
        .first()
        .is_some_and(|child| child.type_is("Array"))
}

fn vector_nodes(node: &Node) -> Result<(&Node, &Node)> {
    let array = node
        .children
        .first()
        .filter(|child| child.type_is("Array"))
        .ok_or_else(|| Error::parse("vector node is missing its Array child"))?;
    if array.children.len() < 2 {
        return Err(Error::parse(format!(
            "Array node has {} children, expected size and data",
            array.children.len()
        )));
    }
    let data = array
        .children
        .get(1)
        .ok_or_else(|| Error::parse("Array node is missing its data child"))?;
    Ok((array, data))
}

fn read_vector(
    reader: &mut Reader<'_>,
    node: &Node,
    depth: usize,
    state: &mut ReadState<'_>,
    has_managed_registry: bool,
) -> Result<(Value, bool)> {
    let (array_node, data_node) = vector_nodes(node)?;
    let length = reader.read_count("TypeTree array", state.options.limits.max_array_len)?;
    let suppress_element_alignment = data_node.is_aligned();

    let value = if data_node.type_is("UInt8") || data_node.type_is("char") {
        Value::Bytes(reader.read_bytes(length)?)
    } else if data_node.type_is("pair") {
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(length)
            .map_err(|error| Error::parse(format!("unable to allocate map entries: {error}")))?;
        for _ in 0..length {
            entries.push(read_pair_parts(
                reader,
                data_node,
                depth.saturating_add(1),
                state,
                has_managed_registry,
            )?);
        }
        Value::Map(entries)
    } else {
        let mut values = Vec::new();
        values
            .try_reserve_exact(length)
            .map_err(|error| Error::parse(format!("unable to allocate array values: {error}")))?;
        for _ in 0..length {
            values.push(read_value(
                reader,
                data_node,
                depth.saturating_add(1),
                state,
                has_managed_registry,
                !suppress_element_alignment,
            )?);
        }
        Value::Array(values)
    };
    if suppress_element_alignment {
        reader.align4()?;
    }
    Ok((value, array_node.is_aligned()))
}

fn read_aligned_unity_string(reader: &mut Reader<'_>, max_size: usize) -> Result<UnityString> {
    let length = reader.read_count("string", max_size)?;
    let bytes = reader.read_bytes(length)?;
    reader.align4()?;
    Ok(UnityString::new(bytes))
}

fn referenced_type_from_fields(fields: &[Field]) -> Result<ReferencedType> {
    let container = find_field(fields, &["type", "m_Type"])
        .ok_or_else(|| Error::parse("ReferencedObjectData appeared before its type descriptor"))?;
    Ok(ReferencedType {
        class: find_string(container, &["class", "m_ClassName"])
            .ok_or_else(|| Error::parse("managed reference type has no class field"))?
            .clone(),
        namespace: find_string(container, &["ns", "namespace", "m_NameSpace"])
            .cloned()
            .unwrap_or_default(),
        assembly: find_string(container, &["asm", "assembly", "m_AssemblyName"])
            .cloned()
            .unwrap_or_default(),
    })
}

fn find_field<'a>(fields: &'a [Field], names: &[&str]) -> Option<&'a Value> {
    fields
        .iter()
        .rev()
        .find(|field| names.iter().any(|name| field.name == *name))
        .map(|field| &field.value)
}

fn find_string<'a>(value: &'a Value, names: &[&str]) -> Option<&'a UnityString> {
    names
        .iter()
        .find_map(|name| value.get(name).and_then(Value::as_unity_string))
}

struct WriteState<'a> {
    options: CodecOptions<'a>,
}

pub fn serialize(value: &Value, byte_order: ByteOrder, tree: &TypeTree) -> Result<Vec<u8>> {
    serialize_with_options(value, byte_order, tree, CodecOptions::default())
}

pub fn serialize_with_limits(
    value: &Value,
    byte_order: ByteOrder,
    tree: &TypeTree,
    limits: &Limits,
) -> Result<Vec<u8>> {
    serialize_with_options(
        value,
        byte_order,
        tree,
        CodecOptions {
            limits: *limits,
            ..CodecOptions::default()
        },
    )
}

pub fn serialize_with_options(
    value: &Value,
    byte_order: ByteOrder,
    tree: &TypeTree,
    options: CodecOptions<'_>,
) -> Result<Vec<u8>> {
    if tree.nodes.len() != 1 {
        return Err(Error::parse(format!(
            "object TypeTree has {} root nodes, expected one",
            tree.nodes.len()
        )));
    }
    let root = tree
        .root()
        .ok_or_else(|| Error::parse("empty object TypeTree"))?;
    let mut writer = Writer::new(byte_order);
    let mut state = WriteState { options };
    write_value(&mut writer, value, root, 0, &mut state, false, true)?;
    check_writer_size(&writer, &options.limits)?;
    Ok(writer.into_inner())
}

fn write_value(
    writer: &mut Writer,
    value: &Value,
    node: &Node,
    depth: usize,
    state: &mut WriteState<'_>,
    has_managed_registry: bool,
    apply_node_alignment: bool,
) -> Result<()> {
    check_codec_depth(depth, &state.options.limits)?;
    let node_type = std::str::from_utf8(node.type_bytes()).unwrap_or("");
    let mut array_alignment = false;
    match node_type {
        "SInt8" => writer.write_i8(value_i8(value, node)?)?,
        "UInt8" | "char" => writer.write_u8(value_u8(value, node)?)?,
        "short" | "SInt16" => writer.write_i16(value_i16(value, node)?)?,
        "unsigned short" | "UInt16" => writer.write_u16(value_u16(value, node)?)?,
        "int" | "SInt32" => writer.write_i32(value_i32(value, node)?)?,
        "unsigned int" | "UInt32" | "Type*" => writer.write_u32(value_u32(value, node)?)?,
        "long long" | "SInt64" => writer.write_i64(value_i64(value, node)?)?,
        "unsigned long long" | "UInt64" | "FileSize" => {
            writer.write_u64(value_u64(value, node)?)?
        }
        "float" => writer.write_f32(value_f32(value, node)?)?,
        "double" => writer.write_f64(value_f64(value, node)?)?,
        "bool" => writer.write_bool(value_bool(value, node)?)?,
        "string" => write_aligned_unity_string(
            writer,
            value_string(value, node)?,
            state.options.limits.max_string_size,
        )?,
        "TypelessData" => {
            let bytes = value_bytes(value, node)?;
            write_length(
                writer,
                bytes.len(),
                "TypelessData",
                state.options.limits.max_array_len,
            )?;
            writer.write_bytes(bytes)?;
        }
        "pair" => write_pair(writer, value, node, depth, state, has_managed_registry)?,
        "ReferencedObject" => {
            write_referenced_object(writer, value, node, depth, state, has_managed_registry)?
        }
        _ if is_vector_node(node) => {
            array_alignment =
                write_vector(writer, value, node, depth, state, has_managed_registry)?;
        }
        _ if !node.children.is_empty() => {
            write_struct(writer, value, node, depth, state, has_managed_registry)?
        }
        _ if node.byte_size > 0 => {
            let bytes = value_bytes(value, node)?;
            let expected = usize::try_from(node.byte_size)
                .map_err(|_| Error::Overflow("unknown TypeTree leaf size"))?;
            if bytes.len() != expected {
                return Err(Error::parse(format!(
                    "field '{}' requires {expected} raw bytes, got {}",
                    node.name,
                    bytes.len()
                )));
            }
            writer.write_bytes(bytes)?;
        }
        _ if node.byte_size == 0 && matches!(value, Value::Null) => {}
        _ => {
            return Err(Error::unsupported(format!(
                "cannot encode TypeTree leaf '{}'",
                node.type_name
            )));
        }
    }
    if (apply_node_alignment && node.is_aligned()) || array_alignment {
        writer.align(4)?;
    }
    check_writer_size(writer, &state.options.limits)
}

fn write_pair(
    writer: &mut Writer,
    value: &Value,
    node: &Node,
    depth: usize,
    state: &mut WriteState<'_>,
    has_managed_registry: bool,
) -> Result<()> {
    let (first, second) = value.as_pair().ok_or_else(|| type_mismatch(node, "pair"))?;
    write_pair_parts(
        writer,
        first,
        second,
        node,
        depth,
        state,
        has_managed_registry,
    )
}

fn write_pair_parts(
    writer: &mut Writer,
    first: &Value,
    second: &Value,
    node: &Node,
    depth: usize,
    state: &mut WriteState<'_>,
    has_managed_registry: bool,
) -> Result<()> {
    let [first_node, second_node] = node.children.as_slice() else {
        return Err(Error::parse(format!(
            "pair node has {} children, expected two",
            node.children.len()
        )));
    };
    write_value(
        writer,
        first,
        first_node,
        depth.saturating_add(1),
        state,
        has_managed_registry,
        true,
    )?;
    write_value(
        writer,
        second,
        second_node,
        depth.saturating_add(1),
        state,
        has_managed_registry,
        true,
    )
}

fn write_struct(
    writer: &mut Writer,
    value: &Value,
    node: &Node,
    depth: usize,
    state: &mut WriteState<'_>,
    has_managed_registry: bool,
) -> Result<()> {
    let mut field_index = 0usize;
    let mut has_managed_registry = has_managed_registry;
    for child in &node.children {
        if child.type_is("ManagedReferencesRegistry") {
            if has_managed_registry {
                continue;
            }
            has_managed_registry = true;
        }
        let field_value = struct_field(value, child, &mut field_index)?;
        write_value(
            writer,
            field_value,
            child,
            depth.saturating_add(1),
            state,
            has_managed_registry,
            true,
        )?;
    }
    require_no_extra_struct_fields(value, field_index, node)
}

fn write_referenced_object(
    writer: &mut Writer,
    value: &Value,
    node: &Node,
    depth: usize,
    state: &mut WriteState<'_>,
    has_managed_registry: bool,
) -> Result<()> {
    let fields = value
        .as_fields()
        .ok_or_else(|| type_mismatch(node, "struct"))?;
    let referenced_type = referenced_type_from_fields(fields)?;
    let mut field_index = 0usize;
    for child in &node.children {
        let field_value = struct_field(value, child, &mut field_index)?;
        if child.type_is("ReferencedObjectData") {
            if referenced_type.class.is_empty() {
                if !matches!(field_value, Value::Null) {
                    return Err(Error::parse(
                        "empty managed-reference class requires null data",
                    ));
                }
            } else if let Some(resolved) = state
                .options
                .referenced_types
                .and_then(|resolver| resolver.resolve(&referenced_type))
            {
                write_value(
                    writer,
                    field_value,
                    resolved,
                    depth.saturating_add(1),
                    state,
                    has_managed_registry,
                    true,
                )?;
            } else if !child.children.is_empty() {
                write_value(
                    writer,
                    field_value,
                    child,
                    depth.saturating_add(1),
                    state,
                    has_managed_registry,
                    true,
                )?;
            } else {
                return Err(Error::unsupported(format!(
                    "no TypeTree for managed reference '{}:{}:{}'",
                    referenced_type.assembly, referenced_type.namespace, referenced_type.class
                )));
            }
        } else {
            write_value(
                writer,
                field_value,
                child,
                depth.saturating_add(1),
                state,
                has_managed_registry,
                true,
            )?;
        }
    }
    require_no_extra_struct_fields(value, field_index, node)
}

fn struct_field<'a>(value: &'a Value, child: &Node, field_index: &mut usize) -> Result<&'a Value> {
    match value {
        Value::Struct(fields) => {
            let field = fields
                .get(*field_index)
                .ok_or_else(|| Error::parse(format!("struct is missing field '{}'", child.name)))?;
            if field.name.as_bytes() != child.name_bytes() {
                return Err(Error::parse(format!(
                    "struct field {} is '{}', expected '{}'",
                    *field_index, field.name, child.name
                )));
            }
            *field_index = field_index.saturating_add(1);
            Ok(&field.value)
        }
        Value::Object(map) => map
            .get(&child.name)
            .ok_or_else(|| Error::parse(format!("object map is missing field '{}'", child.name))),
        _ => Err(type_mismatch(child, "struct")),
    }
}

fn require_no_extra_struct_fields(value: &Value, used: usize, node: &Node) -> Result<()> {
    if let Value::Struct(fields) = value
        && used != fields.len()
    {
        return Err(Error::parse(format!(
            "struct '{}' has {} extra fields",
            node.name,
            fields.len().saturating_sub(used)
        )));
    }
    Ok(())
}

fn write_vector(
    writer: &mut Writer,
    value: &Value,
    node: &Node,
    depth: usize,
    state: &mut WriteState<'_>,
    has_managed_registry: bool,
) -> Result<bool> {
    let (array_node, data_node) = vector_nodes(node)?;
    let suppress_element_alignment = data_node.is_aligned();
    if data_node.type_is("UInt8") || data_node.type_is("char") {
        let bytes = value_bytes(value, node)?;
        write_length(
            writer,
            bytes.len(),
            "TypeTree array",
            state.options.limits.max_array_len,
        )?;
        writer.write_bytes(bytes)?;
    } else if data_node.type_is("pair") {
        let entries = value.as_map().ok_or_else(|| type_mismatch(node, "map"))?;
        write_length(
            writer,
            entries.len(),
            "TypeTree map",
            state.options.limits.max_array_len,
        )?;
        for (first, second) in entries {
            write_pair_parts(
                writer,
                first,
                second,
                data_node,
                depth.saturating_add(1),
                state,
                has_managed_registry,
            )?;
            if !suppress_element_alignment && data_node.is_aligned() {
                writer.align(4)?;
            }
        }
    } else {
        let values = value
            .as_array()
            .ok_or_else(|| type_mismatch(node, "array"))?;
        write_length(
            writer,
            values.len(),
            "TypeTree array",
            state.options.limits.max_array_len,
        )?;
        for element in values {
            write_value(
                writer,
                element,
                data_node,
                depth.saturating_add(1),
                state,
                has_managed_registry,
                !suppress_element_alignment,
            )?;
        }
    }
    if suppress_element_alignment {
        writer.align(4)?;
    }
    Ok(array_node.is_aligned())
}

fn write_aligned_unity_string(
    writer: &mut Writer,
    value: &UnityString,
    max_size: usize,
) -> Result<()> {
    write_length(writer, value.len(), "string", max_size)?;
    writer.write_bytes(value.as_bytes())?;
    writer.align(4)
}

fn write_length(
    writer: &mut Writer,
    length: usize,
    kind: &'static str,
    limit: usize,
) -> Result<()> {
    if length > limit {
        return Err(Error::limit(kind, length, limit));
    }
    writer.write_i32(i32::try_from(length).map_err(|_| Error::Overflow(kind))?)
}

fn value_i64(value: &Value, node: &Node) -> Result<i64> {
    value
        .as_i64()
        .ok_or_else(|| type_mismatch(node, "signed integer"))
}

fn value_i32(value: &Value, node: &Node) -> Result<i32> {
    i32::try_from(value_i64(value, node)?).map_err(|_| range_error(node, "i32"))
}

fn value_i16(value: &Value, node: &Node) -> Result<i16> {
    i16::try_from(value_i64(value, node)?).map_err(|_| range_error(node, "i16"))
}

fn value_i8(value: &Value, node: &Node) -> Result<i8> {
    i8::try_from(value_i64(value, node)?).map_err(|_| range_error(node, "i8"))
}

fn value_u64(value: &Value, node: &Node) -> Result<u64> {
    value
        .as_u64()
        .ok_or_else(|| type_mismatch(node, "unsigned integer"))
}

fn value_u32(value: &Value, node: &Node) -> Result<u32> {
    u32::try_from(value_u64(value, node)?).map_err(|_| range_error(node, "u32"))
}

fn value_u16(value: &Value, node: &Node) -> Result<u16> {
    u16::try_from(value_u64(value, node)?).map_err(|_| range_error(node, "u16"))
}

fn value_u8(value: &Value, node: &Node) -> Result<u8> {
    u8::try_from(value_u64(value, node)?).map_err(|_| range_error(node, "u8"))
}

fn value_f32(value: &Value, node: &Node) -> Result<f32> {
    value.as_f32().ok_or_else(|| type_mismatch(node, "float"))
}

fn value_f64(value: &Value, node: &Node) -> Result<f64> {
    value.as_f64().ok_or_else(|| type_mismatch(node, "double"))
}

fn value_bool(value: &Value, node: &Node) -> Result<bool> {
    value.as_bool().ok_or_else(|| type_mismatch(node, "bool"))
}

fn value_string<'a>(value: &'a Value, node: &Node) -> Result<&'a UnityString> {
    value
        .as_unity_string()
        .ok_or_else(|| type_mismatch(node, "string"))
}

fn value_bytes<'a>(value: &'a Value, node: &Node) -> Result<&'a [u8]> {
    value
        .as_bytes()
        .ok_or_else(|| type_mismatch(node, "raw bytes"))
}

fn type_mismatch(node: &Node, expected: &str) -> Error {
    Error::parse(format!(
        "field '{}' ({}) requires {expected}",
        node.name, node.type_name
    ))
}

fn range_error(node: &Node, target: &str) -> Error {
    Error::parse(format!(
        "field '{}' value is outside the {target} range",
        node.name
    ))
}

fn check_codec_depth(depth: usize, limits: &Limits) -> Result<()> {
    if depth > limits.max_type_tree_depth {
        return Err(Error::limit(
            "TypeTree value depth",
            depth,
            limits.max_type_tree_depth,
        ));
    }
    if depth > MAX_CODEC_RECURSION_DEPTH {
        return Err(Error::limit(
            "TypeTree codec recursion depth",
            depth,
            MAX_CODEC_RECURSION_DEPTH,
        ));
    }
    Ok(())
}

fn check_writer_size(writer: &Writer, limits: &Limits) -> Result<()> {
    if writer.len() > limits.max_input_size {
        return Err(Error::limit(
            "serialized TypeTree object",
            writer.len(),
            limits.max_input_size,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn leaf(type_name: &str, name: &str) -> Node {
        Node {
            type_name: type_name.to_owned(),
            name: name.to_owned(),
            version: 1,
            index: Some(0),
            meta_flags_present: true,
            ..Node::default()
        }
    }

    fn structure(type_name: &str, name: &str, children: Vec<Node>) -> Node {
        Node {
            type_name: type_name.to_owned(),
            name: name.to_owned(),
            byte_size: -1,
            version: 1,
            index: Some(0),
            meta_flags_present: true,
            children,
            ..Node::default()
        }
    }

    fn vector(type_name: &str, name: &str, data: Node, array_flags: i32) -> Node {
        let size = leaf("int", "size");
        let array = Node {
            type_name: "Array".to_owned(),
            name: "Array".to_owned(),
            byte_size: -1,
            meta_flags: array_flags,
            children: vec![size, data],
            ..Node::default()
        };
        structure(type_name, name, vec![array])
    }

    fn pointer_node(name: &str) -> Node {
        structure(
            "PPtr<Object>",
            name,
            vec![leaf("int", "m_FileID"), leaf("SInt64", "m_PathID")],
        )
    }

    fn decoded_pptrs(
        data: &[u8],
        order: ByteOrder,
        tree: &TypeTree,
        options: CodecOptions<'_>,
    ) -> Result<Vec<PPtr>> {
        let value = deserialize_with_options(data, order, tree, options)?;
        crate::dynamic::collect_pptrs(&value, &options.limits)
    }

    fn pptr_scanner_fixture() -> (TypeTree, Value) {
        let mut aligned_i16 = leaf("short", "i16");
        aligned_i16.meta_flags = ALIGN_BYTES;
        let mut opaque = leaf("Opaque", "opaque");
        opaque.byte_size = 3;
        opaque.meta_flags = ALIGN_BYTES;
        let pair = structure(
            "pair",
            "tuple",
            vec![pointer_node("first"), leaf("string", "second")],
        );
        let mut array_pointer = pointer_node("data");
        array_pointer.meta_flags = ALIGN_BYTES;
        let mut map_pair = structure(
            "pair",
            "data",
            vec![pointer_node("first"), pointer_node("second")],
        );
        map_pair.meta_flags = ALIGN_BYTES;
        let outer_pointer = structure(
            "LooksLikePointer",
            "outer",
            vec![
                pointer_node("nested"),
                leaf("int", "fileID"),
                leaf("SInt64", "pathID"),
            ],
        );
        let tree = TypeTree {
            nodes: vec![structure(
                "ScannerFixture",
                "Base",
                vec![
                    leaf("SInt8", "i8"),
                    leaf("UInt8", "u8"),
                    aligned_i16,
                    leaf("UInt16", "u16"),
                    leaf("SInt32", "i32"),
                    leaf("UInt32", "u32"),
                    leaf("SInt64", "i64"),
                    leaf("UInt64", "u64"),
                    leaf("float", "f32"),
                    leaf("double", "f64"),
                    leaf("bool", "enabled"),
                    leaf("string", "text"),
                    leaf("TypelessData", "blob"),
                    opaque,
                    pair,
                    vector("vector", "bytes", leaf("char", "data"), ALIGN_BYTES),
                    vector("vector", "references", array_pointer, ALIGN_BYTES),
                    vector("map", "lookup", map_pair, 0),
                    outer_pointer,
                ],
            )],
        };
        let value = Value::Struct(vec![
            Field::new("i8", Value::Int(-8)),
            Field::new("u8", Value::UInt(250)),
            Field::new("i16", Value::Int(-1600)),
            Field::new("u16", Value::UInt(60_000)),
            Field::new("i32", Value::Int(-32_000)),
            Field::new("u32", Value::UInt(4_000_000_000)),
            Field::new("i64", Value::Int(i64::MIN + 1)),
            Field::new("u64", Value::UInt(u64::MAX)),
            Field::new("f32", Value::Float32(f32::from_bits(0x7fc0_0123))),
            Field::new("f64", Value::Float(f64::from_bits(0x7ff8_0000_0000_0123))),
            Field::new("enabled", Value::Bool(true)),
            Field::new("text", Value::String(UnityString::new(vec![b'a', 0x80]))),
            Field::new("blob", Value::Bytes(vec![1, 2, 3, 4, 5])),
            Field::new("opaque", Value::Bytes(vec![9, 8, 7])),
            Field::new(
                "tuple",
                Value::Pair(Box::new((
                    PPtr::new(1, 11).to_value(),
                    Value::String("tail".into()),
                ))),
            ),
            Field::new("bytes", Value::Bytes(vec![0, 128, 255])),
            Field::new(
                "references",
                Value::Array(vec![
                    PPtr::new(0, 21).to_value(),
                    PPtr::new(2, 22).to_value(),
                ]),
            ),
            Field::new(
                "lookup",
                Value::Map(vec![
                    (PPtr::new(0, 31).to_value(), PPtr::new(3, 32).to_value()),
                    (PPtr::new(0, 33).to_value(), PPtr::new(4, 34).to_value()),
                ]),
            ),
            Field::new(
                "outer",
                Value::Struct(vec![
                    Field::new("nested", PPtr::new(9, 90).to_value()),
                    Field::new("fileID", Value::Int(7)),
                    Field::new("pathID", Value::Int(77)),
                ]),
            ),
        ]);
        (tree, value)
    }

    #[test]
    fn flat_json_import_rebuilds_hierarchy_from_levels() {
        let json = r#"[
            {"m_Level":0,"m_Type":"MonoBehaviour","m_Name":"Base","m_ByteSize":-1,"m_Version":1},
            {"m_Level":1,"m_Type":"int","m_Name":"health","m_ByteSize":4,"m_Version":1,"m_MetaFlag":0},
            {"m_Level":1,"m_Type":"string","m_Name":"title","m_ByteSize":-1,"m_Version":1,"m_MetaFlag":16384}
        ]"#;
        let tree = TypeTree::from_json(json).unwrap();
        let root = tree.root().unwrap();
        assert_eq!(root.type_name, "MonoBehaviour");
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].name, "health");
        assert!(root.children[1].is_aligned());
    }

    #[test]
    fn nested_json_import_accepts_children_and_field_aliases() {
        let json = r#"{
            "type_name":"Root","name":"Base","byte_size":-1,
            "children":[{"type":"int","name":"value","byteSize":4,"metaFlags":0}]
        }"#;
        let tree = TypeTree::from_json(json).unwrap();
        let root = tree.root().unwrap();
        assert_eq!(root.children[0].type_name, "int");
        assert_eq!(root.children[0].level, 1);
    }

    #[test]
    fn json_import_enforces_depth_and_node_limits() {
        let json = r#"[
            {"m_Level":0,"m_Type":"Root","m_Name":"Base"},
            {"m_Level":1,"m_Type":"int","m_Name":"value"}
        ]"#;
        let limits = Limits {
            max_type_tree_nodes: 1,
            ..Limits::default()
        };
        assert!(matches!(
            TypeTree::from_json_with_limits(json, &limits),
            Err(Error::LimitExceeded { .. })
        ));
    }

    #[test]
    fn json_export_round_trips_nested_nodes_and_levels() {
        let mut root = structure(
            "MonoBehaviour",
            "Base",
            vec![leaf("int", "health"), leaf("string", "title")],
        );
        root.children[1].meta_flags = ALIGN_BYTES;
        let tree = TypeTree { nodes: vec![root] };

        let json = tree.to_json_string().unwrap();
        let reparsed = TypeTree::from_json(&json).unwrap();
        let root = reparsed.root().unwrap();
        assert_eq!(root.type_name, "MonoBehaviour");
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].level, 1);
        assert!(root.children[1].is_aligned());
    }

    #[test]
    fn dump_structure_indents_each_node_with_its_field_metadata() {
        let tree = TypeTree {
            nodes: vec![structure("Root", "Base", vec![leaf("int", "value")])],
        };
        assert_eq!(
            tree.dump_structure(),
            concat!(
                "  Root Base // ByteSize{-1}, Index{0}, Version{1}, TypeFlags{0}, MetaFlag{0}\n",
                "    int value // ByteSize{0}, Index{0}, Version{1}, TypeFlags{0}, MetaFlag{0}"
            )
        );
        let flat = tree.to_flat_json_value();
        assert_eq!(flat.as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn scalar_aliases_round_trip_without_unsigned_loss() {
        let tree = TypeTree {
            nodes: vec![structure(
                "Scalars",
                "Base",
                vec![
                    leaf("SInt8", "i8"),
                    leaf("UInt8", "u8"),
                    leaf("short", "i16"),
                    leaf("unsigned short", "u16"),
                    leaf("int", "i32"),
                    leaf("unsigned int", "u32"),
                    leaf("long long", "i64"),
                    leaf("unsigned long long", "u64"),
                    leaf("float", "f32"),
                    leaf("double", "f64"),
                    leaf("bool", "enabled"),
                ],
            )],
        };
        let value = Value::Struct(vec![
            Field::new("i8", Value::Int(i64::from(i8::MIN))),
            Field::new("u8", Value::UInt(u64::from(u8::MAX))),
            Field::new("i16", Value::Int(i64::from(i16::MIN))),
            Field::new("u16", Value::UInt(u64::from(u16::MAX))),
            Field::new("i32", Value::Int(i64::from(i32::MIN))),
            Field::new("u32", Value::UInt(u64::from(u32::MAX))),
            Field::new("i64", Value::Int(i64::MIN)),
            Field::new("u64", Value::UInt(u64::MAX)),
            Field::new("f32", Value::Float32(1.25)),
            Field::new("f64", Value::Float(-9.5)),
            Field::new("enabled", Value::Bool(true)),
        ]);

        for order in [ByteOrder::Little, ByteOrder::Big] {
            let encoded = serialize(&value, order, &tree).unwrap();
            let decoded = deserialize(&encoded, order, &tree).unwrap();
            assert_eq!(decoded, value);
            assert_eq!(decoded.get_u64("u64"), Some(u64::MAX));
        }
    }

    #[test]
    fn pptr_scanner_matches_owned_decode_across_node_families() {
        let (tree, value) = pptr_scanner_fixture();
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let bytes = serialize(&value, order, &tree).unwrap();
            let expected = decoded_pptrs(&bytes, order, &tree, CodecOptions::default()).unwrap();
            let scanned = scan_pptrs_with_options(&bytes, order, &tree, CodecOptions::default())
                .unwrap()
                .expect("default traversal limits should not require fallback");
            assert_eq!(scanned, expected);
            assert_eq!(
                scanned,
                vec![
                    PPtr::new(1, 11),
                    PPtr::new(0, 21),
                    PPtr::new(2, 22),
                    PPtr::new(0, 31),
                    PPtr::new(3, 32),
                    PPtr::new(0, 33),
                    PPtr::new(4, 34),
                    PPtr::new(7, 77),
                ]
            );
        }
    }

    #[test]
    fn pptr_scanner_matches_owned_decode_for_every_truncated_prefix() {
        let (tree, value) = pptr_scanner_fixture();
        let bytes = serialize(&value, ByteOrder::Little, &tree).unwrap();
        for length in 0..=bytes.len() {
            let data = &bytes[..length];
            let decoded = decoded_pptrs(data, ByteOrder::Little, &tree, CodecOptions::default());
            let scanned =
                scan_pptrs_with_options(data, ByteOrder::Little, &tree, CodecOptions::default());
            match (decoded, scanned) {
                (Ok(expected), Ok(Some(actual))) => assert_eq!(actual, expected),
                (Err(expected), Err(actual)) => {
                    assert_eq!(actual.to_string(), expected.to_string(), "prefix {length}")
                }
                (expected, actual) => panic!(
                    "scanner mismatch at prefix {length}: decoded={expected:?}, scanned={actual:?}"
                ),
            }
        }
    }

    #[test]
    fn pptr_scanner_requests_fallback_for_dynamic_traversal_limits() {
        let tree = TypeTree {
            nodes: vec![structure(
                "Root",
                "Base",
                vec![leaf("int", "first"), leaf("int", "second")],
            )],
        };
        let value = Value::Struct(vec![
            Field::new("first", Value::Int(1)),
            Field::new("second", Value::Int(2)),
        ]);
        let bytes = serialize(&value, ByteOrder::Little, &tree).unwrap();
        let limits = Limits {
            max_array_len: 2,
            ..Limits::default()
        };
        let options = CodecOptions {
            limits,
            ..CodecOptions::default()
        };
        assert!(
            deserialize_with_options(&bytes, ByteOrder::Little, &tree, options).is_ok(),
            "the codec itself must accept the fixture"
        );
        assert!(
            crate::dynamic::collect_pptrs(
                &deserialize_with_options(&bytes, ByteOrder::Little, &tree, options).unwrap(),
                &limits,
            )
            .is_err(),
            "the later dynamic traversal must reject it"
        );
        assert!(
            scan_pptrs_with_options(&bytes, ByteOrder::Little, &tree, options)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn pptr_scanner_bounds_pointer_results_before_fallback() {
        let tree = TypeTree {
            nodes: vec![structure(
                "Root",
                "Base",
                vec![
                    pointer_node("first"),
                    pointer_node("second"),
                    pointer_node("third"),
                    leaf("SInt64", "tail"),
                ],
            )],
        };
        let value = Value::Struct(vec![
            Field::new("first", PPtr::new(0, 1).to_value()),
            Field::new("second", PPtr::new(0, 2).to_value()),
            Field::new("third", PPtr::new(0, 3).to_value()),
            Field::new("tail", Value::Int(4)),
        ]);
        let bytes = serialize(&value, ByteOrder::Little, &tree).unwrap();
        let limits = Limits {
            max_array_len: 2,
            ..Limits::default()
        };
        let options = CodecOptions {
            limits,
            ..CodecOptions::default()
        };

        let mut reader = Reader::new(&bytes, ByteOrder::Little);
        let mut state = PPtrScanState {
            options,
            pointers: Vec::new(),
            pointer_limit_exceeded: false,
        };
        let scanned = scan_value(
            &mut reader,
            tree.root().unwrap(),
            0,
            &mut state,
            false,
            true,
        )
        .unwrap();
        assert_eq!(reader.remaining(), 0);
        assert_eq!(state.pointers, vec![PPtr::new(0, 1), PPtr::new(0, 2)]);
        assert!(state.pointer_limit_exceeded);
        assert!(scanned.stats.count > limits.max_array_len);
        assert!(
            scan_pptrs_with_options(&bytes, ByteOrder::Little, &tree, options)
                .unwrap()
                .is_none()
        );

        let decoded = deserialize_with_options(&bytes, ByteOrder::Little, &tree, options).unwrap();
        assert!(matches!(
            crate::dynamic::collect_pptrs(&decoded, &limits),
            Err(Error::LimitExceeded { .. })
        ));

        let truncated = &bytes[..bytes.len() - 1];
        let scanner_error =
            scan_pptrs_with_options(truncated, ByteOrder::Little, &tree, options).unwrap_err();
        let owned_error =
            deserialize_with_options(truncated, ByteOrder::Little, &tree, options).unwrap_err();
        assert_eq!(scanner_error.to_string(), owned_error.to_string());
    }

    #[test]
    fn pptr_scanner_preserves_duplicate_and_alias_precedence() {
        let tree = TypeTree {
            nodes: vec![structure(
                "Root",
                "Base",
                vec![structure(
                    "NearPointer",
                    "value",
                    vec![
                        pointer_node("nested"),
                        leaf("int", "fileID"),
                        leaf("int", "m_FileID"),
                        leaf("string", "m_FileID"),
                        leaf("SInt64", "pathID"),
                    ],
                )],
            )],
        };
        let value = Value::Struct(vec![Field::new(
            "value",
            Value::Struct(vec![
                Field::new("nested", PPtr::new(2, 20).to_value()),
                Field::new("fileID", Value::Int(7)),
                Field::new("m_FileID", Value::Int(8)),
                Field::new("m_FileID", Value::String("not an integer".into())),
                Field::new("pathID", Value::Int(70)),
            ]),
        )]);
        let bytes = serialize(&value, ByteOrder::Little, &tree).unwrap();
        let expected =
            decoded_pptrs(&bytes, ByteOrder::Little, &tree, CodecOptions::default()).unwrap();
        assert_eq!(expected, vec![PPtr::new(2, 20)]);
        assert_eq!(
            scan_pptrs_with_options(&bytes, ByteOrder::Little, &tree, CodecOptions::default(),)
                .unwrap()
                .unwrap(),
            expected
        );
    }

    #[test]
    fn pptr_scanner_matches_owned_errors_for_malformed_trees() {
        let malformed_vector = TypeTree {
            nodes: vec![structure(
                "vector",
                "items",
                vec![structure("Array", "Array", vec![leaf("int", "size")])],
            )],
        };
        let cases = vec![
            (TypeTree::default(), Vec::new()),
            (
                TypeTree {
                    nodes: vec![leaf("int", "first"), leaf("int", "second")],
                },
                Vec::new(),
            ),
            (
                TypeTree {
                    nodes: vec![structure("pair", "value", vec![leaf("int", "first")])],
                },
                Vec::new(),
            ),
            (malformed_vector, Vec::new()),
            (
                TypeTree {
                    nodes: vec![leaf("Unknown", "value")],
                },
                Vec::new(),
            ),
            (
                TypeTree {
                    nodes: vec![structure(
                        "ReferencedObject",
                        "value",
                        vec![leaf("ReferencedObjectData", "data")],
                    )],
                },
                Vec::new(),
            ),
            (
                TypeTree {
                    nodes: vec![structure(
                        "ReferencedObject",
                        "value",
                        vec![leaf("int", "type"), leaf("ReferencedObjectData", "data")],
                    )],
                },
                1i32.to_le_bytes().to_vec(),
            ),
        ];
        for (index, (tree, bytes)) in cases.into_iter().enumerate() {
            let decoded = decoded_pptrs(&bytes, ByteOrder::Little, &tree, CodecOptions::default());
            let scanned =
                scan_pptrs_with_options(&bytes, ByteOrder::Little, &tree, CodecOptions::default());
            match (decoded, scanned) {
                (Ok(expected), Ok(Some(actual))) => assert_eq!(actual, expected),
                (Err(expected), Err(actual)) => {
                    assert_eq!(actual.to_string(), expected.to_string(), "case {index}")
                }
                (expected, actual) => panic!(
                    "malformed tree mismatch in case {index}: decoded={expected:?}, scanned={actual:?}"
                ),
            }
        }
    }

    #[test]
    fn invalid_utf8_string_and_alignment_round_trip() {
        let mut root = leaf("string", "text");
        root.meta_flags = ALIGN_BYTES;
        let tree = TypeTree { nodes: vec![root] };
        let bytes = vec![3, 0, 0, 0, b'a', 0x80, b'z', 0];
        let value = deserialize(&bytes, ByteOrder::Little, &tree).unwrap();
        assert_eq!(
            value.as_unity_string().unwrap().as_bytes(),
            &[b'a', 0x80, b'z']
        );
        assert_eq!(serialize(&value, ByteOrder::Little, &tree).unwrap(), bytes);
    }

    #[test]
    fn vectors_keep_bytes_bools_and_signed_integers_distinct() {
        let tree = TypeTree {
            nodes: vec![structure(
                "Arrays",
                "Base",
                vec![
                    vector("vector", "bytes", leaf("UInt8", "data"), ALIGN_BYTES),
                    vector("vector", "signed", leaf("SInt8", "data"), 0),
                    vector("vector", "bools", leaf("bool", "data"), 0),
                ],
            )],
        };
        let value = Value::Struct(vec![
            Field::new("bytes", Value::Bytes(vec![0, 128, 255])),
            Field::new(
                "signed",
                Value::Array(vec![Value::Int(-1), Value::Int(0), Value::Int(127)]),
            ),
            Field::new(
                "bools",
                Value::Array(vec![Value::Bool(false), Value::Bool(true)]),
            ),
        ]);
        let encoded = serialize(&value, ByteOrder::Little, &tree).unwrap();
        let decoded = deserialize(&encoded, ByteOrder::Little, &tree).unwrap();
        assert_eq!(decoded, value);
        assert_eq!(encoded.get(7), Some(&0));
    }

    #[test]
    fn maps_and_structs_retain_duplicate_keys() {
        let pair = structure(
            "pair",
            "data",
            vec![leaf("int", "first"), leaf("int", "second")],
        );
        let tree = TypeTree {
            nodes: vec![structure(
                "Duplicates",
                "Base",
                vec![
                    leaf("int", "same"),
                    leaf("int", "same"),
                    vector("map", "lookup", pair, 0),
                ],
            )],
        };
        let value = Value::Struct(vec![
            Field::new("same", Value::Int(1)),
            Field::new("same", Value::Int(2)),
            Field::new(
                "lookup",
                Value::Map(vec![
                    (Value::Int(7), Value::Int(10)),
                    (Value::Int(7), Value::Int(20)),
                ]),
            ),
        ]);
        let encoded = serialize(&value, ByteOrder::Little, &tree).unwrap();
        let decoded = deserialize(&encoded, ByteOrder::Little, &tree).unwrap();
        assert_eq!(decoded, value);
        assert_eq!(decoded.get_all("same").len(), 2);
        assert_eq!(decoded.get("lookup").unwrap().as_map().unwrap().len(), 2);
    }

    #[test]
    fn modern_blob_preserves_metadata_in_both_byte_orders() {
        let mut child = leaf("UInt64", "value");
        child.byte_size = 8;
        child.version = -7;
        child.type_flags = 0xa5;
        child.index = Some(-123);
        child.meta_flags = ALIGN_BYTES | 3;
        child.ref_type_hash = Some(u64::MAX - 4);
        child.set_name(UnityString::new(vec![b'v', 0x80]));
        let mut root = structure("BlobRoot", "Base", vec![child]);
        root.version = 12;
        root.type_flags = 3;
        root.index = Some(44);
        root.meta_flags = 9;
        root.ref_type_hash = Some(0x1234_5678_9abc_def0);
        let tree = TypeTree { nodes: vec![root] };

        for order in [ByteOrder::Little, ByteOrder::Big] {
            let first_bytes = dump_blob(&tree, 19, order).unwrap();
            let parsed = parse_blob_endian(&first_bytes, 19, order).unwrap();
            let second_bytes = dump_blob(&parsed, 19, order).unwrap();
            let reparsed = parse_blob_endian(&second_bytes, 19, order).unwrap();
            assert_eq!(parsed, reparsed);
            let parsed_child = &parsed.root().unwrap().children[0];
            assert!(parsed.root().unwrap().type_name_bytes.is_some());
            assert!(parsed_child.type_name_bytes.is_some());
            assert!(parsed_child.name_bytes.is_some());
            assert_eq!(parsed_child.version, -7);
            assert_eq!(parsed_child.type_flags, 0xa5);
            assert_eq!(parsed_child.index, Some(-123));
            assert_eq!(parsed_child.ref_type_hash, Some(u64::MAX - 4));
            assert_eq!(parsed_child.name_bytes(), &[b'v', 0x80]);
        }
    }

    #[test]
    fn recursive_legacy_tree_round_trips_all_conditional_fields() {
        let mut child = leaf("int", "answer");
        child.byte_size = 4;
        child.version = 6;
        child.type_flags = -3;
        child.variable_count = Some(17);
        child.index = Some(22);
        child.meta_flags = ALIGN_BYTES;
        child.meta_flags_present = true;
        let mut root = structure("Legacy", "Base", vec![child]);
        root.variable_count = Some(2);
        root.index = Some(1);
        root.meta_flags_present = true;
        let tree = TypeTree { nodes: vec![root] };

        for order in [ByteOrder::Little, ByteOrder::Big] {
            let bytes = dump_old(&tree, 2, order).unwrap();
            let parsed = parse_old_endian(&bytes, 2, order).unwrap();
            let redumped = dump_old(&parsed, 2, order).unwrap();
            assert_eq!(redumped, bytes);
            let parsed_child = &parsed.root().unwrap().children[0];
            assert_eq!(parsed_child.variable_count, Some(17));
            assert_eq!(parsed_child.index, Some(22));
            assert_eq!(parsed_child.type_flags, -3);
            assert_eq!(parsed_child.meta_flags, ALIGN_BYTES);
        }
    }

    #[test]
    fn repeated_managed_registry_is_only_encoded_once() {
        let registry = structure(
            "ManagedReferencesRegistry",
            "references",
            vec![leaf("int", "version")],
        );
        let tree = TypeTree {
            nodes: vec![structure("Root", "Base", vec![registry.clone(), registry])],
        };
        let bytes = 3i32.to_le_bytes();
        let value = deserialize(&bytes, ByteOrder::Little, &tree).unwrap();
        assert_eq!(value.get_all("references").len(), 1);
        assert_eq!(serialize(&value, ByteOrder::Little, &tree).unwrap(), bytes);
    }

    struct OneReference {
        node: Node,
    }

    impl ReferencedTypeResolver for OneReference {
        fn resolve(&self, referenced_type: &ReferencedType) -> Option<&Node> {
            (referenced_type.class == "Thing").then_some(&self.node)
        }
    }

    #[test]
    fn referenced_object_uses_generic_type_resolver() {
        let type_descriptor = structure(
            "ManagedType",
            "type",
            vec![
                leaf("string", "class"),
                leaf("string", "ns"),
                leaf("string", "asm"),
            ],
        );
        let tree = TypeTree {
            nodes: vec![structure(
                "ReferencedObject",
                "reference",
                vec![
                    leaf("SInt64", "rid"),
                    type_descriptor,
                    leaf("ReferencedObjectData", "data"),
                ],
            )],
        };
        let resolver = OneReference {
            node: structure("Thing", "data", vec![leaf("UInt64", "number")]),
        };
        let value = Value::Struct(vec![
            Field::new("rid", Value::Int(8)),
            Field::new(
                "type",
                Value::Struct(vec![
                    Field::new("class", Value::String("Thing".into())),
                    Field::new("ns", Value::String("Example".into())),
                    Field::new("asm", Value::String("Assembly".into())),
                ]),
            ),
            Field::new(
                "data",
                Value::Struct(vec![Field::new("number", Value::UInt(u64::MAX))]),
            ),
        ]);
        let options = CodecOptions {
            referenced_types: Some(&resolver),
            ..CodecOptions::default()
        };
        let bytes = serialize_with_options(&value, ByteOrder::Little, &tree, options).unwrap();
        let decoded = deserialize_with_options(&bytes, ByteOrder::Little, &tree, options).unwrap();
        assert_eq!(decoded, value);
        assert_eq!(
            scan_pptrs_with_options(&bytes, ByteOrder::Little, &tree, options)
                .unwrap()
                .unwrap(),
            crate::dynamic::collect_pptrs(&decoded, &options.limits).unwrap()
        );
    }

    #[test]
    fn pptr_scanner_resolves_managed_reference_payloads() {
        let type_descriptor = structure(
            "ManagedType",
            "m_Type",
            vec![
                leaf("string", "m_ClassName"),
                leaf("string", "m_NameSpace"),
                leaf("string", "m_AssemblyName"),
            ],
        );
        let tree = TypeTree {
            nodes: vec![structure(
                "ReferencedObject",
                "reference",
                vec![
                    leaf("SInt64", "rid"),
                    type_descriptor,
                    leaf("ReferencedObjectData", "data"),
                ],
            )],
        };
        let resolver = OneReference {
            node: pointer_node("data"),
        };
        let value = Value::Struct(vec![
            Field::new("rid", Value::Int(8)),
            Field::new(
                "m_Type",
                Value::Struct(vec![
                    Field::new("m_ClassName", Value::String("Thing".into())),
                    Field::new("m_NameSpace", Value::String("Example".into())),
                    Field::new("m_AssemblyName", Value::String("Assembly".into())),
                ]),
            ),
            Field::new("data", PPtr::new(5, 1234).to_value()),
        ]);
        let options = CodecOptions {
            referenced_types: Some(&resolver),
            ..CodecOptions::default()
        };
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let bytes = serialize_with_options(&value, order, &tree, options).unwrap();
            let expected = decoded_pptrs(&bytes, order, &tree, options).unwrap();
            assert_eq!(expected, vec![PPtr::new(5, 1234)]);
            assert_eq!(
                scan_pptrs_with_options(&bytes, order, &tree, options)
                    .unwrap()
                    .unwrap(),
                expected
            );
            for length in 0..=bytes.len() {
                let decoded = decoded_pptrs(&bytes[..length], order, &tree, options);
                let scanned = scan_pptrs_with_options(&bytes[..length], order, &tree, options);
                match (decoded, scanned) {
                    (Ok(expected), Ok(Some(actual))) => assert_eq!(actual, expected),
                    (Err(expected), Err(actual)) => {
                        assert_eq!(actual.to_string(), expected.to_string(), "prefix {length}")
                    }
                    (expected, actual) => panic!(
                        "managed scanner mismatch at prefix {length}: decoded={expected:?}, scanned={actual:?}"
                    ),
                }
            }
        }
    }

    #[test]
    fn limits_and_exact_consumption_are_enforced() {
        let scalar_tree = TypeTree {
            nodes: vec![leaf("int", "value")],
        };
        assert!(deserialize(&[1, 0, 0, 0, 9], ByteOrder::Little, &scalar_tree).is_err());

        let array_tree = TypeTree {
            nodes: vec![vector("vector", "items", leaf("int", "data"), 0)],
        };
        let limits = Limits {
            max_array_len: 2,
            ..Limits::default()
        };
        let bytes = 3i32.to_le_bytes();
        assert!(deserialize_with_limits(&bytes, ByteOrder::Little, &array_tree, &limits).is_err());
    }

    proptest! {
        #[test]
        fn malformed_blob_and_object_inputs_return_without_panicking(data in prop::collection::vec(any::<u8>(), 0..256)) {
            let limits = Limits::conservative();
            let _ = parse_blob_with_limits(&data, 19, ByteOrder::Little, &limits);
            let tree = TypeTree { nodes: vec![leaf("string", "value")] };
            let _ = deserialize_with_limits(&data, ByteOrder::Little, &tree, &limits);
        }
    }
}
