//! Run the generator with bounded, concurrently drained output pipes.

use crate::error::{Error, Result};
use crate::limits::Limits;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

pub(super) struct GeneratorOutput {
    pub(super) status: std::process::ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

enum PipeCapture {
    Stdout(Result<Vec<u8>>),
    Stderr(Result<Vec<u8>>),
}

pub(super) fn run_generator_command_bounded(
    command: &mut Command,
    limits: &Limits,
    python: &Path,
) -> Result<GeneratorOutput> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        Error::stream(format!(
            "failed to start TypeTreeGeneratorAPI via {python:?}: {error}"
        ))
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::stream("TypeTree generator stdout pipe was not created"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::stream("TypeTree generator stderr pipe was not created"))?;
    let (sender, receiver) = mpsc::channel();

    let stdout_sender = sender.clone();
    let stdout_limit = limits.max_input_size;
    thread::spawn(move || {
        let result = read_pipe_bounded(stdout, stdout_limit, "TypeTree generator output");
        let _ = stdout_sender.send(PipeCapture::Stdout(result));
    });
    let stderr_limit = limits.max_string_size.min(64 * 1024);
    thread::spawn(move || {
        let result = read_pipe_bounded(stderr, stderr_limit, "TypeTree generator stderr");
        let _ = sender.send(PipeCapture::Stderr(result));
    });

    let mut captured_stdout = None;
    let mut captured_stderr = None;
    let mut first_error = None;
    for _ in 0..2 {
        let capture = match receiver.recv() {
            Ok(capture) => capture,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::stream(
                    "TypeTree generator output reader stopped unexpectedly",
                ));
            }
        };
        match capture {
            PipeCapture::Stdout(Ok(bytes)) => captured_stdout = Some(bytes),
            PipeCapture::Stderr(Ok(bytes)) => captured_stderr = Some(bytes),
            PipeCapture::Stdout(Err(error)) | PipeCapture::Stderr(Err(error)) => {
                if first_error.is_none() {
                    first_error = Some(error);
                    let _ = child.kill();
                }
            }
        }
    }
    let status = child.wait().map_err(|error| {
        Error::stream(format!("failed to wait for TypeTreeGeneratorAPI: {error}"))
    })?;
    if let Some(error) = first_error {
        return Err(error);
    }
    Ok(GeneratorOutput {
        status,
        stdout: captured_stdout.unwrap_or_default(),
        stderr: captured_stderr.unwrap_or_default(),
    })
}

fn read_pipe_bounded(mut pipe: impl Read, maximum: usize, kind: &'static str) -> Result<Vec<u8>> {
    let detection_limit = maximum.saturating_add(1);
    let mut output = Vec::new();
    output
        .try_reserve_exact(detection_limit.min(8192))
        .map_err(|_| Error::Allocation {
            kind,
            requested: detection_limit.min(8192),
        })?;
    let mut buffer = [0u8; 8192];
    loop {
        let remaining = detection_limit.saturating_sub(output.len());
        if remaining == 0 {
            return Err(Error::limit(kind, output.len(), maximum));
        }
        let read_length = remaining.min(buffer.len());
        let read = pipe
            .read(&mut buffer[..read_length])
            .map_err(|error| Error::stream(format!("failed to read {kind}: {error}")))?;
        if read == 0 {
            return Ok(output);
        }
        output.try_reserve(read).map_err(|_| Error::Allocation {
            kind,
            requested: output.len().saturating_add(read),
        })?;
        output.extend_from_slice(&buffer[..read]);
        if output.len() > maximum {
            return Err(Error::limit(kind, output.len(), maximum));
        }
    }
}
