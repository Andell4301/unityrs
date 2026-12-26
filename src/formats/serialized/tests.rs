use super::*;

fn lookup_object(path_id: i64) -> ObjectInfo {
    let source = Arc::new(vec![u8::try_from(path_id).unwrap_or(0)]);
    ObjectInfo {
        path_id,
        byte_start: 0,
        byte_size: 1,
        type_id: 0,
        class_id: 0,
        raw_type_id: 0,
        type_index: -1,
        is_destroyed: None,
        script_type_index: None,
        is_stripped: None,
        source,
        source_range: 0..1,
        replacement: None,
    }
}

pub(crate) fn minimal_v22() -> Vec<u8> {
    let mut metadata = Writer::new(ByteOrder::Little);
    metadata.write_cstring("2022.3.62f2").unwrap();
    metadata.write_i32(13).unwrap();
    metadata.write_bool(false).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_cstring("").unwrap();
    let metadata = metadata.into_inner();
    let data_offset = align_up(48 + metadata.len(), 16, "test").unwrap();

    let mut file = Writer::new(ByteOrder::Big);
    file.write_u32(0).unwrap();
    file.write_u32(0).unwrap();
    file.write_u32(22).unwrap();
    file.write_u32(0).unwrap();
    file.write_bool(false).unwrap();
    file.write_bytes(&[0; 3]).unwrap();
    file.write_u32(metadata.len() as u32).unwrap();
    file.write_i64(data_offset as i64).unwrap();
    file.write_i64(data_offset as i64).unwrap();
    file.write_i64(0).unwrap();
    file.write_bytes(&metadata).unwrap();
    pad_writer_to(&mut file, data_offset).unwrap();
    file.into_inner()
}

pub(crate) fn minimal_v22_with_object(class_id: i32) -> Vec<u8> {
    let mut file = SerializedFile::from_bytes(minimal_v22()).unwrap();
    file.types.push(SerializedType {
        class_id,
        is_stripped_type: Some(false),
        script_type_index: -1,
        script_id: None,
        old_type_hash: Some([0; 16]),
        tree: None,
        node_info_handler: None,
        fallback_tree: None,
        class_name: None,
        namespace: None,
        assembly_name: None,
        type_dependencies: None,
    });
    let mut object = lookup_object(42);
    object.type_id = class_id;
    object.class_id = class_id;
    object.raw_type_id = 0;
    object.type_index = 0;
    file.objects.push(object);
    file.save().unwrap()
}

// These fixtures write the upstream wire layout directly, without calling
// the TypeTree/SerializedFile serializers being exercised.
fn raw_tree_record(
    order: ByteOrder,
    hash: u8,
    blob_version: u32,
    nodes: &[(u8, u8, u64)],
    refs: &[[u8; 16]],
) -> Vec<u8> {
    let strings = b"Root\0Base\0int\0value\0";
    let mut record = Writer::new(order);
    record.write_bytes(b"mhtt").unwrap();
    record.write_u32(blob_version).unwrap();
    record.write_i32(nodes.len() as i32).unwrap();
    record.write_i32(strings.len() as i32).unwrap();
    for (index, &(level, flags, reference)) in nodes.iter().enumerate() {
        record.write_i16(1).unwrap();
        record.write_u8(level).unwrap();
        record.write_u8(flags).unwrap();
        record.write_u32(if index == 0 { 0 } else { 10 }).unwrap();
        record.write_u32(if index == 0 { 5 } else { 14 }).unwrap();
        record.write_i32(if index == 0 { -1 } else { 4 }).unwrap();
        record.write_i32(index as i32).unwrap();
        record.write_i32(0).unwrap();
        if blob_version >= 19 {
            record.write_u64(reference).unwrap();
        }
    }
    record.write_bytes(strings).unwrap();
    record.write_u32(refs.len() as u32).unwrap();
    for hash in refs {
        record.write_bytes(hash).unwrap();
    }
    let mut handler = Writer::new(order);
    handler.write_bytes(&[hash; 16]).unwrap();
    handler.write_u32(record.len() as u32).unwrap();
    handler.write_bytes(record.as_slice()).unwrap();
    handler.into_inner()
}

fn raw_empty_tree_record(order: ByteOrder, hash: u8) -> Vec<u8> {
    let mut handler = Writer::new(order);
    handler.write_bytes(&[hash; 16]).unwrap();
    handler.write_u32(0).unwrap();
    handler.into_inner()
}

fn raw_modern_file(
    version: u32,
    order: ByteOrder,
    tree_record: &[u8],
    reference_record: Option<&[u8]>,
    shared_records: &[Vec<u8>],
) -> Vec<u8> {
    let mut metadata = Writer::new(order);
    metadata.write_cstring("6000.5.0a1").unwrap();
    metadata.write_i32(13).unwrap();
    metadata.write_bool(true).unwrap();
    metadata.write_i32(1).unwrap();
    metadata.write_i32(49).unwrap();
    metadata.write_bool(false).unwrap();
    metadata.write_i16(-1).unwrap();
    metadata.write_bytes(&[0; 16]).unwrap();
    metadata.write_bytes(tree_record).unwrap();
    metadata.write_i32(0).unwrap(); // type dependencies
    metadata.write_i32(1).unwrap(); // object count
    metadata.align(4).unwrap();
    metadata.write_i64(42).unwrap();
    metadata.write_i64(0).unwrap();
    metadata.write_u32(4).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap(); // scripts
    metadata.write_i32(0).unwrap(); // externals
    metadata
        .write_i32(i32::from(reference_record.is_some()))
        .unwrap();
    if let Some(reference_record) = reference_record {
        metadata.write_i32(49).unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i16(-1).unwrap();
        metadata.write_bytes(&[0; 16]).unwrap();
        metadata.write_bytes(reference_record).unwrap();
        metadata.write_cstring("Thing").unwrap();
        metadata.write_cstring("Example").unwrap();
        metadata.write_cstring("Assembly").unwrap();
    }
    if version >= 26 {
        metadata.write_i32(shared_records.len() as i32).unwrap();
        for record in shared_records {
            metadata.write_bytes(record).unwrap();
        }
    }
    metadata.write_cstring("record-boundary").unwrap();
    let data_offset = align_up(48 + metadata.len(), 16, "test").unwrap();
    let mut file = Writer::new(ByteOrder::Big);
    file.write_u32(0).unwrap();
    file.write_u32(0).unwrap();
    file.write_u32(version).unwrap();
    file.write_u32(0).unwrap();
    file.write_bool(order == ByteOrder::Big).unwrap();
    file.write_bytes(&[0; 3]).unwrap();
    file.write_u32(metadata.len() as u32).unwrap();
    file.write_i64((data_offset + 4) as i64).unwrap();
    file.write_i64(data_offset as i64).unwrap();
    file.write_i64(0).unwrap();
    file.write_bytes(metadata.as_slice()).unwrap();
    pad_writer_to(&mut file, data_offset).unwrap();
    file.order = order;
    file.write_i32(7).unwrap();
    file.into_inner()
}

#[test]
fn format_23_versioned_records_parse_and_edit_in_both_byte_orders() {
    for order in [ByteOrder::Little, ByteOrder::Big] {
        // The inner blob uses version 18's 24-byte nodes, independently of
        // the outer file version 23's versioned record layout.
        let record = raw_tree_record(order, 10, 18, &[(0, 0, 0), (1, 0, 0)], &[]);
        let empty = raw_empty_tree_record(order, 11);
        let mut file =
            SerializedFile::from_bytes(raw_modern_file(23, order, &record, Some(&empty), &[]))
                .unwrap();
        assert_eq!(
            file.types[0]
                .node_info_handler
                .as_ref()
                .unwrap()
                .info
                .as_ref()
                .unwrap()
                .version,
            18
        );
        assert!(file.ref_types[0].tree.is_none());
        assert!(
            file.ref_types[0]
                .node_info_handler
                .as_ref()
                .unwrap()
                .info
                .is_none()
        );
        assert_eq!(file.ref_types[0].class_name.as_ref().unwrap(), "Thing");
        assert_eq!(file.user_information.as_ref().unwrap(), "record-boundary");
        assert_eq!(
            file.read_object_value(42).unwrap().get("value"),
            Some(&Value::Int(7))
        );
        file.types[0].tree.as_mut().unwrap().nodes[0].children[0].set_name("answer");
        let reparsed = SerializedFile::from_bytes(file.save().unwrap()).unwrap();
        assert_eq!(
            reparsed.read_object_value(42).unwrap().get("answer"),
            Some(&Value::Int(7))
        );
        assert_eq!(
            reparsed.types[0].node_info_handler.as_ref().unwrap().hash,
            [10; 16]
        );
        assert!(
            reparsed.ref_types[0]
                .node_info_handler
                .as_ref()
                .unwrap()
                .info
                .is_none()
        );
        file.ref_types[0].tree = Some(TypeTree::default());
        assert!(file.save().unwrap_err().to_string().contains("disagree"));
    }
}

#[test]
fn format_26_nested_shared_trees_resolve_and_round_trip_in_both_byte_orders() {
    for order in [ByteOrder::Little, ByteOrder::Big] {
        let record = raw_tree_record(order, 10, 19, &[(0, 32, 0)], &[[1; 16]]);
        let shared = vec![
            raw_tree_record(order, 1, 19, &[(0, 32, 0)], &[[2; 16]]),
            raw_tree_record(order, 2, 19, &[(0, 0, 0), (1, 0, 0)], &[]),
        ];
        let mut file =
            SerializedFile::from_bytes(raw_modern_file(26, order, &record, Some(&record), &shared))
                .unwrap();
        assert_eq!(
            file.read_object_value(42).unwrap().get("value"),
            Some(&Value::Int(7))
        );
        assert_eq!(
            file.ref_types[0].tree.as_ref().unwrap().nodes[0]
                .children
                .len(),
            1
        );
        let saved = file.save().unwrap();
        let reparsed = SerializedFile::from_bytes(saved.clone()).unwrap();
        assert_eq!(reparsed.save().unwrap(), saved);
        assert_eq!(
            reparsed.types[0].tree.as_ref().unwrap().nodes[0]
                .children
                .len(),
            1
        );
        // Resolved children must not be duplicated into a shared reference's
        // wire blob. The original node-info tree still contains only the root.
        assert!(
            reparsed.types[0]
                .node_info_handler
                .as_ref()
                .unwrap()
                .info
                .as_ref()
                .unwrap()
                .tree
                .nodes[0]
                .children
                .is_empty()
        );
        file.shared_subtrees[1].info.as_mut().unwrap().tree.nodes[0].children[0]
            .set_name("shared_answer");
        let edited = SerializedFile::from_bytes(file.save().unwrap()).unwrap();
        assert_eq!(
            edited.read_object_value(42).unwrap().get("shared_answer"),
            Some(&Value::Int(7))
        );
    }
}

#[test]
fn malformed_shared_tree_references_and_expansion_limits_are_rejected() {
    let order = ByteOrder::Little;
    let root = raw_tree_record(order, 10, 19, &[(0, 32, 0)], &[[1; 16]]);
    let cycle = vec![
        raw_tree_record(order, 1, 19, &[(0, 32, 0)], &[[2; 16]]),
        raw_tree_record(order, 2, 19, &[(0, 32, 0)], &[[1; 16]]),
    ];
    let cases = [
        (root.clone(), Vec::new(), "hash is missing"),
        (
            raw_tree_record(order, 10, 19, &[(0, 32, 1)], &[[1; 16]]),
            Vec::new(),
            "index 1 is out of range",
        ),
        (
            raw_tree_record(order, 10, 18, &[(0, 32, 0)], &[[1; 16]]),
            Vec::new(),
            "no reference index",
        ),
        (root.clone(), cycle, "cyclic"),
    ];
    for (record, shared, expected) in cases {
        let error = SerializedFile::from_bytes(raw_modern_file(26, order, &record, None, &shared))
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    let shared = vec![raw_tree_record(order, 1, 19, &[(0, 0, 0), (1, 0, 0)], &[])];
    let duplicate = vec![shared[0].clone(), shared[0].clone()];
    assert!(
        SerializedFile::from_bytes(raw_modern_file(26, order, &root, None, &duplicate))
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );
    let branching = raw_tree_record(
        order,
        10,
        19,
        &[(0, 0, 0), (1, 32, 0), (1, 32, 0)],
        &[[1; 16]],
    );
    let limits = Limits {
        max_type_tree_nodes: 4,
        ..Limits::default()
    };
    let bytes = raw_modern_file(26, order, &branching, None, &shared);
    assert!(matches!(
        SerializedFile::from_bytes_with_limits(bytes, limits),
        Err(Error::LimitExceeded { .. })
    ));
    let depth_limited = Limits {
        max_type_tree_depth: 1,
        ..Limits::default()
    };
    let bytes = raw_modern_file(26, order, &branching, None, &shared);
    assert!(matches!(
        SerializedFile::from_bytes_with_limits(bytes, depth_limited),
        Err(Error::LimitExceeded { .. })
    ));
    let bytes = raw_modern_file(26, order, &root, None, &shared);
    let shallow = SerializedFile::from_bytes_with_limits(bytes, depth_limited).unwrap();
    assert_eq!(
        shallow.types[0].tree.as_ref().unwrap().nodes[0].children[0].level,
        1
    );
    let empty = vec![raw_empty_tree_record(order, 1)];
    let limits = Limits {
        max_type_tree_depth: 0,
        ..Limits::default()
    };
    let file = SerializedFile::from_bytes_with_limits(
        raw_modern_file(26, order, &root, None, &empty),
        limits,
    )
    .unwrap();
    assert!(
        file.types[0].tree.as_ref().unwrap().nodes[0]
            .children
            .is_empty()
    );
}

#[test]
fn shared_tree_alias_chains_have_an_independent_recursion_bound() {
    let order = ByteOrder::Little;
    let record = raw_tree_record(order, 10, 19, &[(0, 32, 0)], &[1u128.to_le_bytes()]);
    let shared: Vec<_> = (1u128..=514)
        .map(|index| {
            let mut record =
                raw_tree_record(order, 0, 19, &[(0, 32, 0)], &[(index + 1).to_le_bytes()]);
            record[..16].copy_from_slice(&index.to_le_bytes());
            record
        })
        .collect();
    let limits = Limits {
        max_type_tree_depth: 0,
        ..Limits::default()
    };
    let error = SerializedFile::from_bytes_with_limits(
        raw_modern_file(26, order, &record, None, &shared),
        limits,
    )
    .unwrap_err();
    assert!(matches!(error, Error::LimitExceeded { .. }));
    assert!(error.to_string().contains("recursion"));
}

#[test]
fn type_tree_record_sizes_and_hash_counts_are_bounded() {
    for order in [ByteOrder::Little, ByteOrder::Big] {
        let record = raw_tree_record(order, 10, 19, &[(0, 0, 0), (1, 0, 0)], &[]);
        let actual_size = u32::try_from(record.len() - 20).unwrap();
        for bad_size in [1, 7, actual_size - 4, actual_size + 4] {
            let mut damaged = record.clone();
            let bytes = match order {
                ByteOrder::Little => bad_size.to_le_bytes(),
                ByteOrder::Big => bad_size.to_be_bytes(),
            };
            damaged[16..20].copy_from_slice(&bytes);
            // Extra bytes mimic a following valid record. A short length may
            // never borrow its data to complete this record's reference count.
            damaged.extend_from_slice(&[0; 24]);
            let mut reader = Reader::new(&damaged, order);
            assert!(TypeTreeNodeInfoHandler::read(&mut reader, &Limits::default()).is_err());
            assert_eq!(reader.pos(), u64::from(bad_size) + 20);
        }
        let refs = raw_tree_record(order, 10, 19, &[(0, 0, 0)], &[[1; 16], [2; 16]]);
        let limits = Limits {
            max_collection_len: 1,
            ..Limits::default()
        };
        assert!(matches!(
            TypeTreeNodeInfoHandler::read(&mut Reader::new(&refs, order), &limits),
            Err(Error::LimitExceeded { .. })
        ));
        let limits = Limits {
            max_input_size: 8,
            ..Limits::default()
        };
        assert!(matches!(
            TypeTreeNodeInfoHandler::read(&mut Reader::new(&record, order), &limits),
            Err(Error::LimitExceeded { .. })
        ));
        let mut damaged = record.clone();
        damaged[20] ^= 1;
        assert!(
            TypeTreeNodeInfoHandler::read(&mut Reader::new(&damaged, order), &Limits::default())
                .unwrap_err()
                .to_string()
                .contains("magic")
        );
    }
}

#[test]
fn parses_and_rebuilds_minimal_v22() {
    let bytes = minimal_v22();
    let file = SerializedFile::from_bytes(bytes).unwrap();
    assert_eq!(file.version, 22);
    assert_eq!(file.unity_version, "2022.3.62f2");
    assert_eq!(file.target_platform, BuildTarget::ANDROID);
    assert!(!file.enable_type_tree);
    assert!(file.objects.is_empty());

    let saved = file.save().unwrap();
    let reparsed = SerializedFile::from_bytes(saved).unwrap();
    assert_eq!(reparsed.version, 22);
    assert_eq!(reparsed.unity_version, "2022.3.62f2");
    assert_eq!(
        reparsed.header.file_size as usize,
        reparsed.raw_bytes().len()
    );
}

#[test]
fn rejects_truncated_object_table() {
    let mut bytes = minimal_v22();
    let metadata_start = 48;
    let mut reader = Reader::new(&bytes[metadata_start..], ByteOrder::Little);
    reader.read_cstring().unwrap();
    reader.skip(5).unwrap();
    reader.skip(4).unwrap();
    let object_count_offset = metadata_start + reader.pos() as usize;
    bytes[object_count_offset..object_count_offset + 4].copy_from_slice(&1i32.to_le_bytes());
    assert!(SerializedFile::from_bytes(bytes).is_err());
}

#[test]
fn platform_update_round_trips_through_rebuild() {
    let file = SerializedFile::from_bytes(minimal_v22()).unwrap();
    let saved = file.with_target_platform(20).unwrap();
    let reparsed = SerializedFile::from_bytes(saved).unwrap();
    assert_eq!(reparsed.target_platform, BuildTarget::WEB_GL);
}

#[test]
fn texture_array_object_decodes_streamed_layers_for_the_file_platform() {
    use crate::bundle::{BundleEntry, UnityBundle};
    use crate::enums::ClassIDType;
    use crate::resource::ResourceStore;
    use crate::value::Field;

    let bytes = minimal_v22_with_object(ClassIDType::TEXTURE2_D_ARRAY.value());
    let mut file = SerializedFile::from_bytes(bytes).unwrap();
    file.set_target_platform(BuildTarget::XBOX360);
    let settings = Value::Struct(vec![
        Field::new("m_FilterMode", Value::Int(0)),
        Field::new("m_Aniso", Value::Int(0)),
        Field::new("m_MipBias", Value::Float32(0.0)),
        Field::new("m_WrapU", Value::Int(0)),
        Field::new("m_WrapV", Value::Int(0)),
        Field::new("m_WrapW", Value::Int(0)),
    ]);
    let stream = Value::Struct(vec![
        Field::new("offset", Value::UInt(2)),
        Field::new("size", Value::UInt(16)),
        Field::new("path", Value::String("archive:/layers.resS".into())),
    ]);
    let mut value = Value::Struct(vec![
        Field::new("m_Name", Value::String("layers".into())),
        Field::new("m_ForcedFallbackFormat", Value::Int(0)),
        Field::new("m_DownscaleFallback", Value::Bool(false)),
        Field::new("m_IsAlphaChannelOptional", Value::Bool(false)),
        Field::new("m_ColorSpace", Value::Int(1)),
        Field::new("m_Format", Value::Int(96)), // BC1
        Field::new("m_Width", Value::Int(4)),
        Field::new("m_Height", Value::Int(4)),
        Field::new("m_Depth", Value::Int(2)),
        Field::new("m_MipCount", Value::Int(1)),
        Field::new("m_DataSize", Value::UInt(16)),
        Field::new("m_TextureSettings", settings),
        Field::new("m_UsageMode", Value::Int(0)),
        Field::new("m_IsReadable", Value::Bool(true)),
        Field::new("image data", Value::Bytes(Vec::new())),
        Field::new("m_StreamData", stream),
    ]);
    file.write_object_value(42, &value).unwrap();
    let mut file = SerializedFile::from_bytes(file.save().unwrap()).unwrap();
    let object = file.object_ref(42).unwrap();

    // BC1 in Xbox 360 byte order. The first layer has a black last row.
    let data = vec![
        0, 0, // stream offset
        0xf8, 0, 0, 0, 0, 0, 0x55, 0, // red and black
        0x07, 0xe0, 0, 0, 0, 0, 0, 0, // green
    ];
    let mut resources = ResourceStore::default();
    resources.insert("layers.resS", data.clone()).unwrap();
    let layers = object
        .decode_texture2d_array(Some(&resources), false)
        .unwrap();
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].get_pixel(0, 0).0, [255, 0, 0, 255]);
    assert_eq!(layers[0].get_pixel(0, 3).0, [0, 0, 0, 255]);
    assert_eq!(layers[1].get_pixel(0, 0).0, [0, 255, 0, 255]);

    value.set("image data", Value::Bytes(data[2..].to_vec()));
    let mut bundle = UnityBundle::new_unityfs(7, "5.x.x", "2022.3.62f2");
    bundle.push_entry(BundleEntry::new("layers.resS", 0, data));
    let bundled = ObjectRef::new(object.info, &file, Some(&bundle));
    assert_eq!(bundled.decode_texture2d_array(None, false).unwrap(), layers);

    file.write_object_value(42, &value).unwrap();
    let inline = file
        .object_ref(42)
        .unwrap()
        .decode_texture2d_array(None, true)
        .unwrap();
    assert_eq!(inline[0].get_pixel(0, 0).0, [0, 0, 0, 255]);
    assert_eq!(inline[0].get_pixel(0, 3).0, [255, 0, 0, 255]);
    assert_eq!(inline[1], layers[1]);
}

#[test]
fn object_lookup_handles_sorted_and_publicly_reordered_tables() {
    let mut file = SerializedFile::from_bytes(minimal_v22()).unwrap();
    file.objects = vec![lookup_object(1), lookup_object(2), lookup_object(3)];
    assert_eq!(file.object(2).map(|object| object.path_id), Some(2));

    file.objects.swap(0, 2);
    assert_eq!(file.object(1).map(|object| object.path_id), Some(1));
    file.object_mut(2).unwrap().class_id = 28;
    assert_eq!(file.object(2).map(|object| object.class_id), Some(28));

    file.objects = vec![lookup_object(2), lookup_object(1), lookup_object(2)];
    file.objects.get_mut(2).unwrap().class_id = 99;
    assert_eq!(file.object(2).map(|object| object.class_id), Some(0));
    file.object_mut(2).unwrap().class_id = 28;
    assert_eq!(file.objects.first().map(|object| object.class_id), Some(28));
}

#[test]
fn parsing_reuses_the_input_allocation() {
    let bytes = minimal_v22();
    let source_pointer = bytes.as_ptr();
    let file = SerializedFile::from_bytes(bytes).unwrap();
    assert_eq!(file.raw_bytes().as_ptr(), source_pointer);
}

#[test]
fn parsing_can_share_a_range_of_parent_storage() {
    let bytes = minimal_v22_with_object(49);
    let start = 7usize;
    let mut storage = vec![0xa5; start];
    storage.extend_from_slice(&bytes);
    storage.extend_from_slice(&[0x5a; 3]);
    let storage = Arc::new(storage);
    let expected_pointer = storage.as_ptr().wrapping_add(start);
    let file = SerializedFile::from_shared_range(
        Arc::clone(&storage),
        start..start + bytes.len(),
        Limits::default(),
    )
    .unwrap();
    assert_eq!(file.raw_bytes(), bytes);
    assert_eq!(file.raw_bytes().as_ptr(), expected_pointer);
    let object = file.objects.first().unwrap();
    assert_eq!(object.path_id, 42);
    assert_eq!(object.raw_data().unwrap(), &[42]);

    let saved = file.save().unwrap();
    let reparsed = SerializedFile::from_bytes(saved).unwrap();
    assert_eq!(reparsed.objects.first().unwrap().raw_data().unwrap(), &[42]);
}

#[test]
fn object_order_avoids_an_index_for_sorted_tables_and_stabilizes_duplicates() {
    let sorted = vec![lookup_object(1), lookup_object(2), lookup_object(3)];
    assert!(build_object_order(&sorted).unwrap().is_none());

    let reordered = vec![
        lookup_object(3),
        lookup_object(1),
        lookup_object(1),
        lookup_object(2),
    ];
    assert_eq!(
        build_object_order(&reordered).unwrap().unwrap(),
        vec![1, 2, 3, 0]
    );
}
