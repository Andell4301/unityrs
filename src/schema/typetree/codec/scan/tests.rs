use super::super::super::tests::{leaf, pointer_node, structure};
use super::super::{deserialize_with_options, serialize};
use super::*;
use crate::limits::Limits;
use crate::value::{Field, Value};

#[test]
fn pptr_scanner_bounds_pointer_results_before_fallback() {
    let tree = TypeTree {
        nodes: vec![structure(
            "Root",
            "Base",
            vec![
                pointer_node("first"),
                pointer_node("second"),
                pointer_node("third"),
                leaf("SInt64", "tail"),
            ],
        )],
    };
    let value = Value::Struct(vec![
        Field::new("first", PPtr::new(0, 1).to_value()),
        Field::new("second", PPtr::new(0, 2).to_value()),
        Field::new("third", PPtr::new(0, 3).to_value()),
        Field::new("tail", Value::Int(4)),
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

    let mut reader = Reader::new(&bytes, ByteOrder::Little);
    let mut state = PPtrScanState {
        options,
        pointers: Vec::new(),
        pointer_limit_exceeded: false,
    };
    let scanned = scan_value(
        &mut reader,
        tree.root().unwrap(),
        0,
        &mut state,
        false,
        true,
    )
    .unwrap();
    assert_eq!(reader.remaining(), 0);
    assert_eq!(state.pointers, vec![PPtr::new(0, 1), PPtr::new(0, 2)]);
    assert!(state.pointer_limit_exceeded);
    assert!(scanned.stats.count > limits.max_array_len);
    assert!(
        scan_pptrs_with_options(&bytes, ByteOrder::Little, &tree, options)
            .unwrap()
            .is_none()
    );

    let decoded = deserialize_with_options(&bytes, ByteOrder::Little, &tree, options).unwrap();
    assert!(matches!(
        crate::dynamic::collect_pptrs(&decoded, &limits),
        Err(Error::LimitExceeded { .. })
    ));

    let truncated = &bytes[..bytes.len() - 1];
    let scanner_error =
        scan_pptrs_with_options(truncated, ByteOrder::Little, &tree, options).unwrap_err();
    let owned_error =
        deserialize_with_options(truncated, ByteOrder::Little, &tree, options).unwrap_err();
    assert_eq!(scanner_error.to_string(), owned_error.to_string());
}
