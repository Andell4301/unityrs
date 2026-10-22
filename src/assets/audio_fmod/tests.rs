use super::*;

struct UnsupportedDecoder;

impl AudioDecoder for UnsupportedDecoder {
    fn decode(
        &self,
        _data: &[u8],
        _name: &UnityString,
        _channels: u32,
        _frequency: u32,
        _convert_pcm_float: bool,
        _limits: Limits,
    ) -> Result<Vec<AudioSample>> {
        Err(Error::unsupported("first backend cannot decode this"))
    }
}

struct SuccessfulDecoder;

impl AudioDecoder for SuccessfulDecoder {
    fn decode(
        &self,
        _data: &[u8],
        _name: &UnityString,
        _channels: u32,
        _frequency: u32,
        _convert_pcm_float: bool,
        _limits: Limits,
    ) -> Result<Vec<AudioSample>> {
        Ok(vec![AudioSample {
            name: "fallback.wav".into(),
            data: b"RIFFfallback".to_vec(),
        }])
    }
}

#[test]
fn composite_tries_the_next_decoder_only_for_unsupported_errors() {
    let mut decoder = CompositeAudioDecoder::new();
    decoder.push(UnsupportedDecoder);
    decoder.push(SuccessfulDecoder);
    let samples = decoder
        .decode(b"data", &"clip".into(), 2, 44_100, true, Limits::default())
        .expect("fallback decoder succeeds");
    assert_eq!(samples[0].name, "fallback.wav");
}

#[test]
fn request_preserves_unity_surrogateescape_name_bytes() {
    let name = UnityString::new(vec![b'c', b'l', b'i', b'p', 0xff]);
    let request = encode_request(b"FSB5", &name, 2, 44_100, true, Limits::default())
        .expect("request encodes");
    assert!(request.ends_with(b"clip\xffFSB5"));
}

#[test]
fn response_parser_enforces_decoded_size_limit() {
    let mut response = Vec::new();
    response.extend_from_slice(FMOD_PROTOCOL_MAGIC);
    response.extend_from_slice(&1u32.to_le_bytes());
    response.extend_from_slice(&8u64.to_le_bytes());
    response.extend_from_slice(&8u64.to_le_bytes());
    response.extend_from_slice(b"fake.wav");
    response.extend_from_slice(b"RIFFfake");
    let limits = Limits {
        max_decompressed_size: 7,
        ..Limits::default()
    };
    assert!(matches!(
        decode_response(&response, limits),
        Err(Error::LimitExceeded {
            kind: "Python FMOD decoded size",
            ..
        })
    ));
}

#[cfg(unix)]
#[test]
fn subprocess_bridge_accepts_the_bounded_binary_protocol() {
    use std::fs::{OpenOptions, remove_file, set_permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    let script = std::env::temp_dir().join(format!(
        "unityrs-fake-fmod-{}-{nonce}.sh",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&script)
        .expect("create fake FMOD executable");
    file.write_all(
            br#"#!/bin/sh
cat >/dev/null
printf 'URSFMD01\001\000\000\000\010\000\000\000\000\000\000\000\010\000\000\000\000\000\000\000fake.wavRIFFfake'
"#,
        )
        .expect("write fake FMOD executable");
    drop(file);
    set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        .expect("make fake FMOD executable runnable");

    let decoder = PythonFmodDecoder::new().with_python_executable(&script);
    let result = decoder.decode(
        b"FSB4payload",
        &"clip".into(),
        2,
        44_100,
        true,
        Limits::default(),
    );
    remove_file(&script).expect("remove fake FMOD executable");
    let samples = result.expect("fake subprocess response decodes");
    assert_eq!(samples[0].name, "fake.wav");
    assert_eq!(samples[0].data, b"RIFFfake");
}

#[cfg(unix)]
#[test]
fn fmod_first_chain_does_not_replace_fmod_vorbis_with_native_output() {
    use std::fs::{OpenOptions, remove_file, set_permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    let script = std::env::temp_dir().join(format!(
        "unityrs-fake-fmod-first-{}-{nonce}.sh",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&script)
        .expect("create fake FMOD executable");
    file.write_all(
            br#"#!/bin/sh
cat >/dev/null
printf 'URSFMD01\001\000\000\000\010\000\000\000\000\000\000\000\010\000\000\000\000\000\000\000fake.wavRIFFfmod'
"#,
        )
        .expect("write fake FMOD executable");
    drop(file);
    set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        .expect("make fake FMOD executable runnable");

    let fmod = PythonFmodDecoder::new().with_python_executable(&script);
    let decoder = CompositeAudioDecoder::fmod_then_native(fmod);
    let result = decoder.decode(
        b"FSB5invalid-native-bank",
        &"clip".into(),
        2,
        44_100,
        true,
        Limits::default(),
    );
    remove_file(&script).expect("remove fake FMOD executable");
    let samples = result.expect("FMOD-first output wins");
    assert_eq!(samples[0].data, b"RIFFfmod");
}
