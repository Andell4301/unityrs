use super::*;
use crate::compression::compress_block;
use crate::value::Field;
use crate::version::UnityVersionType;
use crate::writer::Writer;
use proptest::prelude::*;

fn version(major: u16, minor: u16) -> UnityVersion {
    UnityVersion::new(major, minor, 0, UnityVersionType::Final, 0)
}

fn object(fields: Vec<(&str, Value)>) -> Value {
    Value::Struct(
        fields
            .into_iter()
            .map(|(name, value)| Field::new(name, value))
            .collect(),
    )
}

fn string(value: &str) -> Value {
    Value::String(value.into())
}

fn array(values: Vec<Value>) -> Value {
    Value::Array(values)
}

fn shader_float(value: f32) -> Value {
    object(vec![("val", Value::Float32(value))])
}

fn bound_shader_float(value: f32, name: &str) -> Value {
    object(vec![("val", Value::Float32(value)), ("name", string(name))])
}

fn blend_state(
    source: Value,
    destination: Value,
    source_alpha: Value,
    destination_alpha: Value,
    operation: Value,
    operation_alpha: Value,
    color_mask: Value,
) -> Value {
    object(vec![
        ("srcBlend", source),
        ("destBlend", destination),
        ("srcBlendAlpha", source_alpha),
        ("destBlendAlpha", destination_alpha),
        ("blendOp", operation),
        ("blendOpAlpha", operation_alpha),
        ("colMask", color_mask),
    ])
}

fn stencil_state(pass: Value, fail: Value, z_fail: Value, comp: Value) -> Value {
    object(vec![
        ("pass", pass),
        ("fail", fail),
        ("zFail", z_fail),
        ("comp", comp),
    ])
}

fn minimal_state(extra: Vec<(&str, Value)>) -> Value {
    let mut fields = vec![
        ("m_Name", string("")),
        ("m_LOD", Value::Int(0)),
        ("m_Tags", tags(&[])),
        ("alphaToMask", shader_float(0.0)),
        ("zTest", shader_float(4.0)),
        ("zWrite", shader_float(1.0)),
        ("culling", shader_float(2.0)),
        ("offsetFactor", shader_float(0.0)),
        ("offsetUnits", shader_float(0.0)),
        ("lighting", Value::Bool(false)),
        ("gpuProgramID", Value::Int(0)),
    ];
    fields.extend(extra);
    object(fields)
}

fn tags(values: &[(&str, &str)]) -> Value {
    object(vec![(
        "tags",
        Value::Map(
            values
                .iter()
                .map(|(key, value)| (string(key), string(value)))
                .collect(),
        ),
    )])
}

fn state() -> Value {
    object(vec![
        ("m_Name", string("FORWARD")),
        ("m_LOD", Value::Int(100)),
        ("m_Tags", tags(&[("LightMode", "ForwardBase")])),
        ("alphaToMask", shader_float(1.0)),
        ("zClip", shader_float(0.0)),
        ("zTest", shader_float(2.0)),
        ("zWrite", shader_float(0.0)),
        ("culling", shader_float(1.0)),
        ("offsetFactor", shader_float(1.5)),
        ("offsetUnits", shader_float(-2.0)),
        ("lighting", Value::Bool(true)),
        ("gpuProgramID", Value::Int(77)),
    ])
}

fn program_stage(subprograms: Vec<Value>) -> Value {
    object(vec![("m_SubPrograms", array(subprograms))])
}

fn serialized_subprogram(blob: u64, program_type: i64, tier: i64) -> Value {
    object(vec![
        ("m_BlobIndex", Value::UInt(blob)),
        ("m_GpuProgramType", Value::Int(program_type)),
        ("m_ShaderHardwareTier", Value::Int(tier)),
    ])
}

fn property(
    name: &str,
    property_type: i64,
    defaults: [f32; 4],
    texture: Option<(&str, i64)>,
) -> Value {
    let mut fields = vec![
        ("m_Attributes", array(vec![string("Header(Test)")])),
        ("m_Name", string(name)),
        ("m_Description", string("Description")),
        ("m_Type", Value::Int(property_type)),
        ("m_DefValue_0_", Value::Float32(defaults[0])),
        ("m_DefValue_1_", Value::Float32(defaults[1])),
        ("m_DefValue_2_", Value::Float32(defaults[2])),
        ("m_DefValue_3_", Value::Float32(defaults[3])),
    ];
    if let Some((default_name, dimension)) = texture {
        fields.push((
            "m_DefTexture",
            object(vec![
                ("m_DefaultName", string(default_name)),
                ("m_TexDim", Value::Int(dimension)),
            ]),
        ));
    }
    object(fields)
}

fn parsed_form() -> Value {
    let use_pass = object(vec![
        (
            "m_Type",
            Value::Int(PassType::K_PASS_TYPE_USE.value() as i64),
        ),
        ("m_UseName", string("Other/FORWARD")),
    ]);
    let grab_pass = object(vec![
        (
            "m_Type",
            Value::Int(PassType::K_PASS_TYPE_GRAB.value() as i64),
        ),
        ("m_TextureName", string("_Grab")),
    ]);
    let normal_pass = object(vec![
        (
            "m_Type",
            Value::Int(PassType::K_PASS_TYPE_NORMAL.value() as i64),
        ),
        ("m_State", state()),
        (
            "progVertex",
            program_stage(vec![
                serialized_subprogram(0, 1, 0),
                serialized_subprogram(0, 1, 1),
            ]),
        ),
        ("progFragment", program_stage(Vec::new())),
        ("progGeometry", program_stage(Vec::new())),
        ("progHull", program_stage(Vec::new())),
        ("progDomain", program_stage(Vec::new())),
    ]);
    object(vec![
        ("m_Name", string("Synthetic/Test")),
        (
            "m_PropInfo",
            object(vec![(
                "m_Props",
                array(vec![
                    property("_Color", 0, [1.0, 0.5, 0.25, 1.0], None),
                    property("_Vector", 1, [1.0, 2.0, 3.0, 4.0], None),
                    property("_Float", 2, [1.0, 0.0, 0.0, 0.0], None),
                    property("_Range", 3, [0.5, -1.0, 2.0, 0.0], None),
                    property("_MainTex", 4, [0.0; 4], Some(("white", 2))),
                ]),
            )]),
        ),
        (
            "m_SubShaders",
            array(vec![object(vec![
                ("m_LOD", Value::Int(200)),
                ("m_Tags", tags(&[("Queue", "Geometry")])),
                ("m_Passes", array(vec![use_pass, grab_pass, normal_pass])),
            ])]),
        ),
        ("m_FallbackName", string("Diffuse")),
        ("m_CustomEditorName", string("Example.Editor")),
    ])
}

fn build_program_blob(
    modern_table: bool,
    subprogram_version: i32,
    program_type: i32,
    keywords: &[&str],
    local_keywords: &[&str],
    code: &[u8],
) -> Vec<u8> {
    let mut writer = Writer::new(ByteOrder::Little);
    writer.write_i32(1).unwrap();
    writer.write_u32(0).unwrap();
    writer.write_u32(0).unwrap();
    if modern_table {
        writer.write_u32(0x2222_2222).unwrap();
    }
    let offset = writer.position();
    writer.patch_u32(4, u32::try_from(offset).unwrap()).unwrap();
    writer.write_i32(subprogram_version).unwrap();
    writer.write_i32(program_type).unwrap();
    writer.write_bytes(&[0; 12]).unwrap();
    if subprogram_version >= 201_608_170 {
        writer.write_u32(0).unwrap();
    }
    writer
        .write_i32(i32::try_from(keywords.len()).unwrap())
        .unwrap();
    for keyword in keywords {
        writer.write_aligned_string(keyword).unwrap();
    }
    if (201_806_140..202_012_090).contains(&subprogram_version) {
        writer
            .write_i32(i32::try_from(local_keywords.len()).unwrap())
            .unwrap();
        for keyword in local_keywords {
            writer.write_aligned_string(keyword).unwrap();
        }
    }
    writer.write_byte_array(code).unwrap();
    writer.align(4).unwrap();
    let length = writer.position() - offset;
    writer.patch_u32(8, u32::try_from(length).unwrap()).unwrap();
    writer.into_inner()
}

fn program_with_code(program_type: i32, code: &[u8]) -> ShaderProgram {
    ShaderProgram {
        entries: vec![ShaderProgramEntry {
            offset: 0,
            metadata: Vec::new(),
        }],
        sub_programs: vec![ShaderSubProgram {
            version: 201_509_030,
            program_type: ShaderGpuProgramType(program_type),
            keywords: Vec::new(),
            local_keywords: None,
            program_code: code.to_vec(),
            parameter_blob: None,
        }],
    }
}

mod programs;

mod state;

mod modern;

mod export;
