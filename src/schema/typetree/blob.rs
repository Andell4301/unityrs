//! Modern flat TypeTree blob encoding and its shared string buffer.

use super::tree::{build_tree, flatten_tree};
use super::util::{check_input_size, decode_lossless_string, require_consumed, try_clone_string};
use super::{Node, TypeTree};
use crate::common_strings;
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use crate::reader::{ByteOrder, Reader};
use crate::writer::Writer;
use std::collections::HashMap;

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

pub(super) fn validate_blob_level(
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
