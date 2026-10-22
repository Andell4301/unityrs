use crate::error::Error;
use crate::limits::Limits;
use std::path::PathBuf;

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
