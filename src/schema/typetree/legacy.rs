//! Recursive TypeTree encoding used by older SerializedFile versions.

use super::tree::{build_tree, flatten_tree};
use super::util::{check_input_size, decode_lossless_string_owned, require_consumed};
use super::{Node, TypeTree};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::{ByteOrder, Reader};
use crate::writer::Writer;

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
