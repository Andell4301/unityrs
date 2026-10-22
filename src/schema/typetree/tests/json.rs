use super::*;

#[test]
fn flat_json_import_rebuilds_hierarchy_from_levels() {
    let json = r#"[
        {"m_Level":0,"m_Type":"MonoBehaviour","m_Name":"Base","m_ByteSize":-1,"m_Version":1},
        {"m_Level":1,"m_Type":"int","m_Name":"health","m_ByteSize":4,"m_Version":1,"m_MetaFlag":0},
        {"m_Level":1,"m_Type":"string","m_Name":"title","m_ByteSize":-1,"m_Version":1,"m_MetaFlag":16384}
    ]"#;
    let tree = TypeTree::from_json(json).unwrap();
    let root = tree.root().unwrap();
    assert_eq!(root.type_name, "MonoBehaviour");
    assert_eq!(root.children.len(), 2);
    assert_eq!(root.children[0].name, "health");
    assert!(root.children[1].is_aligned());
}

#[test]
fn nested_json_import_accepts_children_and_field_aliases() {
    let json = r#"{
        "type_name":"Root","name":"Base","byte_size":-1,
        "children":[{"type":"int","name":"value","byteSize":4,"metaFlags":0}]
    }"#;
    let tree = TypeTree::from_json(json).unwrap();
    let root = tree.root().unwrap();
    assert_eq!(root.children[0].type_name, "int");
    assert_eq!(root.children[0].level, 1);
}

#[test]
fn json_import_enforces_depth_and_node_limits() {
    let json = r#"[
        {"m_Level":0,"m_Type":"Root","m_Name":"Base"},
        {"m_Level":1,"m_Type":"int","m_Name":"value"}
    ]"#;
    let limits = Limits {
        max_type_tree_nodes: 1,
        ..Limits::default()
    };
    assert!(matches!(
        TypeTree::from_json_with_limits(json, &limits),
        Err(Error::LimitExceeded { .. })
    ));
}

#[test]
fn json_export_round_trips_nested_nodes_and_levels() {
    let mut root = structure(
        "MonoBehaviour",
        "Base",
        vec![leaf("int", "health"), leaf("string", "title")],
    );
    root.children[1].meta_flags = ALIGN_BYTES;
    let tree = TypeTree { nodes: vec![root] };

    let json = tree.to_json_string().unwrap();
    let reparsed = TypeTree::from_json(&json).unwrap();
    let root = reparsed.root().unwrap();
    assert_eq!(root.type_name, "MonoBehaviour");
    assert_eq!(root.children.len(), 2);
    assert_eq!(root.children[0].level, 1);
    assert!(root.children[1].is_aligned());
}

#[test]
fn dump_structure_indents_each_node_with_its_field_metadata() {
    let tree = TypeTree {
        nodes: vec![structure("Root", "Base", vec![leaf("int", "value")])],
    };
    assert_eq!(
        tree.dump_structure(),
        concat!(
            "  Root Base // ByteSize{-1}, Index{0}, Version{1}, TypeFlags{0}, MetaFlag{0}\n",
            "    int value // ByteSize{0}, Index{0}, Version{1}, TypeFlags{0}, MetaFlag{0}"
        )
    );
    let flat = tree.to_flat_json_value();
    assert_eq!(flat.as_array().map(Vec::len), Some(2));
}
