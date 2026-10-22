//! Encode lossless dynamic values using a TypeTree.

use super::super::{Node, TypeTree};
use super::{
    CodecOptions, check_codec_depth, is_vector_node, referenced_type_from_fields, vector_nodes,
};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::ByteOrder;
use crate::value::{UnityString, Value};
use crate::writer::Writer;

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
