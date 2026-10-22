use super::*;

#[test]
fn enforces_zip_entry_and_nesting_limits() {
    let archive = zip_bytes(&[("one", b"1"), ("two", b"2")]);
    let limits = Limits {
        max_archive_entries: 1,
        ..Limits::default()
    };
    assert!(matches!(
        Environment::from_named_bytes_with_limits("limited.zip", archive, limits),
        Err(Error::LimitExceeded {
            kind: "ZIP entry count",
            ..
        })
    ));

    let mut nested = b"payload".to_vec();
    for index in 0..3 {
        nested = web_bytes(&format!("level-{index}.data"), nested, WebCompression::None);
    }
    let limits = Limits {
        max_type_tree_depth: 2,
        ..Limits::default()
    };
    assert!(matches!(
        Environment::from_named_bytes_with_limits("nested.data", nested, limits),
        Err(Error::LimitExceeded {
            kind: "environment nesting depth",
            ..
        })
    ));
}

#[test]
fn enforces_total_expanded_byte_budget() {
    let bundle = bundle_bytes(vec![BundleEntry::new("large.resource", 0, vec![0x41; 64])]);
    let limits = Limits {
        max_decompressed_size: bundle.len().saturating_add(32),
        ..Limits::default()
    };
    assert!(matches!(
        Environment::from_named_bytes_with_limits("limited.bundle", bundle, limits),
        Err(Error::LimitExceeded {
            kind: "environment expanded byte count",
            ..
        })
    ));
}

#[test]
fn enforces_top_level_name_limit() {
    let limits = Limits {
        max_string_size: 3,
        ..Limits::default()
    };
    assert!(matches!(
        Environment::from_named_bytes_with_limits("four", b"data".to_vec(), limits),
        Err(Error::LimitExceeded {
            kind: "environment file name length",
            ..
        })
    ));
}
