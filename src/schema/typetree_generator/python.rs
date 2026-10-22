//! Python TypeTreeGeneratorAPI bridge and normalized schema cache.

use super::process::run_generator_command_bounded;
use super::validation::{normalized_assembly_name, validate_script_identity, validate_tree_limits};
use super::{MonoScriptIdentity, TypeTreeGenerator};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::typetree::TypeTree;
use crate::value::UnityString;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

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
