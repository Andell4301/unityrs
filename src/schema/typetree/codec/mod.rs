//! Dynamic object codecs and managed-reference resolution.

mod decode;
mod encode;
mod scan;

pub use decode::{deserialize, deserialize_map, deserialize_with_limits, deserialize_with_options};
pub use encode::{serialize, serialize_with_limits, serialize_with_options};
pub(crate) use scan::scan_pptrs_with_options;

use super::{MAX_CODEC_RECURSION_DEPTH, Node};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::value::{Field, UnityString, Value};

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
