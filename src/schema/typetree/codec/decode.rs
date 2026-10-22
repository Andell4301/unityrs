//! Decode serialized object bytes into lossless dynamic values.

use super::super::util::{check_input_size, require_consumed};
use super::super::{Node, TypeTree};
use super::{
    CodecOptions, check_codec_depth, is_vector_node, referenced_type_from_fields, vector_nodes,
};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::{ByteOrder, Reader};
use crate::value::{Field, UnityString, Value};
use indexmap::IndexMap;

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
