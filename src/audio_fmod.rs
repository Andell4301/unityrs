//! Optional FMOD audio decoding through Python's `fmod_toolkit`.
//!
//! `fmod_toolkit` bundles proprietary FMOD binaries on supported platforms.
//! Those binaries are not distributed with `unityrs`: they must already be
//! installed in the Python interpreter [`PythonFmodDecoder`] runs.

use crate::audio::{AudioDecoder, AudioSample, Fsb5Decoder};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::value::UnityString;
use std::fmt::{Debug, Formatter};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;

const FMOD_PROTOCOL_MAGIC: &[u8; 8] = b"URSFMD01";
const MAX_DIAGNOSTIC_BYTES: usize = 4096;

/// Runs the installed Python `fmod_toolkit.raw_to_wav` decoder in a subprocess.
///
/// Select it explicitly, either directly or through
/// [`CompositeAudioDecoder::fmod_then_native`]. FMOD must run before
/// [`Fsb5Decoder`] for sample parity because the native Vorbis path re-encodes
/// lossily. The subprocess isolates native crashes, uses `NOSOUND_NRT` for
/// headless decoding, and bounds its input and captured output with [`Limits`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PythonFmodDecoder {
    python: PathBuf,
}

impl PythonFmodDecoder {
    pub fn new() -> Self {
        Self {
            python: PathBuf::from("python"),
        }
    }

    pub fn set_python_executable(&mut self, executable: impl Into<PathBuf>) {
        self.python = executable.into();
    }

    pub fn with_python_executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.set_python_executable(executable);
        self
    }

    pub fn python_executable(&self) -> &Path {
        &self.python
    }

    fn decode_subprocess(
        &self,
        data: &[u8],
        name: &UnityString,
        channels: u32,
        frequency: u32,
        convert_pcm_float: bool,
        limits: Limits,
    ) -> Result<Vec<AudioSample>> {
        let request = encode_request(data, name, channels, frequency, convert_pcm_float, limits)?;
        let response_limit = limits
            .max_decompressed_size
            .checked_add(limits.max_input_size)
            .ok_or(Error::Overflow("Python FMOD response limit"))?;

        let mut child = Command::new(&self.python)
            .arg("-c")
            .arg(PYTHON_FMOD_SCRIPT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                Error::stream(format!(
                    "failed to start fmod_toolkit via {:?}: {error}",
                    self.python
                ))
            })?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            terminate_child(&mut child);
            return Err(Error::stream(
                "Python FMOD subprocess did not expose all requested pipes",
            ));
        };

        let diagnostic_thread = match thread::Builder::new()
            .name("unityrs-fmod-stderr".to_owned())
            .spawn(move || read_diagnostic(stderr, MAX_DIAGNOSTIC_BYTES))
        {
            Ok(thread) => thread,
            Err(error) => {
                terminate_child(&mut child);
                return Err(Error::stream(format!(
                    "failed to start Python FMOD diagnostic reader: {error}"
                )));
            }
        };
        let request_thread = match thread::Builder::new()
            .name("unityrs-fmod-input".to_owned())
            .spawn(move || write_request(stdin, &request))
        {
            Ok(thread) => thread,
            Err(error) => {
                terminate_child(&mut child);
                let diagnostic_result = diagnostic_thread.join();
                drop(diagnostic_result);
                return Err(Error::stream(format!(
                    "failed to start Python FMOD input writer: {error}"
                )));
            }
        };
        let response = read_limited(stdout, response_limit);
        let should_stop = matches!(&response, Ok((_, true)) | Err(_));
        if should_stop {
            let kill_result = child.kill();
            drop(kill_result);
        }
        let status = child
            .wait()
            .map_err(|error| Error::stream(format!("failed to wait for fmod_toolkit: {error}")))?;
        let request_result = request_thread
            .join()
            .map_err(|_| Error::stream("Python FMOD request writer panicked"))?;
        let diagnostic_result = diagnostic_thread
            .join()
            .map_err(|_| Error::stream("Python FMOD diagnostic reader panicked"))?;

        let response = match response {
            Ok((_, true)) => {
                return Err(Error::limit(
                    "Python FMOD response",
                    response_limit.saturating_add(1),
                    response_limit,
                ));
            }
            Ok((response, false)) => response,
            Err(error) => {
                return Err(Error::stream(format!(
                    "failed to read fmod_toolkit output: {error}"
                )));
            }
        };
        let (diagnostic, diagnostic_error) = match diagnostic_result {
            Ok(bytes) => (String::from_utf8_lossy(&bytes).into_owned(), None),
            Err(error) => (format!("failed to read stderr: {error}"), Some(error)),
        };
        if !status.success() {
            return Err(Error::stream(format!(
                "fmod_toolkit exited with {status}: {diagnostic}"
            )));
        }
        request_result.map_err(|error| {
            Error::stream(format!("failed to send audio to fmod_toolkit: {error}"))
        })?;
        if let Some(error) = diagnostic_error {
            return Err(Error::stream(format!(
                "failed to read fmod_toolkit diagnostics: {error}"
            )));
        }
        decode_response(&response, limits)
    }
}

fn terminate_child(child: &mut Child) {
    let kill_result = child.kill();
    drop(kill_result);
    let wait_result = child.wait();
    drop(wait_result);
}

impl Default for PythonFmodDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioDecoder for PythonFmodDecoder {
    fn decode(
        &self,
        data: &[u8],
        name: &UnityString,
        channels: u32,
        frequency: u32,
        convert_pcm_float: bool,
        limits: Limits,
    ) -> Result<Vec<AudioSample>> {
        self.decode_subprocess(data, name, channels, frequency, convert_pcm_float, limits)
    }
}

/// An ordered decoder chain.
///
/// A decoder is tried only when every earlier decoder returned
/// [`Error::Unsupported`]. Parse, limit, I/O, and stream errors stop the chain
/// so corrupt input is not silently reinterpreted by another backend.
#[derive(Default)]
pub struct CompositeAudioDecoder {
    decoders: Vec<Box<dyn AudioDecoder>>,
}

impl CompositeAudioDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Tries installed FMOD, then the built-in FSB5 decoder for unsupported codecs.
    ///
    /// FMOD parse, process, and initialization errors stop the chain instead
    /// of silently falling back to lossy native Vorbis.
    pub fn fmod_then_native(fmod: PythonFmodDecoder) -> Self {
        let mut chain = Self::new();
        chain.push(fmod);
        chain.push(Fsb5Decoder);
        chain
    }

    /// Tries the built-in FSB5 decoder before FMOD.
    ///
    /// Avoids Python for FSB5 PCM and Vorbis. Native Vorbis is not
    /// sample-identical to FMOD.
    pub fn native_then_fmod(fmod: PythonFmodDecoder) -> Self {
        let mut chain = Self::new();
        chain.push(Fsb5Decoder);
        chain.push(fmod);
        chain
    }

    pub fn push<D>(&mut self, decoder: D)
    where
        D: AudioDecoder + 'static,
    {
        self.decoders.push(Box::new(decoder));
    }

    pub fn push_boxed(&mut self, decoder: Box<dyn AudioDecoder>) {
        self.decoders.push(decoder);
    }

    pub fn len(&self) -> usize {
        self.decoders.len()
    }

    pub fn is_empty(&self) -> bool {
        self.decoders.is_empty()
    }
}

impl Debug for CompositeAudioDecoder {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompositeAudioDecoder")
            .field("decoder_count", &self.decoders.len())
            .finish()
    }
}

impl AudioDecoder for CompositeAudioDecoder {
    fn decode(
        &self,
        data: &[u8],
        name: &UnityString,
        channels: u32,
        frequency: u32,
        convert_pcm_float: bool,
        limits: Limits,
    ) -> Result<Vec<AudioSample>> {
        let mut last_unsupported = None;
        for decoder in &self.decoders {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                decoder.decode(data, name, channels, frequency, convert_pcm_float, limits)
            })) {
                Ok(Ok(samples)) => return Ok(samples),
                Ok(Err(Error::Unsupported(message))) => last_unsupported = Some(message),
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(Error::stream("audio decoder in chain panicked")),
            }
        }
        Err(Error::unsupported(last_unsupported.unwrap_or_else(|| {
            "audio decoder chain contains no backend".to_owned()
        })))
    }
}

fn encode_request(
    data: &[u8],
    name: &UnityString,
    channels: u32,
    frequency: u32,
    convert_pcm_float: bool,
    limits: Limits,
) -> Result<Vec<u8>> {
    if data.len() > limits.max_input_size {
        return Err(Error::limit(
            "Python FMOD input",
            data.len(),
            limits.max_input_size,
        ));
    }
    if channels == 0 || frequency == 0 {
        return Err(Error::parse(
            "Python FMOD channels and frequency must be non-zero",
        ));
    }
    let name = name.as_bytes();
    if name.len() > limits.max_string_size {
        return Err(Error::limit(
            "Python FMOD sample name",
            name.len(),
            limits.max_string_size,
        ));
    }
    let request_size = FMOD_PROTOCOL_MAGIC
        .len()
        .checked_add(25)
        .and_then(|size| size.checked_add(name.len()))
        .and_then(|size| size.checked_add(data.len()))
        .ok_or(Error::Overflow("Python FMOD request size"))?;
    let name_len = u64::try_from(name.len()).map_err(|_| Error::Overflow("FMOD name length"))?;
    let data_len = u64::try_from(data.len()).map_err(|_| Error::Overflow("FMOD data length"))?;
    let mut request = Vec::new();
    request
        .try_reserve_exact(request_size)
        .map_err(|_| Error::Allocation {
            kind: "Python FMOD request",
            requested: request_size,
        })?;
    request.extend_from_slice(FMOD_PROTOCOL_MAGIC);
    request.extend_from_slice(&channels.to_le_bytes());
    request.extend_from_slice(&frequency.to_le_bytes());
    request.push(u8::from(convert_pcm_float));
    request.extend_from_slice(&name_len.to_le_bytes());
    request.extend_from_slice(&data_len.to_le_bytes());
    request.extend_from_slice(name);
    request.extend_from_slice(data);
    Ok(request)
}

fn write_request(mut stdin: std::process::ChildStdin, request: &[u8]) -> std::io::Result<()> {
    stdin.write_all(request)?;
    stdin.flush()
}

fn read_limited(
    mut stdout: std::process::ChildStdout,
    limit: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut output = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = stdout.read(&mut buffer)?;
        if read == 0 {
            return Ok((output, false));
        }
        let prospective = output
            .len()
            .checked_add(read)
            .ok_or_else(|| std::io::Error::other("Python FMOD output size overflow"))?;
        if prospective > limit {
            return Ok((output, true));
        }
        output
            .try_reserve(read)
            .map_err(|_| std::io::Error::other("unable to allocate Python FMOD output"))?;
        let bytes = buffer
            .get(..read)
            .ok_or_else(|| std::io::Error::other("Python FMOD read size is invalid"))?;
        output.extend_from_slice(bytes);
    }
}

fn read_diagnostic(
    mut stderr: std::process::ChildStderr,
    retained_limit: usize,
) -> std::io::Result<Vec<u8>> {
    let mut retained = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let read = stderr.read(&mut buffer)?;
        if read == 0 {
            return Ok(retained);
        }
        let remaining = retained_limit.saturating_sub(retained.len());
        let keep = read.min(remaining);
        if keep > 0 {
            retained
                .try_reserve(keep)
                .map_err(|_| std::io::Error::other("unable to allocate FMOD diagnostics"))?;
            let bytes = buffer
                .get(..keep)
                .ok_or_else(|| std::io::Error::other("FMOD diagnostic read size is invalid"))?;
            retained.extend_from_slice(bytes);
        }
    }
}

fn decode_response(response: &[u8], limits: Limits) -> Result<Vec<AudioSample>> {
    let mut reader = ProtocolReader::new(response);
    if reader.take(FMOD_PROTOCOL_MAGIC.len(), "Python FMOD response magic")? != FMOD_PROTOCOL_MAGIC
    {
        return Err(Error::parse(
            "Python FMOD response has an invalid signature",
        ));
    }
    let sample_count = reader.u32("Python FMOD sample count")? as usize;
    if sample_count > limits.max_collection_len {
        return Err(Error::limit(
            "Python FMOD sample count",
            sample_count,
            limits.max_collection_len,
        ));
    }
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(sample_count)
        .map_err(|_| Error::Allocation {
            kind: "Python FMOD samples",
            requested: sample_count,
        })?;
    let mut decoded_size = 0usize;
    for _ in 0..sample_count {
        let name_len = usize::try_from(reader.u64("Python FMOD output name length")?)
            .map_err(|_| Error::Overflow("Python FMOD output name length"))?;
        let data_len = usize::try_from(reader.u64("Python FMOD output data length")?)
            .map_err(|_| Error::Overflow("Python FMOD output data length"))?;
        if name_len > limits.max_string_size {
            return Err(Error::limit(
                "Python FMOD output name",
                name_len,
                limits.max_string_size,
            ));
        }
        decoded_size = decoded_size
            .checked_add(data_len)
            .ok_or(Error::Overflow("Python FMOD decoded size"))?;
        if decoded_size > limits.max_decompressed_size {
            return Err(Error::limit(
                "Python FMOD decoded size",
                decoded_size,
                limits.max_decompressed_size,
            ));
        }
        let name = copy_protocol_bytes(
            reader.take(name_len, "Python FMOD output name")?,
            "Python FMOD output name",
        )?;
        let data = copy_protocol_bytes(
            reader.take(data_len, "Python FMOD output data")?,
            "Python FMOD output data",
        )?;
        samples.push(AudioSample {
            name: UnityString::new(name),
            data,
        });
    }
    if reader.remaining() != 0 {
        return Err(Error::parse(format!(
            "Python FMOD response has {} trailing bytes",
            reader.remaining()
        )));
    }
    Ok(samples)
}

fn copy_protocol_bytes(bytes: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(bytes.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: bytes.len(),
        })?;
    output.extend_from_slice(bytes);
    Ok(output)
}

struct ProtocolReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> ProtocolReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn take(&mut self, size: usize, context: &'static str) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(size)
            .ok_or(Error::Overflow(context))?;
        let available = self.data.len().saturating_sub(self.position);
        let bytes = self
            .data
            .get(self.position..end)
            .ok_or(Error::NotEnoughData {
                offset: self.position as u64,
                need: size,
                have: available,
            })?;
        self.position = end;
        Ok(bytes)
    }

    fn u32(&mut self, context: &'static str) -> Result<u32> {
        let bytes: [u8; 4] = self
            .take(4, context)?
            .try_into()
            .map_err(|_| Error::parse(context))?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self, context: &'static str) -> Result<u64> {
        let bytes: [u8; 8] = self
            .take(8, context)?
            .try_into()
            .map_err(|_| Error::parse(context))?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.position)
    }
}

const PYTHON_FMOD_SCRIPT: &str = r#"
import struct
import sys
from threading import Lock

import fmod_toolkit.fmod as fmod

MAGIC = b"URSFMD01"
source = sys.stdin.buffer
sink = sys.stdout.buffer

def read_exact(size):
    data = source.read(size)
    if len(data) != size:
        raise ValueError(f"truncated unityrs FMOD request: needed {size}, got {len(data)}")
    return data

if read_exact(len(MAGIC)) != MAGIC:
    raise ValueError("invalid unityrs FMOD request signature")
channels, frequency, convert_pcm_float, name_len, data_len = struct.unpack("<IIBQQ", read_exact(25))
name = read_exact(name_len).decode("utf-8", errors="surrogateescape")
audio_data = read_exact(data_len)
if source.read(1):
    raise ValueError("trailing data in unityrs FMOD request")

# FMOD's default output backend tries to open an operating-system audio device
# even though raw_to_wav only locks decoded sample memory. Headless builders and
# containers commonly have no such device. Use FMOD's non-realtime null output,
# while otherwise retaining fmod_toolkit's exact decoding path.
decode_system = fmod.pyfmodex.System()
decode_system.output = fmod.pyfmodex.enums.OUTPUTTYPE.NOSOUND_NRT
decode_system.init(channels, fmod.pyfmodex.flags.INIT_FLAGS.NORMAL, None)
decode_lock = Lock()

def get_nosound_system(_channels, _flags):
    return decode_system, decode_lock

fmod.get_pyfmodex_system_instance = get_nosound_system
samples = fmod.raw_to_wav(
    audio_data,
    name,
    channels,
    frequency,
    convert_pcm_float=bool(convert_pcm_float),
)
sink.write(MAGIC)
sink.write(struct.pack("<I", len(samples)))
for filename, sample in samples.items():
    filename = filename.encode("utf-8", errors="surrogateescape")
    sample = bytes(sample)
    sink.write(struct.pack("<QQ", len(filename), len(sample)))
    sink.write(filename)
    sink.write(sample)
sink.flush()
"#;

#[cfg(test)]
mod tests {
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
}
