use super::*;

#[test]
fn legacy_subprogram_blob_patches_gpu_program_indices() {
    let program_blob = build_program_blob(
        false,
        201_509_030,
        ShaderGpuProgramType::K_SHADER_GPU_PROGRAM_GL_LEGACY.value(),
        &["FOO"],
        &[],
        b"void main() {}",
    );
    let compressed = compress_block(&program_blob, Compression::Lz4).unwrap();
    let shader = object(vec![
        ("m_SubProgramBlob", Value::Bytes(compressed)),
        ("decompressedSize", Value::UInt(program_blob.len() as u64)),
        ("m_Script", string("GpuProgramIndex 0\n")),
    ]);
    let output = export_shader(&shader, &version(5, 3), &Limits::default()).unwrap();
    assert!(output.contains("Keywords { \"FOO\" }"));
    assert!(output.contains("\"void main() {}\"\n"));
    assert!(!output.contains("GpuProgramIndex"));
}

#[test]
fn both_program_table_layouts_and_local_keywords_parse() {
    let old = build_program_blob(false, 201_509_030, 1, &["OLD"], &[], b"old");
    let parsed_old = parse_shader_program(&old, &version(2019, 2), &Limits::default()).unwrap();
    assert_eq!(
        usize::try_from(parsed_old.entries[0].metadata[0]).unwrap(),
        old.len() - parsed_old.entries[0].offset
    );
    assert_eq!(parsed_old.sub_programs[0].local_keywords, None);

    let modern = build_program_blob(true, 201_806_140, 1, &["GLOBAL"], &["LOCAL"], b"modern");
    let parsed_modern =
        parse_shader_program(&modern, &version(2019, 3), &Limits::default()).unwrap();
    assert_eq!(
        parsed_modern.entries[0].metadata,
        vec![
            u32::try_from(modern.len() - parsed_modern.entries[0].offset).unwrap(),
            0x2222_2222
        ]
    );
    assert_eq!(
        parsed_modern.sub_programs[0].local_keywords,
        Some(vec![UnityString::from("LOCAL")])
    );
}

#[test]
fn program_export_text_varies_by_gpu_backend() {
    let limits = Limits::default();
    assert_eq!(
        program_with_code(15, b"DXBC")
            .sub_program(0)
            .unwrap()
            .export_text(&limits)
            .unwrap(),
        "\"// shader disassembly not supported on DXBC\""
    );
    assert_eq!(
        program_with_code(25, b"SPIR-V")
            .sub_program(0)
            .unwrap()
            .export_text(&limits)
            .unwrap(),
        "\"\""
    );
    assert_eq!(
        program_with_code(26, b"console text")
            .sub_program(0)
            .unwrap()
            .export_text(&limits)
            .unwrap(),
        "\"console text\""
    );
    assert!(
        program_with_code(31, b"ray")
            .sub_program(0)
            .unwrap()
            .export_text(&limits)
            .unwrap()
            .contains("not supported on 31")
    );

    let mut metal = Writer::new(ByteOrder::Little);
    metal.write_u32(0xf00d_cafe).unwrap();
    metal.write_i32(12).unwrap();
    metal.write_u32(0).unwrap();
    metal.write_cstring("entry").unwrap();
    metal.write_bytes(b"metal body").unwrap();
    assert_eq!(
        program_with_code(23, &metal.into_inner())
            .sub_program(0)
            .unwrap()
            .export_text(&limits)
            .unwrap(),
        "\"metal body\""
    );
}

#[test]
fn platform_selection_and_names_cover_supported_backends() {
    assert!(gpu_program_usable(ShaderCompilerPlatform(14), ShaderGpuProgramType(24)).unwrap());
    assert!(gpu_program_usable(ShaderCompilerPlatform(18), ShaderGpuProgramType(25)).unwrap());
    assert!(!gpu_program_usable(ShaderCompilerPlatform(0), ShaderGpuProgramType(15)).unwrap());
    assert!(gpu_program_usable(ShaderCompilerPlatform(20), ShaderGpuProgramType(30)).unwrap());
    assert!(gpu_program_usable(ShaderCompilerPlatform(3), ShaderGpuProgramType(26)).is_err());
    assert_eq!(platform_name(ShaderCompilerPlatform(20)), "xboxone+_d3d12");
    assert_eq!(platform_name(ShaderCompilerPlatform(999)), "unknown");
}

#[test]
fn malformed_offsets_lengths_and_output_limits_are_rejected() {
    let mut bad_table = Writer::new(ByteOrder::Little);
    bad_table.write_i32(1).unwrap();
    bad_table.write_u32(4).unwrap();
    bad_table.write_u32(0).unwrap();
    assert!(
        parse_shader_program(
            &bad_table.into_inner(),
            &version(2019, 2),
            &Limits::conservative()
        )
        .is_err()
    );

    let shader = object(vec![
        ("compressedBlob", Value::Bytes(vec![1, 2, 3])),
        ("platforms", array(vec![Value::Int(0)])),
        ("compressedLengths", array(vec![Value::UInt(8)])),
        ("decompressedLengths", array(vec![Value::UInt(8)])),
        ("offsets", array(vec![Value::UInt(1)])),
    ]);
    assert!(
        extract_compressed_programs(&shader, &version(2019, 3), &Limits::conservative()).is_err()
    );

    let missing_offset = object(vec![
        ("compressedBlob", Value::Bytes(Vec::new())),
        ("platforms", array(vec![Value::Int(0)])),
        ("compressedLengths", array(vec![Value::UInt(0)])),
        ("decompressedLengths", array(vec![Value::UInt(0)])),
        ("offsets", array(Vec::new())),
    ]);
    assert!(
        extract_compressed_programs(&missing_offset, &version(2019, 3), &Limits::conservative())
            .is_err()
    );

    let tiny_limits = Limits {
        max_decompressed_size: 8,
        ..Limits::conservative()
    };
    assert!(
        export_shader(
            &object(vec![("m_Script", string("long shader text"))]),
            &version(5, 2),
            &tiny_limits
        )
        .is_err()
    );
}

proptest! {
    #[test]
    fn arbitrary_program_blobs_return_without_panicking(data in prop::collection::vec(any::<u8>(), 0..512)) {
        let _ = parse_shader_program(&data, &version(2019, 3), &Limits::conservative());
    }
}
