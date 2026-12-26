use super::*;

use crate::bundle::BundleEntry;

use crate::filesystem::MemoryFileSystem;

use crate::reader::ByteOrder;

use crate::typetree::{Node, serialize};

use crate::value::Field;

use crate::web::{WebCompression, WebFileEntry};

use crate::writer::Writer;

use proptest::prelude::*;

use std::io::Write;

use std::sync::Mutex;

use std::time::{SystemTime, UNIX_EPOCH};

use zip::ZipWriter;

use zip::write::SimpleFileOptions;

mod archives;
mod dependencies;
mod dependency_aliases;
mod generation;
mod limits;
mod on_demand;
mod resolution;
mod saving;
mod source;
mod split_files;
mod streaming;
mod writable_cab;

fn minimal_v22() -> Vec<u8> {
    minimal_v22_with_version("2022.3.62f2")
}

fn minimal_v22_with_version(version: &str) -> Vec<u8> {
    let mut metadata = Writer::new(ByteOrder::Little);
    metadata.write_cstring(version).unwrap();
    metadata.write_i32(13).unwrap();
    metadata.write_bool(false).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_cstring("").unwrap();
    let metadata = metadata.into_inner();
    let unaligned_offset = 48 + metadata.len();
    let data_offset = (unaligned_offset + 15) & !15;

    let mut file = Writer::new(ByteOrder::Big);
    file.write_u32(0).unwrap();
    file.write_u32(0).unwrap();
    file.write_u32(22).unwrap();
    file.write_u32(0).unwrap();
    file.write_bool(false).unwrap();
    file.write_bytes(&[0; 3]).unwrap();
    file.write_u32(metadata.len() as u32).unwrap();
    file.write_i64(data_offset as i64).unwrap();
    file.write_i64(data_offset as i64).unwrap();
    file.write_i64(0).unwrap();
    file.write_bytes(&metadata).unwrap();
    file.write_bytes(&vec![0; data_offset - unaligned_offset])
        .unwrap();
    file.into_inner()
}

fn minimal_v22_with_externals(paths: &[&str]) -> Vec<u8> {
    let mut serialized = SerializedFile::from_bytes(minimal_v22()).unwrap();
    serialized.externals = paths
        .iter()
        .map(|path| FileIdentifier {
            temp_empty: Some("".into()),
            guid: Some([0; 16]),
            kind: Some(0),
            path: (*path).into(),
        })
        .collect();
    serialized.save().unwrap()
}

fn v22_with_typed_object(
    tree: TypeTree,
    value: Value,
    path_id: i64,
    externals: &[&str],
) -> Vec<u8> {
    let object_data = serialize(&value, ByteOrder::Little, &tree).unwrap();
    let tree_blob = crate::typetree::dump_blob(&tree, 22, ByteOrder::Little).unwrap();
    let mut metadata = Writer::new(ByteOrder::Little);
    metadata.write_cstring("2022.3.62f2").unwrap();
    metadata.write_i32(13).unwrap();
    metadata.write_bool(true).unwrap();
    metadata.write_i32(1).unwrap();
    metadata.write_i32(49).unwrap();
    metadata.write_bool(false).unwrap();
    metadata.write_i16(-1).unwrap();
    metadata.write_bytes(&[0; 16]).unwrap();
    metadata.write_bytes(&tree_blob).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(1).unwrap();
    metadata.align(4).unwrap();
    metadata.write_i64(path_id).unwrap();
    metadata.write_i64(0).unwrap();
    metadata.write_u32(object_data.len() as u32).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(externals.len() as i32).unwrap();
    for path in externals {
        metadata.write_cstring("").unwrap();
        metadata.write_bytes(&[0; 16]).unwrap();
        metadata.write_i32(0).unwrap();
        metadata.write_cstring(path).unwrap();
    }
    metadata.write_i32(0).unwrap();
    metadata.write_cstring("").unwrap();
    let metadata = metadata.into_inner();
    let unaligned_offset = 48 + metadata.len();
    let data_offset = (unaligned_offset + 15) & !15;
    let file_size = data_offset + object_data.len();

    let mut file = Writer::new(ByteOrder::Big);
    file.write_u32(0).unwrap();
    file.write_u32(0).unwrap();
    file.write_u32(22).unwrap();
    file.write_u32(0).unwrap();
    file.write_bool(false).unwrap();
    file.write_bytes(&[0; 3]).unwrap();
    file.write_u32(metadata.len() as u32).unwrap();
    file.write_i64(file_size as i64).unwrap();
    file.write_i64(data_offset as i64).unwrap();
    file.write_i64(0).unwrap();
    file.write_bytes(&metadata).unwrap();
    file.write_bytes(&vec![0; data_offset - unaligned_offset])
        .unwrap();
    file.write_bytes(&object_data).unwrap();
    file.into_inner()
}

fn v22_with_monobehaviour_and_script() -> (Vec<u8>, TypeTree) {
    let version = "2022.3.62f2";
    let base_monobehaviour =
        crate::tpk::lookup_type_tree(crate::enums::ClassIDType::MONO_BEHAVIOUR.value(), version)
            .unwrap()
            .unwrap();
    let mono_script =
        crate::tpk::lookup_type_tree(crate::enums::ClassIDType::MONO_SCRIPT.value(), version)
            .unwrap()
            .unwrap();
    let mut generated = base_monobehaviour.clone();
    let generated_root = generated.nodes.first_mut().unwrap();
    generated_root.set_type_name("Stats");
    generated_root.children.push(Node::new("int", "health"));

    let monobehaviour_value = Value::Struct(vec![
        Field::new("m_GameObject", PPtr::new(0, 0).to_value()),
        Field::new("m_Enabled", Value::UInt(1)),
        Field::new("m_Script", PPtr::new(0, 2).to_value()),
        Field::new("m_Name", Value::String("Stats component".into())),
        Field::new("health", Value::Int(42)),
    ]);
    let hash_node = mono_script
        .root()
        .unwrap()
        .children
        .iter()
        .find(|node| node.name_is("m_PropertiesHash"))
        .unwrap();
    let hash = Value::Struct(
        hash_node
            .children
            .iter()
            .map(|node| Field::new(UnityString::from_bytes(node.name_bytes()), Value::UInt(0)))
            .collect(),
    );
    let script_value = Value::Struct(vec![
        Field::new("m_Name", Value::String("Stats".into())),
        Field::new("m_ExecutionOrder", Value::Int(0)),
        Field::new("m_PropertiesHash", hash),
        Field::new("m_ClassName", Value::String("Stats".into())),
        Field::new("m_Namespace", Value::String("Game.Player".into())),
        Field::new("m_AssemblyName", Value::String("Assembly-CSharp".into())),
    ]);
    let monobehaviour_data =
        serialize(&monobehaviour_value, ByteOrder::Little, &generated).unwrap();
    let script_data = serialize(&script_value, ByteOrder::Little, &mono_script).unwrap();

    let mut object_data = Writer::new(ByteOrder::Little);
    object_data.write_bytes(&monobehaviour_data).unwrap();
    object_data.align(8).unwrap();
    let script_offset = object_data.len();
    object_data.write_bytes(&script_data).unwrap();
    let object_data = object_data.into_inner();

    let mut metadata = Writer::new(ByteOrder::Little);
    metadata.write_cstring(version).unwrap();
    metadata.write_i32(13).unwrap();
    metadata.write_bool(false).unwrap();
    metadata.write_i32(2).unwrap();
    metadata
        .write_i32(crate::enums::ClassIDType::MONO_BEHAVIOUR.value())
        .unwrap();
    metadata.write_bool(false).unwrap();
    metadata.write_i16(-1).unwrap();
    metadata.write_bytes(&[0; 16]).unwrap();
    metadata.write_bytes(&[0; 16]).unwrap();
    metadata
        .write_i32(crate::enums::ClassIDType::MONO_SCRIPT.value())
        .unwrap();
    metadata.write_bool(false).unwrap();
    metadata.write_i16(-1).unwrap();
    metadata.write_bytes(&[0; 16]).unwrap();
    metadata.write_i32(2).unwrap();
    metadata.align(4).unwrap();
    metadata.write_i64(1).unwrap();
    metadata.write_i64(0).unwrap();
    metadata
        .write_u32(u32::try_from(monobehaviour_data.len()).unwrap())
        .unwrap();
    metadata.write_i32(0).unwrap();
    metadata.align(4).unwrap();
    metadata.write_i64(2).unwrap();
    metadata
        .write_i64(i64::try_from(script_offset).unwrap())
        .unwrap();
    metadata
        .write_u32(u32::try_from(script_data.len()).unwrap())
        .unwrap();
    metadata.write_i32(1).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_i32(0).unwrap();
    metadata.write_cstring("").unwrap();
    let metadata = metadata.into_inner();
    let unaligned_offset = 48 + metadata.len();
    let data_offset = (unaligned_offset + 15) & !15;
    let file_size = data_offset + object_data.len();

    let mut file = Writer::new(ByteOrder::Big);
    file.write_u32(0).unwrap();
    file.write_u32(0).unwrap();
    file.write_u32(22).unwrap();
    file.write_u32(0).unwrap();
    file.write_bool(false).unwrap();
    file.write_bytes(&[0; 3]).unwrap();
    file.write_u32(u32::try_from(metadata.len()).unwrap())
        .unwrap();
    file.write_i64(i64::try_from(file_size).unwrap()).unwrap();
    file.write_i64(i64::try_from(data_offset).unwrap()).unwrap();
    file.write_i64(0).unwrap();
    file.write_bytes(&metadata).unwrap();
    file.write_bytes(&vec![0; data_offset - unaligned_offset])
        .unwrap();
    file.write_bytes(&object_data).unwrap();
    (file.into_inner(), generated)
}

fn scalar_object(path_id: i64) -> Vec<u8> {
    scalar_object_with_externals(path_id, &[])
}

fn scalar_object_with_externals(path_id: i64, externals: &[&str]) -> Vec<u8> {
    let mut root = Node::new("TestObject", "Base");
    root.children.push(Node::new("int", "m_Value"));
    v22_with_typed_object(
        TypeTree { nodes: vec![root] },
        Value::Struct(vec![Field::new("m_Value", Value::Int(7))]),
        path_id,
        externals,
    )
}

fn streamed_root(externals: &[&str], path: &str) -> Vec<u8> {
    let mut stream = Node::new("StreamingInfo", "m_Resource");
    stream.children.push(Node::new("string", "m_Source"));
    let mut root = Node::new("TestObject", "Base");
    root.children.push(stream);
    v22_with_typed_object(
        TypeTree { nodes: vec![root] },
        Value::Struct(vec![Field::new(
            "m_Resource",
            Value::Struct(vec![Field::new("m_Source", Value::String(path.into()))]),
        )]),
        1,
        externals,
    )
}

#[derive(Clone)]
struct CountingMemoryFileSystem {
    inner: MemoryFileSystem,
    reads: Arc<Mutex<Vec<String>>>,
}

impl CountingMemoryFileSystem {
    fn new(inner: MemoryFileSystem) -> Self {
        Self {
            inner,
            reads: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn reads(&self) -> Vec<String> {
        self.reads.lock().unwrap().clone()
    }
}

impl AssetFileSystem for CountingMemoryFileSystem {
    fn read(&self, path: &str, max_size: usize) -> Result<Option<Vec<u8>>> {
        self.reads.lock().unwrap().push(path.to_owned());
        self.inner.read(path, max_size)
    }

    fn list(&self, directory: &str, limits: Limits) -> Result<Vec<String>> {
        self.inner.list(directory, limits)
    }
}

struct TestDirectory {
    path: PathBuf,
}

impl TestDirectory {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "unityrs-dependencies-{label}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn bundle_bytes(entries: Vec<BundleEntry>) -> Vec<u8> {
    let mut bundle = UnityBundle::new_unityfs(7, "2022.3.62f2", "2022.3.62f2");
    bundle.entries = entries;
    bundle.save().unwrap()
}

fn web_bytes(path: &str, payload: Vec<u8>, compression: WebCompression) -> Vec<u8> {
    let web = WebFile::new(vec![WebFileEntry::new(path, payload)]);
    web.repack(compression).unwrap()
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut archive = ZipWriter::new(cursor);
    let options = SimpleFileOptions::default();
    for (name, data) in entries {
        archive.start_file(*name, options).unwrap();
        archive.write_all(data).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

proptest! {
    #[test]
    fn arbitrary_short_inputs_do_not_panic(data in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = detect_file_kind(&data, Some("fuzz.data"));
        let mut limits = Limits::conservative();
        limits.max_input_size = 1024;
        limits.max_decompressed_size = 4096;
        limits.max_collection_len = 64;
        limits.max_archive_entries = 64;
        let _ = Environment::from_named_bytes_with_limits("fuzz.data", data, limits);
    }
}
