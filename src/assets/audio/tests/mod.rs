use super::*;
use crate::value::Field;

#[cfg(feature = "audio-fsb5")]
fn test_fsb5(format: u32, streams: &[(&[u8], u32)]) -> Vec<u8> {
    let mut stream_data = Vec::new();
    let mut offsets = Vec::new();
    for (data, _) in streams {
        while stream_data.len() % 32 != 0 {
            stream_data.push(0);
        }
        offsets.push(stream_data.len());
        stream_data.extend_from_slice(data);
    }

    let mut bank = Vec::new();
    bank.extend_from_slice(b"FSB5");
    bank.extend_from_slice(&0u32.to_le_bytes());
    bank.extend_from_slice(&(streams.len() as u32).to_le_bytes());
    bank.extend_from_slice(&((streams.len() as u32) * 8).to_le_bytes());
    bank.extend_from_slice(&0u32.to_le_bytes());
    bank.extend_from_slice(&(stream_data.len() as u32).to_le_bytes());
    bank.extend_from_slice(&format.to_le_bytes());
    bank.resize(64, 0);
    for ((_, sample_count), offset) in streams.iter().zip(offsets) {
        let stream_header =
            (u64::from(*sample_count) << 34) | (((offset / 32) as u64) << 7) | (8u64 << 1);
        bank.extend_from_slice(&stream_header.to_le_bytes());
    }
    bank.extend_from_slice(&stream_data);
    bank
}

fn test_clip(data: Vec<u8>) -> AudioClip {
    AudioClip {
        name: "clip".into(),
        channels: Some(1),
        frequency: Some(44_100),
        bits_per_sample: None,
        audio_type: Some(AudioType::AUDIOQUEUE),
        compression_format: None,
        audio_data: data,
        resource: None,
    }
}

struct PanickingDecoder;

impl AudioDecoder for PanickingDecoder {
    fn decode(
        &self,
        _data: &[u8],
        _name: &UnityString,
        _channels: u32,
        _frequency: u32,
        _convert_pcm_float: bool,
        _limits: Limits,
    ) -> Result<Vec<AudioSample>> {
        panic!("backend failure")
    }
}

struct OverrideDecoder;

impl AudioDecoder for OverrideDecoder {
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
            name: "override.wav".into(),
            data: b"RIFFoverride".to_vec(),
        }])
    }
}

struct FallbackMetadataDecoder;

impl AudioDecoder for FallbackMetadataDecoder {
    fn decode(
        &self,
        _data: &[u8],
        _name: &UnityString,
        channels: u32,
        frequency: u32,
        _convert_pcm_float: bool,
        _limits: Limits,
    ) -> Result<Vec<AudioSample>> {
        if channels != 2 || frequency != 44_100 {
            return Err(Error::parse(format!(
                "expected the 2-channel 44100 Hz metadata fallback, received {channels} channels at {frequency} Hz"
            )));
        }
        Ok(Vec::new())
    }
}

#[test]
fn embedded_ogg_is_returned_without_a_decoder() {
    let clip = AudioClip {
        name: "music".into(),
        channels: Some(2),
        frequency: Some(48_000),
        bits_per_sample: None,
        audio_type: None,
        compression_format: None,
        audio_data: b"OggSdata".to_vec(),
        resource: None,
    };
    let samples = clip
        .samples(None, None, true, Limits::default())
        .expect("passthrough succeeds");
    assert_eq!(samples[0].name, "music.ogg");
    assert_eq!(samples[0].data, b"OggSdata");
}

#[test]
fn external_payload_is_range_checked() {
    let value = Value::Struct(vec![
        Field::new("m_Name", Value::String("voice".into())),
        Field::new(
            "m_Resource",
            Value::Struct(vec![
                Field::new("m_Source", Value::String("sound.resource".into())),
                Field::new("m_Offset", Value::UInt(2)),
                Field::new("m_Size", Value::UInt(8)),
            ]),
        ),
    ]);
    let clip = AudioClip::from_value(&value).unwrap();
    let mut resources = ResourceStore::default();
    resources
        .insert("sound.resource", b"xxRIFFwaveyy".to_vec())
        .unwrap();
    let samples = clip
        .samples(Some(&resources), None, true, Limits::default())
        .unwrap();
    assert_eq!(samples[0].name, "voice.wav");
    assert_eq!(samples[0].data, b"RIFFwave");
}

#[test]
fn fsb4_requires_a_caller_decoder() {
    let clip = test_clip(b"FSB4data".to_vec());
    assert!(matches!(
        clip.samples(None, None, true, Limits::default()),
        Err(Error::Unsupported(_))
    ));
}

#[test]
#[cfg(feature = "audio-fsb5")]
fn bundled_decoder_extracts_small_pcm8_bank_as_wav() {
    let clip = test_clip(test_fsb5(1, &[(&[0, 64, 128, 255], 4)]));
    let samples = clip
        .samples(None, None, true, Limits::default())
        .expect("bundled PCM8 decode succeeds");
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].name, "clip.wav");
    assert_eq!(samples[0].data.get(..4), Some(b"RIFF".as_slice()));
    assert_eq!(samples[0].data.get(8..12), Some(b"WAVE".as_slice()));
    assert_eq!(
        samples[0].data.get(20..22),
        Some(1u16.to_le_bytes().as_slice())
    );
    assert_eq!(
        samples[0].data.get(34..36),
        Some(8u16.to_le_bytes().as_slice())
    );
    assert_eq!(
        samples[0].data.get(40..44),
        Some(4u32.to_le_bytes().as_slice())
    );
    assert_eq!(
        samples[0].data.get(44..),
        Some([0, 64, 128, 255].as_slice())
    );
}

#[test]
#[cfg(feature = "audio-fsb5")]
fn bundled_decoder_names_subsounds_by_clip_and_index() {
    let clip = test_clip(test_fsb5(1, &[(&[1, 2], 2), (&[3, 4], 2)]));
    let samples = clip
        .samples(None, None, true, Limits::default())
        .expect("multi-stream PCM8 decode succeeds");
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0].name, "clip.wav");
    assert_eq!(samples[1].name, "clip-1.wav");
    assert_eq!(samples[0].data.get(44..), Some([1, 2].as_slice()));
    assert_eq!(samples[1].data.get(44..), Some([3, 4].as_slice()));
}

#[test]
#[cfg(feature = "audio-fsb5")]
fn pcm_float_samples_convert_to_sixteen_bit_by_default() {
    let mut pcm = Vec::new();
    pcm.extend_from_slice(&(-1.0f32).to_le_bytes());
    pcm.extend_from_slice(&0.5f32.to_le_bytes());
    let bank = test_fsb5(5, &[(pcm.as_slice(), 2)]);

    let converted = test_clip(bank.clone())
        .samples(None, None, true, Limits::default())
        .expect("PCM-float conversion succeeds");
    assert_eq!(
        converted[0].data.get(20..22),
        Some(1u16.to_le_bytes().as_slice())
    );
    assert_eq!(
        converted[0].data.get(34..36),
        Some(16u16.to_le_bytes().as_slice())
    );
    assert_eq!(
        converted[0].data.get(44..),
        Some([0, 128, 0, 64].as_slice())
    );

    let preserved = test_clip(bank)
        .samples(None, None, false, Limits::default())
        .expect("PCM-float preservation succeeds");
    assert_eq!(
        preserved[0].data.get(20..22),
        Some(3u16.to_le_bytes().as_slice())
    );
    assert_eq!(
        preserved[0].data.get(34..36),
        Some(32u16.to_le_bytes().as_slice())
    );
    assert_eq!(preserved[0].data.get(44..), Some(pcm.as_slice()));
}

#[test]
#[cfg(feature = "audio-fsb5")]
fn big_endian_integer_pcm_is_normalized_at_every_sample_width() {
    let cases: &[(u32, &[u8], &[u8])] = &[
        (1, &[1, 2], &[1, 2]),
        (2, &[1, 2, 3, 4], &[2, 1, 4, 3]),
        (3, &[1, 2, 3, 4, 5, 6], &[3, 2, 1, 6, 5, 4]),
        (4, &[1, 2, 3, 4, 5, 6, 7, 8], &[4, 3, 2, 1, 8, 7, 6, 5]),
    ];
    for (format, input, expected) in cases {
        let mut bank = test_fsb5(*format, &[(input, 2)]);
        bank.get_mut(4..8)
            .expect("FSB5 version field exists")
            .copy_from_slice(&1u32.to_le_bytes());
        bank.get_mut(32..36)
            .expect("FSB5 flags field exists")
            .copy_from_slice(&1u32.to_le_bytes());
        bank.drain(60..64);
        let samples = test_clip(bank)
            .samples(None, None, true, Limits::default())
            .expect("big-endian integer PCM decode succeeds");
        assert_eq!(samples[0].data.get(44..), Some(*expected));
    }
}

#[test]
#[cfg(feature = "audio-fsb5")]
fn unsupported_fsb5_codec_reports_the_codec() {
    let clip = test_clip(test_fsb5(11, &[(&[1, 2, 3, 4], 4)]));
    let error = clip
        .samples(None, None, true, Limits::default())
        .expect_err("MPEG requires an external backend");
    match error {
        Error::Unsupported(message) => assert!(message.contains("MPEG")),
        other => panic!("expected an unsupported-codec error, got {other}"),
    }
}

#[test]
#[cfg(feature = "audio-fsb5")]
fn bundled_decoder_checks_stream_count_before_backend_allocation() {
    let clip = test_clip(test_fsb5(1, &[(&[1], 1), (&[2], 1)]));
    let limits = Limits {
        max_collection_len: 1,
        ..Limits::default()
    };
    assert!(matches!(
        clip.samples(None, None, true, limits),
        Err(Error::LimitExceeded {
            kind: "FSB5 stream count",
            ..
        })
    ));
}

#[test]
#[cfg(feature = "audio-fsb5")]
fn vorbis_trailing_single_byte_padding_is_excluded_from_packet_reads() {
    let bank = test_fsb5(15, &[(&[1, 0, 0x7f, 0], 1)]);
    let layout = parse_fsb5_layout(&bank, Limits::default()).expect("layout parses");
    let normalized = normalize_fsb5_vorbis_padding(&bank, &layout).expect("padding normalizes");
    assert!(matches!(normalized, Cow::Owned(_)));
    assert_eq!(
        read_fsb_u32(normalized.as_ref(), 20, "stream size").expect("size parses"),
        3
    );
}

#[test]
fn decoder_panics_are_returned_as_errors() {
    let clip = AudioClip {
        name: "clip".into(),
        channels: None,
        frequency: None,
        bits_per_sample: None,
        audio_type: None,
        compression_format: None,
        audio_data: b"FSB5data".to_vec(),
        resource: None,
    };
    let error = clip
        .samples(None, Some(&PanickingDecoder), true, Limits::default())
        .unwrap_err();
    assert!(matches!(error, Error::Stream(_)));
}

#[test]
fn caller_decoder_overrides_the_bundled_backend() {
    let clip = test_clip(b"FSB5anything".to_vec());
    let samples = clip
        .samples(None, Some(&OverrideDecoder), true, Limits::default())
        .expect("caller decoder succeeds");
    assert_eq!(samples[0].name, "override.wav");
    assert_eq!(samples[0].data, b"RIFFoverride");
}

#[test]
fn zero_audio_metadata_falls_back_to_stereo_44100() {
    let mut clip = test_clip(b"FSB4data".to_vec());
    clip.channels = Some(0);
    clip.frequency = Some(0);
    assert!(
        clip.samples(
            None,
            Some(&FallbackMetadataDecoder),
            true,
            Limits::default()
        )
        .is_ok()
    );
}
