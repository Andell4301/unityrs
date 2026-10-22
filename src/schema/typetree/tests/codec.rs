use super::*;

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
