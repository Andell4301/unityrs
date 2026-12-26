use super::*;

#[test]
fn tracked_object_edits_select_only_the_containing_root() {
    let bundle = bundle_bytes(vec![BundleEntry::new("CAB-main", 0, scalar_object(5))]);
    let web = web_bytes("inner.bundle", bundle, WebCompression::Gzip);
    let zip = zip_bytes(&[("build.data", &web)]);
    let mut env = Environment::from_named_bytes("game.zip", zip).unwrap();
    env.add_bytes("other.assets", minimal_v22()).unwrap();
    assert!(env.save_changed().unwrap().is_empty());

    let file = env.find_serialized_mut("CAB-main").unwrap();
    let mut value = file.read_object_value(5).unwrap();
    assert!(value.set("m_Value", Value::Int(42)));
    file.write_object_value(5, &value).unwrap();
    let saved = env.save_changed().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].0, "game.zip");
    let reopened = Environment::from_bytes(saved[0].1.clone()).unwrap();
    assert_eq!(
        reopened
            .find_serialized("CAB-main")
            .unwrap()
            .read_object_value(5)
            .unwrap(),
        value
    );
    assert!(env.entries[0].is_changed());
    assert!(!reopened.entries[0].is_changed());
    env.find_serialized_mut("CAB-main")
        .unwrap()
        .object_mut(5)
        .unwrap()
        .clear_replacement();
    assert!(env.save_changed().unwrap().is_empty());
    assert_eq!(env.save_all().unwrap().len(), 2);
}

#[test]
fn save_changed_counts_only_selected_outputs_and_applies_the_total_budget() {
    let mut env = Environment::new();
    for name in ["one.resS", "two.resS", "three.resS"] {
        env.add_bytes(name, vec![0; 100]).unwrap();
    }
    let limits = Limits {
        max_archive_entries: 1,
        max_decompressed_size: 5,
        ..Limits::default()
    };
    env.entries[1]
        .file
        .as_resource_mut()
        .unwrap()
        .set_data(vec![1; 4]);
    assert_eq!(
        env.save_changed_with_limits(limits).unwrap(),
        vec![("two.resS".to_owned(), vec![1; 4])]
    );
    env.entries[2]
        .file
        .as_resource_mut()
        .unwrap()
        .set_data(vec![2; 4]);
    assert!(matches!(
        env.save_changed_with_limits(limits),
        Err(Error::LimitExceeded {
            kind: "environment output file count",
            ..
        })
    ));
    assert!(matches!(
        env.save_changed_with_limits(Limits {
            max_archive_entries: 2,
            ..limits
        }),
        Err(Error::LimitExceeded {
            kind: "environment output size",
            ..
        })
    ));
}

#[test]
fn tracked_metadata_and_new_empty_writable_cabs_are_saved() {
    let bundle = bundle_bytes(vec![BundleEntry::new("CAB-main", 0, minimal_v22())]);
    let mut env = Environment::from_named_bytes("app.bundle", bundle).unwrap();
    env.add_bytes("platform.assets", minimal_v22()).unwrap();
    env.get_writable_cab("CAB-main").unwrap();
    let saved = env.save_changed().unwrap();
    assert_eq!(saved.len(), 1);
    let reopened = Environment::from_bytes(saved[0].1.clone()).unwrap();
    assert!(
        reopened
            .find_resource(DEFAULT_WRITABLE_CAB_NAME)
            .unwrap()
            .is_empty()
    );
    env.find_serialized_mut("platform.assets")
        .unwrap()
        .set_target_platform(crate::enums::BuildTarget(5));
    assert_eq!(env.save_changed().unwrap().len(), 2);
}

#[test]
fn container_directory_and_packing_changes_are_saved() {
    let bundle = bundle_bytes(vec![BundleEntry::new("old.resS", 0, vec![0; 32])]);
    let mut env = Environment::from_named_bytes("app.bundle", bundle).unwrap();
    env.entries[0].children_mut()[0].name = "new.resS".to_owned();
    let saved = env.save_changed().unwrap();
    let mut reopened = Environment::from_bytes(saved[0].1.clone()).unwrap();
    assert!(reopened.find_resource("new.resS").is_some());
    let EnvironmentFile::Bundle { bundle, .. } = &mut reopened.entries[0].file else {
        panic!("expected bundle")
    };
    bundle
        .reconfigure_packer(crate::BundlePacker::Lz4Hc)
        .unwrap();
    assert_eq!(reopened.save_changed().unwrap().len(), 1);
}
