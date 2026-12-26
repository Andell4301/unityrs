//! MonoBehaviour schema generation and script identity resolution.

use super::{
    Arc, Environment, EnvironmentEntry, EnvironmentFile, Error, GeneratedMonoBehaviourTypeTree,
    MonoScriptIdentity, ObjectRef, Result, SerializedFile, TypeTree, TypeTreeGenerationFailure,
    TypeTreeGenerationReport, TypeTreeGenerator, apply_fallback_version,
    try_clone_environment_string,
};
use crate::object::is_base_monobehaviour_tree;

pub(super) struct PendingGeneratedTypeTree {
    pub(super) file_ordinal: usize,
    pub(super) source_file: String,
    pub(super) type_index: usize,
    pub(super) script: MonoScriptIdentity,
    pub(super) tree: TypeTree,
}

pub(super) fn push_type_tree_failure(
    report: &mut TypeTreeGenerationReport,
    source_file: &str,
    type_index: usize,
    script: Option<MonoScriptIdentity>,
    message: String,
) -> Result<()> {
    report
        .failures
        .try_reserve(1)
        .map_err(|_| Error::Allocation {
            kind: "TypeTree generation failure report",
            requested: report.failures.len().saturating_add(1),
        })?;
    report.failures.push(TypeTreeGenerationFailure {
        source_file: source_file.to_owned(),
        type_index,
        script,
        message,
    });
    Ok(())
}

pub(super) fn serialized_file_mut_by_ordinal<'a>(
    entries: &'a mut [EnvironmentEntry],
    target: usize,
    seen: &mut usize,
) -> Option<&'a mut SerializedFile> {
    for entry in entries {
        match &mut entry.file {
            EnvironmentFile::Serialized(file) => {
                if *seen == target {
                    return Some(file);
                }
                *seen = seen.saturating_add(1);
            }
            EnvironmentFile::Bundle { entries, .. }
            | EnvironmentFile::Web { entries, .. }
            | EnvironmentFile::Zip { entries } => {
                if let Some(file) = serialized_file_mut_by_ordinal(entries, target, seen) {
                    return Some(file);
                }
            }
            EnvironmentFile::Resource(_) => {}
        }
    }
    None
}

impl Environment {
    /// Sets a fallback engine version on files without a usable version.
    pub fn set_fallback_unity_version(&mut self, version: &str) -> Result<usize> {
        let mut updated = 0usize;
        for entry in &mut self.entries {
            apply_fallback_version(entry, version, &mut updated)?;
        }
        Ok(updated)
    }

    /// Sets the MonoBehaviour schema generator and fills missing TypeTrees in
    /// currently loaded script types.
    ///
    /// Generation is eager, so immutable object reads do not mutate the
    /// environment.
    pub fn set_type_tree_generator(
        &mut self,
        generator: Arc<dyn TypeTreeGenerator>,
    ) -> Result<TypeTreeGenerationReport> {
        self.type_tree_generator = Some(Arc::clone(&generator));
        self.populate_monobehaviour_type_trees(generator.as_ref())
    }

    pub fn type_tree_generator(&self) -> Option<&dyn TypeTreeGenerator> {
        self.type_tree_generator.as_deref()
    }

    pub fn clear_type_tree_generator(&mut self) -> Option<Arc<dyn TypeTreeGenerator>> {
        self.type_tree_generator.take()
    }

    /// Replaces built-in class-114 fallback trees with generated per-script
    /// MonoBehaviour TypeTrees.
    pub fn populate_monobehaviour_type_trees(
        &mut self,
        generator: &dyn TypeTreeGenerator,
    ) -> Result<TypeTreeGenerationReport> {
        let mut report = TypeTreeGenerationReport::default();
        let mut pending = Vec::new();

        for (file_ordinal, (entry, file)) in self.serialized_files().enumerate() {
            for (type_index, serialized_type) in file.types.iter().enumerate() {
                let Ok(type_index_i32) = i32::try_from(type_index) else {
                    return Err(Error::Overflow("MonoBehaviour serialized type index"));
                };
                let Some(object) = file.objects.iter().find(|object| {
                    object.type_index == type_index_i32
                        && object.class_id == crate::enums::ClassIDType::MONO_BEHAVIOUR.value()
                }) else {
                    continue;
                };
                if serialized_type.tree.is_some()
                    || serialized_type
                        .fallback_tree
                        .as_ref()
                        .is_some_and(|tree| !is_base_monobehaviour_tree(tree))
                {
                    report.embedded_or_custom = report
                        .embedded_or_custom
                        .checked_add(1)
                        .ok_or(Error::Overflow("custom MonoBehaviour TypeTree count"))?;
                    continue;
                }

                let reference = ObjectRef::new(object, file, None);
                let identity = match reference.mono_script_identity(self) {
                    Ok(identity) => identity,
                    Err(error) => {
                        push_type_tree_failure(
                            &mut report,
                            entry.name.as_str(),
                            type_index,
                            None,
                            error.to_string(),
                        )?;
                        continue;
                    }
                };
                match reference.generate_script_tree(&identity, generator) {
                    Ok(Some(tree)) => {
                        pending.try_reserve(1).map_err(|_| Error::Allocation {
                            kind: "generated MonoBehaviour TypeTrees",
                            requested: pending.len().saturating_add(1),
                        })?;
                        pending.push(PendingGeneratedTypeTree {
                            file_ordinal,
                            source_file: try_clone_environment_string(
                                entry.name.as_str(),
                                "TypeTree generation source name",
                            )?,
                            type_index,
                            script: identity,
                            tree,
                        });
                    }
                    Ok(None) => push_type_tree_failure(
                        &mut report,
                        entry.name.as_str(),
                        type_index,
                        Some(identity),
                        "TypeTree generator returned no schema".to_owned(),
                    )?,
                    Err(error) => push_type_tree_failure(
                        &mut report,
                        entry.name.as_str(),
                        type_index,
                        Some(identity),
                        error.to_string(),
                    )?,
                }
            }
        }

        for job in pending {
            let file =
                serialized_file_mut_by_ordinal(&mut self.entries, job.file_ordinal, &mut 0usize)
                    .ok_or_else(|| {
                        Error::stream("serialized file disappeared during TypeTree generation")
                    })?;
            let serialized_type = file.types.get_mut(job.type_index).ok_or_else(|| {
                Error::stream("serialized type disappeared during TypeTree generation")
            })?;
            serialized_type.fallback_tree = Some(job.tree);
            report
                .generated
                .try_reserve(1)
                .map_err(|_| Error::Allocation {
                    kind: "generated MonoBehaviour TypeTree report",
                    requested: report.generated.len().saturating_add(1),
                })?;
            report.generated.push(GeneratedMonoBehaviourTypeTree {
                source_file: job.source_file,
                type_index: job.type_index,
                script: job.script,
            });
        }
        Ok(report)
    }
}
