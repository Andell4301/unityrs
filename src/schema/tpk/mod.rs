//! TPK fallback for files built without serialized TypeTrees.
//!
//! Built-in class trees are selected by class ID and Unity version from an
//! embedded TPK type-tree package, `resources/lzma.tpk`.

mod database;
mod payload;
mod records;
mod util;

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::typetree::TypeTree;
use crate::version::UnityVersion;
use once_cell::sync::Lazy;
use payload::read_tpk_payload;
use records::{TpkClassInformation, TpkCommonStrings, TpkUnityNode};
use std::collections::HashMap;
use util::{try_reserve, unity_version_key};

const EMBEDDED_TPK: &[u8] = include_bytes!("../../resources/lzma.tpk");
const TPK_MAGIC: u32 = 0x2A4B_5054; // b"TPK*" as little-endian u32
const TPK_VERSIONS: [u8; 2] = [1, 2];

static TPK_DB: Lazy<std::result::Result<TypeTreeDatabase, String>> =
    Lazy::new(|| TypeTreeDatabase::from_tpk(EMBEDDED_TPK).map_err(|e| e.to_string()));

/// A parsed TPK type-tree database.
#[derive(Debug, PartialEq, Eq)]
pub struct TypeTreeDatabase {
    classes: Vec<TpkClassInformation>,
    class_indices: HashMap<i32, usize>,
    common_strings: TpkCommonStrings,
    latest_common_strings: Option<HashMap<u32, u16>>,
    nodes: Vec<TpkUnityNode>,
    strings: Vec<String>,
    limits: Limits,
}

impl TypeTreeDatabase {
    pub fn from_tpk(data: &[u8]) -> Result<Self> {
        Self::from_tpk_with_limits(data, &Limits::default())
    }

    /// Parses a TPK database under the supplied resource limits.
    pub fn from_tpk_with_limits(data: &[u8], limits: &Limits) -> Result<Self> {
        if data.len() > limits.max_input_size {
            return Err(Error::limit(
                "TPK input size",
                data.len(),
                limits.max_input_size,
            ));
        }
        let (version, decompressed) = read_tpk_payload(data, limits)?;
        Self::from_payload(&decompressed, version, limits)
    }

    pub fn lookup_type_tree(
        &self,
        class_id: i32,
        unity_version: &UnityVersion,
    ) -> Result<Option<TypeTree>> {
        self.lookup_type_tree_packed(class_id, unity_version.packed())
    }

    pub fn lookup_type_tree_str(
        &self,
        class_id: i32,
        unity_version: &str,
    ) -> Result<Option<TypeTree>> {
        let Some(version) = unity_version_key(unity_version) else {
            return Ok(None);
        };
        self.lookup_type_tree_packed(class_id, version)
    }

    pub fn lookup_common_string(
        &self,
        offset: u32,
        unity_version: Option<&UnityVersion>,
    ) -> Option<&str> {
        self.lookup_common_string_packed(offset, unity_version.map(UnityVersion::packed))
    }

    pub fn available_class_ids(&self) -> Result<Vec<i32>> {
        let mut ids = Vec::new();
        try_reserve(&mut ids, self.classes.len(), "TPK class IDs")?;
        for class in &self.classes {
            ids.push(class.id);
        }
        Ok(ids)
    }
}

pub fn embedded_database() -> Result<&'static TypeTreeDatabase> {
    TPK_DB
        .as_ref()
        .map_err(|error| Error::parse(format!("failed to load embedded TPK database: {error}")))
}

pub const fn embedded_tpk_bytes() -> &'static [u8] {
    EMBEDDED_TPK
}

/// Resolves a release TypeTree from the embedded database.
pub fn lookup_type_tree(class_id: i32, unity_version: &str) -> Result<Option<TypeTree>> {
    let version = match unity_version_key(unity_version) {
        Some(v) => v,
        None => return Ok(None),
    };

    embedded_database()?.lookup_type_tree_packed(class_id, version)
}

pub fn lookup_type_tree_for_version(
    class_id: i32,
    unity_version: &UnityVersion,
) -> Result<Option<TypeTree>> {
    embedded_database()?.lookup_type_tree(class_id, unity_version)
}

/// Looks up a common string. `None` selects the newest version map.
pub fn lookup_common_string(
    offset: u32,
    unity_version: Option<&UnityVersion>,
) -> Result<Option<&'static str>> {
    Ok(embedded_database()?.lookup_common_string(offset, unity_version))
}

pub fn available_class_ids() -> Result<Vec<i32>> {
    embedded_database()?.available_class_ids()
}

#[cfg(test)]
mod tests;
