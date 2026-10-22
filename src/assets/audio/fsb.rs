//! FSB5 codec dispatch, PCM conversion, and Vorbis stream normalization.

use super::*;

#[cfg(feature = "audio-fsb5")]
pub(super) fn decode_fsb5(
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
pub(super) fn normalize_fsb5_vorbis_padding<'a>(
    data: &'a [u8],
    layout: &Fsb5Layout,
) -> Result<Cow<'a, [u8]>> {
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
