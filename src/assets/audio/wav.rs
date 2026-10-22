//! Bounded WAV output and reconstructed Vorbis decoding.

use super::*;

#[cfg(feature = "audio-fsb5")]
pub(super) fn decode_ogg_to_wav(
    encoded: Vec<u8>,
    sample_count: u32,
    output_limit: usize,
) -> Result<Vec<u8>> {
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
pub(super) fn encode_wav(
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
pub(super) struct LimitedVecWriter {
    data: Vec<u8>,
    limit: usize,
    limit_exceeded: Arc<AtomicBool>,
}

#[cfg(feature = "audio-fsb5")]
impl LimitedVecWriter {
    pub(super) fn new(limit: usize, limit_exceeded: Arc<AtomicBool>) -> Self {
        Self {
            data: Vec::new(),
            limit,
            limit_exceeded,
        }
    }

    pub(super) fn into_inner(self) -> Vec<u8> {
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
