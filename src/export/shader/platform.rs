//! GPU backend selection and ShaderLab enum names.

use super::{
    Error, Result, ShaderCompilerPlatform, ShaderGpuProgramType, TextureDimension,
    is_console_program,
};

pub fn gpu_program_usable(
    platform: ShaderCompilerPlatform,
    program_type: ShaderGpuProgramType,
) -> Result<bool> {
    let platform = platform.value();
    let program_type = program_type.value();
    let usable = match platform {
        0 => program_type == 1,
        1 => matches!(program_type, 9..=12),
        2 | 10..=12 | 16..=17 | 19..=20 => is_console_program(program_type),
        4 => matches!(program_type, 15..=22),
        5 => program_type == 5,
        8 => matches!(program_type, 13..=14),
        9 => matches!(program_type, 2..=4),
        14 => matches!(program_type, 23..=24),
        15 => matches!(program_type, 6..=8),
        18 => program_type == 25,
        3 | 6 | 7 | 13 | -1 => {
            return Err(Error::unsupported(format!(
                "shader compiler platform {platform}"
            )));
        }
        other => {
            return Err(Error::unsupported(format!(
                "shader compiler platform {other}"
            )));
        }
    };
    Ok(usable)
}

pub const fn platform_name(platform: ShaderCompilerPlatform) -> &'static str {
    match platform.0 {
        0 => "openGL",
        1 => "d3d9",
        2 => "xbox360",
        3 => "ps3",
        4 => "d3d11",
        5 => "gles",
        6 => "glesdesktop",
        7 => "flash",
        8 => "d3d11_9x",
        9 => "gles3",
        10 => "psp2",
        11 => "ps4",
        12 => "xboxone",
        13 => "psm",
        14 => "metal",
        15 => "glcore",
        16 => "n3ds",
        17 => "wiiu",
        18 => "vulkan",
        19 => "switch",
        20 => "xboxone+_d3d12",
        _ => "unknown",
    }
}

pub(super) fn texture_dimension_name(value: i32) -> Option<&'static str> {
    match value {
        value if value == TextureDimension::K_TEX_DIM_ANY.value() => Some("any"),
        value if value == TextureDimension::K_TEX_DIM2_D.value() => Some("2D"),
        value if value == TextureDimension::K_TEX_DIM3_D.value() => Some("3D"),
        value if value == TextureDimension::K_TEX_DIM_CUBE.value() => Some("Cube"),
        value if value == TextureDimension::K_TEX_DIM2_D_ARRAY.value() => Some("2DArray"),
        value if value == TextureDimension::K_TEX_DIM_CUBE_ARRAY.value() => Some("CubeArray"),
        _ => None,
    }
}

pub(super) fn comparison_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Off")
    } else if value == 1.0 {
        Some("Never")
    } else if value == 2.0 {
        Some("Less")
    } else if value == 3.0 {
        Some("Equal")
    } else if value == 4.0 {
        Some("LEqual")
    } else if value == 5.0 {
        Some("Greater")
    } else if value == 6.0 {
        Some("NotEqual")
    } else if value == 7.0 {
        Some("GEqual")
    } else if value == 8.0 {
        Some("Always")
    } else {
        None
    }
}

pub(super) fn stencil_operation_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Keep")
    } else if value == 1.0 {
        Some("Zero")
    } else if value == 2.0 {
        Some("Replace")
    } else if value == 3.0 {
        Some("IncrSat")
    } else if value == 4.0 {
        Some("DecrSat")
    } else if value == 5.0 {
        Some("Invert")
    } else if value == 6.0 {
        Some("IncrWrap")
    } else if value == 7.0 {
        Some("DecrWrap")
    } else {
        None
    }
}

pub(super) fn culling_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Off")
    } else if value == 1.0 {
        Some("Front")
    } else if value == 2.0 {
        Some("Back")
    } else {
        None
    }
}

pub(super) fn blend_factor_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Zero")
    } else if value == 1.0 {
        Some("One")
    } else if value == 2.0 {
        Some("DstColor")
    } else if value == 3.0 {
        Some("SrcColor")
    } else if value == 4.0 {
        Some("OneMinusDstColor")
    } else if value == 5.0 {
        Some("SrcAlpha")
    } else if value == 6.0 {
        Some("OneMinusSrcColor")
    } else if value == 7.0 {
        Some("DstAlpha")
    } else if value == 8.0 {
        Some("OneMinusDstAlpha")
    } else if value == 9.0 {
        Some("SrcAlphaSaturate")
    } else if value == 10.0 {
        Some("OneMinusSrcAlpha")
    } else {
        None
    }
}

pub(super) fn blend_operation_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("Add")
    } else if value == 1.0 {
        Some("Sub")
    } else if value == 2.0 {
        Some("RevSub")
    } else if value == 3.0 {
        Some("Min")
    } else if value == 4.0 {
        Some("Max")
    } else if value == 5.0 {
        Some("LogicalClear")
    } else if value == 6.0 {
        Some("LogicalSet")
    } else if value == 7.0 {
        Some("LogicalCopy")
    } else if value == 8.0 {
        Some("LogicalCopyInverted")
    } else if value == 9.0 {
        Some("LogicalNoop")
    } else if value == 10.0 {
        Some("LogicalInvert")
    } else if value == 11.0 {
        Some("LogicalAnd")
    } else if value == 12.0 {
        Some("LogicalNand")
    } else if value == 13.0 {
        Some("LogicalOr")
    } else if value == 14.0 {
        Some("LogicalNor")
    } else if value == 15.0 {
        Some("LogicalXor")
    } else if value == 16.0 {
        Some("LogicalEquiv")
    } else if value == 17.0 {
        Some("LogicalAndReverse")
    } else if value == 18.0 {
        Some("LogicalAndInverted")
    } else if value == 19.0 {
        Some("LogicalOrReverse")
    } else if value == 20.0 {
        Some("LogicalOrInverted")
    } else if value == 21.0 {
        Some("Multiply")
    } else if value == 22.0 {
        Some("Screen")
    } else if value == 23.0 {
        Some("Overlay")
    } else if value == 24.0 {
        Some("Darken")
    } else if value == 25.0 {
        Some("Lighten")
    } else if value == 26.0 {
        Some("ColorDodge")
    } else if value == 27.0 {
        Some("ColorBurn")
    } else if value == 28.0 {
        Some("HardLight")
    } else if value == 29.0 {
        Some("SoftLight")
    } else if value == 30.0 {
        Some("Difference")
    } else if value == 31.0 {
        Some("Exclusion")
    } else if value == 32.0 {
        Some("HSLHue")
    } else if value == 33.0 {
        Some("HSLSaturation")
    } else if value == 34.0 {
        Some("HSLColor")
    } else if value == 35.0 {
        Some("HSLLuminosity")
    } else {
        None
    }
}

pub(super) fn color_mask_name(value: f64) -> Option<&'static str> {
    if value == 0.0 {
        Some("0")
    } else if value == 1.0 {
        Some("A")
    } else if value == 2.0 {
        Some("B")
    } else if value == 3.0 {
        Some("BA")
    } else if value == 4.0 {
        Some("G")
    } else if value == 5.0 {
        Some("GA")
    } else if value == 6.0 {
        Some("GB")
    } else if value == 7.0 {
        Some("GBA")
    } else if value == 8.0 {
        Some("R")
    } else if value == 9.0 {
        Some("RA")
    } else if value == 10.0 {
        Some("RB")
    } else if value == 11.0 {
        Some("RBA")
    } else if value == 12.0 {
        Some("RG")
    } else if value == 13.0 {
        Some("RGA")
    } else if value == 14.0 {
        Some("RGB")
    } else if value == 15.0 {
        Some("RGBA")
    } else {
        None
    }
}
