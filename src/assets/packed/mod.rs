//! Checked codecs for Unity packed vectors.

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::value::Value;
use std::borrow::Cow;

mod bitstream;

#[cfg(test)]
use bitstream::bit_mask;
pub(crate) use bitstream::{PackedFloatIter, PackedIntIter};
use bitstream::{iter_floats_range, iter_ints_range, pack_values, validate_parts};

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
mod tests;
