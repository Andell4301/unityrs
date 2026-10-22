use super::*;

#[test]
fn retained_typetree_generator_attaches_to_files_loaded_later() {
    let (fixture, generated_tree) = v22_with_monobehaviour_and_script();
    let mut static_generator = crate::typetree_generator::StaticTypeTreeGenerator::new();
    static_generator.insert("Assembly-CSharp.dll", "Game.Player.Stats", generated_tree);
    let static_generator: Arc<dyn TypeTreeGenerator> = Arc::new(static_generator);
    let mut environment = Environment::new();
    let initial = environment
        .set_type_tree_generator(Arc::clone(&static_generator))
        .unwrap();
    assert!(initial.generated.is_empty());
    assert!(initial.failures.is_empty());

    environment.add_bytes("scripts.assets", fixture).unwrap();
    let (_, file) = environment.serialized_files().next().unwrap();
    assert!(
        file.types[0]
            .fallback_tree
            .as_ref()
            .unwrap()
            .root()
            .unwrap()
            .children
            .iter()
            .any(|node| node.name_is("health"))
    );
    let value = file.read_object_value(1).unwrap();
    assert_eq!(value.get("health").and_then(Value::as_i64), Some(42));

    let repeated = environment
        .populate_monobehaviour_type_trees(static_generator.as_ref())
        .unwrap();
    assert!(repeated.generated.is_empty());
    assert_eq!(repeated.embedded_or_custom, 1);
}

#[test]
fn retained_source_refresh_applies_configured_typetree_generator_to_dependencies() {
    let (fixture, generated_tree) = v22_with_monobehaviour_and_script();
    let filesystem = MemoryFileSystem::new([
        (
            "catalog/root.assets",
            minimal_v22_with_externals(&["scripts.assets"]),
        ),
        ("catalog/scripts.assets", fixture),
    ])
    .unwrap();
    let mut environment = Environment::from_filesystem_at_root(
        Arc::new(filesystem),
        "catalog",
        "catalog/root.assets",
    )
    .unwrap();
    let mut static_generator = crate::typetree_generator::StaticTypeTreeGenerator::new();
    static_generator.insert("Assembly-CSharp", "Game.Player.Stats", generated_tree);
    environment
        .set_type_tree_generator(Arc::new(static_generator))
        .unwrap();

    let refresh = environment.refresh_source().unwrap();
    assert_eq!(refresh.dependencies.loaded.len(), 1);
    let file = environment.find_serialized("scripts.assets").unwrap();
    let value = file.read_object_value(1).unwrap();
    assert_eq!(value.get("health").and_then(Value::as_i64), Some(42));
}

#[test]
fn typetree_generation_reports_resolved_identity_when_schema_is_missing() {
    let (fixture, _) = v22_with_monobehaviour_and_script();
    let mut environment = Environment::from_named_bytes("scripts.assets", fixture).unwrap();
    let report = environment
        .set_type_tree_generator(Arc::new(
            crate::typetree_generator::StaticTypeTreeGenerator::new(),
        ))
        .unwrap();

    assert_eq!(report.failures.len(), 1);
    assert_eq!(
        report.failures[0].script,
        Some(MonoScriptIdentity::new(
            "Assembly-CSharp",
            "Game.Player",
            "Stats"
        ))
    );
    assert!(report.failures[0].message.contains("returned no schema"));
}

#[test]
fn typetree_generation_recognizes_legacy_negative_script_type_ids() {
    let (fixture, generated_tree) = v22_with_monobehaviour_and_script();
    let mut environment = Environment::from_named_bytes("legacy.assets", fixture).unwrap();
    let EnvironmentFile::Serialized(file) = &mut environment.entries[0].file else {
        panic!("fixture was not parsed as a SerializedFile");
    };
    // Before format 16, script type IDs are negative while their objects
    // still use class 114.
    file.types[0].class_id = -7;

    let mut static_generator = crate::typetree_generator::StaticTypeTreeGenerator::new();
    static_generator.insert("Assembly-CSharp", "Game.Player.Stats", generated_tree);
    let report = environment
        .set_type_tree_generator(Arc::new(static_generator))
        .unwrap();
    assert_eq!(report.generated.len(), 1);
    assert!(report.failures.is_empty());
    assert_eq!(
        report.generated[0].script,
        MonoScriptIdentity::new("Assembly-CSharp", "Game.Player", "Stats")
    );
}
