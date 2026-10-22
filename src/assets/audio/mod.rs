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

#[cfg(feature = "audio-fsb5")]
mod fsb;
#[cfg(feature = "audio-fsb5")]
mod layout;
#[cfg(feature = "audio-fsb5")]
mod wav;

#[cfg(feature = "audio-fsb5")]
use fsb::decode_fsb5;
#[cfg(feature = "audio-fsb5")]
#[cfg(test)]
use fsb::normalize_fsb5_vorbis_padding;
#[cfg(feature = "audio-fsb5")]
use layout::{parse_fsb5_layout, read_fsb_u32};
#[cfg(feature = "audio-fsb5")]
use wav::{LimitedVecWriter, decode_ogg_to_wav, encode_wav};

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
mod tests;
