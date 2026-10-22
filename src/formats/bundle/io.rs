//! Checked reads and alignment for seekable bundle sources.

use super::{Error, Read, Result, Seek, SeekFrom};

pub(super) fn read_seek_cstring<R: Read>(reader: &mut R, max_len: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        if byte[0] == 0 {
            return Ok(output);
        }
        if output.len() >= max_len {
            return Err(Error::limit(
                "bundle probe null-terminated string",
                output.len().saturating_add(1),
                max_len,
            ));
        }
        output.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "bundle probe null-terminated string",
            requested: output.len().saturating_add(1),
        })?;
        output.push(byte[0]);
    }
}

pub(super) fn read_seek_u32<R: Read>(reader: &mut R) -> Result<u32> {
    let mut bytes = [0u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_be_bytes(bytes))
}

pub(super) fn read_seek_i64<R: Read>(reader: &mut R) -> Result<i64> {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(i64::from_be_bytes(bytes))
}

pub(super) fn read_seek_bytes<R: Read>(
    reader: &mut R,
    size: usize,
    kind: &'static str,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(size)
        .map_err(|_| Error::Allocation {
            kind,
            requested: size,
        })?;
    output.resize(size, 0);
    reader.read_exact(&mut output)?;
    Ok(output)
}

pub(super) fn seek_align<R: Seek>(
    reader: &mut R,
    alignment: usize,
    file_end: usize,
    field: &'static str,
) -> Result<()> {
    let position = usize::try_from(reader.stream_position()?)
        .map_err(|_| Error::Overflow("bundle probe stream position"))?;
    let aligned = align_offset(position, alignment, field)?;
    if aligned > file_end {
        return Err(Error::parse(format!(
            "{field} {aligned} exceeds bundle size {file_end}"
        )));
    }
    reader.seek(SeekFrom::Start(
        u64::try_from(aligned).map_err(|_| Error::Overflow("bundle probe aligned offset"))?,
    ))?;
    Ok(())
}

pub(super) fn align_offset(value: usize, alignment: usize, field: &'static str) -> Result<usize> {
    let mask = alignment
        .checked_sub(1)
        .ok_or_else(|| Error::parse(format!("{field} has zero alignment")))?;
    value
        .checked_add(mask)
        .map(|value| value & !mask)
        .ok_or(Error::Overflow(field))
}
