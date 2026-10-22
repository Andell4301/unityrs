//! In-memory generation from cached schemas.

use super::validation::{copy_unity_string, validate_script_identity, validate_tree_limits};
use super::{MonoScriptIdentity, TypeTreeGenerator};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::typetree::TypeTree;
use crate::value::UnityString;
use std::collections::HashMap;

/// In-memory schema provider for cached generator output.
#[derive(Debug, Clone, Default)]
pub struct StaticTypeTreeGenerator {
    schemas: HashMap<(UnityString, UnityString), TypeTree>,
}

impl StaticTypeTreeGenerator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(
        &mut self,
        assembly_name: impl Into<UnityString>,
        full_name: impl Into<UnityString>,
        tree: TypeTree,
    ) -> Option<TypeTree> {
        self.schemas
            .insert((assembly_name.into(), full_name.into()), tree)
    }

    pub fn insert_json(
        &mut self,
        assembly_name: impl Into<UnityString>,
        full_name: impl Into<UnityString>,
        json: &str,
        limits: &Limits,
    ) -> Result<Option<TypeTree>> {
        let tree = TypeTree::from_json_with_limits(json, limits)?;
        Ok(self.insert(assembly_name, full_name, tree))
    }
}

impl TypeTreeGenerator for StaticTypeTreeGenerator {
    fn generate(
        &self,
        _unity_version: &str,
        script: &MonoScriptIdentity,
        limits: &Limits,
    ) -> Result<Option<TypeTree>> {
        validate_script_identity(script, limits)?;
        let full_name = script.full_name_with_limits(limits)?;
        if let Some(tree) = self
            .schemas
            .get(&(script.assembly_name.clone(), full_name.clone()))
        {
            validate_tree_limits(tree, limits)?;
            return Ok(Some(tree.clone()));
        }
        let assembly = script.assembly_name.as_bytes();
        if assembly.ends_with(b".dll") {
            let without_suffix = copy_unity_string(
                &assembly[..assembly.len().saturating_sub(4)],
                "MonoScript assembly name",
            )?;
            return self
                .schemas
                .get(&(without_suffix, full_name))
                .map(|tree| {
                    validate_tree_limits(tree, limits)?;
                    Ok(tree.clone())
                })
                .transpose();
        }
        let mut with_suffix = Vec::new();
        with_suffix
            .try_reserve_exact(assembly.len().saturating_add(4))
            .map_err(|_| Error::Allocation {
                kind: "MonoScript assembly name",
                requested: assembly.len().saturating_add(4),
            })?;
        with_suffix.extend_from_slice(assembly);
        with_suffix.extend_from_slice(b".dll");
        self.schemas
            .get(&(UnityString::new(with_suffix), full_name))
            .map(|tree| {
                validate_tree_limits(tree, limits)?;
                Ok(tree.clone())
            })
            .transpose()
    }
}
