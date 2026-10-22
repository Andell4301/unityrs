use super::*;

#[test]
fn cli_packer_reconfigures_loaded_bundle_roots() {
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.1f1", "2022.3.1f1");
    bundle.entries = vec![BundleEntry::new("payload.resource", 0, vec![7; 512])];
    let bytes = bundle.save().unwrap();
    let mut environment = Environment::from_named_bytes("input.bundle", bytes).unwrap();

    reconfigure_environment_packer(&mut environment, BundlePacker::Lzma).unwrap();
    let EnvironmentFile::Bundle { bundle, .. } = &environment.entries[0].file else {
        panic!("bundle root was not retained");
    };
    assert_eq!(
        bundle.archive_flags,
        ARCHIVE_BLOCKS_AND_DIRECTORY_COMBINED | Compression::Lzma as u32
    );
    assert_eq!(bundle.blocks.len(), 1);
    assert_eq!(bundle.blocks[0].flags, Compression::Lzma as u16);

    let saved = environment.save().unwrap();
    let parsed = UnityBundle::from_bytes(saved).unwrap();
    assert_eq!(parsed.blocks[0].flags, Compression::Lzma as u16);
    assert_eq!(parsed.extract("payload.resource"), Some(&vec![7; 512][..]));
}
