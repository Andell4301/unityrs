use super::*;
use proptest::prelude::*;

#[test]
fn modern_blob_preserves_metadata_in_both_byte_orders() {
    let mut child = leaf("UInt64", "value");
    child.byte_size = 8;
    child.version = -7;
    child.type_flags = 0xa5;
    child.index = Some(-123);
    child.meta_flags = ALIGN_BYTES | 3;
    child.ref_type_hash = Some(u64::MAX - 4);
    child.set_name(UnityString::new(vec![b'v', 0x80]));
    let mut root = structure("BlobRoot", "Base", vec![child]);
    root.version = 12;
    root.type_flags = 3;
    root.index = Some(44);
    root.meta_flags = 9;
    root.ref_type_hash = Some(0x1234_5678_9abc_def0);
    let tree = TypeTree { nodes: vec![root] };

    for order in [ByteOrder::Little, ByteOrder::Big] {
        let first_bytes = dump_blob(&tree, 19, order).unwrap();
        let parsed = parse_blob_endian(&first_bytes, 19, order).unwrap();
        let second_bytes = dump_blob(&parsed, 19, order).unwrap();
        let reparsed = parse_blob_endian(&second_bytes, 19, order).unwrap();
        assert_eq!(parsed, reparsed);
        let parsed_child = &parsed.root().unwrap().children[0];
        assert!(parsed.root().unwrap().type_name_bytes.is_some());
        assert!(parsed_child.type_name_bytes.is_some());
        assert!(parsed_child.name_bytes.is_some());
        assert_eq!(parsed_child.version, -7);
        assert_eq!(parsed_child.type_flags, 0xa5);
        assert_eq!(parsed_child.index, Some(-123));
        assert_eq!(parsed_child.ref_type_hash, Some(u64::MAX - 4));
        assert_eq!(parsed_child.name_bytes(), &[b'v', 0x80]);
    }
}

#[test]
fn recursive_legacy_tree_round_trips_all_conditional_fields() {
    let mut child = leaf("int", "answer");
    child.byte_size = 4;
    child.version = 6;
    child.type_flags = -3;
    child.variable_count = Some(17);
    child.index = Some(22);
    child.meta_flags = ALIGN_BYTES;
    child.meta_flags_present = true;
    let mut root = structure("Legacy", "Base", vec![child]);
    root.variable_count = Some(2);
    root.index = Some(1);
    root.meta_flags_present = true;
    let tree = TypeTree { nodes: vec![root] };

    for order in [ByteOrder::Little, ByteOrder::Big] {
        let bytes = dump_old(&tree, 2, order).unwrap();
        let parsed = parse_old_endian(&bytes, 2, order).unwrap();
        let redumped = dump_old(&parsed, 2, order).unwrap();
        assert_eq!(redumped, bytes);
        let parsed_child = &parsed.root().unwrap().children[0];
        assert_eq!(parsed_child.variable_count, Some(17));
        assert_eq!(parsed_child.index, Some(22));
        assert_eq!(parsed_child.type_flags, -3);
        assert_eq!(parsed_child.meta_flags, ALIGN_BYTES);
    }
}

proptest! {
    #[test]
    fn malformed_blob_and_object_inputs_return_without_panicking(data in prop::collection::vec(any::<u8>(), 0..256)) {
        let limits = Limits::conservative();
        let _ = parse_blob_with_limits(&data, 19, ByteOrder::Little, &limits);
        let tree = TypeTree { nodes: vec![leaf("string", "value")] };
        let _ = deserialize_with_limits(&data, ByteOrder::Little, &tree, &limits);
    }
}
