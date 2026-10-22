//! TPK framing and bounded payload decompression.

use super::util::try_copy_bytes;
use super::{TPK_MAGIC, TPK_VERSIONS};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::{ByteOrder, Reader};

pub(super) fn read_tpk_payload(data: &[u8], limits: &Limits) -> Result<(u8, Vec<u8>)> {
    let mut r = Reader::new(data, ByteOrder::Little);
    let magic = r.read_u32()?;
    if magic != TPK_MAGIC {
        return Err(Error::parse("invalid TPK magic bytes"));
    }

    let version = r.read_u8()?;
    if !TPK_VERSIONS.contains(&version) {
        return Err(Error::parse(format!("unsupported TPK version {version}")));
    }

    let compression_type = r.read_u8()?;
    let data_type = r.read_u8()?;
    let _reserved_byte = r.read_u8()?;
    let _reserved_u32 = r.read_u32()?;
    let compressed_size =
        usize::try_from(r.read_u32()?).map_err(|_| Error::Overflow("TPK compressed size"))?;
    let uncompressed_size =
        usize::try_from(r.read_u32()?).map_err(|_| Error::Overflow("TPK uncompressed size"))?;
    if compressed_size > limits.max_input_size {
        return Err(Error::limit(
            "TPK compressed size",
            compressed_size,
            limits.max_input_size,
        ));
    }
    if uncompressed_size > limits.max_decompressed_size {
        return Err(Error::limit(
            "TPK uncompressed size",
            uncompressed_size,
            limits.max_decompressed_size,
        ));
    }
    let compressed = r.read_slice(compressed_size)?;

    if data_type != 0 {
        return Err(Error::parse(format!(
            "embedded TPK data type {data_type} is not TypeTreeInformation"
        )));
    }

    let payload = match compression_type {
        0 => {
            if compressed.len() != uncompressed_size {
                return Err(Error::parse(format!(
                    "uncompressed TPK payload has {} bytes; expected {uncompressed_size}",
                    compressed.len()
                )));
            }
            try_copy_bytes(compressed, "TPK uncompressed payload")
        }
        1 => crate::compression::decompress_block(
            compressed,
            uncompressed_size,
            crate::compression::Compression::Lz4,
            limits.max_decompressed_size,
        ),
        2 => decompress_lzma(compressed, uncompressed_size, limits.max_decompressed_size),
        3 => crate::compression::decompress_brotli(compressed, limits.max_decompressed_size)
            .and_then(|bytes| {
                if bytes.len() == uncompressed_size {
                    Ok(bytes)
                } else {
                    Err(Error::parse(format!(
                        "Brotli TPK payload has {} bytes; expected {uncompressed_size}",
                        bytes.len()
                    )))
                }
            }),
        other => Err(Error::unsupported(format!(
            "embedded TPK compression type {other}"
        ))),
    }?;
    Ok((version, payload))
}

fn decompress_lzma(data: &[u8], expected: usize, max_output_size: usize) -> Result<Vec<u8>> {
    if data.len() < 5 {
        return Err(Error::parse("TPK LZMA data too short"));
    }

    // TPK stores raw LZMA as properties plus compressed bytes. lzma-rs also
    // expects the unpacked size, which comes from the TPK header.
    let (properties, payload) = data
        .split_at_checked(5)
        .ok_or_else(|| Error::parse("TPK LZMA data too short"))?;
    let framed_capacity = data
        .len()
        .checked_add(8)
        .ok_or(Error::Overflow("TPK LZMA frame size"))?;
    let mut framed = Vec::new();
    framed
        .try_reserve_exact(framed_capacity)
        .map_err(|_| Error::Allocation {
            kind: "TPK LZMA frame",
            requested: framed_capacity,
        })?;
    framed.extend_from_slice(properties);
    framed.extend_from_slice(
        &u64::try_from(expected)
            .map_err(|_| Error::Overflow("TPK LZMA expected size"))?
            .to_le_bytes(),
    );
    framed.extend_from_slice(payload);

    crate::compression::decompress_unity_lzma(&framed, expected, max_output_size)
}
