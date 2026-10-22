//! Shared fixtures for metadata formats, value codecs, and pointer scanning.

use super::*;
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::ByteOrder;
use crate::reference::PPtr;
use crate::value::{Field, UnityString, Value};

mod codec;
mod formats;
mod json;
mod scan;

pub(super) fn leaf(type_name: &str, name: &str) -> Node {
    Node {
        type_name: type_name.to_owned(),
        name: name.to_owned(),
        version: 1,
        index: Some(0),
        meta_flags_present: true,
        ..Node::default()
    }
}

pub(super) fn structure(type_name: &str, name: &str, children: Vec<Node>) -> Node {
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

pub(super) fn pointer_node(name: &str) -> Node {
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

struct OneReference {
    node: Node,
}

impl ReferencedTypeResolver for OneReference {
    fn resolve(&self, referenced_type: &ReferencedType) -> Option<&Node> {
        (referenced_type.class == "Thing").then_some(&self.node)
    }
}
