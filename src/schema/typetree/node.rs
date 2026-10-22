//! Lossless node model and human-readable tree formatting.

use super::ALIGN_BYTES;
use super::json::node_to_json_value;
use crate::value::UnityString;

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

impl TypeTree {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn root(&self) -> Option<&Node> {
        self.nodes.first()
    }
}

pub(super) fn dump_node_structure(node: &Node, indent: &str, output: &mut String) {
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
