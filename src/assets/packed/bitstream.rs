//! Checked packed-bit iteration and encoding.

use super::*;

pub(super) fn validate_parts(num_items: usize, bit_size: u8, data: &[u8]) -> Result<()> {
    if bit_size > 64 {
        return Err(Error::parse(format!(
            "packed vector bit size {bit_size} exceeds 64"
        )));
    }
    let required_bits = num_items
        .checked_mul(usize::from(bit_size))
        .ok_or(Error::Overflow("packed vector bit count"))?;
    let required_bytes = required_bits
        .checked_add(7)
        .ok_or(Error::Overflow("packed vector byte count"))?
        / 8;
    if required_bytes > data.len() {
        return Err(Error::NotEnoughData {
            offset: 0,
            need: required_bytes,
            have: data.len(),
        });
    }
    Ok(())
}

pub(super) fn iter_ints_range<'a>(
    data: &'a [u8],
    num_items: usize,
    bit_size: u8,
    start: usize,
    count: usize,
    limits: &Limits,
) -> Result<PackedIntIter<'a>> {
    validate_parts(num_items, bit_size, data)?;
    if count > limits.max_array_len {
        return Err(Error::limit(
            "packed vector result",
            count,
            limits.max_array_len,
        ));
    }
    let end = start
        .checked_add(count)
        .ok_or(Error::Overflow("packed vector range"))?;
    if end > num_items {
        return Err(Error::parse(format!(
            "packed vector range {start}..{end} exceeds {num_items} items"
        )));
    }
    int_iter(
        data,
        bit_size,
        start,
        end - start,
        "packed vector item offset",
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn iter_floats_range<'a>(
    data: &'a [u8],
    num_items: usize,
    range: Option<f32>,
    start: Option<f32>,
    bit_size: u8,
    start_index: usize,
    count: usize,
    limits: &Limits,
) -> Result<PackedFloatIter<'a>> {
    validate_parts(num_items, bit_size, data)?;
    let range = range.ok_or_else(|| Error::parse("packed float vector has no m_Range"))?;
    let start = start.ok_or_else(|| Error::parse("packed float vector has no m_Start"))?;
    if count > limits.max_array_len {
        return Err(Error::limit(
            "packed float result",
            count,
            limits.max_array_len,
        ));
    }
    let end_index = start_index
        .checked_add(count)
        .ok_or(Error::Overflow("packed float vector range"))?;
    if end_index > num_items {
        return Err(Error::parse("packed float vector range exceeds item count"));
    }
    let (scale, constant) = if bit_size == 0 {
        (0.0, Some(start))
    } else {
        let denominator = if bit_size == 64 {
            u64::MAX as f64
        } else {
            ((1u64 << bit_size) - 1) as f64
        };
        (f64::from(range) / denominator, None)
    };
    Ok(PackedFloatIter {
        values: int_iter(
            data,
            bit_size,
            start_index,
            end_index - start_index,
            "packed float vector item offset",
        )?,
        start,
        scale,
        constant,
    })
}

fn int_iter<'a>(
    data: &'a [u8],
    bit_size: u8,
    start: usize,
    count: usize,
    overflow_kind: &'static str,
) -> Result<PackedIntIter<'a>> {
    let width = usize::from(bit_size);
    let bit_offset = start
        .checked_mul(width)
        .ok_or(Error::Overflow(overflow_kind))?;
    Ok(PackedIntIter {
        data,
        remaining: count,
        byte_index: bit_offset / 8,
        source_shift: u8::try_from(bit_offset % 8)
            .map_err(|_| Error::Overflow("packed vector bit offset"))?,
        reservoir: 0,
        reservoir_bits: 0,
        width: bit_size,
    })
}

fn unpack_next(
    data: &[u8],
    byte_index: &mut usize,
    source_shift: &mut u8,
    reservoir: &mut u64,
    reservoir_bits: &mut u8,
    width: u8,
) -> Result<u64> {
    // Keeping whole-byte leftovers avoids re-reading boundary bytes for the
    // widths used by Unity's compressed mesh vectors. Widths above 56 bits
    // use the checked direct path so the iterator needs only a u64 reservoir.
    if width > 56 {
        return unpack_next_wide(data, byte_index, source_shift, width);
    }
    while *reservoir_bits < width {
        let byte = *data.get(*byte_index).ok_or(Error::NotEnoughData {
            offset: u64::try_from(*byte_index).unwrap_or(u64::MAX),
            need: 1,
            have: data.len().saturating_sub(*byte_index),
        })?;
        let (chunk, available) = if *source_shift == 0 {
            (byte, 8)
        } else {
            (byte >> *source_shift, 8 - *source_shift)
        };
        *reservoir |= u64::from(chunk) << *reservoir_bits;
        *reservoir_bits += available;
        *source_shift = 0;
        *byte_index = byte_index
            .checked_add(1)
            .ok_or(Error::Overflow("packed vector byte index"))?;
    }
    let value = *reservoir & bit_mask(width);
    *reservoir >>= width;
    *reservoir_bits -= width;
    Ok(value)
}

fn unpack_next_wide(
    data: &[u8],
    byte_index: &mut usize,
    source_shift: &mut u8,
    width: u8,
) -> Result<u64> {
    let mut written = 0u8;
    let mut value = 0u64;
    while written < width {
        let byte = *data.get(*byte_index).ok_or(Error::NotEnoughData {
            offset: u64::try_from(*byte_index).unwrap_or(u64::MAX),
            need: 1,
            have: data.len().saturating_sub(*byte_index),
        })?;
        let available = (8 - *source_shift).min(width - written);
        let chunk_mask = if available == 8 {
            u8::MAX
        } else {
            (1u8 << available) - 1
        };
        value |= u64::from((byte >> *source_shift) & chunk_mask) << written;
        written += available;
        *source_shift += available;
        if *source_shift == 8 {
            *source_shift = 0;
            *byte_index = byte_index
                .checked_add(1)
                .ok_or(Error::Overflow("packed vector byte index"))?;
        }
    }
    Ok(value)
}

pub(crate) struct PackedIntIter<'a> {
    data: &'a [u8],
    remaining: usize,
    byte_index: usize,
    source_shift: u8,
    reservoir: u64,
    reservoir_bits: u8,
    width: u8,
}

impl Iterator for PackedIntIter<'_> {
    type Item = Result<u64>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        if self.width == 0 {
            return Some(Ok(0));
        }
        Some(unpack_next(
            self.data,
            &mut self.byte_index,
            &mut self.source_shift,
            &mut self.reservoir,
            &mut self.reservoir_bits,
            self.width,
        ))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for PackedIntIter<'_> {}

pub(crate) struct PackedFloatIter<'a> {
    values: PackedIntIter<'a>,
    start: f32,
    scale: f64,
    constant: Option<f32>,
}

impl Iterator for PackedFloatIter<'_> {
    type Item = Result<f32>;

    fn next(&mut self) -> Option<Self::Item> {
        self.values.next().map(|value| {
            let value = value?;
            Ok(self
                .constant
                .unwrap_or_else(|| (value as f64 * self.scale + f64::from(self.start)) as f32))
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.values.size_hint()
    }
}

impl ExactSizeIterator for PackedFloatIter<'_> {}

pub(super) fn bit_mask(bit_size: u8) -> u64 {
    if bit_size == 64 {
        u64::MAX
    } else {
        (1u64 << bit_size) - 1
    }
}

pub(super) fn pack_values(
    values: impl IntoIterator<Item = u64>,
    len: usize,
    bit_size: u8,
    limits: &Limits,
) -> Result<Vec<u8>> {
    let width = usize::from(bit_size);
    let bit_count = len
        .checked_mul(width)
        .ok_or(Error::Overflow("packed vector output bits"))?;
    let byte_count = bit_count
        .checked_add(7)
        .ok_or(Error::Overflow("packed vector output bytes"))?
        / 8;
    if byte_count > limits.max_decompressed_size {
        return Err(Error::limit(
            "packed vector output",
            byte_count,
            limits.max_decompressed_size,
        ));
    }
    let mut data = try_filled_vec(byte_count, 0u8, "packed vector output")?;
    let mut byte_index = 0usize;
    let mut destination_shift = 0usize;
    let mut item_count = 0usize;
    for value in values {
        if item_count >= len {
            return Err(Error::parse("packed vector iterator exceeded item count"));
        }
        let mut consumed = 0usize;
        while consumed < width {
            let available = (8 - destination_shift).min(width - consumed);
            let chunk_mask = if available == 8 {
                u8::MAX
            } else {
                (1u8 << available) - 1
            };
            let chunk = ((value >> consumed) as u8) & chunk_mask;
            let destination = data
                .get_mut(byte_index)
                .ok_or(Error::Overflow("packed vector destination byte index"))?;
            *destination |= chunk << destination_shift;
            consumed += available;
            destination_shift += available;
            if destination_shift == 8 {
                destination_shift = 0;
                byte_index = byte_index
                    .checked_add(1)
                    .ok_or(Error::Overflow("packed vector byte index"))?;
            }
        }
        item_count = item_count
            .checked_add(1)
            .ok_or(Error::Overflow("packed vector item count"))?;
    }
    if item_count != len {
        return Err(Error::parse(format!(
            "packed vector iterator produced {item_count} items; expected {len}"
        )));
    }
    Ok(data)
}
