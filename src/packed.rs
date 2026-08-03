//! Checked codecs for Unity packed vectors.

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::value::Value;
use std::borrow::Cow;

/// Shared on-disk representation for Unity packed vectors.
#[derive(Debug, Clone, PartialEq)]
pub struct PackedBitVector {
    pub num_items: usize,
    pub range: Option<f32>,
    pub start: Option<f32>,
    pub data: Vec<u8>,
    pub bit_size: u8,
}

impl PackedBitVector {
    pub fn new(num_items: usize, data: Vec<u8>, bit_size: u8) -> Result<Self> {
        let value = Self {
            num_items,
            range: None,
            start: None,
            data,
            bit_size,
        };
        value.validate()?;
        Ok(value)
    }

    /// Builds a packed vector from a typetree value (`m_NumItems`, `m_Data`,
    /// `m_BitSize`, and optionally `m_Range`/`m_Start`).
    pub fn from_value(value: &Value) -> Result<Self> {
        Self::from_value_with_limits(value, &Limits::default())
    }

    pub fn from_value_with_limits(value: &Value, limits: &Limits) -> Result<Self> {
        let num_items = value
            .get_u64("m_NumItems")
            .ok_or_else(|| Error::parse("packed vector has no m_NumItems"))
            .and_then(|count| {
                usize::try_from(count).map_err(|_| Error::Overflow("packed vector item count"))
            })?;
        if num_items > limits.max_array_len {
            return Err(Error::limit(
                "packed vector item count",
                num_items,
                limits.max_array_len,
            ));
        }
        let bit_size = value
            .get_u64("m_BitSize")
            .ok_or_else(|| Error::parse("packed vector has no m_BitSize"))
            .and_then(|size| {
                u8::try_from(size).map_err(|_| Error::Overflow("packed vector bit size"))
            })?;
        let data_value = value
            .get("m_Data")
            .ok_or_else(|| Error::parse("packed vector has no byte m_Data"))?;
        let data_len = match data_value {
            Value::Bytes(bytes) => bytes.len(),
            Value::Array(items) => items.len(),
            _ => return Err(Error::parse("packed vector has no byte m_Data")),
        };
        if data_len > limits.max_array_len {
            return Err(Error::limit(
                "packed vector byte data",
                data_len,
                limits.max_array_len,
            ));
        }
        let mut data = Vec::new();
        data.try_reserve_exact(data_len)
            .map_err(|_| Error::Allocation {
                kind: "packed vector byte data",
                requested: data_len,
            })?;
        match data_value {
            Value::Bytes(bytes) => data.extend_from_slice(bytes),
            Value::Array(items) => {
                for item in items {
                    let byte = item
                        .as_u64()
                        .and_then(|number| u8::try_from(number).ok())
                        .ok_or_else(|| {
                            Error::parse("packed vector m_Data contains a non-byte value")
                        })?;
                    data.push(byte);
                }
            }
            _ => return Err(Error::parse("packed vector has no byte m_Data")),
        }
        let packed = Self {
            num_items,
            range: value.get("m_Range").and_then(Value::as_f32),
            start: value.get("m_Start").and_then(Value::as_f32),
            data,
            bit_size,
        };
        packed.validate()?;
        Ok(packed)
    }

    pub fn validate(&self) -> Result<()> {
        validate_parts(self.num_items, self.bit_size, &self.data)
    }

    pub fn unpack_ints(&self) -> Result<Vec<u64>> {
        self.unpack_ints_range(0, self.num_items, &Limits::default())
    }

    pub fn unpack_ints_range(
        &self,
        start: usize,
        count: usize,
        limits: &Limits,
    ) -> Result<Vec<u64>> {
        let values = self.iter_ints_range(start, count, limits)?;
        let mut output = Vec::new();
        output
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation {
                kind: "packed vector result",
                requested: count,
            })?;
        for value in values {
            output.push(value?);
        }
        Ok(output)
    }

    pub(crate) fn iter_ints_range(
        &self,
        start: usize,
        count: usize,
        limits: &Limits,
    ) -> Result<PackedIntIter<'_>> {
        iter_ints_range(
            &self.data,
            self.num_items,
            self.bit_size,
            start,
            count,
            limits,
        )
    }

    pub fn unpack_floats(&self) -> Result<Vec<f32>> {
        self.unpack_floats_range(0, self.num_items, &Limits::default())
    }

    pub fn unpack_floats_range(
        &self,
        start_index: usize,
        count: usize,
        limits: &Limits,
    ) -> Result<Vec<f32>> {
        let values = self.iter_floats_range(start_index, count, limits)?;
        let mut output = Vec::new();
        output
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation {
                kind: "packed float result",
                requested: count,
            })?;
        for value in values {
            output.push(value?);
        }
        Ok(output)
    }

    pub(crate) fn iter_floats_range(
        &self,
        start_index: usize,
        count: usize,
        limits: &Limits,
    ) -> Result<PackedFloatIter<'_>> {
        iter_floats_range(
            &self.data,
            self.num_items,
            self.range,
            self.start,
            self.bit_size,
            start_index,
            count,
            limits,
        )
    }

    pub fn pack_ints(values: &[u64], bit_size: Option<u8>, limits: &Limits) -> Result<Self> {
        if values.len() > limits.max_array_len {
            return Err(Error::limit(
                "packed vector input",
                values.len(),
                limits.max_array_len,
            ));
        }
        let maximum = values.iter().copied().max().unwrap_or(0);
        let inferred = if maximum == 0 {
            0
        } else {
            u8::try_from(64 - maximum.leading_zeros())
                .map_err(|_| Error::Overflow("packed vector bit size"))?
        };
        let bit_size = bit_size.unwrap_or(inferred);
        if bit_size > 64 {
            return Err(Error::parse(format!(
                "packed vector bit size {bit_size} exceeds 64"
            )));
        }
        let maximum_encodable = if bit_size == 64 {
            u64::MAX
        } else if bit_size == 0 {
            0
        } else {
            (1u64 << bit_size) - 1
        };
        if maximum > maximum_encodable {
            return Err(Error::parse(format!(
                "value {maximum} does not fit in {bit_size} bits"
            )));
        }
        let data = pack_values(values.iter().copied(), values.len(), bit_size, limits)?;
        Self::new(values.len(), data, bit_size)
    }

    pub fn pack_floats(values: &[f32], bit_size: u8, limits: &Limits) -> Result<Self> {
        if values.len() > limits.max_array_len {
            return Err(Error::limit(
                "packed float input",
                values.len(),
                limits.max_array_len,
            ));
        }
        if bit_size == 0 || bit_size > 64 {
            return Err(Error::parse(format!(
                "packed float bit size must be 1..=64, got {bit_size}"
            )));
        }
        let (start, end) = if let Some(first) = values.first().copied() {
            if !first.is_finite() {
                return Err(Error::parse(
                    "packed float vector contains a non-finite value",
                ));
            }
            let mut start = first;
            let mut end = first;
            for value in values.iter().copied().skip(1) {
                if !value.is_finite() {
                    return Err(Error::parse(
                        "packed float vector contains a non-finite value",
                    ));
                }
                start = start.min(value);
                end = end.max(value);
            }
            (start, end)
        } else {
            (0.0, 0.0)
        };
        let range = end - start;
        let maximum = if bit_size == 64 {
            u64::MAX
        } else {
            (1u64 << bit_size) - 1
        };
        let data = if range == 0.0 {
            pack_values(
                std::iter::repeat_n(0, values.len()),
                values.len(),
                bit_size,
                limits,
            )?
        } else {
            pack_values(
                values.iter().map(|value| {
                    let unit = f64::from(*value - start) / f64::from(range);
                    (unit * maximum as f64).round().clamp(0.0, maximum as f64) as u64
                }),
                values.len(),
                bit_size,
                limits,
            )?
        };
        Ok(Self {
            num_items: values.len(),
            range: Some(range),
            start: Some(start),
            data,
            bit_size,
        })
    }
}

/// Borrowed packed-vector data used by decoders that do not need to retain the
/// serialized byte buffer. Typetree byte arrays stay borrowed; generic value
/// arrays use the checked owned fallback needed to validate each element.
pub(crate) struct PackedBitVectorView<'a> {
    pub(crate) num_items: usize,
    pub(crate) range: Option<f32>,
    pub(crate) start: Option<f32>,
    data: Cow<'a, [u8]>,
    pub(crate) bit_size: u8,
}

impl<'a> PackedBitVectorView<'a> {
    pub(crate) fn from_value(value: &'a Value) -> Result<Self> {
        let limits = Limits::default();
        let num_items = value
            .get_u64("m_NumItems")
            .ok_or_else(|| Error::parse("packed vector has no m_NumItems"))
            .and_then(|count| {
                usize::try_from(count).map_err(|_| Error::Overflow("packed vector item count"))
            })?;
        if num_items > limits.max_array_len {
            return Err(Error::limit(
                "packed vector item count",
                num_items,
                limits.max_array_len,
            ));
        }
        let bit_size = value
            .get_u64("m_BitSize")
            .ok_or_else(|| Error::parse("packed vector has no m_BitSize"))
            .and_then(|size| {
                u8::try_from(size).map_err(|_| Error::Overflow("packed vector bit size"))
            })?;
        let data_value = value
            .get("m_Data")
            .ok_or_else(|| Error::parse("packed vector has no byte m_Data"))?;
        let data_len = match data_value {
            Value::Bytes(bytes) => bytes.len(),
            Value::Array(items) => items.len(),
            _ => return Err(Error::parse("packed vector has no byte m_Data")),
        };
        if data_len > limits.max_array_len {
            return Err(Error::limit(
                "packed vector byte data",
                data_len,
                limits.max_array_len,
            ));
        }
        let data = match data_value {
            Value::Bytes(bytes) => Cow::Borrowed(bytes.as_slice()),
            Value::Array(items) => {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(data_len)
                    .map_err(|_| Error::Allocation {
                        kind: "packed vector byte data",
                        requested: data_len,
                    })?;
                for item in items {
                    let byte = item
                        .as_u64()
                        .and_then(|number| u8::try_from(number).ok())
                        .ok_or_else(|| {
                            Error::parse("packed vector m_Data contains a non-byte value")
                        })?;
                    bytes.push(byte);
                }
                Cow::Owned(bytes)
            }
            _ => return Err(Error::parse("packed vector has no byte m_Data")),
        };
        validate_parts(num_items, bit_size, &data)?;
        Ok(Self {
            num_items,
            range: value.get("m_Range").and_then(Value::as_f32),
            start: value.get("m_Start").and_then(Value::as_f32),
            data,
            bit_size,
        })
    }

    pub(crate) fn empty() -> Self {
        Self {
            num_items: 0,
            range: None,
            start: None,
            data: Cow::Borrowed(&[]),
            bit_size: 0,
        }
    }

    pub(crate) fn data_len(&self) -> usize {
        self.data.len()
    }

    pub(crate) fn iter_ints_range(
        &self,
        start: usize,
        count: usize,
        limits: &Limits,
    ) -> Result<PackedIntIter<'_>> {
        iter_ints_range(
            &self.data,
            self.num_items,
            self.bit_size,
            start,
            count,
            limits,
        )
    }

    pub(crate) fn iter_floats_range(
        &self,
        start_index: usize,
        count: usize,
        limits: &Limits,
    ) -> Result<PackedFloatIter<'_>> {
        iter_floats_range(
            &self.data,
            self.num_items,
            self.range,
            self.start,
            self.bit_size,
            start_index,
            count,
            limits,
        )
    }
}

fn validate_parts(num_items: usize, bit_size: u8, data: &[u8]) -> Result<()> {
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

fn iter_ints_range<'a>(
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
fn iter_floats_range<'a>(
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

fn bit_mask(bit_size: u8) -> u64 {
    if bit_size == 64 {
        u64::MAX
    } else {
        (1u64 << bit_size) - 1
    }
}

fn pack_values(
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

fn try_filled_vec<T: Clone>(len: usize, value: T, kind: &'static str) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(len)
        .map_err(|_| Error::Allocation {
            kind,
            requested: len,
        })?;
    values.resize(len, value);
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Field;

    #[test]
    fn integer_packing_crosses_byte_boundaries() {
        let values = [0, 1, 7, 3, 5, 6, 2, 4, 7];
        let packed = PackedBitVector::pack_ints(&values, Some(3), &Limits::default())
            .expect("packing succeeds");
        assert_eq!(packed.unpack_ints().expect("unpacking succeeds"), values);
    }

    #[test]
    fn range_unpack_is_checked() {
        let packed = PackedBitVector::pack_ints(&[1, 2, 3], None, &Limits::default())
            .expect("packing succeeds");
        assert!(packed.unpack_ints_range(2, 2, &Limits::default()).is_err());
    }

    #[test]
    fn range_unpack_starts_mid_byte_without_restarting_the_bitstream() {
        let source: Vec<u64> = (0..20).collect();
        let packed = PackedBitVector::pack_ints(&source, Some(5), &Limits::default())
            .expect("packing succeeds");
        let expected: Vec<u64> = source.iter().copied().skip(3).take(11).collect();
        assert_eq!(
            packed
                .unpack_ints_range(3, 11, &Limits::default())
                .expect("range unpack succeeds"),
            expected
        );
    }

    #[test]
    fn every_integer_width_and_unaligned_range_matches_the_source() {
        let limits = Limits::default();
        for width in 0..=64 {
            let mask = bit_mask(width);
            let source: Vec<u64> = (0..131_u64)
                .map(|index| index.wrapping_mul(0x9e37_79b9_7f4a_7c15) & mask)
                .collect();
            let packed = PackedBitVector::pack_ints(&source, Some(width), &limits).unwrap();
            assert_eq!(packed.unpack_ints().unwrap(), source, "width {width}");

            for start in 0..source.len() {
                let remaining = source.len() - start;
                let count = (start.wrapping_mul(17) % remaining) + 1;
                assert_eq!(
                    packed.unpack_ints_range(start, count, &limits).unwrap(),
                    source[start..start + count],
                    "width {width}, range {start}..{}",
                    start + count,
                );
            }
        }

        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<PackedIntIter<'_>>(), 48);
        #[cfg(target_pointer_width = "32")]
        assert!(std::mem::size_of::<PackedIntIter<'_>>() <= 32);
    }

    #[test]
    fn floats_round_trip_with_quantization() {
        let source = [-2.0, -1.0, 0.0, 0.5, 2.0];
        let packed = PackedBitVector::pack_floats(&source, 16, &Limits::default())
            .expect("packing succeeds");
        let decoded = packed.unpack_floats().expect("unpacking succeeds");
        for (actual, expected) in decoded.iter().zip(source) {
            assert!((actual - expected).abs() < 0.001);
        }
    }

    #[test]
    fn zero_bit_float_vector_is_constant() {
        let packed = PackedBitVector {
            num_items: 4,
            range: Some(0.0),
            start: Some(7.25),
            data: Vec::new(),
            bit_size: 0,
        };
        assert_eq!(
            packed.unpack_floats().expect("unpacking succeeds"),
            vec![7.25; 4]
        );
    }

    #[test]
    fn zero_bit_results_obey_array_limits_before_allocating() {
        let packed = PackedBitVector {
            num_items: 4,
            range: None,
            start: None,
            data: Vec::new(),
            bit_size: 0,
        };
        let mut limits = Limits::conservative();
        limits.max_array_len = 3;
        let error = packed
            .unpack_ints_range(0, 4, &limits)
            .expect_err("result limit is enforced");
        assert!(matches!(error, Error::LimitExceeded { .. }));
    }

    #[test]
    fn typetree_byte_data_obeys_limits_before_copying() {
        let value = Value::Struct(vec![
            Field::new("m_NumItems", Value::UInt(1)),
            Field::new("m_BitSize", Value::UInt(8)),
            Field::new("m_Data", Value::Bytes(vec![1, 2, 3, 4])),
        ]);
        let mut limits = Limits::conservative();
        limits.max_array_len = 3;
        let error = PackedBitVector::from_value_with_limits(&value, &limits)
            .expect_err("byte data limit is enforced");
        assert!(matches!(error, Error::LimitExceeded { .. }));
    }

    #[test]
    fn borrowed_view_matches_owned_decoding_and_keeps_byte_storage() {
        let encoded =
            PackedBitVector::pack_floats(&[-2.0, -0.5, 1.25, 3.0], 13, &Limits::default()).unwrap();
        let value = Value::Struct(vec![
            Field::new("m_NumItems", Value::UInt(encoded.num_items as u64)),
            Field::new("m_BitSize", Value::UInt(u64::from(encoded.bit_size))),
            Field::new("m_Data", Value::Bytes(encoded.data.clone())),
            Field::new("m_Range", Value::Float32(encoded.range.unwrap())),
            Field::new("m_Start", Value::Float32(encoded.start.unwrap())),
        ]);
        let source = value.get("m_Data").unwrap().as_bytes().unwrap();
        let view = PackedBitVectorView::from_value(&value).unwrap();

        assert!(matches!(view.data, Cow::Borrowed(_)));
        assert_eq!(view.data.as_ptr(), source.as_ptr());
        let actual = view
            .iter_floats_range(0, view.num_items, &Limits::default())
            .unwrap()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(actual, encoded.unpack_floats().unwrap());

        let array_value = Value::Struct(vec![
            Field::new("m_NumItems", Value::UInt(3)),
            Field::new("m_BitSize", Value::UInt(8)),
            Field::new(
                "m_Data",
                Value::Array(vec![Value::UInt(4), Value::UInt(5), Value::UInt(6)]),
            ),
        ]);
        let array_view = PackedBitVectorView::from_value(&array_value).unwrap();
        assert!(matches!(array_view.data, Cow::Owned(_)));
        assert_eq!(
            array_view
                .iter_ints_range(0, 3, &Limits::default())
                .unwrap()
                .collect::<Result<Vec<_>>>()
                .unwrap(),
            vec![4, 5, 6]
        );
    }
}
