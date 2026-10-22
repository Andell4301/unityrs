//! MonoBehaviour TypeTree generation.
//!
//! Backends include an in-memory table and an explicit subprocess bridge to
//! `TypeTreeGeneratorAPI` for DLL and IL2CPP inspection.

mod identity;
mod process;
mod python;
mod static_backend;
mod validation;

pub use identity::{
    GeneratedMonoBehaviourTypeTree, MonoScriptIdentity, TypeTreeGenerationFailure,
    TypeTreeGenerationReport, TypeTreeGenerator,
};
pub use python::{PythonGeneratorSource, PythonTypeTreeGenerator};
pub use static_backend::StaticTypeTreeGenerator;
pub(crate) use validation::validate_tree_limits;

#[cfg(test)]
mod tests;
