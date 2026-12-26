//! Internal TPK class, node, and common-string records.

use super::util::{ensure_minimum_bytes, read_count, try_reserve};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::Reader;
use std::collections::HashMap;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TpkCommonStrings {
    V1 {
        versions: Vec<(u64, u8)>,
        string_indices: Vec<u16>,
    },
    V2 {
        versions: Vec<(u64, Vec<(u16, u16)>)>,
    },
}

impl TpkCommonStrings {
    pub(super) fn read(reader: &mut Reader<'_>, tpk_version: u8, limits: &Limits) -> Result<Self> {
        let version_count = read_count(
            reader,
            "TPK common string version count",
            limits.max_collection_len,
        )?;
        match tpk_version {
            1 => {
                ensure_minimum_bytes(reader, version_count, 9, "TPK common string versions")?;
                let mut versions = Vec::new();
                try_reserve(&mut versions, version_count, "TPK common string versions")?;
                for _ in 0..version_count {
                    versions.push((reader.read_u64()?, reader.read_u8()?));
                }
                let index_count = read_count(
                    reader,
                    "TPK common string index count",
                    limits.max_collection_len,
                )?;
                ensure_minimum_bytes(reader, index_count, 2, "TPK common string indices")?;
                let mut string_indices = Vec::new();
                try_reserve(
                    &mut string_indices,
                    index_count,
                    "TPK common string indices",
                )?;
                for _ in 0..index_count {
                    string_indices.push(reader.read_u16()?);
                }
                Ok(Self::V1 {
                    versions,
                    string_indices,
                })
            }
            2 => {
                ensure_minimum_bytes(reader, version_count, 12, "TPK common string versions")?;
                let mut versions = Vec::new();
                try_reserve(&mut versions, version_count, "TPK common string versions")?;
                for _ in 0..version_count {
                    let version = reader.read_u64()?;
                    let entry_count = read_count(
                        reader,
                        "TPK common string entry count",
                        limits.max_collection_len,
                    )?;
                    ensure_minimum_bytes(reader, entry_count, 4, "TPK common string entries")?;
                    let mut entries = Vec::new();
                    try_reserve(&mut entries, entry_count, "TPK common string entries")?;
                    for _ in 0..entry_count {
                        entries.push((reader.read_u16()?, reader.read_u16()?));
                    }
                    versions.push((version, entries));
                }
                Ok(Self::V2 { versions })
            }
            other => Err(Error::unsupported(format!("TPK version {other}"))),
        }
    }

    pub(super) fn latest_lookup(&self, strings: &[String]) -> Result<Option<HashMap<u32, u16>>> {
        let mut lookup = HashMap::new();
        match self {
            Self::V1 {
                versions,
                string_indices,
            } => {
                let count = versions
                    .last()
                    .map_or(string_indices.len(), |(_, count)| usize::from(*count));
                lookup.try_reserve(count).map_err(|_| Error::Allocation {
                    kind: "TPK latest common string lookup",
                    requested: count,
                })?;
                let mut offset = 0u32;
                for string_index in string_indices.iter().take(count) {
                    let Some(string) = strings.get(usize::from(*string_index)) else {
                        return Ok(None);
                    };
                    lookup.entry(offset).or_insert(*string_index);
                    offset = offset
                        .checked_add(
                            u32::try_from(string.len())
                                .map_err(|_| Error::Overflow("TPK common string length"))?,
                        )
                        .and_then(|value| value.checked_add(1))
                        .ok_or(Error::Overflow("TPK common string offset"))?;
                }
            }
            Self::V2 { versions } => {
                let Some((_, entries)) = versions.last() else {
                    return Ok(Some(lookup));
                };
                lookup
                    .try_reserve(entries.len())
                    .map_err(|_| Error::Allocation {
                        kind: "TPK latest common string lookup",
                        requested: entries.len(),
                    })?;
                for (offset, string_index) in entries {
                    lookup.entry(u32::from(*offset)).or_insert(*string_index);
                }
            }
        }
        Ok(Some(lookup))
    }
}

pub(super) fn select_version<T>(entries: &[(u64, T)], requested: Option<u64>) -> Option<&T> {
    match requested {
        Some(requested) => entries
            .iter()
            .take_while(|(version, _)| *version <= requested)
            .last()
            .map(|(_, value)| value),
        None => entries.last().map(|(_, value)| value),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TpkClassInformation {
    pub(super) id: i32,
    pub(super) versions: Vec<(u64, Option<TpkUnityClass>)>,
}

impl TpkClassInformation {
    pub(super) fn read(r: &mut Reader<'_>, limits: &Limits) -> Result<Self> {
        let id = r.read_i32()?;
        let count = read_count(r, "TPK class version count", limits.max_collection_len)?;
        ensure_minimum_bytes(r, count, 9, "TPK class versions")?;
        let mut versions = Vec::new();
        try_reserve(&mut versions, count, "TPK class versions")?;
        for _ in 0..count {
            let version = r.read_u64()?;
            let has_class = r.read_u8()? != 0;
            let class = if has_class {
                Some(TpkUnityClass::read(r)?)
            } else {
                None
            };
            versions.push((version, class));
        }
        Ok(Self { id, versions })
    }

    pub(super) fn for_version(&self, version: u64) -> Option<&TpkUnityClass> {
        let mut selected: Option<&TpkUnityClass> = None;
        for (entry_version, class) in &self.versions {
            if version >= *entry_version {
                selected = class.as_ref();
            } else {
                break;
            }
        }
        selected
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TpkUnityClass {
    #[allow(dead_code)]
    pub(super) name: u16,
    #[allow(dead_code)]
    pub(super) base: u16,
    #[allow(dead_code)]
    pub(super) flags: u8,
    pub(super) editor_root_node: Option<u16>,
    pub(super) release_root_node: Option<u16>,
}

impl TpkUnityClass {
    const HAS_EDITOR_ROOT_NODE: u8 = 64;
    const HAS_RELEASE_ROOT_NODE: u8 = 128;

    pub(super) fn read(r: &mut Reader<'_>) -> Result<Self> {
        let name = r.read_u16()?;
        let base = r.read_u16()?;
        let flags = r.read_u8()?;
        let editor_root_node = if flags & Self::HAS_EDITOR_ROOT_NODE != 0 {
            Some(r.read_u16()?)
        } else {
            None
        };
        let release_root_node = if flags & Self::HAS_RELEASE_ROOT_NODE != 0 {
            Some(r.read_u16()?)
        } else {
            None
        };
        Ok(Self {
            name,
            base,
            flags,
            editor_root_node,
            release_root_node,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TpkUnityNode {
    pub(super) type_name: u16,
    pub(super) name: u16,
    pub(super) byte_size: i32,
    #[allow(dead_code)]
    pub(super) version: i16,
    #[allow(dead_code)]
    pub(super) type_flags: u8,
    pub(super) meta_flag: u32,
    pub(super) sub_nodes: Vec<u16>,
}

impl TpkUnityNode {
    pub(super) fn read(r: &mut Reader<'_>, limits: &Limits) -> Result<Self> {
        let type_name = r.read_u16()?;
        let name = r.read_u16()?;
        let byte_size = r.read_i32()?;
        let version = r.read_i16()?;
        let type_flags = r.read_u8()?;
        let meta_flag = r.read_u32()?;
        let sub_node_count = usize::from(r.read_u16()?);
        if sub_node_count > limits.max_type_tree_nodes {
            return Err(Error::limit(
                "TPK child node count",
                sub_node_count,
                limits.max_type_tree_nodes,
            ));
        }
        ensure_minimum_bytes(r, sub_node_count, 2, "TPK child node indices")?;
        let mut sub_nodes = Vec::new();
        try_reserve(&mut sub_nodes, sub_node_count, "TPK child node indices")?;
        for _ in 0..sub_node_count {
            sub_nodes.push(r.read_u16()?);
        }
        Ok(Self {
            type_name,
            name,
            byte_size,
            version,
            type_flags,
            meta_flag,
            sub_nodes,
        })
    }
}
