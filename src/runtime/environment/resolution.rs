//! Scoped external references and ambiguity handling.

use super::{
    Environment, EnvironmentEntry, ExternalResolver, FileIdentifier, MAX_CONTAINER_DEPTH, PPtr,
    SerializedFile, dependency_match_keys, normalize_dependency_relative, simplify_name,
};

pub(super) fn pointer_resolves_to_object(
    pointer: PPtr,
    source_file: &SerializedFile,
    environment: &Environment,
    target_file: &SerializedFile,
    target_path_id: i64,
) -> bool {
    if pointer.is_null() || pointer.path_id != target_path_id {
        return false;
    }
    pointer
        .resolve(source_file, environment)
        .is_ok_and(|resolved| {
            std::ptr::eq(resolved.file, target_file) && resolved.info.path_id == target_path_id
        })
}

impl ExternalResolver for Environment {
    fn resolve_external<'a>(
        &'a self,
        source: &SerializedFile,
        external: &FileIdentifier,
    ) -> Option<&'a SerializedFile> {
        let key = ExternalMatchKey::from_identifier(external)?;
        match resolve_from_source_scopes(
            &self.entries,
            source,
            &key,
            0,
            self.limits.max_type_tree_depth.min(MAX_CONTAINER_DEPTH),
        ) {
            ScopedResolution::Found(file) => return Some(file),
            ScopedResolution::Ambiguous => return None,
            ScopedResolution::SourceMissing | ScopedResolution::NoMatch => {}
        }

        match select_serialized_candidate(
            self.serialized_files()
                .map(|(entry, file)| (entry.name.as_str(), file)),
            source,
            &key,
        ) {
            CandidateMatch::Found(file) => Some(file),
            CandidateMatch::None | CandidateMatch::Ambiguous => None,
        }
    }
}

#[derive(Debug)]
pub(super) struct ExternalMatchKey {
    pub(super) relative: Option<String>,
    pub(super) basename: String,
}

impl ExternalMatchKey {
    pub(super) fn from_identifier(external: &FileIdentifier) -> Option<Self> {
        if external.name()?.is_empty() {
            return None;
        }
        let (relative, basename, _) = dependency_match_keys(external.path.as_bytes());
        Some(Self {
            relative,
            basename: basename?,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum CandidateMatch<'a> {
    None,
    Found(&'a SerializedFile),
    Ambiguous,
}

impl<'a> CandidateMatch<'a> {
    pub(super) fn include(self, candidate: &'a SerializedFile) -> Self {
        match self {
            Self::None => Self::Found(candidate),
            Self::Found(existing) if std::ptr::eq(existing, candidate) => Self::Found(existing),
            Self::Found(_) | Self::Ambiguous => Self::Ambiguous,
        }
    }
}

pub(super) enum ScopedResolution<'a> {
    SourceMissing,
    NoMatch,
    Found(&'a SerializedFile),
    Ambiguous,
}

pub(super) fn resolve_from_source_scopes<'a>(
    entries: &'a [EnvironmentEntry],
    source: &SerializedFile,
    key: &ExternalMatchKey,
    depth: usize,
    maximum_depth: usize,
) -> ScopedResolution<'a> {
    if depth >= maximum_depth {
        return ScopedResolution::SourceMissing;
    }
    let source_is_direct_child = entries.iter().any(|entry| {
        entry
            .file
            .as_serialized()
            .is_some_and(|file| std::ptr::eq(file, source))
    });
    if source_is_direct_child {
        return candidate_to_scoped(select_serialized_candidate(
            entries.iter().filter_map(|entry| {
                entry
                    .file
                    .as_serialized()
                    .map(|file| (entry.name.as_str(), file))
            }),
            source,
            key,
        ));
    }

    for entry in entries {
        let children = entry.children();
        if children.is_empty() {
            continue;
        }
        match resolve_from_source_scopes(
            children,
            source,
            key,
            depth.saturating_add(1),
            maximum_depth,
        ) {
            ScopedResolution::SourceMissing => {}
            ScopedResolution::Found(file) => return ScopedResolution::Found(file),
            ScopedResolution::Ambiguous => return ScopedResolution::Ambiguous,
            ScopedResolution::NoMatch => {
                return candidate_to_scoped(select_serialized_candidate(
                    entries.iter().filter_map(|peer| {
                        peer.file
                            .as_serialized()
                            .map(|file| (peer.name.as_str(), file))
                    }),
                    source,
                    key,
                ));
            }
        }
    }
    ScopedResolution::SourceMissing
}

pub(super) fn candidate_to_scoped(candidate: CandidateMatch<'_>) -> ScopedResolution<'_> {
    match candidate {
        CandidateMatch::None => ScopedResolution::NoMatch,
        CandidateMatch::Found(file) => ScopedResolution::Found(file),
        CandidateMatch::Ambiguous => ScopedResolution::Ambiguous,
    }
}

pub(super) fn select_serialized_candidate<'a, I>(
    candidates: I,
    source: &SerializedFile,
    key: &ExternalMatchKey,
) -> CandidateMatch<'a>
where
    I: IntoIterator<Item = (&'a str, &'a SerializedFile)>,
{
    let mut exact = CandidateMatch::None;
    let mut basename = CandidateMatch::None;
    for (name, file) in candidates {
        if std::ptr::eq(file, source) {
            continue;
        }
        if key.relative.as_deref().is_some_and(|requested| {
            normalize_dependency_relative(name).as_deref() == Some(requested)
        }) {
            exact = exact.include(file);
        }
        if simplify_name(name) == key.basename {
            basename = basename.include(file);
        }
    }
    match exact {
        CandidateMatch::None => basename,
        CandidateMatch::Found(_) | CandidateMatch::Ambiguous => exact,
    }
}
