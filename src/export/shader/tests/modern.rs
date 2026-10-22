use super::*;

#[test]
fn modern_compressed_shader_renders_parsed_form_and_platform_metadata() {
    let program_blob = build_program_blob(true, 202_012_090, 1, &[], &[], b"GLSL");
    let compressed = compress_block(&program_blob, Compression::Lz4).unwrap();
    let shader = object(vec![
        ("compressedBlob", Value::Bytes(compressed.clone())),
        ("platforms", array(vec![Value::Int(0)])),
        (
            "compressedLengths",
            array(vec![array(vec![Value::UInt(compressed.len() as u64)])]),
        ),
        (
            "decompressedLengths",
            array(vec![array(vec![Value::UInt(program_blob.len() as u64)])]),
        ),
        ("offsets", array(vec![array(vec![Value::UInt(0)])])),
        ("m_ParsedForm", parsed_form()),
    ]);
    let output = export_shader(&shader, &version(2019, 3), &Limits::default()).unwrap();
    assert!(output.contains("Shader \"Synthetic/Test\""));
    assert!(output.contains("_MainTex (\"Description\", 2D) = \"white\" { }"));
    assert!(output.contains(" UsePass \"Other/FORWARD\""));
    assert!(output.contains(" GrabPass {\n \"_Grab\""));
    assert!(output.contains(" ZClip Off"));
    assert!(output.contains(" ZTest Less"));
    assert!(output.contains("SubProgram \"openGL hw_tier00 \""));
    assert!(output.contains("SubProgram \"openGL hw_tier01 \""));
    assert!(output.contains("\"GLSL\""));
    assert!(output.contains("Fall back \"Diffuse\""));
    assert!(output.contains("CustomEditor \"Example.Editor\""));
}

#[test]
fn unity_2021_2_parameter_blobs_are_not_parsed_as_gpu_subprograms() {
    let mut blob = Writer::new(ByteOrder::Little);
    blob.write_i32(2).unwrap();
    for _ in 0..2 {
        blob.write_u32(0).unwrap();
        blob.write_u32(0).unwrap();
        blob.write_u32(0).unwrap();
    }

    let parameter_offset = blob.position();
    blob.write_i32(202_012_090).unwrap();
    blob.write_i32(2).unwrap();
    blob.write_bytes(&[0; 16]).unwrap();
    blob.write_i32(8).unwrap();
    blob.write_bytes(b"VGlobals").unwrap();
    let parameter_length = blob.position() - parameter_offset;

    let program_offset = blob.position();
    blob.write_i32(202_012_090).unwrap();
    blob.write_i32(ShaderGpuProgramType::K_SHADER_GPU_PROGRAM_METAL_VS.value())
        .unwrap();
    blob.write_bytes(&[0; 12]).unwrap();
    blob.write_u32(0).unwrap();
    blob.write_i32(0).unwrap();
    blob.write_byte_array(b"metal").unwrap();
    blob.align(4).unwrap();
    let program_length = blob.position() - program_offset;

    blob.patch_u32(4, u32::try_from(parameter_offset).unwrap())
        .unwrap();
    blob.patch_u32(8, u32::try_from(parameter_length).unwrap())
        .unwrap();
    blob.patch_u32(16, u32::try_from(program_offset).unwrap())
        .unwrap();
    blob.patch_u32(20, u32::try_from(program_length).unwrap())
        .unwrap();
    let program_blob = blob.into_inner();

    assert!(parse_shader_program(&program_blob, &version(2022, 3), &Limits::default()).is_err());

    let compressed = compress_block(&program_blob, Compression::Lz4).unwrap();
    let parsed_form = object(vec![(
        "m_SubShaders",
        array(vec![object(vec![(
            "m_Passes",
            array(vec![object(vec![(
                "progVertex",
                object(vec![(
                    "m_ParameterBlobIndices",
                    array(vec![array(vec![Value::UInt(0)])]),
                )]),
            )])]),
        )])]),
    )]);
    let shader = object(vec![
        ("compressedBlob", Value::Bytes(compressed.clone())),
        ("platforms", array(vec![Value::Int(14)])),
        (
            "compressedLengths",
            array(vec![array(vec![Value::UInt(compressed.len() as u64)])]),
        ),
        (
            "decompressedLengths",
            array(vec![array(vec![Value::UInt(program_blob.len() as u64)])]),
        ),
        ("offsets", array(vec![array(vec![Value::UInt(0)])])),
        ("m_ParsedForm", parsed_form),
    ]);

    let (_, programs) =
        extract_compressed_programs(&shader, &version(2022, 3), &Limits::default()).unwrap();
    assert_eq!(programs.len(), 1);
    assert_eq!(programs[0].sub_programs.len(), 2);
    assert_eq!(
        programs[0].sub_programs[0].parameter_blob.as_deref(),
        Some(&program_blob[parameter_offset..parameter_offset + parameter_length])
    );
    assert!(programs[0].sub_program(0).is_err());
    assert_eq!(programs[0].sub_program(1).unwrap().program_code, b"metal");
}

#[test]
fn modern_player_subprogram_mappings_preserve_pass_stage_and_group() {
    let mapping = |blob_index, program_type, keywords: &[u64]| {
        object(vec![
            ("m_BlobIndex", Value::UInt(blob_index)),
            (
                "m_KeywordIndices",
                array(keywords.iter().copied().map(Value::UInt).collect()),
            ),
            ("m_ShaderRequirements", Value::Int(33)),
            ("m_GpuProgramType", Value::Int(program_type)),
        ])
    };
    let vertex = object(vec![
        ("m_SubPrograms", array(Vec::new())),
        (
            "m_PlayerSubPrograms",
            array(vec![
                array(vec![mapping(1, 23, &[7, 9])]),
                array(Vec::new()),
            ]),
        ),
        (
            "m_ParameterBlobIndices",
            array(vec![array(vec![Value::UInt(0)]), array(Vec::new())]),
        ),
    ]);
    let fragment = object(vec![
        ("m_SubPrograms", array(Vec::new())),
        (
            "m_PlayerSubPrograms",
            array(vec![array(vec![mapping(3, 24, &[])]), array(Vec::new())]),
        ),
        (
            "m_ParameterBlobIndices",
            array(vec![array(vec![Value::UInt(2)]), array(Vec::new())]),
        ),
    ]);
    let shader = object(vec![(
        "m_ParsedForm",
        object(vec![(
            "m_SubShaders",
            array(vec![object(vec![(
                "m_Passes",
                array(vec![object(vec![
                    ("progVertex", vertex),
                    ("progFragment", fragment),
                ])]),
            )])]),
        )]),
    )]);

    let mappings =
        extract_player_subprograms(&shader, &version(2022, 3), &Limits::default()).unwrap();
    assert_eq!(mappings.len(), 2);
    assert_eq!(
        mappings[0],
        ShaderPlayerSubProgram {
            sub_shader_index: 0,
            pass_index: 0,
            stage: ShaderProgramStage::Vertex,
            group_index: 0,
            sub_program_index: 0,
            blob_index: 1,
            keyword_indices: vec![7, 9],
            shader_requirements: 33,
            gpu_program_type: ShaderGpuProgramType(23),
            parameter_blob_index: Some(0),
        }
    );
    assert_eq!(mappings[1].stage, ShaderProgramStage::Fragment);
    assert_eq!(mappings[1].blob_index, 3);
    assert_eq!(mappings[1].parameter_blob_index, Some(2));
    assert!(
        extract_player_subprograms(&shader, &version(2021, 1), &Limits::default())
            .unwrap()
            .is_empty()
    );
}
