use super::*;

use crate::reader::ByteOrder;

use crate::value::{Field, UnityString, Value};

use crate::writer::Writer;

mod formats;
mod images;
mod pipeline;
mod writing;

fn asset(path: &str, data: &[u8]) -> ExportedAsset {
    ExportedAsset {
        relative_path: PathBuf::from(path),
        data: data.to_vec(),
        source_file: "memory".to_owned(),
        path_id: 1,
        class_id: 49,
    }
}

fn minimal_serialized_file() -> SerializedFile {
    serialized_file_with_objects(&[])
}

fn serialized_file_with_objects(classes: &[ClassIDType]) -> SerializedFile {
    let mut metadata = Writer::new(ByteOrder::Little);
    metadata.write_cstring("2022.3.62f2").unwrap();
    metadata.write_i32(13).unwrap();
    metadata.write_bool(false).unwrap();
    metadata.write_i32(classes.len() as i32).unwrap();
    for class in classes {
        metadata.write_i32(class.value()).unwrap();
        metadata.write_bool(false).unwrap();
        metadata.write_i16(-1).unwrap();
        metadata.write_zeros(16).unwrap();
    }
    metadata.write_i32(classes.len() as i32).unwrap();
    for index in 0..classes.len() {
        metadata.align(4).unwrap();
        metadata.write_i64(index as i64 + 1).unwrap();
        metadata.write_zeros(12).unwrap();
        metadata.write_i32(index as i32).unwrap();
    }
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
    SerializedFile::from_bytes(file.into_inner()).unwrap()
}
