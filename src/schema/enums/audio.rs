//! Audio container and compression identifiers.

unity_numeric_type! {
    pub struct AudioType {
        UNKNOWN = 0 => "UNKNOWN",
        ACC = 1 => "ACC",
        AIFF = 2 => "AIFF",
        IT = 10 => "IT",
        MOD = 12 => "MOD",
        MPEG = 13 => "MPEG",
        OGGVORBIS = 14 => "OGGVORBIS",
        S3_M = 17 => "S3M",
        WAV = 20 => "WAV",
        XM = 21 => "XM",
        XMA = 22 => "XMA",
        VAG = 23 => "VAG",
        AUDIOQUEUE = 24 => "AUDIOQUEUE",
    }
}

unity_numeric_type! {
    pub struct AudioCompressionFormat {
        PCM = 0 => "PCM",
        VORBIS = 1 => "Vorbis",
        ADPCM = 2 => "ADPCM",
        MP3 = 3 => "MP3",
        VAG = 4 => "VAG",
        HEVAG = 5 => "HEVAG",
        XMA = 6 => "XMA",
        AAC = 7 => "AAC",
        GCADPCM = 8 => "GCADPCM",
        ATRAC9 = 9 => "ATRAC9",
    }
}
