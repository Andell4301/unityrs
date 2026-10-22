//! Endian-aware in-memory writer for Unity container formats.

use crate::error::{Error, Result};
use crate::reader::ByteOrder;

#[derive(Debug, Clone)]
pub struct Writer {
    data: Vec<u8>,
    position: usize,
    pub order: ByteOrder,
}

impl Writer {
    pub fn new(order: ByteOrder) -> Self {
        Self {
            data: Vec::new(),
            position: 0,
            order,
        }
    }

    /// Creates an empty writer with at least `capacity` bytes reserved.
    pub fn with_capacity(capacity: usize, order: ByteOrder) -> Result<Self> {
        let mut data = Vec::new();
        data.try_reserve_exact(capacity)
            .map_err(|_| Error::Allocation {
                kind: "writer output",
                requested: capacity,
            })?;
        Ok(Self {
            data,
            position: 0,
            order,
        })
    }

    pub fn with_bytes(data: Vec<u8>, order: ByteOrder) -> Self {
        let position = data.len();
        Self {
            data,
            position,
            order,
        }
    }

    pub fn position(&self) -> usize {
        self.position
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn seek(&mut self, position: usize) -> Result<()> {
        if position > self.data.len() {
            return Err(Error::NotEnoughData {
                offset: self.data.len() as u64,
                need: position - self.data.len(),
                have: 0,
            });
        }
        self.position = position;
        Ok(())
    }

    pub fn into_inner(self) -> Vec<u8> {
        self.data
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let end = self
            .position
            .checked_add(bytes.len())
            .ok_or(Error::Overflow("writer position"))?;
        if end > self.data.len() {
            let additional = end - self.data.len();
            self.data
                .try_reserve(additional)
                .map_err(|_| Error::Allocation {
                    kind: "writer output",
                    requested: end,
                })?;
        }
        if self.position == self.data.len() {
            self.data.extend_from_slice(bytes);
        } else {
            if end > self.data.len() {
                self.data.resize(end, 0);
            }
            let destination = self
                .data
                .get_mut(self.position..end)
                .ok_or(Error::Overflow("writer slice"))?;
            destination.copy_from_slice(bytes);
        }
        self.position = end;
        Ok(())
    }

    pub fn write_zeros(&mut self, count: usize) -> Result<()> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(Error::Overflow("writer position"))?;
        if end > self.data.len() {
            let additional = end - self.data.len();
            self.data
                .try_reserve(additional)
                .map_err(|_| Error::Allocation {
                    kind: "writer output",
                    requested: end,
                })?;
            self.data.resize(end, 0);
        }
        self.data
            .get_mut(self.position..end)
            .ok_or(Error::Overflow("writer zero padding"))?
            .fill(0);
        self.position = end;
        Ok(())
    }

    pub fn write_u8(&mut self, value: u8) -> Result<()> {
        self.write_bytes(&[value])
    }

    pub fn write_i8(&mut self, value: i8) -> Result<()> {
        self.write_u8(value as u8)
    }

    pub fn write_bool(&mut self, value: bool) -> Result<()> {
        self.write_u8(u8::from(value))
    }

    pub fn write_u16(&mut self, value: u16) -> Result<()> {
        let bytes = match self.order {
            ByteOrder::Big => value.to_be_bytes(),
            ByteOrder::Little => value.to_le_bytes(),
        };
        self.write_bytes(&bytes)
    }

    pub fn write_i16(&mut self, value: i16) -> Result<()> {
        self.write_u16(value as u16)
    }

    pub fn write_u32(&mut self, value: u32) -> Result<()> {
        let bytes = match self.order {
            ByteOrder::Big => value.to_be_bytes(),
            ByteOrder::Little => value.to_le_bytes(),
        };
        self.write_bytes(&bytes)
    }

    pub fn write_i32(&mut self, value: i32) -> Result<()> {
        self.write_u32(value as u32)
    }

    pub fn write_u64(&mut self, value: u64) -> Result<()> {
        let bytes = match self.order {
            ByteOrder::Big => value.to_be_bytes(),
            ByteOrder::Little => value.to_le_bytes(),
        };
        self.write_bytes(&bytes)
    }

    pub fn write_i64(&mut self, value: i64) -> Result<()> {
        self.write_u64(value as u64)
    }

    pub fn write_f16(&mut self, value: f32) -> Result<()> {
        self.write_u16(half::f16::from_f32(value).to_bits())
    }

    pub fn write_f32(&mut self, value: f32) -> Result<()> {
        self.write_u32(value.to_bits())
    }

    pub fn write_f64(&mut self, value: f64) -> Result<()> {
        self.write_u64(value.to_bits())
    }

    pub fn write_cstring(&mut self, value: &str) -> Result<()> {
        self.write_cstring_bytes(value.as_bytes())
    }

    pub fn write_cstring_bytes(&mut self, value: &[u8]) -> Result<()> {
        if value.contains(&0) {
            return Err(Error::parse(
                "a null-terminated string contains an interior null byte",
            ));
        }
        self.write_bytes(value)?;
        self.write_u8(0)
    }

    pub fn write_aligned_string(&mut self, value: &str) -> Result<()> {
        let len = i32::try_from(value.len()).map_err(|_| Error::Overflow("string length"))?;
        self.write_i32(len)?;
        self.write_bytes(value.as_bytes())?;
        self.align(4)
    }

    pub fn write_byte_array(&mut self, value: &[u8]) -> Result<()> {
        let len = i32::try_from(value.len()).map_err(|_| Error::Overflow("byte array length"))?;
        self.write_i32(len)?;
        self.write_bytes(value)
    }

    pub fn align(&mut self, alignment: usize) -> Result<()> {
        if alignment == 0 || !alignment.is_power_of_two() {
            return Err(Error::parse(format!("invalid alignment {alignment}")));
        }
        let aligned = self
            .position
            .checked_add(alignment - 1)
            .ok_or(Error::Overflow("writer alignment"))?
            & !(alignment - 1);
        let padding = aligned.saturating_sub(self.position);
        if padding != 0 {
            self.write_zeros(padding)?;
        }
        Ok(())
    }

    pub fn patch_u32(&mut self, offset: usize, value: u32) -> Result<()> {
        let current = self.position;
        self.seek(offset)?;
        self.write_u32(value)?;
        self.seek(current)
    }

    pub fn patch_u64(&mut self, offset: usize, value: u64) -> Result<()> {
        let current = self.position;
        self.seek(offset)?;
        self.write_u64(value)?;
        self.seek(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patching_keeps_position_and_endianness() {
        let mut writer = Writer::new(ByteOrder::Big);
        writer.write_u32(0).unwrap();
        writer.write_u16(0x1234).unwrap();
        writer.patch_u32(0, 6).unwrap();
        assert_eq!(writer.as_slice(), &[0, 0, 0, 6, 0x12, 0x34]);
        assert_eq!(writer.position(), 6);
    }

    #[test]
    fn zero_fill_handles_extension_and_overwrite_in_one_operation() {
        let mut writer = Writer::with_capacity(12, ByteOrder::Little).unwrap();
        writer.write_bytes(&[1, 2, 3, 4]).unwrap();
        writer.seek(1).unwrap();
        writer.write_zeros(6).unwrap();
        assert_eq!(writer.as_slice(), &[1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(writer.position(), 7);
    }
}
