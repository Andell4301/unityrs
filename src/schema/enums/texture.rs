//! Texture formats, dimensions, and sprite packing identifiers.

unity_numeric_type! {
    pub struct SpriteMeshType {
        K_SPRITE_MESH_TYPE_FULL_RECT = 0 => "kSpriteMeshTypeFullRect",
        K_SPRITE_MESH_TYPE_TIGHT = 1 => "kSpriteMeshTypeTight",
    }
}

unity_numeric_type! {
    pub struct SpritePackingMode {
        K_SPM_TIGHT = 0 => "kSPMTight",
        K_SPM_RECTANGLE = 1 => "kSPMRectangle",
    }
}

unity_numeric_type! {
    pub struct SpritePackingRotation {
        K_SPR_NONE = 0 => "kSPRNone",
        K_SPR_FLIP_HORIZONTAL = 1 => "kSPRFlipHorizontal",
        K_SPR_FLIP_VERTICAL = 2 => "kSPRFlipVertical",
        K_SPR_ROTATE180 = 3 => "kSPRRotate180",
        K_SPR_ROTATE90 = 4 => "kSPRRotate90",
    }
}

unity_numeric_type! {
    pub struct TextureDimension {
        K_TEX_DIM_UNKNOWN = -1 => "kTexDimUnknown",
        K_TEX_DIM_NONE = 0 => "kTexDimNone",
        K_TEX_DIM_ANY = 1 => "kTexDimAny",
        K_TEX_DIM2_D = 2 => "kTexDim2D",
        K_TEX_DIM3_D = 3 => "kTexDim3D",
        K_TEX_DIM_CUBE = 4 => "kTexDimCUBE",
        K_TEX_DIM2_D_ARRAY = 5 => "kTexDim2DArray",
        K_TEX_DIM_CUBE_ARRAY = 6 => "kTexDimCubeArray",
        K_TEX_DIM_FORCE32_BIT = 2147483647 => "kTexDimForce32Bit",
    }
}

unity_numeric_type! {
    pub struct TextureFormat {
        ALPHA8 = 1 => "Alpha8",
        ARGB4444 = 2 => "ARGB4444",
        RGB24 = 3 => "RGB24",
        RGBA32 = 4 => "RGBA32",
        ARGB32 = 5 => "ARGB32",
        ARGB_FLOAT = 6 => "ARGBFloat",
        RGB565 = 7 => "RGB565",
        BGR24 = 8 => "BGR24",
        R16 = 9 => "R16",
        DXT1 = 10 => "DXT1",
        DXT3 = 11 => "DXT3",
        DXT5 = 12 => "DXT5",
        RGBA4444 = 13 => "RGBA4444",
        BGRA32 = 14 => "BGRA32",
        R_HALF = 15 => "RHalf",
        RG_HALF = 16 => "RGHalf",
        RGBA_HALF = 17 => "RGBAHalf",
        R_FLOAT = 18 => "RFloat",
        RG_FLOAT = 19 => "RGFloat",
        RGBA_FLOAT = 20 => "RGBAFloat",
        YUY2 = 21 => "YUY2",
        RGB9E5_FLOAT = 22 => "RGB9e5Float",
        RGB_FLOAT = 23 => "RGBFloat",
        BC6_H = 24 => "BC6H",
        BC7 = 25 => "BC7",
        BC4 = 26 => "BC4",
        BC5 = 27 => "BC5",
        DXT1_CRUNCHED = 28 => "DXT1Crunched",
        DXT5_CRUNCHED = 29 => "DXT5Crunched",
        PVRTC_RGB2 = 30 => "PVRTC_RGB2",
        PVRTC_RGBA2 = 31 => "PVRTC_RGBA2",
        PVRTC_RGB4 = 32 => "PVRTC_RGB4",
        PVRTC_RGBA4 = 33 => "PVRTC_RGBA4",
        ETC_RGB4 = 34 => "ETC_RGB4",
        ATC_RGB4 = 35 => "ATC_RGB4",
        ATC_RGBA8 = 36 => "ATC_RGBA8",
        EAC_R = 41 => "EAC_R",
        EAC_R_SIGNED = 42 => "EAC_R_SIGNED",
        EAC_RG = 43 => "EAC_RG",
        EAC_RG_SIGNED = 44 => "EAC_RG_SIGNED",
        ETC2_RGB = 45 => "ETC2_RGB",
        ETC2_RGBA1 = 46 => "ETC2_RGBA1",
        ETC2_RGBA8 = 47 => "ETC2_RGBA8",
        ASTC_RGB_4X4 = 48 => "ASTC_RGB_4x4",
        ASTC_RGB_5X5 = 49 => "ASTC_RGB_5x5",
        ASTC_RGB_6X6 = 50 => "ASTC_RGB_6x6",
        ASTC_RGB_8X8 = 51 => "ASTC_RGB_8x8",
        ASTC_RGB_10X10 = 52 => "ASTC_RGB_10x10",
        ASTC_RGB_12X12 = 53 => "ASTC_RGB_12x12",
        ASTC_RGBA_4X4 = 54 => "ASTC_RGBA_4x4",
        ASTC_RGBA_5X5 = 55 => "ASTC_RGBA_5x5",
        ASTC_RGBA_6X6 = 56 => "ASTC_RGBA_6x6",
        ASTC_RGBA_8X8 = 57 => "ASTC_RGBA_8x8",
        ASTC_RGBA_10X10 = 58 => "ASTC_RGBA_10x10",
        ASTC_RGBA_12X12 = 59 => "ASTC_RGBA_12x12",
        ETC_RGB4_3_DS = 60 => "ETC_RGB4_3DS",
        ETC_RGBA8_3_DS = 61 => "ETC_RGBA8_3DS",
        RG16 = 62 => "RG16",
        R8 = 63 => "R8",
        ETC_RGB4_CRUNCHED = 64 => "ETC_RGB4Crunched",
        ETC2_RGBA8_CRUNCHED = 65 => "ETC2_RGBA8Crunched",
        ASTC_HDR_4X4 = 66 => "ASTC_HDR_4x4",
        ASTC_HDR_5X5 = 67 => "ASTC_HDR_5x5",
        ASTC_HDR_6X6 = 68 => "ASTC_HDR_6x6",
        ASTC_HDR_8X8 = 69 => "ASTC_HDR_8x8",
        ASTC_HDR_10X10 = 70 => "ASTC_HDR_10x10",
        ASTC_HDR_12X12 = 71 => "ASTC_HDR_12x12",
        RG32 = 72 => "RG32",
        RGB48 = 73 => "RGB48",
        RGBA64 = 74 => "RGBA64",
        R8_SIGNED = 75 => "R8_SIGNED",
        RG16_SIGNED = 76 => "RG16_SIGNED",
        RGB24_SIGNED = 77 => "RGB24_SIGNED",
        RGBA32_SIGNED = 78 => "RGBA32_SIGNED",
        R16_SIGNED = 79 => "R16_SIGNED",
        RG32_SIGNED = 80 => "RG32_SIGNED",
        RGB48_SIGNED = 81 => "RGB48_SIGNED",
        RGBA64_SIGNED = 82 => "RGBA64_SIGNED",
    }
}
