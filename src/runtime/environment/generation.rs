//! MonoBehaviour schema generation and script identity resolution.

use super::{
    Arc, CodecOptions, Environment, EnvironmentEntry, EnvironmentFile, Error,
    GeneratedMonoBehaviourTypeTree, MonoScriptIdentity, ObjectInfo, PPtr, Result, SerializedFile,
    TypeTree, TypeTreeGenerationFailure, TypeTreeGenerationReport, TypeTreeGenerator, UnityString,
    Value, apply_fallback_version, deserialize_with_options, try_clone_environment_string,
};

pub(super) struct PendingGeneratedTypeTree {
    pub(super) file_ordinal: usize,
    pub(super) source_file: String,
    pub(super) type_index: usize,
    pub(super) script: MonoScriptIdentity,
    pub(super) tree: TypeTree,
}

pub(super) fn resolve_monobehaviour_script_identity(
    environment: &Environment,
    file: &SerializedFile,
    object: &ObjectInfo,
) -> Result<MonoScriptIdentity> {
    let tree = file
        .type_tree(object)
        .ok_or_else(|| Error::parse("MonoBehaviour object has no base TypeTree"))?;
    let value = deserialize_with_options(
        object.raw_data()?,
        file.byte_order,
        tree,
        CodecOptions {
            limits: file.limits(),
            require_exact_consumption: false,
            referenced_types: Some(file),
        },
    )?;
    let pointer_value = value
        .get("m_Script")
        .ok_or_else(|| Error::parse("MonoBehaviour base schema has no m_Script"))?;
    let pointer = PPtr::from_value(pointer_value)?;
    let resolved = pointer.resolve(file, environment)?;
    if resolved.info.class_id != crate::enums::ClassIDType::MONO_SCRIPT.value() {
        return Err(Error::parse(format!(
            "MonoBehaviour m_Script resolves to class {}, expected MonoScript",
            resolved.info.class_id
        )));
    }
    let script_value = resolved.file.read_object_info_value(resolved.info)?;
    Ok(MonoScriptIdentity {
        assembly_name: required_unity_string(&script_value, "m_AssemblyName")?,
        namespace: optional_unity_string(&script_value, "m_Namespace")?,
        class_name: required_unity_string(&script_value, "m_ClassName")?,
    })
}

pub(super) fn required_unity_string(value: &Value, name: &str) -> Result<UnityString> {
    value
        .get(name)
        .and_then(Value::as_unity_string)
        .cloned()
        .ok_or_else(|| Error::parse(format!("MonoScript has no string {name}")))
}

pub(super) fn optional_unity_string(value: &Value, name: &str) -> Result<UnityString> {
    match value.get(name) {
        Some(value) => value
            .as_unity_string()
            .cloned()
            .ok_or_else(|| Error::parse(format!("MonoScript {name} is not a string"))),
        None => Ok(UnityString::default()),
    }
}

pub(super) fn is_base_monobehaviour_tree(tree: &TypeTree) -> bool {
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

                let identity = match resolve_monobehaviour_script_identity(self, file, object) {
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
                let version = file.unity_version.to_string_lossy();
                match generator.generate(version.as_ref(), &identity, &file.limits()) {
                    Ok(Some(tree)) if tree.nodes.len() == 1 => {
                        if let Err(error) =
                            crate::typetree_generator::validate_tree_limits(&tree, &file.limits())
                        {
                            push_type_tree_failure(
                                &mut report,
                                entry.name.as_str(),
                                type_index,
                                Some(identity),
                                error.to_string(),
                            )?;
                            continue;
                        }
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
                    Ok(Some(tree)) => push_type_tree_failure(
                        &mut report,
                        entry.name.as_str(),
                        type_index,
                        Some(identity),
                        format!(
                            "generated MonoBehaviour TypeTree has {} roots, expected one",
                            tree.nodes.len()
                        ),
                    )?,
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
