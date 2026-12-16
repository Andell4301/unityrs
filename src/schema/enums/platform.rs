//! Build target, file, and serialized-property identifiers.

unity_numeric_type! {
    pub struct BuildTarget {
        UNKNOWN_PLATFORM = 3716 => "UnknownPlatform",
        DASHBOARD_WIDGET = 1 => "DashboardWidget",
        STANDALONE_OSX = 2 => "StandaloneOSX",
        STANDALONE_OSXPPC = 3 => "StandaloneOSXPPC",
        STANDALONE_OSX_INTEL = 4 => "StandaloneOSXIntel",
        STANDALONE_WINDOWS = 5 => "StandaloneWindows",
        WEB_PLAYER = 6 => "WebPlayer",
        WEB_PLAYER_STREAMED = 7 => "WebPlayerStreamed",
        WII = 8 => "Wii",
        I_OS = 9 => "iOS",
        PS3 = 10 => "PS3",
        XBOX360 = 11 => "XBOX360",
        STANDALONE_BROADCOM = 12 => "StandaloneBroadcom",
        ANDROID = 13 => "Android",
        STANDALONE_GLES_EMU = 14 => "StandaloneGLESEmu",
        STANDALONE_GLES20_EMU = 15 => "StandaloneGLES20Emu",
        NA_CL = 16 => "NaCl",
        STANDALONE_LINUX = 17 => "StandaloneLinux",
        FLASH_PLAYER = 18 => "FlashPlayer",
        STANDALONE_WINDOWS64 = 19 => "StandaloneWindows64",
        WEB_GL = 20 => "WebGL",
        WSA_PLAYER = 21 => "WSAPlayer",
        STANDALONE_LINUX64 = 24 => "StandaloneLinux64",
        STANDALONE_LINUX_UNIVERSAL = 25 => "StandaloneLinuxUniversal",
        WP8_PLAYER = 26 => "WP8Player",
        STANDALONE_OSX_INTEL64 = 27 => "StandaloneOSXIntel64",
        BLACK_BERRY = 28 => "BlackBerry",
        TIZEN = 29 => "Tizen",
        PSP2 = 30 => "PSP2",
        PS4 = 31 => "PS4",
        PSM = 32 => "PSM",
        XBOX_ONE = 33 => "XboxOne",
        SAMSUNG_TV = 34 => "SamsungTV",
        N3_DS = 35 => "N3DS",
        WII_U = 36 => "WiiU",
        TV_OS = 37 => "tvOS",
        SWITCH = 38 => "Switch",
        LUMIN = 39 => "Lumin",
        STADIA = 40 => "Stadia",
        LINUX_HEADLESS_SIMULATION = 41 => "LinuxHeadlessSimulation",
        GAME_CORE_XBOX_SERIES = 42 => "GameCoreXboxSeries",
        GAME_CORE_XBOX_ONE = 43 => "GameCoreXboxOne",
        PS5 = 44 => "PS5",
        EMBEDDED_LINUX = 45 => "EmbeddedLinux",
        QNX = 46 => "QNX",
        VISION_OS = 47 => "VisionOS",
        SWITCH2 = 48 => "Switch2",
        KEPLER = 49 => "Kepler",
        NO_TARGET = -2 => "NoTarget",
    }
}

unity_numeric_type! {
    pub struct FileType {
        ASSETS_FILE = 0 => "AssetsFile",
        BUNDLE_FILE = 1 => "BundleFile",
        WEB_FILE = 2 => "WebFile",
        RESOURCE_FILE = 9 => "ResourceFile",
        ZIP = 10 => "ZIP",
    }
}

unity_numeric_type! {
    pub struct SerializedPropertyType {
        K_COLOR = 0 => "kColor",
        K_VECTOR = 1 => "kVector",
        K_FLOAT = 2 => "kFloat",
        K_RANGE = 3 => "kRange",
        K_TEXTURE = 4 => "kTexture",
    }
}
