//! Size-delimited, hashed TypeTree records used by SerializedFile 23+.

use super::TypeTree;
use super::blob::{read_blob, write_blob};
use super::util::require_consumed;
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::Reader;
use crate::writer::Writer;

/// A versioned `mhtt` TypeTree record used by SerializedFile format 23+.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTreeNodeInfo {
    /// Blob layout version, independent of the enclosing SerializedFile version.
    pub version: u32,
    pub tree: TypeTree,
    pub ref_hashes: Vec<[u8; 16]>,
}

/// A hashed, optionally empty TypeTree record from SerializedFile format 23+.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTreeNodeInfoHandler {
    pub hash: [u8; 16],
    pub info: Option<TypeTreeNodeInfo>,
}

impl TypeTreeNodeInfoHandler {
    /// Reads one size-delimited record without consuming a following record.
    pub fn read(reader: &mut Reader<'_>, limits: &Limits) -> Result<Self> {
        let hash = reader.read_bytes_fixed::<16>()?;
        let size = usize::try_from(reader.read_u32()?)
            .map_err(|_| Error::Overflow("TypeTree record size"))?;
        if size == 0 {
            return Ok(Self { hash, info: None });
        }
        if size > limits.max_input_size {
            return Err(Error::limit(
                "TypeTree record size",
                size,
                limits.max_input_size,
            ));
        }
        let mut record = Reader::new(reader.read_slice(size)?, reader.order);
        if record.read_bytes_fixed::<4>()? != *b"mhtt" {
            return Err(Error::parse("invalid TypeTree record magic"));
        }
        let version = u32::try_from(record.read_i32()?)
            .map_err(|_| Error::parse("negative TypeTree record version"))?;
        let tree = read_blob(&mut record, version, limits)?;
        let count = usize::try_from(record.read_u32()?)
            .map_err(|_| Error::Overflow("TypeTree reference hash count"))?;
        if count > limits.max_collection_len {
            return Err(Error::limit(
                "TypeTree reference hashes",
                count,
                limits.max_collection_len,
            ));
        }
        let bytes = count
            .checked_mul(16)
            .ok_or(Error::Overflow("TypeTree reference hashes"))?;
        if bytes > record.remaining() {
            return Err(Error::NotEnoughData {
                offset: record.pos(),
                need: bytes,
                have: record.remaining(),
            });
        }
        let mut ref_hashes = Vec::new();
        ref_hashes
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation {
                kind: "TypeTree reference hashes",
                requested: count,
            })?;
        for _ in 0..count {
            ref_hashes.push(record.read_bytes_fixed::<16>()?);
        }
        require_consumed(&record, "TypeTree record")?;
        Ok(Self {
            hash,
            info: Some(TypeTreeNodeInfo {
                version,
                tree,
                ref_hashes,
            }),
        })
    }

    pub fn write(&self, writer: &mut Writer, limits: &Limits) -> Result<()> {
        self.write_with_tree(writer, None, limits)
    }

    pub(crate) fn write_with_tree(
        &self,
        writer: &mut Writer,
        tree: Option<&TypeTree>,
        limits: &Limits,
    ) -> Result<()> {
        writer.write_bytes(&self.hash)?;
        let size_offset = writer.position();
        writer.write_u32(0)?;
        let Some(info) = &self.info else {
            return Ok(());
        };
        let start = writer.position();
        writer.write_bytes(b"mhtt")?;
        writer.write_i32(
            i32::try_from(info.version).map_err(|_| Error::Overflow("TypeTree record version"))?,
        )?;
        write_blob(writer, tree.unwrap_or(&info.tree), info.version, limits)?;
        if info.ref_hashes.len() > limits.max_collection_len {
            return Err(Error::limit(
                "TypeTree reference hashes",
                info.ref_hashes.len(),
                limits.max_collection_len,
            ));
        }
        writer.write_u32(
            u32::try_from(info.ref_hashes.len())
                .map_err(|_| Error::Overflow("TypeTree reference hash count"))?,
        )?;
        for hash in &info.ref_hashes {
            writer.write_bytes(hash)?;
        }
        let end = writer.position();
        let size = end
            .checked_sub(start)
            .ok_or(Error::Overflow("TypeTree record size"))?;
        if size > limits.max_input_size {
            return Err(Error::limit(
                "TypeTree record size",
                size,
                limits.max_input_size,
            ));
        }
        writer.seek(size_offset)?;
        writer
            .write_u32(u32::try_from(size).map_err(|_| Error::Overflow("TypeTree record size"))?)?;
        writer.seek(end)
    }
}
