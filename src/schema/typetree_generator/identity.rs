//! Script identity, generation interface, and result reports.

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::typetree::TypeTree;
use crate::value::UnityString;

/// The script identity stored by a Unity `MonoScript` object.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MonoScriptIdentity {
    pub assembly_name: UnityString,
    pub namespace: UnityString,
    pub class_name: UnityString,
}

impl MonoScriptIdentity {
    pub fn new(
        assembly_name: impl Into<UnityString>,
        namespace: impl Into<UnityString>,
        class_name: impl Into<UnityString>,
    ) -> Self {
        Self {
            assembly_name: assembly_name.into(),
            namespace: namespace.into(),
            class_name: class_name.into(),
        }
    }

    pub fn full_name(&self) -> UnityString {
        if self.namespace.is_empty() {
            return self.class_name.clone();
        }
        let capacity = self
            .namespace
            .len()
            .saturating_add(1)
            .saturating_add(self.class_name.len());
        let mut output = Vec::with_capacity(capacity);
        output.extend_from_slice(self.namespace.as_bytes());
        output.push(b'.');
        output.extend_from_slice(self.class_name.as_bytes());
        UnityString::new(output)
    }

    /// Builds the namespace-qualified class name within the codec's string limit.
    pub fn full_name_with_limits(&self, limits: &Limits) -> Result<UnityString> {
        let separator = usize::from(!self.namespace.is_empty());
        let requested = self
            .namespace
            .len()
            .checked_add(separator)
            .and_then(|length| length.checked_add(self.class_name.len()))
            .ok_or(Error::Overflow("MonoScript full type name"))?;
        if requested > limits.max_string_size {
            return Err(Error::limit(
                "MonoScript full type name",
                requested,
                limits.max_string_size,
            ));
        }
        let mut output = Vec::new();
        output
            .try_reserve_exact(requested)
            .map_err(|_| Error::Allocation {
                kind: "MonoScript full type name",
                requested,
            })?;
        output.extend_from_slice(self.namespace.as_bytes());
        if separator != 0 {
            output.push(b'.');
        }
        output.extend_from_slice(self.class_name.as_bytes());
        Ok(UnityString::new(output))
    }
}

/// Supplies a full, script-specific MonoBehaviour schema.
pub trait TypeTreeGenerator: Send + Sync {
    fn generate(
        &self,
        unity_version: &str,
        script: &MonoScriptIdentity,
        limits: &Limits,
    ) -> Result<Option<TypeTree>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedMonoBehaviourTypeTree {
    pub source_file: String,
    pub type_index: usize,
    pub script: MonoScriptIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTreeGenerationFailure {
    pub source_file: String,
    pub type_index: usize,
    pub script: Option<MonoScriptIdentity>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeTreeGenerationReport {
    pub generated: Vec<GeneratedMonoBehaviourTypeTree>,
    pub failures: Vec<TypeTreeGenerationFailure>,
    pub embedded_or_custom: usize,
}

impl TypeTreeGenerationReport {
    pub fn is_complete(&self) -> bool {
        self.failures.is_empty()
    }
}
