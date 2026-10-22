//! Bounded output buffers for compressed streams.

use super::{Error, Read, Result, Write};

pub(super) fn read_limited(
    mut reader: impl Read,
    max_output_size: usize,
    kind: &'static str,
) -> Result<Vec<u8>> {
    let mut output = LimitedWriter::new(max_output_size);
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        let bytes = buffer
            .get(..read)
            .ok_or(Error::Overflow("decompression read size"))?;
        output.append(bytes, kind)?;
    }
    Ok(output.into_inner())
}

pub(super) struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
}

impl LimitedWriter {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }

    fn reserve_for_end(
        &mut self,
        end: usize,
    ) -> std::result::Result<(), std::collections::TryReserveError> {
        if end <= self.bytes.capacity() {
            return Ok(());
        }
        let minimum_growth = 8 * 1024;
        let target = end
            .max(self.bytes.capacity().saturating_mul(2))
            .max(minimum_growth.min(self.limit))
            .min(self.limit);
        self.bytes
            .try_reserve_exact(target.saturating_sub(self.bytes.len()))
    }

    fn append(&mut self, buffer: &[u8], kind: &'static str) -> Result<()> {
        let end = self
            .bytes
            .len()
            .checked_add(buffer.len())
            .ok_or(Error::Overflow("compressed stream output size"))?;
        if end > self.limit {
            return Err(Error::limit(kind, end, self.limit));
        }
        self.reserve_for_end(end).map_err(|_| Error::Allocation {
            kind,
            requested: end,
        })?;
        self.bytes.extend_from_slice(buffer);
        Ok(())
    }

    pub(super) fn into_inner(self) -> Vec<u8> {
        self.bytes
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let end = self
            .bytes
            .len()
            .checked_add(buffer.len())
            .ok_or_else(|| std::io::Error::other("decompressed output size overflow"))?;
        if end > self.limit {
            return Err(std::io::Error::other("decompressed output exceeds limit"));
        }
        self.reserve_for_end(end)
            .map_err(|_| std::io::Error::other("unable to reserve output memory"))?;
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) struct AppendingWriter<'a> {
    pub(super) bytes: &'a mut Vec<u8>,
    limit: usize,
}

impl<'a> AppendingWriter<'a> {
    pub(super) fn new(bytes: &'a mut Vec<u8>, limit: usize) -> Self {
        Self { bytes, limit }
    }
}

impl Write for AppendingWriter<'_> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let end = self
            .bytes
            .len()
            .checked_add(buffer.len())
            .ok_or_else(|| std::io::Error::other("decompressed output size overflow"))?;
        if end > self.limit {
            return Err(std::io::Error::other("decompressed output exceeds limit"));
        }
        self.bytes
            .try_reserve_exact(buffer.len())
            .map_err(|_| std::io::Error::other("unable to reserve output memory"))?;
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn try_zeroed_bytes(len: usize, kind: &'static str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| Error::Allocation {
            kind,
            requested: len,
        })?;
    bytes.resize(len, 0);
    Ok(bytes)
}

pub(super) fn try_copy_bytes(data: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(data.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: data.len(),
        })?;
    bytes.extend_from_slice(data);
    Ok(bytes)
}

pub(super) fn extend_bytes(output: &mut Vec<u8>, data: &[u8], kind: &'static str) -> Result<()> {
    let requested = output
        .len()
        .checked_add(data.len())
        .ok_or(Error::Overflow("byte buffer size"))?;
    output
        .try_reserve_exact(data.len())
        .map_err(|_| Error::Allocation { kind, requested })?;
    output.extend_from_slice(data);
    Ok(())
}
