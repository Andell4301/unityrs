//! Help.

pub(super) fn print_help() {
    println!(
        "unityrs {version}\n\n\
         Usage:\n  \
         unityrs inspect SOURCE [--key HEX]\n  \
         unityrs extract SOURCE OUTPUT_DIRECTORY [OPTIONS]\n  \
         unityrs repack SOURCE OUTPUT [--packer MODE] [--key HEX] [--overwrite]\n\n\
         Extract options:\n  \
         --no-container  Export objects by name instead of AssetBundle paths\n  \
         --path-id       Append each Unity path ID to its filename\n  \
         --unknown       Export other TypeTrees as JSON (or raw .bin)\n  \
         --strict        Stop on the first object export error\n  \
         --fmod-python EXE  Decode FSB audio with fmod_toolkit via EXE\n  \
         --overwrite     Replace files and reuse paths for colliding assets\n\n\
         Repack options:\n  \
         --packer MODE   original, none, lz4, lz4hc, or lzma (default: parsed settings)\n  \
         --overwrite     Replace an existing output file\n\n\
         Shared options:\n  \
         --key HEX       128-bit Unity China AssetBundle key (32 hex digits)",
        version = env!("CARGO_PKG_VERSION")
    );
}
