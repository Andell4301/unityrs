# unityrs

Read, extract, edit and repack Unity's on-disk formats from Rust — no Unity Editor, no .NET runtime, no Python interpreter.

Games ship their content inside Unity's own containers: `*.bundle` and `*.unity3d` AssetBundles, `*.assets` and `CAB-*` SerializedFiles, `.resS` streamed resources, WebGL data archives. `unityrs` parses those containers, recovers each object's TypeTree schema, decodes the object graph into typed values, exports the common asset types to ordinary file formats, and writes the whole tree back out after you change something. It is a library and a single self-contained `unityrs` binary.

It began as a Rust port of [UnityPy](https://github.com/K0lb3/UnityPy), carried out with the help of OpenAI Codex, and borrows heavily from it — the container layouts, the TypeTree codec, the class database and the export conventions were all worked out there first.

MIT · Rust 2024 edition, MSRV 1.88 · library crate is `#![forbid(unsafe_code)]`

## Install

```toml
[dependencies]
unityrs = { git = "https://github.com/Andell4301/unityrs" }
image = "0.25"   # decoded textures come back as image::RgbaImage
```

```console
$ cargo install --git https://github.com/Andell4301/unityrs
```

## Command line

```
unityrs inspect SOURCE [--key HEX]
unityrs extract SOURCE OUTPUT_DIRECTORY [OPTIONS]
unityrs repack  SOURCE OUTPUT [--packer MODE] [--key HEX] [--overwrite]
```

`SOURCE` may be a file, a split file group, or a directory.

```console
$ unityrs inspect Bundles/characters.bundle
roots: 1
nodes: 3
asset files: 1
resources: 1
objects: 412
  AssetBundle: 1
  GameObject: 96
  Texture2D: 84
  ...

$ unityrs extract Bundles/characters.bundle out --path-id
wrote 388 files
```

Extraction writes each asset to the path its AssetBundle recorded. `--no-container` names outputs by asset name instead, `--path-id` appends each Unity path ID, `--unknown` exports unrecognised objects as TypeTree JSON, `--strict` stops on the first export error, and `--fmod-python EXE` routes FSB audio through an external decoder. `repack` rewrites a container with `--packer original`, `none`, `lz4`, `lz4hc` or `lzma`. The `lz4hc` preset writes Unity's codec-3 flags using the existing LZ4 encoder; it does not select a higher compression level.

## Library

### Walk the objects

```rust
use unityrs::enums::ClassIDType;
use unityrs::{Environment, Result};

fn main() -> Result<()> {
    let environment = Environment::load_eager("Bundles/characters.bundle")?;

    for (entry, object) in environment.object_refs() {
        let class = ClassIDType(object.class_id()).name().unwrap_or("UnknownType");
        // Reads only the schema prefix needed to reach m_Name.
        let name = object.peek_name()?.unwrap_or_default();
        println!(
            "{} {class} {} {}",
            entry.name,
            object.path_id(),
            name.to_string_lossy()
        );
    }
    Ok(())
}
```

`object_refs()` yields lazy handles; nothing is decoded until you ask. `peek_name()` reads just the prefix of the object up to `m_Name`, which makes "find the one asset I want" cheap on a bundle holding thousands. `Environment::load` reads only the path you name; `load_eager` also resolves sibling asset files, streamed resources and `.split0`/`.split1` groups from the same directory.

### Decode a texture

```rust
use unityrs::enums::ClassIDType;
use unityrs::{Environment, Result};

fn main() -> Result<()> {
    let environment = Environment::load_eager("Bundles/characters.bundle")?;
    let resources = environment.resource_store()?;  // resolves .resS-backed pixel data

    for (_entry, object) in environment.object_refs() {
        if object.class_id() != ClassIDType::TEXTURE2_D.value() {
            continue;
        }
        // Decompresses, de-swizzles if needed, and flips to top-left origin.
        let image = object.decode_texture2d(Some(&resources), true)?;
        println!("{}x{} RGBA", image.width(), image.height());
    }
    Ok(())
}
```

The result is an `image::RgbaImage`, so `image.save("out.png")` and the rest of the `image` ecosystem work directly. `ObjectRef` also offers `parse()` and `parse_value()` for the raw TypeTree, plus `as_mesh`, `as_audio_clip`, `as_font`, `as_mono_behaviour`, `as_game_object`, `export_shader` and `decode_texture2d_mipmaps`.

### Extract to disk

```rust
use unityrs::{Environment, ExtractOptions, Result, extract_assets_to_directory};

fn main() -> Result<()> {
    let environment = Environment::load_eager("Bundles/characters.bundle")?;

    let options = ExtractOptions {
        append_path_id: true,
        export_unknown_as_typetree: true,
        ..ExtractOptions::default()
    };

    // Streams each asset out as it is produced rather than holding
    // the whole export in memory.
    let report = extract_assets_to_directory(
        &environment,
        options,
        None,   // no external audio decoder
        "out",  // destination directory
        false,  // do not overwrite existing files
    )?;

    println!("wrote {} files", report.written.len());
    for failure in &report.failures {
        eprintln!(
            "{} (path id {}): {}",
            failure.source_file, failure.path_id, failure.message
        );
    }
    Ok(())
}
```

Use `extract_assets` to get the encoded bytes in memory instead, or `extract_assets_with_filter` to accept or reject objects by metadata before decoding and again once decoded data is available.

### Edit and write back

```rust
use unityrs::{Environment, Error, Result, Value};

fn main() -> Result<()> {
    let mut environment = Environment::load("Bundles/text.bundle")?;

    let file = environment
        .find_serialized_mut("CAB-8f0f2f0f1f1e1d1c")
        .ok_or_else(|| Error::parse("asset file not in bundle"))?;

    let mut value = file.read_object_value(1)?;
    value.set("m_Name", Value::String("renamed".into()));
    file.write_object_value(1, &value)?;

    std::fs::write("out.bundle", environment.save()?)?;
    Ok(())
}
```

Objects re-encode through their own TypeTree, so a write that does not fit the schema fails instead of producing a corrupt file. Unmodified files are written back from their original bytes, and strings that are not valid UTF-8 — which real bundles contain — keep theirs. `Environment::save` rebuilds the whole container tree, nested bundles, web archives and ZIPs included.

### Bound the parser

```rust
use unityrs::{Environment, Limits, Result};

fn main() -> Result<()> {
    let limits = Limits {
        max_input_size: 64 * 1024 * 1024,
        max_decompressed_size: 256 * 1024 * 1024,
        ..Limits::conservative()
    };

    let environment = Environment::load_with_limits("untrusted.bundle", limits)?;
    println!("{} roots", environment.entries.len());
    Ok(())
}
```

`Limits` is a plain struct of ten named ceilings — input size, decompressed size, string size, array length, collection length, TypeTree node count and depth, bundle blocks, bundle entries, archive entries. `Limits::default()` is `Limits::conservative()`, and every entry point has a `*_with_limits` counterpart, so working with trusted files means raising one named bound rather than disabling checking.

## Format support

| Container | Read | Write |
| --- | --- | --- |
| `UnityFS` bundles — stored, LZ4, LZ4HC, LZMA blocks, including v9 block offsets | yes | yes |
| Legacy `UnityWeb` / `UnityRaw`, pre-v6 streamed levels, v6 block-and-directory | yes | yes |
| `SerializedFile` (`.assets`, `CAB-*`, `level*`, `globalgamemanagers`), both byte orders, including v23 TypeTree records and v26 shared subtrees | yes | yes |
| `UnityWebData` / `TuanjieWebData` WebGL archives — raw, gzip, Brotli | yes | yes |
| ZIP (deflate, deflate64, bzip2, zstd), APKs, directories, split file groups | yes | yes |
| Unity China (UnityCN) encrypted bundles | with a key | as plain bundles |

Containers nest, and so does the reader: a bundle inside a WebData archive inside a ZIP loads as one `Environment`.

| Asset | Export |
| --- | --- |
| `Texture2D`, `Sprite` | PNG — atlas crop, packing rotation, tight-mesh masking, alpha merge, final flip |
| `Mesh` | Wavefront OBJ — vertex streams across Unity's format generations, compressed-mesh dequantization |
| `AudioClip` | WAV for FSB5 PCM and Vorbis; otherwise the raw payload |
| `Font` | `.ttf` or `.otf`, chosen from the `OTTO` signature |
| `Shader` | text — keyword and property tables plus per-platform subprograms |
| `MonoBehaviour` | JSON, or `.bin` when no schema resolves |
| `GameObject` | a directory grouping its components' exports |

A complete TypeTree codec sits under all of it: any object decodes into a `Value` tree and re-serializes through the same tree, preserving field order, duplicate names and alignment. For files built without type trees, an embedded TPK class database supplies built-in schemas by class ID and Unity version — 368 named Unity class IDs and 78 `TextureFormat` values are known. Bundles whose script schemas were stripped can be given their own through the `TypeTreeGenerator` trait, either from JSON you supply or from managed DLLs via a `TypeTreeGeneratorAPI` subprocess.

**Textures decode** from BC1–BC7, ETC1/ETC2, EAC, ATC, PVRTC, ASTC 4×4 through 12×12, Crunch, and the uncompressed integer, half and float layouts. ASTC HDR uses Arm `astcenc` with its HDR profile on little-endian x86-64 and AArch64 on Linux, macOS and Windows; other targets return `Error::Unsupported` for HDR formats. Switch textures are de-swizzled from block-linear order; Xbox 360 textures are byte-swapped. **Encoding** covers the uncompressed layouts everywhere, plus DXT, BC4/BC5/BC7, ETC1/ETC2 and every ASTC block size through vendored `etcpak`, `bc7enc_rdo` and Arm `astcenc` on little-endian x86-64 and AArch64.

## Parsing untrusted input

Asset bundles from the internet are attacker-controlled data, and every length, count, offset and nesting depth in the file decides how much memory the parser allocates. The parsing surface is treated as hostile throughout: allocation driven by file-supplied sizes goes through `try_reserve_exact` and surfaces as `Error::Allocation` rather than aborting; size and offset math uses `checked_add`/`try_from` and reports `Error::Overflow` naming the field; nested containers and nested TypeTrees are both depth-capped on read and on save.

Output paths get the same treatment. Extraction paths come from a bundle's `m_Container` table, so `..`, absolute paths and path prefixes are rejected, the output tree is validated component by component, and a symlink anywhere along it is refused. Where a decode path cannot guarantee correct bytes it returns `Error::Unsupported` rather than emitting plausible-looking garbage, and calls through the `AudioDecoder` boundary are wrapped in `catch_unwind` so a panic inside a third-party codec becomes an `Err`.

## Extension points

| Trait | Purpose |
| --- | --- |
| `AssetFileSystem` | Back an `Environment` with something other than local disk |
| `BundleCompressionCodec` | Handle a game's custom block compression by codec ID |
| `TextureEncoder` | Supply your own compressed-texture encoder |
| `AudioDecoder` | Supply your own audio backend |
| `AssetFilter` | Accept or reject objects during extraction |
| `ExternalResolver` | Control how `PPtr` cross-file references resolve |
| `TypeTreeGenerator` | Supply MonoBehaviour schemas from anywhere |

## Source organization

The implementation is grouped by responsibility:

```text
src/
  assets/    Audio, meshes, objects, sprites, textures and packed vectors
  formats/   Bundles, SerializedFiles, WebData, compression and encryption
  schema/    TypeTrees, class databases, generators, enums and values
  runtime/   Environment loading, dependencies, references and resources
  export/    Asset extraction, renderer exports and shader exports
  io/        Checked binary readers and writers
  cli/       Argument parsing, command dispatch and command implementations
  file.rs    The UnityFile format-detection entry point
  lib.rs     Public modules and compatibility reexports
```

Each component's `mod.rs` exposes its API; private child modules hold focused implementations such as parsing, writing, vertex decoding, shared TypeTrees or source discovery. Unit tests live beside their component, with larger suites divided by behavior under `tests/`.

Existing imports such as `unityrs::bundle::UnityBundle` and `unityrs::texture::parse_image_data` remain supported. The grouped paths, `unityrs::formats::bundle::UnityBundle` and `unityrs::assets::texture::parse_image_data`, refer to the same items. Add implementation code to the relevant subsystem and keep helper visibility within that component; separate parsing, writing and decoding when they evolve independently.

## Upstream tracking

UnityPy changes since the initial port were reviewed through [`417d595`](https://github.com/K0lb3/UnityPy/commit/417d59522a998fdee9a9c2b29fe35f3063222457) (October 5, 2026). The review starts at [`79dfc74`](https://github.com/K0lb3/UnityPy/commit/79dfc74), the last upstream commit before this repository's initial commit; its TPK checksum matches the embedded database.

The applicable updates add the newer SerializedFile and UnityFS layouts, the `lz4hc` preset, correct ASTC HDR endpoint decoding, and handling for meshes without indices. ZIP entries were already decompressed before parsing, and compression already handled exact chunk boundaries. The October TPK rebuild changes its creation timestamp and compressed representation; its schema data matches the embedded database.

## Building

```console
$ cargo build --release      # binary at target/release/unityrs
$ cargo test --all-features
```

The one feature, `audio-fsb5`, is on by default and pulls in `fsbex` and `vorbis_rs` for the built-in FSB5 decoder; the crate builds with `--no-default-features`. Compressed-texture encoding and ASTC HDR decoding are selected by target rather than by feature — little-endian x86-64 or AArch64 on Linux, macOS or Windows pulls in the native codec crates, and elsewhere `BuiltinTextureEncoder::is_available()` returns `false` while uncompressed formats still encode. The remaining format support is portable Rust and runs on either endianness.

Built on [`texture2ddecoder`](https://crates.io/crates/texture2ddecoder), [`fsbex`](https://crates.io/crates/fsbex), [`vorbis_rs`](https://crates.io/crates/vorbis_rs), [`image`](https://crates.io/crates/image), [`lz4_flex`](https://crates.io/crates/lz4_flex), [`lzma-rs`](https://crates.io/crates/lzma-rs), [`lzma-rust2`](https://crates.io/crates/lzma-rust2), [`flate2`](https://crates.io/crates/flate2), [`brotli`](https://crates.io/crates/brotli) and [`zip`](https://crates.io/crates/zip).

## License

MIT. See [LICENSE](LICENSE), which carries two copyright lines — this project's and UnityPy's — because a substantial part of the format-handling logic here is derived from that project.
