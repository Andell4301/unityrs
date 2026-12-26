use super::*;
use crate::enums::BuildTarget;
use crate::serialized::tests::{minimal_v22, minimal_v22_with_object};

#[test]
fn lazy_entries_share_ranges_and_keep_going_after_a_bad_header() {
    let mut bundle = UnityBundle::new_unityfs(7, "5.x.x", "6000.0.68f1");
    bundle.push_entry(BundleEntry::new("first", 4, minimal_v22()));
    bundle.push_entry(BundleEntry::new("broken", 4, vec![0; 12]));
    bundle.push_entry(BundleEntry::new("shared.resS", 0, minimal_v22()));
    bundle.push_entry(BundleEntry::new("second", 0, minimal_v22_with_object(49)));
    let bundle = UnityBundle::from_bytes(bundle.save().unwrap()).unwrap();
    let mut files = bundle.serialized_entries();
    let (entry, file) = files.next().unwrap();
    assert_eq!(entry.name, "first");
    assert_eq!(file.unwrap().effective_unity_version().unwrap().major, 2022);
    let (entry, file) = files.next().unwrap();
    assert_eq!(entry.name, "broken");
    assert!(file.is_err());
    let (entry, file) = files.next().unwrap();
    let file = file.unwrap();
    assert!(files.next().is_none());
    assert_eq!(entry.name, "second");
    assert!(entry.source_offset > 0);
    assert!(std::ptr::eq(entry.data(), file.raw_bytes()));
    let object = file.object_refs_in(Some(&bundle)).next().unwrap();
    assert!(std::ptr::eq(object.bundle().unwrap(), &bundle));
    assert_eq!(object.info.raw_data().unwrap(), &[42]);
    assert!(file.object_refs().next().unwrap().bundle().is_none());
}

#[test]
fn lazy_entries_use_valid_fallbacks_without_replacing_metadata() {
    let mut file = SerializedFile::from_bytes(minimal_v22()).unwrap();
    file.unity_version = "".into();
    let mut bundle = UnityBundle::new_unityfs(7, "5.x.x", "6000.0.68f1");
    bundle.push_entry(BundleEntry::new("asset", 4, file.save().unwrap()));
    let parsed = bundle.serialized_entries().next().unwrap().1.unwrap();
    assert_eq!(parsed.effective_unity_version().unwrap().major, 6000);
    assert_eq!(parsed.unity_version, "");
    assert_eq!(parsed.save().unwrap(), bundle.entries[0].data());
    bundle.set_version_engine("unknown");
    let parsed = bundle.serialized_entries().next().unwrap().1.unwrap();
    assert!(parsed.effective_unity_version().is_none());
}

#[test]
fn entry_iteration_and_rewriting_obey_the_bundles_limits() {
    let mut bundle = UnityBundle::new_unityfs(7, "5.x.x", "2022.3.62f2");
    let original = minimal_v22_with_object(49);
    bundle.push_entry(BundleEntry::new("oversized", 4, original.clone()));
    bundle.limits.max_collection_len = 0;
    let (_, result) = bundle.serialized_entries().next().unwrap();
    assert!(matches!(result, Err(Error::LimitExceeded { .. })));
    // The original API parsed each file with its own default limits.
    let legacy = UnityBundle::from_bytes(bundle.clone().save_with_platform(20).unwrap()).unwrap();
    let file = legacy.serialized_entries().next().unwrap().1.unwrap();
    assert_eq!(file.target_platform, BuildTarget::WEB_GL);

    let report = bundle
        .save_with_platform_report(BuildTarget::WEB_GL)
        .unwrap();
    assert!(matches!(
        report.entries[0].1,
        PlatformRewrite::Failed(Error::LimitExceeded { .. })
    ));
    let saved = UnityBundle::from_bytes(report.bytes).unwrap();
    assert_eq!(saved.entries[0].data(), original);
}

#[test]
fn platform_report_distinguishes_duplicates_failures_and_unchanged_entries() {
    let target = BuildTarget::WEB_GL;
    let mut bundle = UnityBundle::new_unityfs(7, "5.x.x", "2022.3.62f2");
    let mut file = SerializedFile::from_bytes(minimal_v22()).unwrap();
    file.set_target_platform(target);
    let already = file.save().unwrap();
    file.header.format_version = 7;
    let legacy = file.save().unwrap();
    bundle.push_entry(BundleEntry::new("same", 4, minimal_v22_with_object(49)));
    bundle.push_entry(BundleEntry::new("same", 4, already.clone()));
    bundle.push_entry(BundleEntry::new("data.resource", 0, vec![2, 1]));
    bundle.push_entry(BundleEntry::new("broken", 4, vec![0]));
    bundle.push_entry(BundleEntry::new("legacy", 4, legacy.clone()));

    let report = bundle.save_with_platform_report(target).unwrap();
    assert_eq!(report.entries.len(), 5);
    assert_eq!(report.entries[0].0, "same");
    assert_eq!(report.entries[1].0, "same");
    assert!(matches!(
        report.entries[0].1,
        PlatformRewrite::Patched {
            previous: BuildTarget::ANDROID
        }
    ));
    assert!(matches!(
        report.entries[1].1,
        PlatformRewrite::AlreadyTarget
    ));
    assert!(matches!(report.entries[2].1, PlatformRewrite::Skipped));
    assert!(matches!(report.entries[3].1, PlatformRewrite::Failed(_)));
    assert!(matches!(
        report.entries[4].1,
        PlatformRewrite::Failed(Error::Unsupported(_))
    ));

    let saved = UnityBundle::from_bytes(report.bytes).unwrap();
    let file = saved.serialized_entries().next().unwrap().1.unwrap();
    assert_eq!(file.target_platform, target);
    assert_eq!(file.objects[0].raw_data().unwrap(), &[42]);
    assert_eq!(saved.entries[1].data(), already);
    assert_eq!(saved.entries[2].data(), &[2, 1]);
    assert_eq!(saved.entries[3].data(), &[0]);
    assert_eq!(saved.entries[4].data(), legacy);
}
