//! Endian-aware reader for Unity file formats.

use super::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ByteOrder {
    Big,
    #[default]
    Little,
}

pub struct Reader<'a> {
    data: &'a [u8],
    position: u64,
    pub order: ByteOrder,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8], order: ByteOrder) -> Self {
        Self {
            data,
            position: 0,
            order,
        }
    }
    pub fn pos(&self) -> u64 {
        self.position
    }
    pub fn set_pos(&mut self, pos: u64) {
        self.position = pos;
    }
    pub fn len(&self) -> usize {
        self.data.len()
    }
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
    pub fn remaining(&self) -> usize {
        let data_len = self.data.len() as u64;
        if self.position > data_len {
            0
        } else {
            (data_len - self.position) as usize
        }
    }
    pub fn data(&self) -> &[u8] {
        self.data
    }

    pub fn align4(&mut self) -> Result<()> {
        self.align(4)
    }

    pub fn align16(&mut self) -> Result<()> {
        self.align(16)
    }

    fn check(&self, n: usize) -> Result<()> {
        let remaining = self.remaining();
        if remaining < n {
            Err(Error::NotEnoughData {
                offset: self.pos(),
                need: n,
                have: remaining,
            })
        } else {
            Ok(())
        }
    }

    pub fn read_u8(&mut self) -> Result<u8> {
        let [value] = self.read_bytes_fixed::<1>()?;
        Ok(value)
    }
    pub fn read_i8(&mut self) -> Result<i8> {
        Ok(self.read_u8()? as i8)
    }
    pub fn read_bool(&mut self) -> Result<bool> {
        Ok(self.read_u8()? != 0)
    }

    pub fn read_u16(&mut self) -> Result<u16> {
        let b = self.read_bytes_fixed::<2>()?;
        Ok(match self.order {
            ByteOrder::Big => u16::from_be_bytes(b),
            ByteOrder::Little => u16::from_le_bytes(b),
        })
    }
    pub fn read_i16(&mut self) -> Result<i16> {
        Ok(self.read_u16()? as i16)
    }

    pub fn read_u32(&mut self) -> Result<u32> {
        let b = self.read_bytes_fixed::<4>()?;
        Ok(match self.order {
            ByteOrder::Big => u32::from_be_bytes(b),
            ByteOrder::Little => u32::from_le_bytes(b),
        })
    }
    pub fn read_i32(&mut self) -> Result<i32> {
        Ok(self.read_u32()? as i32)
    }

    pub fn read_u64(&mut self) -> Result<u64> {
        let b = self.read_bytes_fixed::<8>()?;
        Ok(match self.order {
            ByteOrder::Big => u64::from_be_bytes(b),
            ByteOrder::Little => u64::from_le_bytes(b),
        })
    }
    pub fn read_i64(&mut self) -> Result<i64> {
        Ok(self.read_u64()? as i64)
    }

    pub fn read_f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.read_u32()?))
    }
    pub fn read_f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    pub fn read_bytes(&mut self, n: usize) -> Result<Vec<u8>> {
        self.check(n)?;
        let start =
            usize::try_from(self.position).map_err(|_| Error::Overflow("reader position"))?;
        let end = start
            .checked_add(n)
            .ok_or(Error::Overflow("reader byte range"))?;
        let source = self.data.get(start..end).ok_or(Error::NotEnoughData {
            offset: self.position,
            need: n,
            have: self.remaining(),
        })?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(n).map_err(|_| Error::Allocation {
            kind: "reader byte buffer",
            requested: n,
        })?;
        buf.extend_from_slice(source);
        self.position = end as u64;
        Ok(buf)
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.check(n)?;
        let offset = u64::try_from(n).map_err(|_| Error::Overflow("reader skip length"))?;
        self.position = self
            .position
            .checked_add(offset)
            .ok_or(Error::Overflow("reader position"))?;
        Ok(())
    }

    /// Reads a null-terminated UTF-8 string.
    pub fn read_cstring(&mut self) -> Result<String> {
        self.read_cstring_limited(16 * 1024 * 1024)
    }

    /// Reads a null-terminated UTF-8 string without scanning past `max_len`.
    pub fn read_cstring_limited(&mut self, max_len: usize) -> Result<String> {
        String::from_utf8(self.read_cstring_bytes_limited(max_len)?).map_err(Error::Utf8)
    }

    /// Reads a null-terminated byte string without requiring valid UTF-8.
    pub fn read_cstring_bytes_limited(&mut self, max_len: usize) -> Result<Vec<u8>> {
        let start =
            usize::try_from(self.position).map_err(|_| Error::Overflow("reader position"))?;
        let available = self.data.get(start..).ok_or(Error::NotEnoughData {
            offset: self.position,
            need: 1,
            have: 0,
        })?;
        let scan_len = available.len().min(max_len.saturating_add(1));
        let scanned = available
            .get(..scan_len)
            .ok_or(Error::Overflow("null-terminated string range"))?;
        if let Some(terminator) = scanned.iter().position(|&byte| byte == 0) {
            let bytes = scanned
                .get(..terminator)
                .ok_or(Error::Overflow("null-terminated string range"))?;
            let mut output = Vec::new();
            output
                .try_reserve_exact(bytes.len())
                .map_err(|_| Error::Allocation {
                    kind: "null-terminated string",
                    requested: bytes.len(),
                })?;
            output.extend_from_slice(bytes);
            self.position = u64::try_from(
                start
                    .checked_add(terminator)
                    .and_then(|position| position.checked_add(1))
                    .ok_or(Error::Overflow("reader position"))?,
            )
            .map_err(|_| Error::Overflow("reader position"))?;
            return Ok(output);
        }

        self.position = u64::try_from(
            start
                .checked_add(scan_len)
                .ok_or(Error::Overflow("reader position"))?,
        )
        .map_err(|_| Error::Overflow("reader position"))?;
        if available.len() <= max_len {
            Err(Error::NotEnoughData {
                offset: self.position,
                need: 1,
                have: 0,
            })
        } else {
            Err(Error::limit("string", scan_len, max_len))
        }
    }

    /// Reads a length-prefixed string and aligns to four bytes.
    pub fn read_aligned_string(&mut self) -> Result<String> {
        let len = self.read_i32()?;
        if len < 0 {
            return Err(Error::parse(format!("negative string length: {len}")));
        }
        let bytes = self.read_bytes(len as usize)?;
        self.align4()?;
        Ok(String::from_utf8(bytes)?)
    }

    pub fn read_f16(&mut self) -> Result<f32> {
        Ok(half::f16::from_bits(self.read_u16()?).to_f32())
    }

    pub fn read_slice(&mut self, n: usize) -> Result<&'a [u8]> {
        self.check(n)?;
        let start =
            usize::try_from(self.position).map_err(|_| Error::Overflow("reader position"))?;
        let end = start
            .checked_add(n)
            .ok_or(Error::Overflow("reader slice"))?;
        let slice = self.data.get(start..end).ok_or(Error::NotEnoughData {
            offset: self.position,
            need: n,
            have: self.remaining(),
        })?;
        self.position = end as u64;
        Ok(slice)
    }

    pub fn read_count(&mut self, kind: &'static str, max: usize) -> Result<usize> {
        let count = self.read_i32()?;
        let count = usize::try_from(count)
            .map_err(|_| Error::parse(format!("negative {kind}: {count}")))?;
        if count > max {
            return Err(Error::limit(kind, count, max));
        }
        Ok(count)
    }

    pub fn align(&mut self, alignment: usize) -> Result<()> {
        if alignment == 0 || !alignment.is_power_of_two() {
            return Err(Error::parse(format!("invalid alignment {alignment}")));
        }
        let pos = usize::try_from(self.pos()).map_err(|_| Error::Overflow("reader alignment"))?;
        let aligned = pos
            .checked_add(alignment - 1)
            .ok_or(Error::Overflow("reader alignment"))?
            & !(alignment - 1);
        let skip = aligned.saturating_sub(pos);
        self.skip(skip)
    }

    pub fn read_bytes_fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        let data_len = self.data.len() as u64;
        if self.position > data_len {
            // Preserve the overflow reported by `read_slice(0)` on platforms
            // where an out-of-range u64 position does not fit in usize.
            if N == 0 {
                usize::try_from(self.position).map_err(|_| Error::Overflow("reader position"))?;
            }
            return Err(Error::NotEnoughData {
                offset: self.position,
                need: N,
                have: 0,
            });
        }
        let remaining = (data_len - self.position) as usize;
        if remaining < N {
            return Err(Error::NotEnoughData {
                offset: self.position,
                need: N,
                have: remaining,
            });
        }
        // The checks above prove both conversions and the addition fit usize.
        let start = self.position as usize;
        let end = start + N;
        let bytes = &self.data[start..end];
        self.position = end as u64;
        <[u8; N]>::try_from(bytes).map_err(|_| Error::Overflow("fixed-size reader buffer"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_reads_and_slices_advance_without_cursor_io() {
        let bytes = [0x12, 0x34, 0x78, 0x56, b'o', b'k', 0, 9];
        let mut reader = Reader::new(&bytes, ByteOrder::Big);
        assert_eq!(reader.read_u16().unwrap(), 0x1234);
        reader.order = ByteOrder::Little;
        assert_eq!(reader.read_u16().unwrap(), 0x5678);
        assert_eq!(reader.read_cstring_bytes_limited(2).unwrap(), b"ok");
        assert_eq!(reader.pos(), 7);
        assert_eq!(reader.read_slice(1).unwrap(), &[9]);
        assert_eq!(reader.remaining(), 0);
    }

    #[test]
    fn cstring_scan_preserves_limit_and_end_of_input_errors() {
        let mut limited = Reader::new(b"abcd\0", ByteOrder::Little);
        assert!(matches!(
            limited.read_cstring_bytes_limited(3),
            Err(Error::LimitExceeded { .. })
        ));
        assert_eq!(limited.pos(), 4);

        let mut truncated = Reader::new(b"abcd", ByteOrder::Little);
        assert!(matches!(
            truncated.read_cstring_bytes_limited(4),
            Err(Error::NotEnoughData { .. })
        ));
        assert_eq!(truncated.pos(), 4);
    }

    #[test]
    fn fixed_reads_keep_bounds_errors_and_positions() {
        let mut reader = Reader::new(&[1, 2], ByteOrder::Little);
        reader.set_pos(1);
        assert!(matches!(
            reader.read_bytes_fixed::<2>(),
            Err(Error::NotEnoughData {
                offset: 1,
                need: 2,
                have: 1
            })
        ));
        assert_eq!(reader.pos(), 1);

        reader.set_pos(3);
        assert_eq!(reader.remaining(), 0);
        assert!(matches!(
            reader.read_bytes_fixed::<1>(),
            Err(Error::NotEnoughData {
                offset: 3,
                need: 1,
                have: 0
            })
        ));
        assert_eq!(reader.pos(), 3);

        reader.set_pos(2);
        assert_eq!(reader.read_bytes_fixed::<0>().unwrap(), [0u8; 0]);
        assert_eq!(reader.pos(), 2);
    }
}
