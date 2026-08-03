//! AudioClip payload resolution and container-format extraction.

use crate::enums::{AudioCompressionFormat, AudioType};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::resource::ResourceStore;
use crate::value::{UnityString, Value};
#[cfg(feature = "audio-fsb5")]
use fsbex::{AudioFormat as FsbAudioFormat, Bank};
#[cfg(feature = "audio-fsb5")]
use std::borrow::Cow;
#[cfg(feature = "audio-fsb5")]
use std::cell::{Cell, RefCell};
#[cfg(feature = "audio-fsb5")]
use std::io::{Cursor, Write};
#[cfg(feature = "audio-fsb5")]
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(feature = "audio-fsb5")]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
#[cfg(feature = "audio-fsb5")]
use vorbis_rs::VorbisDecoder;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamedResource {
    pub source: UnityString,
    pub offset: u64,
    pub size: u64,
}

impl StreamedResource {
    pub fn from_value(value: &Value) -> Result<Self> {
        let source = ["m_Source", "source", "path"]
            .iter()
            .find_map(|name| value.get(name).and_then(Value::as_unity_string))
            .cloned()
            .ok_or_else(|| Error::parse("streamed resource has no source path"))?;
        let offset = ["m_Offset", "offset"]
            .iter()
            .find_map(|name| value.get_u64(name))
            .ok_or_else(|| Error::parse("streamed resource has no offset"))?;
        let size = ["m_Size", "size"]
            .iter()
            .find_map(|name| value.get_u64(name))
            .ok_or_else(|| Error::parse("streamed resource has no size"))?;
        Ok(Self {
            source,
            offset,
            size,
        })
    }
}

#[derive(Debug, Clone)]
pub struct AudioClip {
    pub name: UnityString,
    pub channels: Option<u32>,
    pub frequency: Option<u32>,
    pub bits_per_sample: Option<u32>,
    pub audio_type: Option<AudioType>,
    pub compression_format: Option<AudioCompressionFormat>,
    pub audio_data: Vec<u8>,
    pub resource: Option<StreamedResource>,
}

impl AudioClip {
    pub fn from_value(value: &Value) -> Result<Self> {
        let name = value
            .get("m_Name")
            .and_then(Value::as_unity_string)
            .cloned()
            .unwrap_or_default();
        let audio_data = value
            .get("m_AudioData")
            .map(Value::try_to_bytes)
            .transpose()?
            .flatten()
            .unwrap_or_default();
        let resource = value
            .get("m_Resource")
            .filter(|resource| !matches!(resource, Value::Null))
            .map(StreamedResource::from_value)
            .transpose()?;
        Ok(Self {
            name,
            channels: optional_u32(value, "m_Channels")?,
            frequency: optional_u32(value, "m_Frequency")?,
            bits_per_sample: optional_u32(value, "m_BitsPerSample")?,
            audio_type: optional_i32(value, "m_Type")?.map(AudioType::from),
            compression_format: optional_i32(value, "m_CompressionFormat")?
                .map(AudioCompressionFormat::from),
            audio_data,
            resource,
        })
    }

    pub fn extension(&self) -> &'static str {
        if let Some(audio_type) = self.audio_type {
            match audio_type {
                AudioType::ACC => ".m4a",
                AudioType::AIFF => ".aif",
                AudioType::IT => ".it",
                AudioType::MOD => ".mod",
                AudioType::MPEG => ".mp3",
                AudioType::OGGVORBIS => ".ogg",
                AudioType::S3_M => ".s3m",
                AudioType::WAV | AudioType::XMA => ".wav",
                AudioType::VAG => ".vag",
                AudioType::AUDIOQUEUE => ".fsb",
                _ => ".audioclip",
            }
        } else if let Some(format) = self.compression_format {
            match format {
                AudioCompressionFormat::VAG | AudioCompressionFormat::HEVAG => ".vag",
                AudioCompressionFormat::XMA => ".wav",
                AudioCompressionFormat::AAC => ".m4a",
                AudioCompressionFormat::ATRAC9 => ".at9",
                _ => ".fsb",
            }
        } else {
            ".audioclip"
        }
    }

    pub fn payload<'a>(&'a self, resources: Option<&'a ResourceStore>) -> Result<&'a [u8]> {
        if !self.audio_data.is_empty() {
            return Ok(&self.audio_data);
        }
        let resource = self.resource.as_ref().ok_or_else(|| {
            Error::stream("AudioClip contains neither m_AudioData nor m_Resource")
        })?;
        let resources = resources.ok_or_else(|| {
            Error::stream("AudioClip uses an external resource but no ResourceStore was supplied")
        })?;
        Ok(resources
            .resolve(resource.source.as_bytes(), resource.offset, resource.size)?
            .data())
    }

    /// Returns Ogg, WAV, or M4A data ready to write.
    ///
    /// [`Fsb5Decoder`] handles FSB5 PCM and Vorbis. FSB4 and other FSB5 codecs
    /// require an [`AudioDecoder`].
    pub fn samples(
        &self,
        resources: Option<&ResourceStore>,
        decoder: Option<&dyn AudioDecoder>,
        convert_pcm_float: bool,
        limits: Limits,
    ) -> Result<Vec<AudioSample>> {
        let payload = self.payload(resources)?;
        if payload.len() > limits.max_decompressed_size {
            return Err(Error::limit(
                "AudioClip payload",
                payload.len(),
                limits.max_decompressed_size,
            ));
        }
        let extension = if payload.starts_with(b"OggS") {
            Some(b".ogg".as_slice())
        } else if payload.starts_with(b"RIFF") {
            Some(b".wav".as_slice())
        } else if payload.get(4..8) == Some(b"ftyp") {
            Some(b".m4a".as_slice())
        } else {
            None
        };
        if let Some(extension) = extension {
            let mut name = Vec::new();
            let name_size = self
                .name
                .len()
                .checked_add(extension.len())
                .ok_or(Error::Overflow("AudioClip sample name"))?;
            if name_size > limits.max_string_size {
                return Err(Error::limit(
                    "decoded audio sample name",
                    name_size,
                    limits.max_string_size,
                ));
            }
            name.try_reserve_exact(name_size)
                .map_err(|_| Error::Allocation {
                    kind: "AudioClip sample name",
                    requested: name_size,
                })?;
            name.extend_from_slice(self.name.as_bytes());
            name.extend_from_slice(extension);
            let mut data = Vec::new();
            data.try_reserve_exact(payload.len())
                .map_err(|_| Error::Allocation {
                    kind: "AudioClip sample data",
                    requested: payload.len(),
                })?;
            data.extend_from_slice(payload);
            return Ok(vec![AudioSample {
                name: UnityString::new(name),
                data,
            }]);
        }
        let built_in = Fsb5Decoder;
        let decoder = decoder.unwrap_or(&built_in);
        let samples = catch_unwind(AssertUnwindSafe(|| {
            decoder.decode(
                payload,
                &self.name,
                self.channels.filter(|channels| *channels != 0).unwrap_or(2),
                self.frequency
                    .filter(|frequency| *frequency != 0)
                    .unwrap_or(44_100),
                convert_pcm_float,
                limits,
            )
        }))
        .map_err(|_| Error::stream("audio decoder panicked"))??;
        if samples.len() > limits.max_collection_len {
            return Err(Error::limit(
                "decoded audio sample count",
                samples.len(),
                limits.max_collection_len,
            ));
        }
        let mut decoded_size = 0usize;
        for sample in &samples {
            if sample.name.len() > limits.max_string_size {
                return Err(Error::limit(
                    "decoded audio sample name",
                    sample.name.len(),
                    limits.max_string_size,
                ));
            }
            decoded_size = decoded_size
                .checked_add(sample.data.len())
                .ok_or(Error::Overflow("decoded audio size"))?;
            if decoded_size > limits.max_decompressed_size {
                return Err(Error::limit(
                    "decoded audio size",
                    decoded_size,
                    limits.max_decompressed_size,
                ));
            }
        }
        Ok(samples)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSample {
    pub name: UnityString,
    pub data: Vec<u8>,
}

/// Backend for audio formats not handled exactly by the core decoder.
///
/// [`Fsb5Decoder`] accepts only FSB5 PCM and Vorbis; FSB4 containers and every
/// other FSB5 codec are rejected as unsupported. Delegating to FMOD itself
/// reaches those, and avoids the bundled decoder's lossy FSB5 Vorbis
/// intermediate.
pub trait AudioDecoder: Send + Sync {
    fn decode(
        &self,
        data: &[u8],
        name: &UnityString,
        channels: u32,
        frequency: u32,
        convert_pcm_float: bool,
        limits: Limits,
    ) -> Result<Vec<AudioSample>>;
}

/// Built-in decoder for FSB5 formats that do not require FMOD.
///
/// It emits WAV for PCM8/16/24/32, PCM float, and Vorbis banks. The `fsbex`
/// Vorbis path reconstructs Ogg through a lossy re-encode, so its PCM is not
/// sample-identical to FMOD. FSB4, XMA, MPEG, CELT, ATRAC9, and Opus return
/// [`Error::Unsupported`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Fsb5Decoder;

impl Fsb5Decoder {
    /// Supported formats, named using FMOD's FSB5 terminology.
    pub const SUPPORTED_FORMATS: &'static [&'static str] =
        &["PCM8", "PCM16", "PCM24", "PCM32", "PCM float", "Vorbis"];

    /// Formats decoded without the lossy Vorbis reconstruction.
    pub const LOSSLESS_FORMATS: &'static [&'static str] =
        &["PCM8", "PCM16", "PCM24", "PCM32", "PCM float"];

    /// Checks the FSB5 signature; the contained codec may still be unsupported.
    pub fn recognizes(data: &[u8]) -> bool {
        data.starts_with(b"FSB5")
    }
}

impl AudioDecoder for Fsb5Decoder {
    fn decode(
        &self,
        data: &[u8],
        name: &UnityString,
        _channels: u32,
        _frequency: u32,
        convert_pcm_float: bool,
        limits: Limits,
    ) -> Result<Vec<AudioSample>> {
        if !Self::recognizes(data) {
            return Err(Error::unsupported(
                "the bundled audio decoder supports FSB5 PCM and Vorbis only; \
                 supply an AudioDecoder for FSB4 or another container",
            ));
        }
        #[cfg(feature = "audio-fsb5")]
        {
            catch_unwind(AssertUnwindSafe(|| {
                decode_fsb5(data, name, convert_pcm_float, limits)
            }))
            .map_err(|_| Error::stream("bundled FSB5 decoder panicked"))?
        }
        #[cfg(not(feature = "audio-fsb5"))]
        {
            let _ = (name, convert_pcm_float, limits);
            Err(Error::unsupported(
                "FSB5 decoding was disabled at compile time; enable the audio-fsb5 feature or \
                 supply an AudioDecoder",
            ))
        }
    }
}

#[cfg(feature = "audio-fsb5")]
#[derive(Debug)]
struct Fsb5Layout {
    flags: u32,
    stream_ranges: Vec<Range<usize>>,
}

#[cfg(feature = "audio-fsb5")]
fn decode_fsb5(
    data: &[u8],
    name: &UnityString,
    convert_pcm_float: bool,
    limits: Limits,
) -> Result<Vec<AudioSample>> {
    let layout = parse_fsb5_layout(data, limits)?;
    let normalized_data = normalize_fsb5_vorbis_padding(data, &layout)?;
    let bank = Bank::new(normalized_data.as_ref())
        .map_err(|error| Error::parse(format!("failed to parse FSB5 bank: {error}")))?;
    let format = bank.format();
    if !matches!(
        format,
        FsbAudioFormat::Pcm8
            | FsbAudioFormat::Pcm16
            | FsbAudioFormat::Pcm24
            | FsbAudioFormat::Pcm32
            | FsbAudioFormat::PcmFloat
            | FsbAudioFormat::Vorbis
    ) {
        return Err(unsupported_fsb5_format(format));
    }

    let stream_count = u32::from(bank.num_streams()) as usize;
    if stream_count != layout.stream_ranges.len() {
        return Err(Error::parse(format!(
            "FSB5 stream table contains {} ranges for {stream_count} streams",
            layout.stream_ranges.len()
        )));
    }

    let mut samples = Vec::new();
    samples
        .try_reserve_exact(stream_count)
        .map_err(|_| Error::Allocation {
            kind: "FSB5 decoded samples",
            requested: stream_count,
        })?;
    let samples = RefCell::new(samples);
    let decoded_size = Cell::new(0usize);
    let processing_error = RefCell::new(None);

    let read_result = bank.read_streams(
        |stream| -> std::result::Result<(), std::convert::Infallible> {
            if processing_error.borrow().is_some() {
                return Ok(());
            }
            let result = (|| {
                let index = stream.index() as usize;
                let range = layout.stream_ranges.get(index).ok_or_else(|| {
                    Error::parse(format!("FSB5 stream {index} has no validated data range"))
                })?;
                let raw = data.get(range.clone()).ok_or_else(|| {
                    Error::parse(format!("FSB5 stream {index} range is outside the payload"))
                })?;
                let sample_name = fsb5_sample_name(name, index, limits)?;
                let sample_count = stream.sample_count().get();
                let stream_channels = stream.channels().get();
                let sample_rate = stream.sample_rate().get();
                let remaining = limits
                    .max_decompressed_size
                    .checked_sub(decoded_size.get())
                    .ok_or(Error::Overflow("FSB5 decoded size"))?;
                let sample_data = match format {
                    FsbAudioFormat::Pcm8
                    | FsbAudioFormat::Pcm16
                    | FsbAudioFormat::Pcm24
                    | FsbAudioFormat::Pcm32
                    | FsbAudioFormat::PcmFloat => encode_fsb5_pcm(
                        format,
                        raw,
                        sample_count,
                        stream_channels,
                        sample_rate,
                        layout.flags,
                        convert_pcm_float,
                        remaining,
                    )?,
                    FsbAudioFormat::Vorbis => {
                        let limit_exceeded = Arc::new(AtomicBool::new(false));
                        let writer = LimitedVecWriter::new(
                            limits.max_decompressed_size,
                            Arc::clone(&limit_exceeded),
                        );
                        let encoded = stream.write(writer).map_err(|error| {
                            if limit_exceeded.load(Ordering::Relaxed) {
                                Error::limit(
                                    "intermediate FSB5 Vorbis stream",
                                    limits.max_decompressed_size.saturating_add(1),
                                    limits.max_decompressed_size,
                                )
                            } else {
                                fsbex_encode_error(error)
                            }
                        })?;
                        decode_ogg_to_wav(encoded.into_inner(), sample_count, remaining)?
                    }
                    _ => return Err(unsupported_fsb5_format(format)),
                };
                let new_decoded_size = decoded_size
                    .get()
                    .checked_add(sample_data.len())
                    .ok_or(Error::Overflow("FSB5 decoded size"))?;
                decoded_size.set(new_decoded_size);
                samples.borrow_mut().push(AudioSample {
                    name: sample_name,
                    data: sample_data,
                });
                Ok(())
            })();
            if let Err(error) = result {
                *processing_error.borrow_mut() = Some(error);
            }
            Ok(())
        },
    );

    if let Some(error) = processing_error.into_inner() {
        return Err(error);
    }
    read_result.map_err(|error| {
        Error::stream(format!(
            "failed to read FSB5 stream {}: {error}",
            error.index()
        ))
    })?;
    let samples = samples.into_inner();
    if samples.len() != stream_count {
        return Err(Error::parse(format!(
            "FSB5 decoder produced {} samples for {stream_count} streams",
            samples.len()
        )));
    }
    Ok(samples)
}

#[cfg(feature = "audio-fsb5")]
fn normalize_fsb5_vorbis_padding<'a>(data: &'a [u8], layout: &Fsb5Layout) -> Result<Cow<'a, [u8]>> {
    if read_fsb_u32(data, 24, "FSB5 audio format")? != 15 {
        return Ok(Cow::Borrowed(data));
    }
    let Some(range) = layout.stream_ranges.last() else {
        return Err(Error::parse("FSB5 Vorbis bank has no stream range"));
    };
    let stream = data
        .get(range.clone())
        .ok_or_else(|| Error::parse("final FSB5 Vorbis stream is outside the payload"))?;
    let mut cursor = 0usize;
    loop {
        let remaining = stream.len().saturating_sub(cursor);
        if remaining == 0 {
            return Ok(Cow::Borrowed(data));
        }
        if remaining == 1 {
            let declared_size = read_fsb_u32(data, 20, "FSB5 stream data size")?;
            let normalized_size = declared_size
                .checked_sub(1)
                .ok_or(Error::Overflow("normalized FSB5 Vorbis data size"))?;
            let mut normalized = Vec::new();
            normalized
                .try_reserve_exact(data.len())
                .map_err(|_| Error::Allocation {
                    kind: "normalized FSB5 Vorbis bank",
                    requested: data.len(),
                })?;
            normalized.extend_from_slice(data);
            let available = normalized.len().saturating_sub(20);
            let size_bytes = normalized.get_mut(20..24).ok_or(Error::NotEnoughData {
                offset: 20,
                need: 4,
                have: available,
            })?;
            size_bytes.copy_from_slice(&normalized_size.to_le_bytes());
            return Ok(Cow::Owned(normalized));
        }
        let packet_size = stream
            .get(cursor..cursor.saturating_add(2))
            .and_then(|bytes| <[u8; 2]>::try_from(bytes).ok())
            .map(u16::from_le_bytes)
            .ok_or_else(|| Error::parse("truncated FSB5 Vorbis packet size"))?;
        cursor = cursor
            .checked_add(2)
            .ok_or(Error::Overflow("FSB5 Vorbis packet cursor"))?;
        if packet_size == 0 || packet_size == u16::MAX {
            return Ok(Cow::Borrowed(data));
        }
        cursor = cursor
            .checked_add(packet_size as usize)
            .ok_or(Error::Overflow("FSB5 Vorbis packet end"))?;
        if cursor > stream.len() {
            return Ok(Cow::Borrowed(data));
        }
    }
}

#[cfg(feature = "audio-fsb5")]
fn unsupported_fsb5_format(format: FsbAudioFormat) -> Error {
    Error::unsupported(format!(
        "the bundled FSB5 decoder cannot decode {format}; supported formats are {}; \
         supply an AudioDecoder (such as an FMOD backend) for this codec",
        Fsb5Decoder::SUPPORTED_FORMATS.join(", ")
    ))
}

#[cfg(feature = "audio-fsb5")]
fn fsbex_encode_error(error: fsbex::encode::EncodeError) -> Error {
    match error {
        fsbex::encode::EncodeError::UnsupportedFormat { format } => unsupported_fsb5_format(format),
        fsbex::encode::EncodeError::Vorbis(error) => {
            if matches!(
                error.kind(),
                fsbex::encode::VorbisErrorKind::MissingCrc32
                    | fsbex::encode::VorbisErrorKind::Crc32Lookup
            ) {
                Error::unsupported(format!(
                    "the bundled FSB5 decoder lacks the Vorbis setup header required by this bank: {error}"
                ))
            } else {
                let detail = std::error::Error::source(&error)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "no backend detail".to_owned());
                Error::stream(format!(
                    "failed to decode FSB5 Vorbis stream ({}): {detail}",
                    error.kind(),
                ))
            }
        }
        error => Error::stream(format!("failed to decode FSB5 stream: {error}")),
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "audio-fsb5")]
fn encode_fsb5_pcm(
    format: FsbAudioFormat,
    raw: &[u8],
    sample_count: u32,
    channels: u8,
    sample_rate: u32,
    flags: u32,
    convert_pcm_float: bool,
    output_limit: usize,
) -> Result<Vec<u8>> {
    let (input_bits, is_float) = match format {
        FsbAudioFormat::Pcm8 => (8u16, false),
        FsbAudioFormat::Pcm16 => (16, false),
        FsbAudioFormat::Pcm24 => (24, false),
        FsbAudioFormat::Pcm32 => (32, false),
        FsbAudioFormat::PcmFloat => (32, true),
        _ => return Err(unsupported_fsb5_format(format)),
    };
    let bytes_per_sample = usize::from(input_bits / 8);
    let expected_input = (sample_count as usize)
        .checked_mul(channels as usize)
        .and_then(|size| size.checked_mul(bytes_per_sample))
        .ok_or(Error::Overflow("FSB5 PCM stream size"))?;
    if raw.len() < expected_input {
        return Err(Error::parse(format!(
            "FSB5 PCM stream needs {expected_input} bytes for {sample_count} samples but contains {}",
            raw.len()
        )));
    }
    let raw = raw
        .get(..expected_input)
        .ok_or_else(|| Error::parse("FSB5 PCM stream range disappeared"))?;

    if is_float && convert_pcm_float {
        let output_len = (sample_count as usize)
            .checked_mul(channels as usize)
            .and_then(|size| size.checked_mul(2))
            .ok_or(Error::Overflow("converted FSB5 PCM-float stream size"))?;
        let mut converted = Vec::new();
        converted
            .try_reserve_exact(output_len)
            .map_err(|_| Error::Allocation {
                kind: "converted FSB5 PCM-float samples",
                requested: output_len,
            })?;
        for bytes in raw.chunks_exact(4) {
            let array: [u8; 4] = bytes
                .try_into()
                .map_err(|_| Error::parse("invalid FSB5 PCM-float sample width"))?;
            let sample = f32::from_le_bytes(array);
            let converted_sample = (sample * 32_768.0).clamp(-32_768.0, 32_767.0) as i16;
            converted.extend_from_slice(&converted_sample.to_le_bytes());
        }
        return encode_wav(
            &converted,
            channels,
            sample_rate,
            16,
            false,
            false,
            output_limit,
        );
    }

    encode_wav(
        raw,
        channels,
        sample_rate,
        input_bits,
        is_float,
        !is_float && flags & 1 != 0,
        output_limit,
    )
}

#[cfg(feature = "audio-fsb5")]
fn decode_ogg_to_wav(encoded: Vec<u8>, sample_count: u32, output_limit: usize) -> Result<Vec<u8>> {
    let mut decoder = VorbisDecoder::new(Cursor::new(encoded)).map_err(|error| {
        Error::stream(format!("failed to open reconstructed FSB5 Vorbis: {error}"))
    })?;
    let channels = decoder.channels().get();
    let sample_rate = decoder.sampling_frequency().get();
    let expected_data_len = (sample_count as usize)
        .checked_mul(channels as usize)
        .and_then(|size| size.checked_mul(2))
        .ok_or(Error::Overflow("decoded FSB5 Vorbis size"))?;
    let expected_total = expected_data_len
        .checked_add(44)
        .ok_or(Error::Overflow("decoded FSB5 Vorbis WAV size"))?;
    if expected_total > output_limit {
        return Err(Error::limit(
            "decoded FSB5 Vorbis WAV",
            expected_total,
            output_limit,
        ));
    }

    let mut pcm = Vec::new();
    pcm.try_reserve_exact(expected_data_len)
        .map_err(|_| Error::Allocation {
            kind: "decoded FSB5 Vorbis samples",
            requested: expected_data_len,
        })?;
    while let Some(block) = decoder
        .decode_audio_block()
        .map_err(|error| Error::stream(format!("failed to decode FSB5 Vorbis packet: {error}")))?
    {
        let planar = block.samples();
        if planar.len() != channels as usize {
            return Err(Error::parse(format!(
                "FSB5 Vorbis decoder returned {} channels instead of {channels}",
                planar.len()
            )));
        }
        let frame_count = planar.first().map_or(0, |channel| channel.len());
        if planar.iter().any(|channel| channel.len() != frame_count) {
            return Err(Error::parse(
                "FSB5 Vorbis decoder returned channels with different lengths",
            ));
        }
        let packet_size = frame_count
            .checked_mul(channels as usize)
            .and_then(|size| size.checked_mul(2))
            .ok_or(Error::Overflow("decoded FSB5 Vorbis packet size"))?;
        let prospective = pcm
            .len()
            .checked_add(packet_size)
            .and_then(|size| size.checked_add(44))
            .ok_or(Error::Overflow("decoded FSB5 Vorbis WAV size"))?;
        if prospective > output_limit {
            return Err(Error::limit(
                "decoded FSB5 Vorbis WAV",
                prospective,
                output_limit,
            ));
        }
        pcm.try_reserve_exact(packet_size)
            .map_err(|_| Error::Allocation {
                kind: "decoded FSB5 Vorbis packet",
                requested: packet_size,
            })?;
        for frame in 0..frame_count {
            for channel in planar {
                let sample = channel.get(frame).copied().ok_or_else(|| {
                    Error::parse("FSB5 Vorbis channel frame disappeared during interleaving")
                })?;
                let sample = (sample * 32_768.0).clamp(-32_768.0, 32_767.0) as i16;
                pcm.extend_from_slice(&sample.to_le_bytes());
            }
        }
    }
    pcm.resize(expected_data_len, 0);
    encode_wav(&pcm, channels, sample_rate, 16, false, false, output_limit)
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "audio-fsb5")]
fn encode_wav(
    pcm: &[u8],
    channels: u8,
    sample_rate: u32,
    bits_per_sample: u16,
    is_float: bool,
    swap_sample_endianness: bool,
    output_limit: usize,
) -> Result<Vec<u8>> {
    let total_size = pcm
        .len()
        .checked_add(44)
        .ok_or(Error::Overflow("WAV size"))?;
    if total_size > output_limit {
        return Err(Error::limit("decoded audio WAV", total_size, output_limit));
    }
    let data_size = u32::try_from(pcm.len()).map_err(|_| Error::Overflow("WAV data size"))?;
    let riff_size = data_size
        .checked_add(36)
        .ok_or(Error::Overflow("WAV RIFF size"))?;
    let byte_depth = bits_per_sample / 8;
    let block_align = u16::from(channels)
        .checked_mul(byte_depth)
        .ok_or(Error::Overflow("WAV block alignment"))?;
    let byte_rate = sample_rate
        .checked_mul(u32::from(block_align))
        .ok_or(Error::Overflow("WAV byte rate"))?;

    let mut wav = Vec::new();
    wav.try_reserve_exact(total_size)
        .map_err(|_| Error::Allocation {
            kind: "decoded audio WAV",
            requested: total_size,
        })?;
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&(if is_float { 3u16 } else { 1u16 }).to_le_bytes());
    wav.extend_from_slice(&u16::from(channels).to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_size.to_le_bytes());
    if swap_sample_endianness {
        let sample_width = usize::from(byte_depth);
        if sample_width == 0 || !pcm.len().is_multiple_of(sample_width) {
            return Err(Error::parse("invalid big-endian PCM sample width"));
        }
        for sample in pcm.chunks_exact(sample_width) {
            wav.extend(sample.iter().rev());
        }
    } else {
        wav.extend_from_slice(pcm);
    }
    Ok(wav)
}

#[cfg(feature = "audio-fsb5")]
fn fsb5_sample_name(name: &UnityString, index: usize, limits: Limits) -> Result<UnityString> {
    let suffix = if index == 0 {
        ".wav".to_owned()
    } else {
        format!("-{index}.wav")
    };
    let name_size = name
        .len()
        .checked_add(suffix.len())
        .ok_or(Error::Overflow("FSB5 sample name"))?;
    if name_size > limits.max_string_size {
        return Err(Error::limit(
            "decoded audio sample name",
            name_size,
            limits.max_string_size,
        ));
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(name_size)
        .map_err(|_| Error::Allocation {
            kind: "FSB5 sample name",
            requested: name_size,
        })?;
    output.extend_from_slice(name.as_bytes());
    output.extend_from_slice(suffix.as_bytes());
    Ok(UnityString::new(output))
}

#[cfg(feature = "audio-fsb5")]
fn parse_fsb5_layout(data: &[u8], limits: Limits) -> Result<Fsb5Layout> {
    let version = read_fsb_u32(data, 4, "FSB5 version")?;
    let base_header_size = match version {
        0 => 64usize,
        1 => 60usize,
        _ => {
            return Err(Error::parse(format!(
                "unsupported FSB5 header version {version}"
            )));
        }
    };
    let stream_count = read_fsb_u32(data, 8, "FSB5 stream count")? as usize;
    if stream_count == 0 {
        return Err(Error::parse("FSB5 bank contains no streams"));
    }
    if stream_count > limits.max_collection_len {
        return Err(Error::limit(
            "FSB5 stream count",
            stream_count,
            limits.max_collection_len,
        ));
    }
    let stream_headers_size = read_fsb_u32(data, 12, "FSB5 stream headers size")? as usize;
    let name_table_size = read_fsb_u32(data, 16, "FSB5 name table size")? as usize;
    let total_stream_size = read_fsb_u32(data, 20, "FSB5 stream data size")? as usize;
    if total_stream_size == 0 {
        return Err(Error::parse("FSB5 bank contains no stream data"));
    }
    let flags = if version == 1 {
        read_fsb_u32(data, 32, "FSB5 encoding flags")?
    } else {
        0
    };

    let stream_headers_end = base_header_size
        .checked_add(stream_headers_size)
        .ok_or(Error::Overflow("FSB5 stream headers end"))?;
    let data_start = stream_headers_end
        .checked_add(name_table_size)
        .ok_or(Error::Overflow("FSB5 stream data start"))?;
    let data_end = data_start
        .checked_add(total_stream_size)
        .ok_or(Error::Overflow("FSB5 stream data end"))?;
    if data_end > data.len() {
        return Err(Error::NotEnoughData {
            offset: data_start as u64,
            need: total_stream_size,
            have: data.len().saturating_sub(data_start),
        });
    }

    let mut cursor = base_header_size;
    let mut stream_offsets = Vec::new();
    stream_offsets
        .try_reserve_exact(stream_count)
        .map_err(|_| Error::Allocation {
            kind: "FSB5 stream offsets",
            requested: stream_count,
        })?;
    for _ in 0..stream_count {
        let header = read_fsb_u64(data, cursor, "FSB5 stream header")?;
        cursor = cursor
            .checked_add(8)
            .ok_or(Error::Overflow("FSB5 stream header cursor"))?;
        let offset_units = (header >> 7) & 0x07ff_ffff;
        let offset = usize::try_from(offset_units)
            .map_err(|_| Error::Overflow("FSB5 stream offset"))?
            .checked_mul(32)
            .ok_or(Error::Overflow("FSB5 stream offset"))?;
        stream_offsets.push(offset);

        if header & 1 != 0 {
            loop {
                let chunk = read_fsb_u32(data, cursor, "FSB5 stream metadata chunk")?;
                cursor = cursor
                    .checked_add(4)
                    .ok_or(Error::Overflow("FSB5 metadata cursor"))?;
                let chunk_size = ((chunk >> 1) & 0x00ff_ffff) as usize;
                cursor = cursor
                    .checked_add(chunk_size)
                    .ok_or(Error::Overflow("FSB5 metadata chunk end"))?;
                if cursor > stream_headers_end {
                    return Err(Error::parse(
                        "FSB5 metadata chunk exceeds the stream-header table",
                    ));
                }
                if chunk & 1 == 0 {
                    break;
                }
            }
        }
    }
    if cursor > stream_headers_end {
        return Err(Error::parse(
            "FSB5 stream headers exceed their declared table size",
        ));
    }

    let mut stream_ranges = Vec::new();
    stream_ranges
        .try_reserve_exact(stream_count)
        .map_err(|_| Error::Allocation {
            kind: "FSB5 stream ranges",
            requested: stream_count,
        })?;
    for index in 0..stream_count {
        let start_offset = *stream_offsets
            .get(index)
            .ok_or_else(|| Error::parse("FSB5 stream offset disappeared"))?;
        let end_offset = stream_offsets
            .get(index.saturating_add(1))
            .copied()
            .unwrap_or(total_stream_size);
        if start_offset >= end_offset || end_offset > total_stream_size {
            return Err(Error::parse(format!(
                "invalid FSB5 stream {index} data range {start_offset}..{end_offset}"
            )));
        }
        let start = data_start
            .checked_add(start_offset)
            .ok_or(Error::Overflow("FSB5 stream start"))?;
        let end = data_start
            .checked_add(end_offset)
            .ok_or(Error::Overflow("FSB5 stream end"))?;
        stream_ranges.push(start..end);
    }
    Ok(Fsb5Layout {
        flags,
        stream_ranges,
    })
}

#[cfg(feature = "audio-fsb5")]
fn read_fsb_u32(data: &[u8], offset: usize, context: &'static str) -> Result<u32> {
    let end = offset.checked_add(4).ok_or(Error::Overflow(context))?;
    let bytes = data.get(offset..end).ok_or(Error::NotEnoughData {
        offset: offset as u64,
        need: 4,
        have: data.len().saturating_sub(offset),
    })?;
    let array: [u8; 4] = bytes.try_into().map_err(|_| Error::parse(context))?;
    Ok(u32::from_le_bytes(array))
}

#[cfg(feature = "audio-fsb5")]
fn read_fsb_u64(data: &[u8], offset: usize, context: &'static str) -> Result<u64> {
    let end = offset.checked_add(8).ok_or(Error::Overflow(context))?;
    let bytes = data.get(offset..end).ok_or(Error::NotEnoughData {
        offset: offset as u64,
        need: 8,
        have: data.len().saturating_sub(offset),
    })?;
    let array: [u8; 8] = bytes.try_into().map_err(|_| Error::parse(context))?;
    Ok(u64::from_le_bytes(array))
}

#[cfg(feature = "audio-fsb5")]
struct LimitedVecWriter {
    data: Vec<u8>,
    limit: usize,
    limit_exceeded: Arc<AtomicBool>,
}

#[cfg(feature = "audio-fsb5")]
impl LimitedVecWriter {
    fn new(limit: usize, limit_exceeded: Arc<AtomicBool>) -> Self {
        Self {
            data: Vec::new(),
            limit,
            limit_exceeded,
        }
    }

    fn into_inner(self) -> Vec<u8> {
        self.data
    }
}

#[cfg(feature = "audio-fsb5")]
impl Write for LimitedVecWriter {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let prospective = self
            .data
            .len()
            .checked_add(buffer.len())
            .ok_or_else(|| std::io::Error::other("FSB5 encoded stream size overflow"))?;
        if prospective > self.limit {
            self.limit_exceeded.store(true, Ordering::Relaxed);
            return Err(std::io::Error::other(
                "FSB5 encoded stream exceeds configured limit",
            ));
        }
        self.data
            .try_reserve(buffer.len())
            .map_err(|_| std::io::Error::other("unable to allocate FSB5 encoded stream"))?;
        self.data.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn optional_i32(value: &Value, name: &str) -> Result<Option<i32>> {
    let Some(value) = value.get(name) else {
        return Ok(None);
    };
    value
        .as_i32()
        .map(Some)
        .ok_or_else(|| Error::parse(format!("AudioClip {name} is not a 32-bit integer")))
}

fn optional_u32(value: &Value, name: &str) -> Result<Option<u32>> {
    let Some(value) = value.get(name) else {
        return Ok(None);
    };
    value.as_u32().map(Some).ok_or_else(|| {
        Error::parse(format!(
            "AudioClip {name} is not an unsigned 32-bit integer"
        ))
    })
}

#[cfg(test)]
mod tests {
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
}
