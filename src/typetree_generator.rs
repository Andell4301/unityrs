//! MonoBehaviour TypeTree generation.
//!
//! Backends include an in-memory table and an explicit subprocess bridge to
//! `TypeTreeGeneratorAPI` for DLL and IL2CPP inspection.

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::typetree::TypeTree;
use crate::value::UnityString;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::thread;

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

/// Input source for the Python `TypeTreeGeneratorAPI` bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PythonGeneratorSource {
    GameRoot(PathBuf),
    DllDirectory(PathBuf),
    DllFiles(Vec<PathBuf>),
    Il2Cpp { binary: PathBuf, metadata: PathBuf },
}

/// Runs an installed Python `TypeTreeGeneratorAPI` package in a subprocess.
///
/// Results are cached by `(assembly, type)` because loading assemblies is
/// expensive.
#[derive(Debug)]
pub struct PythonTypeTreeGenerator {
    python: PathBuf,
    unity_version: String,
    source: PythonGeneratorSource,
    cache: Mutex<HashMap<(UnityString, UnityString), CachedPythonTypeTree>>,
}

#[derive(Debug, Clone)]
struct CachedPythonTypeTree {
    tree: Option<TypeTree>,
    output_size: usize,
}

impl PythonTypeTreeGenerator {
    pub fn from_game_root(unity_version: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        Self::new(unity_version, PythonGeneratorSource::GameRoot(root.into()))
    }

    pub fn from_dll_directory(
        unity_version: impl Into<String>,
        directory: impl Into<PathBuf>,
    ) -> Self {
        Self::new(
            unity_version,
            PythonGeneratorSource::DllDirectory(directory.into()),
        )
    }

    pub fn from_dll_files(unity_version: impl Into<String>, files: Vec<PathBuf>) -> Self {
        Self::new(unity_version, PythonGeneratorSource::DllFiles(files))
    }

    pub fn from_il2cpp_files(
        unity_version: impl Into<String>,
        binary: impl Into<PathBuf>,
        metadata: impl Into<PathBuf>,
    ) -> Self {
        Self::new(
            unity_version,
            PythonGeneratorSource::Il2Cpp {
                binary: binary.into(),
                metadata: metadata.into(),
            },
        )
    }

    pub fn new(unity_version: impl Into<String>, source: PythonGeneratorSource) -> Self {
        Self {
            python: PathBuf::from("python"),
            unity_version: unity_version.into(),
            source,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_python_executable(&mut self, executable: impl Into<PathBuf>) {
        self.python = executable.into();
        // Another interpreter may resolve a different package or backend.
        self.cache = Mutex::new(HashMap::new());
    }

    pub fn python_executable(&self) -> &Path {
        &self.python
    }

    pub fn unity_version(&self) -> &str {
        &self.unity_version
    }

    pub fn source(&self) -> &PythonGeneratorSource {
        &self.source
    }

    pub fn clear_cache(&self) -> Result<()> {
        self.cache
            .lock()
            .map_err(|_| Error::stream("TypeTree generator cache lock was poisoned"))?
            .clear();
        Ok(())
    }

    fn generate_uncached(
        &self,
        script: &MonoScriptIdentity,
        full_name: &UnityString,
        limits: &Limits,
    ) -> Result<CachedPythonTypeTree> {
        let assembly = script.assembly_name.to_string_lossy();
        let full_name_text = full_name.to_string_lossy();
        let mut command = Command::new(&self.python);
        command
            .arg("-c")
            .arg(PYTHON_TYPETREE_GENERATOR_SCRIPT)
            .arg(&self.unity_version)
            .arg(assembly.as_ref())
            .arg(full_name_text.as_ref());
        match &self.source {
            PythonGeneratorSource::GameRoot(root) => {
                command.arg("game").arg(root);
            }
            PythonGeneratorSource::DllDirectory(directory) => {
                command.arg("dll-dir").arg(directory);
            }
            PythonGeneratorSource::DllFiles(files) => {
                if files.len() > limits.max_collection_len {
                    return Err(Error::limit(
                        "TypeTree generator DLL file",
                        files.len(),
                        limits.max_collection_len,
                    ));
                }
                command.arg("dll-files");
                for file in files {
                    command.arg(file);
                }
            }
            PythonGeneratorSource::Il2Cpp { binary, metadata } => {
                command.arg("il2cpp").arg(binary).arg(metadata);
            }
        }
        let output = run_generator_command_bounded(&mut command, limits, &self.python)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let summary: String = stderr.chars().take(4096).collect();
            return Err(Error::stream(format!(
                "TypeTreeGeneratorAPI exited with {}: {summary}",
                output.status
            )));
        }
        let json = std::str::from_utf8(&output.stdout)
            .map_err(|error| {
                Error::parse(format!("TypeTree generator output is not UTF-8: {error}"))
            })?
            .trim();
        if json.is_empty() || json == "null" {
            return Ok(CachedPythonTypeTree {
                tree: None,
                output_size: output.stdout.len(),
            });
        }
        Ok(CachedPythonTypeTree {
            tree: Some(TypeTree::from_json_with_limits(json, limits)?),
            output_size: output.stdout.len(),
        })
    }
}

impl TypeTreeGenerator for PythonTypeTreeGenerator {
    fn generate(
        &self,
        _unity_version: &str,
        script: &MonoScriptIdentity,
        limits: &Limits,
    ) -> Result<Option<TypeTree>> {
        validate_script_identity(script, limits)?;
        let full_name = script.full_name_with_limits(limits)?;
        let key = (
            normalized_assembly_name(&script.assembly_name)?,
            full_name.clone(),
        );
        if let Some(cached) = self
            .cache
            .lock()
            .map_err(|_| Error::stream("TypeTree generator cache lock was poisoned"))?
            .get(&key)
            .cloned()
        {
            if cached.output_size > limits.max_input_size {
                return Err(Error::limit(
                    "TypeTree generator output",
                    cached.output_size,
                    limits.max_input_size,
                ));
            }
            if let Some(tree) = &cached.tree {
                validate_tree_limits(tree, limits)?;
            }
            return Ok(cached.tree);
        }
        let generated = self.generate_uncached(script, &full_name, limits)?;
        self.cache
            .lock()
            .map_err(|_| Error::stream("TypeTree generator cache lock was poisoned"))?
            .insert(key, generated.clone());
        Ok(generated.tree)
    }
}

struct GeneratorOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

enum PipeCapture {
    Stdout(Result<Vec<u8>>),
    Stderr(Result<Vec<u8>>),
}

fn run_generator_command_bounded(
    command: &mut Command,
    limits: &Limits,
    python: &Path,
) -> Result<GeneratorOutput> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        Error::stream(format!(
            "failed to start TypeTreeGeneratorAPI via {python:?}: {error}"
        ))
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::stream("TypeTree generator stdout pipe was not created"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::stream("TypeTree generator stderr pipe was not created"))?;
    let (sender, receiver) = mpsc::channel();

    let stdout_sender = sender.clone();
    let stdout_limit = limits.max_input_size;
    thread::spawn(move || {
        let result = read_pipe_bounded(stdout, stdout_limit, "TypeTree generator output");
        let _ = stdout_sender.send(PipeCapture::Stdout(result));
    });
    let stderr_limit = limits.max_string_size.min(64 * 1024);
    thread::spawn(move || {
        let result = read_pipe_bounded(stderr, stderr_limit, "TypeTree generator stderr");
        let _ = sender.send(PipeCapture::Stderr(result));
    });

    let mut captured_stdout = None;
    let mut captured_stderr = None;
    let mut first_error = None;
    for _ in 0..2 {
        let capture = match receiver.recv() {
            Ok(capture) => capture,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::stream(
                    "TypeTree generator output reader stopped unexpectedly",
                ));
            }
        };
        match capture {
            PipeCapture::Stdout(Ok(bytes)) => captured_stdout = Some(bytes),
            PipeCapture::Stderr(Ok(bytes)) => captured_stderr = Some(bytes),
            PipeCapture::Stdout(Err(error)) | PipeCapture::Stderr(Err(error)) => {
                if first_error.is_none() {
                    first_error = Some(error);
                    let _ = child.kill();
                }
            }
        }
    }
    let status = child.wait().map_err(|error| {
        Error::stream(format!("failed to wait for TypeTreeGeneratorAPI: {error}"))
    })?;
    if let Some(error) = first_error {
        return Err(error);
    }
    Ok(GeneratorOutput {
        status,
        stdout: captured_stdout.unwrap_or_default(),
        stderr: captured_stderr.unwrap_or_default(),
    })
}

fn read_pipe_bounded(mut pipe: impl Read, maximum: usize, kind: &'static str) -> Result<Vec<u8>> {
    let detection_limit = maximum.saturating_add(1);
    let mut output = Vec::new();
    output
        .try_reserve_exact(detection_limit.min(8192))
        .map_err(|_| Error::Allocation {
            kind,
            requested: detection_limit.min(8192),
        })?;
    let mut buffer = [0u8; 8192];
    loop {
        let remaining = detection_limit.saturating_sub(output.len());
        if remaining == 0 {
            return Err(Error::limit(kind, output.len(), maximum));
        }
        let read_length = remaining.min(buffer.len());
        let read = pipe
            .read(&mut buffer[..read_length])
            .map_err(|error| Error::stream(format!("failed to read {kind}: {error}")))?;
        if read == 0 {
            return Ok(output);
        }
        output.try_reserve(read).map_err(|_| Error::Allocation {
            kind,
            requested: output.len().saturating_add(read),
        })?;
        output.extend_from_slice(&buffer[..read]);
        if output.len() > maximum {
            return Err(Error::limit(kind, output.len(), maximum));
        }
    }
}

fn normalized_assembly_name(assembly: &UnityString) -> Result<UnityString> {
    if assembly.as_bytes().ends_with(b".dll") {
        return copy_unity_string(assembly.as_bytes(), "MonoScript assembly name");
    }
    let requested = assembly
        .len()
        .checked_add(4)
        .ok_or(Error::Overflow("MonoScript assembly name"))?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(requested)
        .map_err(|_| Error::Allocation {
            kind: "MonoScript assembly name",
            requested,
        })?;
    output.extend_from_slice(assembly.as_bytes());
    output.extend_from_slice(b".dll");
    Ok(UnityString::new(output))
}

fn copy_unity_string(bytes: &[u8], kind: &'static str) -> Result<UnityString> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(bytes.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: bytes.len(),
        })?;
    output.extend_from_slice(bytes);
    Ok(UnityString::new(output))
}

fn validate_script_identity(script: &MonoScriptIdentity, limits: &Limits) -> Result<()> {
    for (kind, length) in [
        ("MonoScript assembly name", script.assembly_name.len()),
        ("MonoScript namespace", script.namespace.len()),
        ("MonoScript class name", script.class_name.len()),
    ] {
        if length > limits.max_string_size {
            return Err(Error::limit(kind, length, limits.max_string_size));
        }
    }
    let suffix_length = if script.assembly_name.as_bytes().ends_with(b".dll") {
        0
    } else {
        4
    };
    let normalized_assembly_length = script
        .assembly_name
        .len()
        .checked_add(suffix_length)
        .ok_or(Error::Overflow("MonoScript assembly name"))?;
    if normalized_assembly_length > limits.max_string_size {
        return Err(Error::limit(
            "MonoScript assembly name",
            normalized_assembly_length,
            limits.max_string_size,
        ));
    }
    Ok(())
}

pub(crate) fn validate_tree_limits(tree: &TypeTree, limits: &Limits) -> Result<()> {
    if tree.nodes.len() > limits.max_type_tree_nodes {
        return Err(Error::limit(
            "generated TypeTree node",
            tree.nodes.len(),
            limits.max_type_tree_nodes,
        ));
    }
    let mut stack = Vec::new();
    stack
        .try_reserve_exact(tree.nodes.len())
        .map_err(|_| Error::Allocation {
            kind: "generated TypeTree traversal",
            requested: tree.nodes.len(),
        })?;
    stack.extend(tree.nodes.iter().map(|node| (node, 0usize)));
    let mut count = 0usize;
    while let Some((node, depth)) = stack.pop() {
        count = count
            .checked_add(1)
            .ok_or(Error::Overflow("generated TypeTree node count"))?;
        if count > limits.max_type_tree_nodes {
            return Err(Error::limit(
                "generated TypeTree node",
                count,
                limits.max_type_tree_nodes,
            ));
        }
        if depth > limits.max_type_tree_depth {
            return Err(Error::limit(
                "generated TypeTree depth",
                depth,
                limits.max_type_tree_depth,
            ));
        }
        for (kind, length) in [
            ("generated TypeTree type name", node.type_bytes().len()),
            ("generated TypeTree field name", node.name_bytes().len()),
        ] {
            if length > limits.max_string_size {
                return Err(Error::limit(kind, length, limits.max_string_size));
            }
        }
        if node.children.is_empty() {
            continue;
        }
        let projected = count
            .checked_add(stack.len())
            .and_then(|value| value.checked_add(node.children.len()))
            .ok_or(Error::Overflow("generated TypeTree node count"))?;
        if projected > limits.max_type_tree_nodes {
            return Err(Error::limit(
                "generated TypeTree node",
                projected,
                limits.max_type_tree_nodes,
            ));
        }
        let child_depth = depth
            .checked_add(1)
            .ok_or(Error::Overflow("generated TypeTree depth"))?;
        stack
            .try_reserve(node.children.len())
            .map_err(|_| Error::Allocation {
                kind: "generated TypeTree traversal",
                requested: stack.len().saturating_add(node.children.len()),
            })?;
        stack.extend(node.children.iter().map(|child| (child, child_depth)));
    }
    Ok(())
}

const PYTHON_TYPETREE_GENERATOR_SCRIPT: &str = r#"
import json
import os
import sys

from TypeTreeGeneratorAPI import TypeTreeGenerator

version, assembly, fullname, mode, *paths = sys.argv[1:]
generator = TypeTreeGenerator(version)

def load_dll(path):
    with open(path, 'rb') as stream:
        generator.load_dll(stream.read())

if mode == 'game':
    root = paths[0]
    root_files = os.listdir(root)
    data_dir = os.path.join(root, next(item for item in root_files if item.endswith('_Data')))
    if 'GameAssembly.dll' in root_files:
        with open(os.path.join(root, 'GameAssembly.dll'), 'rb') as stream:
            binary = stream.read()
        metadata_path = os.path.join(data_dir, 'il2cpp_data', 'Metadata', 'global-metadata.dat')
        with open(metadata_path, 'rb') as stream:
            metadata = stream.read()
        generator.load_il2cpp(binary, metadata)
    else:
        managed = os.path.join(data_dir, 'Managed')
        for name in os.listdir(managed):
            if name.endswith('.dll'):
                load_dll(os.path.join(managed, name))
elif mode == 'dll-dir':
    for name in os.listdir(paths[0]):
        if name.endswith('.dll'):
            load_dll(os.path.join(paths[0], name))
elif mode == 'dll-files':
    for path in paths:
        load_dll(path)
elif mode == 'il2cpp':
    with open(paths[0], 'rb') as stream:
        binary = stream.read()
    with open(paths[1], 'rb') as stream:
        metadata = stream.read()
    generator.load_il2cpp(binary, metadata)
else:
    raise ValueError(f'unknown generator source mode: {mode}')

if not assembly.endswith('.dll'):
    assembly += '.dll'
result = generator.get_nodes_as_json(assembly, fullname)
if isinstance(result, str):
    print(result)
else:
    print(json.dumps(result))
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::time::{SystemTime, UNIX_EPOCH};

    #[cfg(unix)]
    struct FakePython {
        directory: PathBuf,
        executable: PathBuf,
        log: PathBuf,
    }

    #[cfg(unix)]
    impl FakePython {
        fn new(name: &str, json: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let directory = std::env::temp_dir().join(format!(
                "unityrs-typetree-{name}-{}-{nonce}",
                std::process::id()
            ));
            fs::create_dir(&directory).unwrap();
            let executable = directory.join("python");
            let log = directory.join("calls.log");
            let script = format!(
                concat!(
                    "#!/bin/sh\n",
                    "shift 2\n",
                    "printf '%s' \"$1\" >> '{}'\n",
                    "shift\n",
                    "for argument in \"$@\"; do printf '|%s' \"$argument\" >> '{}'; done\n",
                    "printf '\\n' >> '{}'\n",
                    "printf '%s\\n' '{}'\n",
                ),
                log.display(),
                log.display(),
                log.display(),
                json
            );
            fs::write(&executable, script).unwrap();
            let mut permissions = fs::metadata(&executable).unwrap().permissions();
            permissions.set_mode(0o700);
            fs::set_permissions(&executable, permissions).unwrap();
            Self {
                directory,
                executable,
                log,
            }
        }

        fn calls(&self) -> Vec<String> {
            fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    #[cfg(unix)]
    impl Drop for FakePython {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    #[test]
    fn script_full_name_joins_namespace_and_class() {
        let script = MonoScriptIdentity::new("Assembly-CSharp", "Game.Player", "Stats");
        assert_eq!(script.full_name().as_bytes(), b"Game.Player.Stats");
        let root = MonoScriptIdentity::new("Assembly-CSharp", "", "Bootstrap");
        assert_eq!(root.full_name().as_bytes(), b"Bootstrap");
    }

    #[test]
    fn static_generator_accepts_json_schemas_and_dll_suffix() {
        let mut generator = StaticTypeTreeGenerator::new();
        generator
            .insert_json(
                "Assembly-CSharp.dll",
                "Game.Player",
                r#"[{"m_Level":0,"m_Type":"MonoBehaviour","m_Name":"Base"}]"#,
                &Limits::default(),
            )
            .unwrap();
        let script = MonoScriptIdentity::new("Assembly-CSharp", "Game", "Player");
        assert!(
            generator
                .generate("2022.3.0f1", &script, &Limits::default())
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn static_generator_accepts_dll_suffix_in_either_direction_and_enforces_limits() {
        let mut generator = StaticTypeTreeGenerator::new();
        generator
            .insert_json(
                "Assembly-CSharp",
                "Game.Player",
                r#"[
                    {"m_Level":0,"m_Type":"Player","m_Name":"Base"},
                    {"m_Level":1,"m_Type":"int","m_Name":"health"}
                ]"#,
                &Limits::default(),
            )
            .unwrap();
        let script = MonoScriptIdentity::new("Assembly-CSharp.dll", "Game", "Player");
        assert!(
            generator
                .generate("2022.3.0f1", &script, &Limits::default())
                .unwrap()
                .is_some()
        );

        let limits = Limits {
            max_type_tree_nodes: 1,
            ..Limits::default()
        };
        assert!(matches!(
            generator.generate("2022.3.0f1", &script, &limits),
            Err(Error::LimitExceeded { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn python_bridge_forwards_every_source_mode_and_caches_assembly_aliases() {
        let fake = FakePython::new(
            "sources",
            r#"[{"m_Type":"Stats","m_Name":"Base","m_Level":0,"m_MetaFlag":0}]"#,
        );
        let script = MonoScriptIdentity::new("Assembly-CSharp", "Game.Player", "Stats");
        let sources = [
            (
                PythonGeneratorSource::GameRoot(PathBuf::from("/game")),
                "2022.3.62f2|Assembly-CSharp|Game.Player.Stats|game|/game",
            ),
            (
                PythonGeneratorSource::DllDirectory(PathBuf::from("/managed")),
                "2022.3.62f2|Assembly-CSharp|Game.Player.Stats|dll-dir|/managed",
            ),
            (
                PythonGeneratorSource::DllFiles(vec![
                    PathBuf::from("/managed/A.dll"),
                    PathBuf::from("/managed/B.dll"),
                ]),
                concat!(
                    "2022.3.62f2|Assembly-CSharp|Game.Player.Stats|dll-files|",
                    "/managed/A.dll|/managed/B.dll"
                ),
            ),
            (
                PythonGeneratorSource::Il2Cpp {
                    binary: PathBuf::from("/game/GameAssembly.dll"),
                    metadata: PathBuf::from("/game/global-metadata.dat"),
                },
                concat!(
                    "2022.3.62f2|Assembly-CSharp|Game.Player.Stats|il2cpp|",
                    "/game/GameAssembly.dll|/game/global-metadata.dat"
                ),
            ),
        ];
        for (source, _) in &sources {
            let mut generator = PythonTypeTreeGenerator::new("2022.3.62f2", source.clone());
            generator.set_python_executable(&fake.executable);
            let tree = generator
                .generate("ignored-per-file-version", &script, &Limits::default())
                .unwrap()
                .unwrap();
            assert_eq!(tree.root().unwrap().type_name, "Stats");

            let alias = MonoScriptIdentity::new("Assembly-CSharp.dll", "Game.Player", "Stats");
            assert!(
                generator
                    .generate("ignored-per-file-version", &alias, &Limits::default())
                    .unwrap()
                    .is_some()
            );
        }
        assert_eq!(
            fake.calls(),
            sources
                .iter()
                .map(|(_, expected)| (*expected).to_owned())
                .collect::<Vec<_>>()
        );
    }

    #[cfg(unix)]
    #[test]
    fn python_bridge_revalidates_cached_trees_and_bounds_process_output() {
        let fake = FakePython::new(
            "limits",
            concat!(
                r#"[{"m_Type":"Stats","m_Name":"Base","m_Level":0,"m_MetaFlag":0},"#,
                r#"{"m_Type":"int","m_Name":"health","m_Level":1,"m_MetaFlag":0}]"#
            ),
        );
        let mut generator =
            PythonTypeTreeGenerator::from_dll_files("2022.3.62f2", vec![PathBuf::from("A.dll")]);
        generator.set_python_executable(&fake.executable);
        let script = MonoScriptIdentity::new("Assembly-CSharp", "Game", "Stats");
        generator
            .generate("2022.3.62f2", &script, &Limits::default())
            .unwrap();

        let node_limited = Limits {
            max_type_tree_nodes: 1,
            ..Limits::default()
        };
        assert!(matches!(
            generator.generate("2022.3.62f2", &script, &node_limited),
            Err(Error::LimitExceeded { .. })
        ));
        assert_eq!(fake.calls().len(), 1);

        let output_limited = Limits {
            max_input_size: 8,
            ..Limits::default()
        };
        assert!(matches!(
            generator.generate("2022.3.62f2", &script, &output_limited),
            Err(Error::LimitExceeded { .. })
        ));
        assert_eq!(fake.calls().len(), 1);

        generator.clear_cache().unwrap();
        assert!(matches!(
            generator.generate("2022.3.62f2", &script, &output_limited),
            Err(Error::LimitExceeded { .. })
        ));
        assert_eq!(fake.calls().len(), 2);
    }

    #[test]
    #[ignore = "requires TypeTreeGeneratorAPI and a caller-provided managed DLL"]
    fn python_bridge_accepts_real_typetree_generator_api_json() {
        let python = std::env::var_os("UNITYRS_TYPETREE_PYTHON")
            .expect("set UNITYRS_TYPETREE_PYTHON to a Python with TypeTreeGeneratorAPI 0.0.10");
        let dll = std::env::var_os("UNITYRS_TYPETREE_TEST_DLL")
            .expect("set UNITYRS_TYPETREE_TEST_DLL to a managed mscorlib.dll");
        let mut generator =
            PythonTypeTreeGenerator::from_dll_files("2022.3.62f2", vec![PathBuf::from(dll)]);
        generator.set_python_executable(python);
        let script = MonoScriptIdentity::new("mscorlib.dll", "System", "Version");
        let tree = generator
            .generate("2022.3.62f2", &script, &Limits::default())
            .unwrap()
            .unwrap();
        let root = tree.root().unwrap();
        assert_eq!(root.type_name, "Version");
        assert!(root.children.iter().any(|node| node.name_is("m_Script")));
    }
}
