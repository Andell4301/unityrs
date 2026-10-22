//! Shader passes, compiler platforms, and GPU program identifiers.

unity_numeric_type! {
    pub struct PassType {
        K_PASS_TYPE_NORMAL = 0 => "kPassTypeNormal",
        K_PASS_TYPE_USE = 1 => "kPassTypeUse",
        K_PASS_TYPE_GRAB = 2 => "kPassTypeGrab",
    }
}

unity_numeric_type! {
    pub struct ShaderCompilerPlatform {
        K_SHADER_COMP_PLATFORM_NONE = -1 => "kShaderCompPlatformNone",
        K_SHADER_COMP_PLATFORM_GL = 0 => "kShaderCompPlatformGL",
        K_SHADER_COMP_PLATFORM_D3_D9 = 1 => "kShaderCompPlatformD3D9",
        K_SHADER_COMP_PLATFORM_XBOX360 = 2 => "kShaderCompPlatformXbox360",
        K_SHADER_COMP_PLATFORM_PS3 = 3 => "kShaderCompPlatformPS3",
        K_SHADER_COMP_PLATFORM_D3_D11 = 4 => "kShaderCompPlatformD3D11",
        K_SHADER_COMP_PLATFORM_GLES20 = 5 => "kShaderCompPlatformGLES20",
        K_SHADER_COMP_PLATFORM_NA_CL = 6 => "kShaderCompPlatformNaCl",
        K_SHADER_COMP_PLATFORM_FLASH = 7 => "kShaderCompPlatformFlash",
        K_SHADER_COMP_PLATFORM_D3_D11_9X = 8 => "kShaderCompPlatformD3D11_9x",
        K_SHADER_COMP_PLATFORM_GLES3_PLUS = 9 => "kShaderCompPlatformGLES3Plus",
        K_SHADER_COMP_PLATFORM_PSP2 = 10 => "kShaderCompPlatformPSP2",
        K_SHADER_COMP_PLATFORM_PS4 = 11 => "kShaderCompPlatformPS4",
        K_SHADER_COMP_PLATFORM_XBOX_ONE = 12 => "kShaderCompPlatformXboxOne",
        K_SHADER_COMP_PLATFORM_PSM = 13 => "kShaderCompPlatformPSM",
        K_SHADER_COMP_PLATFORM_METAL = 14 => "kShaderCompPlatformMetal",
        K_SHADER_COMP_PLATFORM_OPEN_GL_CORE = 15 => "kShaderCompPlatformOpenGLCore",
        K_SHADER_COMP_PLATFORM_N3_DS = 16 => "kShaderCompPlatformN3DS",
        K_SHADER_COMP_PLATFORM_WII_U = 17 => "kShaderCompPlatformWiiU",
        K_SHADER_COMP_PLATFORM_VULKAN = 18 => "kShaderCompPlatformVulkan",
        K_SHADER_COMP_PLATFORM_SWITCH = 19 => "kShaderCompPlatformSwitch",
        K_SHADER_COMP_PLATFORM_XBOX_ONE_D3_D12 = 20 => "kShaderCompPlatformXboxOneD3D12",
    }
}

unity_numeric_type! {
    pub struct ShaderGpuProgramType {
        K_SHADER_GPU_PROGRAM_UNKNOWN = 0 => "kShaderGpuProgramUnknown",
        K_SHADER_GPU_PROGRAM_GL_LEGACY = 1 => "kShaderGpuProgramGLLegacy",
        K_SHADER_GPU_PROGRAM_GLES31_AEP = 2 => "kShaderGpuProgramGLES31AEP",
        K_SHADER_GPU_PROGRAM_GLES31 = 3 => "kShaderGpuProgramGLES31",
        K_SHADER_GPU_PROGRAM_GLES3 = 4 => "kShaderGpuProgramGLES3",
        K_SHADER_GPU_PROGRAM_GLES = 5 => "kShaderGpuProgramGLES",
        K_SHADER_GPU_PROGRAM_GL_CORE32 = 6 => "kShaderGpuProgramGLCore32",
        K_SHADER_GPU_PROGRAM_GL_CORE41 = 7 => "kShaderGpuProgramGLCore41",
        K_SHADER_GPU_PROGRAM_GL_CORE43 = 8 => "kShaderGpuProgramGLCore43",
        K_SHADER_GPU_PROGRAM_DX9_VERTEX_SM20 = 9 => "kShaderGpuProgramDX9VertexSM20",
        K_SHADER_GPU_PROGRAM_DX9_VERTEX_SM30 = 10 => "kShaderGpuProgramDX9VertexSM30",
        K_SHADER_GPU_PROGRAM_DX9_PIXEL_SM20 = 11 => "kShaderGpuProgramDX9PixelSM20",
        K_SHADER_GPU_PROGRAM_DX9_PIXEL_SM30 = 12 => "kShaderGpuProgramDX9PixelSM30",
        K_SHADER_GPU_PROGRAM_DX10_LEVEL9_VERTEX = 13 => "kShaderGpuProgramDX10Level9Vertex",
        K_SHADER_GPU_PROGRAM_DX10_LEVEL9_PIXEL = 14 => "kShaderGpuProgramDX10Level9Pixel",
        K_SHADER_GPU_PROGRAM_DX11_VERTEX_SM40 = 15 => "kShaderGpuProgramDX11VertexSM40",
        K_SHADER_GPU_PROGRAM_DX11_VERTEX_SM50 = 16 => "kShaderGpuProgramDX11VertexSM50",
        K_SHADER_GPU_PROGRAM_DX11_PIXEL_SM40 = 17 => "kShaderGpuProgramDX11PixelSM40",
        K_SHADER_GPU_PROGRAM_DX11_PIXEL_SM50 = 18 => "kShaderGpuProgramDX11PixelSM50",
        K_SHADER_GPU_PROGRAM_DX11_GEOMETRY_SM40 = 19 => "kShaderGpuProgramDX11GeometrySM40",
        K_SHADER_GPU_PROGRAM_DX11_GEOMETRY_SM50 = 20 => "kShaderGpuProgramDX11GeometrySM50",
        K_SHADER_GPU_PROGRAM_DX11_HULL_SM50 = 21 => "kShaderGpuProgramDX11HullSM50",
        K_SHADER_GPU_PROGRAM_DX11_DOMAIN_SM50 = 22 => "kShaderGpuProgramDX11DomainSM50",
        K_SHADER_GPU_PROGRAM_METAL_VS = 23 => "kShaderGpuProgramMetalVS",
        K_SHADER_GPU_PROGRAM_METAL_FS = 24 => "kShaderGpuProgramMetalFS",
        K_SHADER_GPU_PROGRAM_SPIRV = 25 => "kShaderGpuProgramSPIRV",
        K_SHADER_GPU_PROGRAM_CONSOLE_VS = 26 => "kShaderGpuProgramConsoleVS",
        K_SHADER_GPU_PROGRAM_CONSOLE_FS = 27 => "kShaderGpuProgramConsoleFS",
        K_SHADER_GPU_PROGRAM_CONSOLE_HS = 28 => "kShaderGpuProgramConsoleHS",
        K_SHADER_GPU_PROGRAM_CONSOLE_DS = 29 => "kShaderGpuProgramConsoleDS",
        K_SHADER_GPU_PROGRAM_CONSOLE_GS = 30 => "kShaderGpuProgramConsoleGS",
        K_SHADER_GPU_PROGRAM_RAY_TRACING = 31 => "kShaderGpuProgramRayTracing",
    }
}
