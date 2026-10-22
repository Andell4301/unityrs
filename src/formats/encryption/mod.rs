//! Decryption for Unity China AssetBundles.

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::Reader;
use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
use std::fmt;

pub const UNITY_CHINA_SIGNATURE: [u8; 16] = *b"#$unity3dchina!@";
pub const ARCHIVE_STORAGE_HEADER_SIZE: usize = 70;

/// A 128-bit Unity China AssetBundle key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AssetBundleKey([u8; 16]);

impl AssetBundleKey {
    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub fn try_from_slice(bytes: &[u8]) -> Result<Self> {
        let key: [u8; 16] = bytes.try_into().map_err(|_| {
            Error::parse(format!(
                "Unity China AssetBundle key must be exactly 16 bytes; got {}",
                bytes.len()
            ))
        })?;
        Ok(Self(key))
    }

    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub const fn into_bytes(self) -> [u8; 16] {
        self.0
    }
}

impl From<[u8; 16]> for AssetBundleKey {
    fn from(value: [u8; 16]) -> Self {
        Self::new(value)
    }
}

impl TryFrom<&[u8]> for AssetBundleKey {
    type Error = Error;

    fn try_from(value: &[u8]) -> Result<Self> {
        Self::try_from_slice(value)
    }
}

impl AsRef<[u8]> for AssetBundleKey {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for AssetBundleKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AssetBundleKey([redacted])")
    }
}

/// Fixed-size encryption header stored after the UnityFS header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveStorageHeader {
    pub unknown: u32,
    pub data_vector: [u8; 16],
    pub key_vector: [u8; 16],
    pub data_vector_marker: u8,
    pub signature_data_vector: [u8; 16],
    pub signature_key_vector: [u8; 16],
    pub signature_vector_marker: u8,
}

impl ArchiveStorageHeader {
    pub fn read(reader: &mut Reader<'_>) -> Result<Self> {
        if reader.remaining() < ARCHIVE_STORAGE_HEADER_SIZE {
            return Err(Error::NotEnoughData {
                offset: reader.pos(),
                need: ARCHIVE_STORAGE_HEADER_SIZE,
                have: reader.remaining(),
            });
        }
        Ok(Self {
            unknown: reader.read_u32()?,
            data_vector: reader.read_bytes_fixed::<16>()?,
            key_vector: reader.read_bytes_fixed::<16>()?,
            data_vector_marker: reader.read_u8()?,
            signature_data_vector: reader.read_bytes_fixed::<16>()?,
            signature_key_vector: reader.read_bytes_fixed::<16>()?,
            signature_vector_marker: reader.read_u8()?,
        })
    }
}

/// Tests 16-byte key candidates against the encrypted archive signature.
///
/// Each candidate is tested in place, without allocating per candidate.
pub fn find_assetbundle_key<'a>(
    header: &ArchiveStorageHeader,
    candidates: impl IntoIterator<Item = &'a [u8]>,
) -> Result<Option<AssetBundleKey>> {
    for candidate in candidates {
        let Ok(key) = AssetBundleKey::try_from_slice(candidate) else {
            continue;
        };
        let signature = derive_aes_xor_vector(
            &header.signature_key_vector,
            &header.signature_data_vector,
            key,
        )?;
        if signature == UNITY_CHINA_SIGNATURE {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

/// Tests each overlapping 16-byte `[A-Za-z0-9_]` window in `data` as a key
/// candidate.
///
/// Returns `Ok(None)` when the whole input is exhausted without a match. Once
/// more than `Limits::default().max_collection_len` candidates have been tried
/// the search aborts with [`Error::LimitExceeded`] rather than reporting a
/// negative result; use [`brute_force_assetbundle_key_with_limit`] to choose
/// that ceiling.
pub fn brute_force_assetbundle_key(
    data: &[u8],
    header: &ArchiveStorageHeader,
) -> Result<Option<AssetBundleKey>> {
    brute_force_assetbundle_key_with_limit(data, header, Limits::default().max_collection_len)
}

/// Like [`brute_force_assetbundle_key`], with a candidate limit.
pub fn brute_force_assetbundle_key_with_limit(
    data: &[u8],
    header: &ArchiveStorageHeader,
    max_candidates: usize,
) -> Result<Option<AssetBundleKey>> {
    let mut tested = 0usize;
    for candidate in data.windows(16).filter(|candidate| {
        candidate
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    }) {
        tested = tested
            .checked_add(1)
            .ok_or(Error::Overflow("AssetBundle key candidate count"))?;
        if tested > max_candidates {
            return Err(Error::limit(
                "AssetBundle key candidate count",
                tested,
                max_candidates,
            ));
        }
        if let Some(key) = find_assetbundle_key(header, std::iter::once(candidate))? {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

/// Lookup tables for Unity China's compressed-block encryption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveStorageDecryptor {
    header: ArchiveStorageHeader,
    index: [u8; 16],
    substitute: [u8; 16],
}

impl ArchiveStorageDecryptor {
    pub fn new(header: ArchiveStorageHeader, key: AssetBundleKey) -> Result<Self> {
        let signature = derive_aes_xor_vector(
            &header.signature_key_vector,
            &header.signature_data_vector,
            key,
        )?;
        if signature != UNITY_CHINA_SIGNATURE {
            return Err(Error::parse(format!(
                "invalid Unity China AssetBundle key: derived signature {}, expected {}",
                hex(&signature),
                hex(&UNITY_CHINA_SIGNATURE)
            )));
        }

        let decrypted = derive_aes_xor_vector(&header.key_vector, &header.data_vector, key)?;
        let mut nibbles = [0u8; 32];
        for (slots, byte) in nibbles.chunks_exact_mut(2).zip(decrypted) {
            let [high, low] = slots else {
                return Err(Error::parse("invalid archive decryptor nibble layout"));
            };
            *high = byte >> 4;
            *low = byte & 0x0f;
        }

        let mut index = [0u8; 16];
        for (slot, nibble) in index.iter_mut().zip(nibbles.iter().copied()) {
            *slot = nibble;
        }
        let mut substitute = [0u8; 16];
        for (target, slot) in substitute.iter_mut().enumerate() {
            let column = target / 4;
            let row = target % 4;
            let source = 16usize
                .checked_add(row * 4 + column)
                .ok_or(Error::Overflow("archive substitute table"))?;
            *slot = table_value(&nibbles, source, "nibble")?;
        }

        Ok(Self {
            header,
            index,
            substitute,
        })
    }

    pub const fn header(&self) -> &ArchiveStorageHeader {
        &self.header
    }

    pub const fn index_table(&self) -> &[u8; 16] {
        &self.index
    }

    pub const fn substitute_table(&self) -> &[u8; 16] {
        &self.substitute
    }

    pub fn decrypt_block(&self, data: &[u8], block_index: u64) -> Result<Vec<u8>> {
        let mut output = Vec::new();
        output
            .try_reserve_exact(data.len())
            .map_err(|_| Error::Allocation {
                kind: "encrypted bundle block",
                requested: data.len(),
            })?;
        output.extend_from_slice(data);
        self.decrypt_block_in_place(&mut output, block_index)?;
        Ok(output)
    }

    pub fn decrypt_block_in_place(&self, data: &mut [u8], block_index: u64) -> Result<()> {
        let mut offset = 0usize;
        let mut sequence_index = block_index;
        while offset < data.len() {
            let consumed = self.decrypt_sequence(
                data.get_mut(offset..)
                    .ok_or_else(|| Error::parse("invalid encrypted block range"))?,
                sequence_index,
            )?;
            if consumed == 0 {
                return Err(Error::parse(
                    "encrypted bundle sequence made no forward progress",
                ));
            }
            offset = offset
                .checked_add(consumed)
                .ok_or(Error::Overflow("encrypted bundle block offset"))?;
            sequence_index = sequence_index
                .checked_add(1)
                .ok_or(Error::Overflow("encrypted bundle sequence index"))?;
        }
        Ok(())
    }

    fn decrypt_sequence(&self, data: &mut [u8], index: u64) -> Result<usize> {
        if data.is_empty() {
            return Err(Error::parse("truncated encrypted bundle sequence"));
        }

        let mut offset = 0usize;
        let mut byte_index = index;
        let token = self.decrypt_byte(data, &mut offset, &mut byte_index)?;
        let mut literal_length = usize::from(token >> 4);
        if literal_length == 0x0f {
            loop {
                let extension = self.decrypt_byte(data, &mut offset, &mut byte_index)?;
                literal_length = literal_length
                    .checked_add(usize::from(extension))
                    .ok_or(Error::Overflow("encrypted bundle literal length"))?;
                if extension != 0xff {
                    break;
                }
            }
        }

        offset = offset
            .checked_add(literal_length)
            .ok_or(Error::Overflow("encrypted bundle literal range"))?;
        if offset > data.len() {
            return Err(Error::parse(format!(
                "encrypted bundle literal run ends at {offset}, beyond its {}-byte sequence",
                data.len()
            )));
        }

        if offset < data.len() {
            self.decrypt_byte(data, &mut offset, &mut byte_index)?;
            self.decrypt_byte(data, &mut offset, &mut byte_index)?;
            if token & 0x0f == 0x0f {
                loop {
                    let extension = self.decrypt_byte(data, &mut offset, &mut byte_index)?;
                    if extension != 0xff {
                        break;
                    }
                }
            }
        }
        Ok(offset)
    }

    fn decrypt_byte(&self, data: &mut [u8], offset: &mut usize, index: &mut u64) -> Result<u8> {
        let encrypted = *data.get(*offset).ok_or_else(|| {
            Error::parse("encrypted bundle sequence ends inside its structural bytes")
        })?;
        let substitution = u16::from(table_value(
            &self.substitute,
            (((*index >> 2) & 3) + 4) as usize,
            "substitute",
        )?) + u16::from(table_value(
            &self.substitute,
            (*index & 3) as usize,
            "substitute",
        )?) + u16::from(table_value(
            &self.substitute,
            (((*index >> 4) & 3) + 8) as usize,
            "substitute",
        )?) + u16::from(table_value(
            &self.substitute,
            usize::from((*index as u8) >> 6) + 12,
            "substitute",
        )?);
        let substitution = (substitution & 0x0f) as u8;
        let low = table_value(&self.index, usize::from(encrypted & 0x0f), "index")?
            .wrapping_sub(substitution)
            & 0x0f;
        let high = table_value(&self.index, usize::from(encrypted >> 4), "index")?
            .wrapping_sub(substitution)
            & 0x0f;
        let decrypted = (high << 4) | low;
        let slot = data.get_mut(*offset).ok_or_else(|| {
            Error::parse("encrypted bundle sequence ends inside its structural bytes")
        })?;
        *slot = decrypted;
        *offset = offset
            .checked_add(1)
            .ok_or(Error::Overflow("encrypted bundle byte offset"))?;
        *index = index
            .checked_add(1)
            .ok_or(Error::Overflow("encrypted bundle byte index"))?;
        Ok(decrypted)
    }
}

/// Returns `AES-128-ECB(key_vector) XOR data_vector`.
pub fn derive_aes_xor_vector(
    key_vector: &[u8; 16],
    data_vector: &[u8; 16],
    key: AssetBundleKey,
) -> Result<[u8; 16]> {
    let cipher = Aes128::new_from_slice(key.as_bytes())
        .map_err(|_| Error::parse("failed to initialize the 16-byte AssetBundle AES key"))?;
    let mut encrypted = GenericArray::clone_from_slice(key_vector);
    cipher.encrypt_block(&mut encrypted);
    let mut output = [0u8; 16];
    for ((slot, encrypted), data) in output
        .iter_mut()
        .zip(encrypted.iter().copied())
        .zip(data_vector.iter().copied())
    {
        *slot = encrypted ^ data;
    }
    Ok(output)
}

pub(crate) fn missing_key_error(header: &ArchiveStorageHeader) -> Error {
    Error::unsupported(format!(
        "encrypted Unity China AssetBundle requires an explicit 16-byte key; key signature vector={}, data signature vector={}",
        hex(&header.signature_key_vector),
        hex(&header.signature_data_vector)
    ))
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        output.push(hex_digit(byte >> 4));
        output.push(hex_digit(byte & 0x0f));
    }
    output
}

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0' + nibble),
        10..=15 => char::from(b'a' + (nibble - 10)),
        _ => '?',
    }
}

fn table_value<const N: usize>(table: &[u8; N], index: usize, kind: &str) -> Result<u8> {
    table
        .get(index)
        .copied()
        .ok_or_else(|| Error::parse(format!("invalid archive {kind} table index {index}")))
}

#[cfg(test)]
mod tests;
