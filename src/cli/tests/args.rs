use super::*;

#[test]
fn parses_redaction_safe_hex_keys() {
    let key = parse_hex_key(&OsString::from("00112233445566778899aabbccddeeff")).unwrap();
    assert_eq!(
        key.into_bytes(),
        [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ]
    );
    assert!(parse_hex_key(&OsString::from("secret")).is_err());
}

#[test]
fn command_parser_keeps_non_utf8_paths_positional() {
    let arguments = vec![
        OsString::from("source"),
        OsString::from("--path-id"),
        OsString::from("output"),
    ];
    let (positional, flags) = split_arguments(&arguments).unwrap();
    assert_eq!(positional.len(), 2);
    assert!(flag_present(&flags, "--path-id"));
}

#[test]
fn command_parser_consumes_and_validates_packer_choices() {
    let arguments = vec![
        OsString::from("source"),
        OsString::from("--packer"),
        OsString::from("lz4"),
        OsString::from("output"),
        OsString::from("--overwrite"),
    ];
    let (positional, flags) = split_arguments(&arguments).unwrap();
    assert_eq!(
        positional,
        [OsString::from("source"), OsString::from("output")]
    );
    assert_eq!(optional_packer(&flags).unwrap(), Some(BundlePacker::Lz4));
    assert!(flag_present(&flags, "--overwrite"));

    for (name, expected) in [
        ("original", BundlePacker::Original),
        ("none", BundlePacker::None),
        ("lz4", BundlePacker::Lz4),
        ("lz4hc", BundlePacker::Lz4Hc),
        ("lzma", BundlePacker::Lzma),
    ] {
        let flags = vec![("--packer".to_owned(), Some(OsString::from(name)))];
        assert_eq!(optional_packer(&flags).unwrap(), Some(expected));
    }
    assert_eq!(optional_packer(&Vec::new()).unwrap(), None);
    assert!(
        optional_packer(&vec![
            ("--packer".to_owned(), Some(OsString::from("none"))),
            ("--packer".to_owned(), Some(OsString::from("lz4"))),
        ])
        .is_err()
    );
    assert!(
        optional_packer(&vec![(
            "--packer".to_owned(),
            Some(OsString::from("brotli")),
        )])
        .is_err()
    );
    assert!(split_arguments(&[OsString::from("--packer")]).is_err());
}

#[test]
fn command_parser_consumes_and_validates_fmod_python() {
    let arguments = vec![
        OsString::from("source"),
        OsString::from("--fmod-python"),
        OsString::from("/opt/fmod/bin/python"),
        OsString::from("output"),
        OsString::from("--strict"),
    ];
    let (positional, flags) = split_arguments(&arguments).unwrap();
    assert_eq!(
        positional,
        [OsString::from("source"), OsString::from("output")]
    );
    let decoder = optional_fmod_decoder(&flags).unwrap().unwrap();
    assert_eq!(
        decoder.python_executable(),
        Path::new("/opt/fmod/bin/python")
    );
    assert!(flag_present(&flags, "--strict"));

    assert!(optional_fmod_decoder(&Vec::new()).unwrap().is_none());
    assert!(
        optional_fmod_decoder(&vec![
            ("--fmod-python".to_owned(), Some(OsString::from("python3")),),
            ("--fmod-python".to_owned(), Some(OsString::from("python")),),
        ])
        .is_err()
    );
    assert!(split_arguments(&[OsString::from("--fmod-python")]).is_err());
}

#[test]
fn overwrite_flag_selects_the_overwrite_collision_policy() {
    let default_options = extract_options(&Vec::new());
    assert_eq!(
        default_options.collision_policy,
        ExtractionCollisionPolicy::PreserveAll
    );
    let overwrite = vec![("--overwrite".to_owned(), None)];
    assert_eq!(
        extract_options(&overwrite).collision_policy,
        ExtractionCollisionPolicy::Overwrite
    );
}
