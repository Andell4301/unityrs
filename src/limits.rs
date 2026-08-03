//! Resource limits for untrusted files.

use crate::error::{Error, Result};

/// Upper bounds for allocations and recursive structures.
///
/// Defaults fit ordinary assets. Raise individual limits for larger trusted
/// files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_input_size: usize,
    pub max_decompressed_size: usize,
    pub max_string_size: usize,
    pub max_array_len: usize,
    pub max_collection_len: usize,
    pub max_type_tree_nodes: usize,
    pub max_type_tree_depth: usize,
    pub max_bundle_blocks: usize,
    pub max_bundle_entries: usize,
    pub max_archive_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self::conservative()
    }
}

impl Limits {
    pub const fn conservative() -> Self {
        Self {
            max_input_size: 512 * 1024 * 1024,
            max_decompressed_size: 1024 * 1024 * 1024,
            max_string_size: 1024 * 1024,
            max_array_len: 16 * 1024 * 1024,
            max_collection_len: 1024 * 1024,
            max_type_tree_nodes: 1024 * 1024,
            max_type_tree_depth: 256,
            max_bundle_blocks: 1024 * 1024,
            max_bundle_entries: 1024 * 1024,
            max_archive_entries: 1024 * 1024,
        }
    }
}

pub(crate) fn copy_bytes(bytes: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(bytes.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: bytes.len(),
        })?;
    output.extend_from_slice(bytes);
    Ok(output)
}
