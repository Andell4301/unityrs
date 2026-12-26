//! Reading the built-in MonoBehaviour header and resolving one script schema.

use super::{MonoBehaviourData, ObjectRef};
use crate::enums::ClassIDType;
use crate::error::{Error, Result};
use crate::reference::{ExternalResolver, PPtr};
use crate::typetree::TypeTree;
use crate::typetree_generator::{MonoScriptIdentity, TypeTreeGenerator, validate_tree_limits};
use crate::value::{UnityString, Value};

impl ObjectRef<'_> {
    /// Reads Unity's built-in MonoBehaviour fields without requiring a
    /// script schema or consuming the script-specific fields that follow.
    pub fn as_mono_behaviour_head(&self) -> Result<MonoBehaviourData> {
        if self.class_id() != ClassIDType::MONO_BEHAVIOUR.value() {
            return Err(Error::parse("expected a MonoBehaviour"));
        }
        let base;
        let tree = match self.file.type_tree(self.info) {
            Some(tree) if is_base_monobehaviour_tree(tree) => tree,
            _ => {
                base = crate::tpk::lookup_type_tree_for_version(
                    self.class_id(),
                    self.unity_version()?,
                )?
                .ok_or_else(|| Error::parse("MonoBehaviour object has no base TypeTree"))?;
                &base
            }
        };
        Ok(MonoBehaviourData {
            props: self.parse_with_type_tree(tree, false)?,
        })
    }

    /// Resolves this MonoBehaviour's script without decoding its custom fields.
    pub fn mono_script_identity(
        &self,
        resolver: &dyn ExternalResolver,
    ) -> Result<MonoScriptIdentity> {
        let head = self.as_mono_behaviour_head()?;
        let pointer = head
            .get("m_Script")
            .ok_or_else(|| Error::parse("MonoBehaviour base schema has no m_Script"))?;
        let resolved = PPtr::from_value(pointer)?.resolve(self.file, resolver)?;
        if resolved.info.class_id != ClassIDType::MONO_SCRIPT.value() {
            return Err(Error::parse(format!(
                "MonoBehaviour m_Script resolves to class {}, expected MonoScript",
                resolved.info.class_id
            )));
        }
        let script = resolved.parse()?;
        Ok(MonoScriptIdentity {
            assembly_name: required_unity_string(&script, "m_AssemblyName")?,
            namespace: optional_unity_string(&script, "m_Namespace")?,
            class_name: required_unity_string(&script, "m_ClassName")?,
        })
    }

    /// Generates a schema for just this MonoBehaviour. The result can be
    /// passed to [`Self::parse_value_with_type_tree`] without changing the file.
    pub fn generate_mono_behaviour_type_tree(
        &self,
        resolver: &dyn ExternalResolver,
        generator: &dyn TypeTreeGenerator,
    ) -> Result<Option<TypeTree>> {
        self.generate_script_tree(&self.mono_script_identity(resolver)?, generator)
    }

    pub(crate) fn generate_script_tree(
        &self,
        identity: &MonoScriptIdentity,
        generator: &dyn TypeTreeGenerator,
    ) -> Result<Option<TypeTree>> {
        let limits = self.file.limits();
        let version = self.file.unity_version.to_string_lossy();
        let tree = generator.generate(version.as_ref(), identity, &limits)?;
        if let Some(tree) = &tree {
            if tree.nodes.len() != 1 {
                return Err(Error::parse(format!(
                    "generated MonoBehaviour TypeTree has {} roots, expected one",
                    tree.nodes.len()
                )));
            }
            validate_tree_limits(tree, &limits)?;
        }
        Ok(tree)
    }
}

fn required_unity_string(value: &Value, name: &str) -> Result<UnityString> {
    value
        .get(name)
        .and_then(Value::as_unity_string)
        .cloned()
        .ok_or_else(|| Error::parse(format!("MonoScript has no string {name}")))
}

fn optional_unity_string(value: &Value, name: &str) -> Result<UnityString> {
    match value.get(name) {
        Some(value) => value
            .as_unity_string()
            .cloned()
            .ok_or_else(|| Error::parse(format!("MonoScript {name} is not a string"))),
        None => Ok(UnityString::default()),
    }
}

pub(crate) fn is_base_monobehaviour_tree(tree: &TypeTree) -> bool {
    let Some(root) = tree.root() else {
        return true;
    };
    root.type_is("MonoBehaviour")
        && root.children.iter().all(|child| {
            matches!(
                child.name_bytes(),
                b"m_GameObject" | b"m_Enabled" | b"m_Script" | b"m_Name"
            )
        })
}
