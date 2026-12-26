use super::*;

fn raw_fixture(signature: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let files = files
        .iter()
        .map(|(path, data)| (path.as_bytes(), *data))
        .collect::<Vec<_>>();
    raw_fixture_bytes(signature.as_bytes(), &files)
}

fn raw_fixture_bytes(signature: &[u8], files: &[(&[u8], &[u8])]) -> Vec<u8> {
    let header_length =
        signature.len() + 1 + 4 + files.iter().map(|(path, _)| 12 + path.len()).sum::<usize>();
    let mut raw = Vec::new();
    raw.extend_from_slice(signature);
    raw.push(0);
    raw.extend_from_slice(&(header_length as i32).to_le_bytes());

    let mut offset = header_length;
    for (path, data) in files {
        raw.extend_from_slice(&(offset as i32).to_le_bytes());
        raw.extend_from_slice(&(data.len() as i32).to_le_bytes());
        raw.extend_from_slice(&(path.len() as i32).to_le_bytes());
        raw.extend_from_slice(path);
        offset += data.len();
    }
    for (_, data) in files {
        raw.extend_from_slice(data);
    }
    raw
}

fn assert_fixture(web: &WebFile, signature: &str, compression: WebCompression) {
    assert_eq!(web.signature, signature);
    assert_eq!(web.compression, compression);
    assert_eq!(web.entries.len(), 2);
    assert_eq!(web.extract("CAB-main"), Some(b"asset bytes".as_slice()));
    assert_eq!(
        web.extract("CAB-main.resS"),
        Some(b"resource bytes".as_slice())
    );
}

#[test]
fn parses_and_rebuilds_raw_unity_webdata() {
    let raw = raw_fixture(
        "UnityWebData1.0",
        &[
            ("CAB-main", b"asset bytes"),
            ("CAB-main.resS", b"resource bytes"),
        ],
    );
    let web = WebFile::from_bytes(raw.clone()).unwrap();
    assert_fixture(&web, "UnityWebData1.0", WebCompression::None);
    assert_eq!(web.save().unwrap(), raw);
}

#[test]
fn parses_and_rebuilds_gzip_tuanjie_webdata() {
    let raw = raw_fixture(
        "TuanjieWebData1.0",
        &[
            ("CAB-main", b"asset bytes"),
            ("CAB-main.resS", b"resource bytes"),
        ],
    );
    let compressed = compress_gzip(&raw).unwrap();
    let web = WebFile::from_bytes(compressed).unwrap();
    assert_fixture(&web, "TuanjieWebData1.0", WebCompression::Gzip);

    let saved = web.save().unwrap();
    let reparsed = WebFile::from_bytes(saved).unwrap();
    assert_fixture(&reparsed, "TuanjieWebData1.0", WebCompression::Gzip);
}

#[test]
fn gzip_members_share_one_output_limit() {
    let raw = raw_fixture("UnityWebData1.0", &[("example.resS", &[8; 512])]);
    let (first, second) = raw.split_at(128);
    let mut compressed = compress_gzip(first).unwrap();
    compressed.extend(compress_gzip(second).unwrap());
    let web = WebFile::from_bytes(compressed.clone()).unwrap();
    assert_eq!(web.extract("example.resS"), Some([8; 512].as_slice()));
    assert!(matches!(
        decompress_gzip(&compressed, raw.len() - 1),
        Err(Error::LimitExceeded { .. })
    ));
}

#[test]
fn parses_and_rebuilds_brotli_webdata_without_magic_marker() {
    let raw = raw_fixture(
        "UnityWebData1.0",
        &[
            ("CAB-main", b"asset bytes"),
            ("CAB-main.resS", b"resource bytes"),
        ],
    );
    let compressed = compress_brotli(&raw).unwrap();
    assert_ne!(
        compressed.get(BROTLI_MARKER_OFFSET..BROTLI_MARKER_OFFSET + 6),
        Some(BROTLI_MARKER.as_slice())
    );

    let web = WebFile::from_bytes(compressed).unwrap();
    assert_fixture(&web, "UnityWebData1.0", WebCompression::Brotli);
    let reparsed = WebFile::from_bytes(web.save().unwrap()).unwrap();
    assert_fixture(&reparsed, "UnityWebData1.0", WebCompression::Brotli);
}

#[test]
fn replacement_is_used_when_repacking() {
    let raw = raw_fixture("UnityWebData1.0", &[("file", b"old")]);
    let mut web = WebFile::from_bytes(raw).unwrap();
    web.entry_mut("file")
        .unwrap()
        .set_data(b"new payload".to_vec());

    let reparsed = WebFile::from_bytes(web.repack(WebCompression::None).unwrap()).unwrap();
    assert_eq!(reparsed.extract("file"), Some(b"new payload".as_slice()));
}

#[test]
fn invalid_utf8_signature_and_paths_round_trip_and_track_edits() {
    let signature = b"UnityWebData1.0\xff";
    let first_path = b"CAB-\x80";
    let second_path = b"CAB-\x81";
    let raw = raw_fixture_bytes(
        signature,
        &[
            (first_path.as_slice(), b"first"),
            (second_path.as_slice(), b"second"),
        ],
    );

    let web = WebFile::from_bytes(raw.clone()).unwrap();
    assert_eq!(web.signature_bytes(), signature);
    assert_eq!(web.entries[0].path_bytes(), first_path);
    assert_eq!(web.entries[1].path_bytes(), second_path);
    assert_eq!(web.entries[0].path, web.entries[1].path);
    assert_eq!(
        web.entry_by_path_bytes(first_path).unwrap().data(),
        b"first"
    );
    assert_eq!(
        web.entry_by_path_bytes(second_path).unwrap().data(),
        b"second"
    );
    assert_eq!(web.save().unwrap(), raw);

    let mut edited = web.clone();
    edited.signature.push_str("-edited");
    edited.entries[0].path.push_str(".assets");
    let reparsed = WebFile::from_bytes(edited.save().unwrap()).unwrap();
    assert_eq!(reparsed.signature_bytes(), edited.signature.as_bytes());
    assert_eq!(
        reparsed.entries[0].path_bytes(),
        edited.entries[0].path.as_bytes()
    );
    assert_eq!(reparsed.entries[1].path_bytes(), second_path);

    let mut explicitly_replaced = web;
    let display_path = explicitly_replaced.entries[0].path.clone();
    explicitly_replaced.entries[0].set_path(display_path.clone());
    assert_eq!(
        explicitly_replaced.entries[0].path_bytes(),
        display_path.as_bytes()
    );
}

#[test]
fn rejects_entry_ranges_outside_the_container() {
    let mut raw = raw_fixture("UnityWebData1.0", &[("file", b"data")]);
    let offset_position = "UnityWebData1.0".len() + 1 + 4;
    raw[offset_position..offset_position + 4].copy_from_slice(&i32::MAX.to_le_bytes());
    assert!(WebFile::from_bytes(raw).is_err());
}

#[test]
fn enforces_decode_limit() {
    let raw = raw_fixture("UnityWebData1.0", &[("file", &[7; 256])]);
    let compressed = compress_gzip(&raw).unwrap();
    let limits = Limits {
        max_decompressed_size: 64,
        ..Limits::conservative()
    };
    assert!(WebFile::from_bytes_with_limits(compressed, limits).is_err());
}
