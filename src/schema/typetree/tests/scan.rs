use super::*;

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
