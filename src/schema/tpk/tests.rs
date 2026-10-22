use super::*;

fn uncompressed_tpk(payload: &[u8]) -> Vec<u8> {
    let payload_len = u32::try_from(payload.len()).expect("test payload fits in a TPK");
    let mut data = Vec::new();
    data.extend_from_slice(&TPK_MAGIC.to_le_bytes());
    data.extend_from_slice(&[2, 0, 0, 0]);
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&payload_len.to_le_bytes());
    data.extend_from_slice(&payload_len.to_le_bytes());
    data.extend_from_slice(payload);
    data
}

fn empty_payload() -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&0i64.to_le_bytes());
    payload.extend_from_slice(&0i32.to_le_bytes());
    payload.extend_from_slice(&0i32.to_le_bytes());
    payload.extend_from_slice(&0i32.to_le_bytes());
    payload.extend_from_slice(&0i32.to_le_bytes());
    payload.extend_from_slice(&0i32.to_le_bytes());
    payload
}

#[test]
fn version_key_packs_components_and_defaults_to_final() {
    assert_eq!(
        unity_version_key("2022.3.62f2"),
        Some((2022u64 << 48) | (3u64 << 32) | (62u64 << 16) | (3u64 << 8) | 2u64)
    );
    assert_eq!(unity_version_key("5.0.0"), Some((5u64 << 48) | (3u64 << 8)));
}

#[test]
fn embedded_tpk_has_texture2d() {
    let tree = lookup_type_tree(28, "2022.3.62f2")
        .expect("TPK loads")
        .expect("Texture2D typetree exists");
    let root = tree.root().expect("root");
    assert_eq!(root.type_name, "Texture2D");
    assert!(root.children.iter().any(|child| child.name == "m_Name"));
    assert!(root.index.is_some());
}

#[test]
fn embedded_tpk_exposes_current_common_strings_and_classes() {
    assert_eq!(
        lookup_common_string(0, None).expect("TPK loads"),
        Some("AABB")
    );
    let ids = available_class_ids().expect("TPK loads");
    assert!(ids.contains(&28));
    assert!(ids.len() > 300);
}

#[test]
fn embedded_tpk_builds_hot_lookup_indices() {
    let database = embedded_database().expect("TPK loads");
    assert_eq!(database.class_indices.len(), database.classes.len());
    assert!(
        database
            .latest_common_strings
            .as_ref()
            .is_some_and(|lookup| !lookup.is_empty())
    );
}

#[test]
fn v1_latest_common_lookup_respects_the_latest_version_count() {
    let common = TpkCommonStrings::V1 {
        versions: vec![(1, 1)],
        string_indices: vec![0, 1],
    };
    let strings = vec!["first".to_owned(), "trailing".to_owned()];
    let lookup = common.latest_lookup(&strings).unwrap().unwrap();
    assert_eq!(lookup.len(), 1);
    assert_eq!(lookup.get(&0), Some(&0));
}

#[test]
fn caller_owned_database_matches_embedded_lookup() {
    let database = TypeTreeDatabase::from_tpk(embedded_tpk_bytes()).expect("TPK parses");
    let version = UnityVersion::parse("2022.3.62f2").expect("version parses");
    let tree = database
        .lookup_type_tree(28, &version)
        .expect("lookup succeeds")
        .expect("Texture2D exists");
    assert_eq!(
        tree.root().map(|node| node.type_name.as_str()),
        Some("Texture2D")
    );
    assert_eq!(database.lookup_common_string(0, None), Some("AABB"));
}

#[test]
fn caller_limits_bound_tpk_input_and_decompressed_payload() {
    let data = uncompressed_tpk(&empty_payload());
    let mut limits = Limits::conservative();
    limits.max_input_size = data.len() - 1;
    let input_error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
        .expect_err("input limit is enforced");
    assert!(matches!(input_error, Error::LimitExceeded { .. }));

    limits.max_input_size = data.len();
    limits.max_decompressed_size = empty_payload().len() - 1;
    let output_error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
        .expect_err("decompressed limit is enforced");
    assert!(matches!(output_error, Error::LimitExceeded { .. }));
}

#[test]
fn collection_count_is_bounded_before_reservation() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&0i64.to_le_bytes());
    payload.extend_from_slice(&0i32.to_le_bytes());
    payload.extend_from_slice(&2i32.to_le_bytes());
    let data = uncompressed_tpk(&payload);
    let mut limits = Limits::conservative();
    limits.max_collection_len = 1;
    let error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
        .expect_err("class count limit is enforced");
    assert!(matches!(error, Error::LimitExceeded { .. }));
}

#[test]
fn impossible_count_is_rejected_from_remaining_bytes() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&0i64.to_le_bytes());
    payload.extend_from_slice(&0i32.to_le_bytes());
    payload.extend_from_slice(&100i32.to_le_bytes());
    let data = uncompressed_tpk(&payload);
    let mut limits = Limits::conservative();
    limits.max_collection_len = 100;
    let error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
        .expect_err("truncated class list is rejected before reserving");
    assert!(matches!(error, Error::NotEnoughData { .. }));
}

#[test]
fn varint_strings_obey_string_limit() {
    let mut payload = empty_payload();
    payload.truncate(payload.len() - 4);
    payload.extend_from_slice(&1i32.to_le_bytes());
    payload.push(5);
    payload.extend_from_slice(b"hello");
    let data = uncompressed_tpk(&payload);
    let mut limits = Limits::conservative();
    limits.max_string_size = 4;
    let error = TypeTreeDatabase::from_tpk_with_limits(&data, &limits)
        .expect_err("string limit is enforced");
    assert!(matches!(error, Error::LimitExceeded { .. }));
}
