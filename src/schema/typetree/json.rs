//! UnityPy-compatible JSON import and export.

use super::blob::validate_blob_level;
use super::node::dump_node_structure;
use super::tree::build_tree;
use super::util::try_clone_string;
use super::{Node, TypeTree};
use crate::error::{Error, Result};
use crate::limits::Limits;

impl TypeTree {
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

pub(super) fn node_to_json_value(node: &Node, level: usize) -> serde_json::Value {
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
