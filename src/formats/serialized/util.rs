//! Checked metadata counts, integer conversions, and output allocation.

use super::{ByteOrder, Error, Limits, Reader, Result, Writer};

pub(super) fn read_count(
    reader: &mut Reader<'_>,
    kind: &'static str,
    limit: usize,
    minimum_entry_size: usize,
) -> Result<usize> {
    let value = reader.read_i32()?;
    let count =
        usize::try_from(value).map_err(|_| Error::parse(format!("negative {kind}: {value}")))?;
    if count > limit {
        return Err(Error::limit(kind, count, limit));
    }
    let minimum_size = count
        .checked_mul(minimum_entry_size)
        .ok_or(Error::Overflow(kind))?;
    if minimum_size > reader.remaining() {
        return Err(Error::parse(format!(
            "{kind} {count} requires at least {minimum_size} bytes; metadata has {}",
            reader.remaining()
        )));
    }
    Ok(count)
}

pub(super) fn reserve_vec<T>(count: usize, kind: &'static str) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation {
            kind,
            requested: count,
        })?;
    Ok(values)
}
pub(super) fn writer_with_capacity(
    order: ByteOrder,
    capacity: usize,
    kind: &'static str,
) -> Result<Writer> {
    let mut data = Vec::new();
    data.try_reserve_exact(capacity)
        .map_err(|_| Error::Allocation {
            kind,
            requested: capacity,
        })?;
    Ok(Writer::with_bytes(data, order))
}

pub(super) fn write_len_i32(writer: &mut Writer, len: usize, kind: &'static str) -> Result<()> {
    writer.write_i32(i32::try_from(len).map_err(|_| Error::Overflow(kind))?)
}

pub(super) fn nonnegative_i64(value: i64, kind: &'static str) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::parse(format!("negative {kind}: {value}")))
}

pub(super) fn usize_to_u32(value: usize, kind: &'static str) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::Overflow(kind))
}

pub(super) fn usize_to_i64(value: usize, kind: &'static str) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::Overflow(kind))
}

pub(super) fn align_up(value: usize, alignment: usize, kind: &'static str) -> Result<usize> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return Err(Error::parse(format!("invalid alignment {alignment}")));
    }
    Ok(value
        .checked_add(alignment - 1)
        .ok_or(Error::Overflow(kind))?
        & !(alignment - 1))
}

pub(super) fn pad_writer_to(writer: &mut Writer, position: usize) -> Result<()> {
    if writer.position() > position {
        return Err(Error::parse(format!(
            "writer position {} exceeds requested position {position}",
            writer.position()
        )));
    }
    let padding = position - writer.position();
    if padding != 0 {
        writer.write_zeros(padding)?;
    }
    Ok(())
}

pub(super) fn check_output_limit(file_size: usize, limits: Limits) -> Result<()> {
    if file_size > limits.max_decompressed_size {
        Err(Error::limit(
            "SerializedFile output size",
            file_size,
            limits.max_decompressed_size,
        ))
    } else {
        Ok(())
    }
}
