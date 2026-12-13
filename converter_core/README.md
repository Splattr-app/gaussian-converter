# Gaussian splatting converter
This is a library to perform gaussian splatting conversions, written in Rust for maximum performance and safety, it serves as the core conversion engine for the [Splattr](https://splattr.app) ecosystem.

Version 1.0 is built to use **very little RAM**: splats are streamed through a **scratch buffer** that you choose (memory, a file on disk, or anything you implement), instead of being loaded into one giant in-memory structure.

## How to use
Add the library to your `Cargo.toml`:

```toml
[dependencies]
converter_core = { git = "https://github.com/Splattr-app/gaussian-converter.git", package = "converter_core", rev = "<commit hash>" }
```

The whole public API is two functions, `import` and `export`:

```rust
use converter_core::{Format, export, import};
use std::{fs::File, io::{BufReader, BufWriter}};

fn main() -> Result<(), Box<dyn std::error::Error>> {
  let reader = BufReader::new(File::open("my_file.ply")?);
  let writer = BufWriter::new(File::create("my_file.spz")?);

  // `None` = keep the splats in memory
  let scene = import(reader, Format::Ply, None)?;
  export(&scene, writer, Format::SpzV3)?;
  Ok(())
}
```

### Using a scratch buffer
The third argument of `import` is the scratch buffer: the place where the splats are stored while converting. Pass one to keep RAM usage low on big scenes:

```rust
use converter_core::scratch::FileScratch;

// A temporary file that is deleted when the scene is dropped
let scene = import(reader, Format::Ply, Some(Box::new(FileScratch::temp()?)))?;

// A file at a location you choose, capped at 8 GiB
let scratch = FileScratch::create("/mnt/fast-disk/scratch.bin")?.max_size(8 << 30);
let scene = import(reader, Format::Ply, Some(Box::new(scratch)))?;
```

If the scratch buffer reaches its size limit the conversion stops with `ConversionError::ScratchFull`.

Built-in buffers:

| Buffer | Where the data lives |
| :--- | :--- |
| `MemScratch` | RAM (this is what `None` uses). `MemScratch::with_max_size(n)` adds a limit. |
| `FileScratch` | A file. `FileScratch::temp()` / `temp_in(dir)` make a self-deleting temp file, `FileScratch::create(path)` keeps the file. `.max_size(n)` adds a limit. |

You can also bring your own storage (network, a database, browser storage, ...) by implementing the `ScratchBuffer` trait, which is just random-access bytes:

```rust
pub trait ScratchBuffer {
  fn len(&self) -> u64;
  fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<()>;
  fn write_at(&mut self, off: u64, buf: &[u8]) -> std::io::Result<()>;
  fn set_len(&mut self, len: u64) -> std::io::Result<()>; // fail with ErrorKind::StorageFull when out of space
}
```

### Formats
`Format` is one of `Ply`, `PlyAscii`, `PlyCompressed`, `Splat`, `Csv`, `Spz`.

- On **import**, `Format::Ply` detects binary, ASCII and compressed PLY automatically.
- On **export**, `Format::Ply` writes binary PLY. Use `PlyAscii` or `PlyCompressed` for the other variants.
- `"compressed_ply".parse::<Format>()` and `Format::from_extension("spz")` are available for CLIs and UIs.

### Invalid splats
`import` returns the file's splats as they are. `SplatScene::remove_invalid()` drops the ones that cannot be drawn (a NaN anywhere, or an infinite position, scale, rotation or SH value) and returns how many it removed; it only rewrites the scratch buffer when there is something to drop. An infinite opacity is kept, since it just means fully opaque. `gs-flux` calls it for every conversion unless `--keep-invalid` is given.

### Memory use
Measured on a 99 MB PLY with 400,946 splats (SH degree 3), release build:

| | Peak RAM | Time |
| :--- | ---: | ---: |
| 0.x: PLY → compressed PLY | 3,666 MB | 10.6 s |
| 1.0: PLY → compressed PLY, in-memory scratch | 102 MB | 0.6 s |
| 1.0: PLY → compressed PLY, file scratch | 12 MB | 1.2 s |

With a file scratch buffer the RAM use stays roughly flat no matter how big the scene is. The compressed PLY exporter additionally keeps 16 bytes per splat in RAM for its spatial sort, and for scenes up to 16 million splats about 60 bytes per splat more, so that each chunk is read once.

## How It Works

This library is designed around a scalable **hourglass architecture**. Instead of writing direct, one-to-one converters for every possible format pair (e.g., PLY-to-SPZ, SPZ-to-PLY, etc.), all conversions pass through a common representation of the scene, which lives in the scratch buffer.

```mermaid
flowchart TD
    subgraph "Input Formats"
        A1[file.ply]
        A2[file.spz]
        A3[other_format.abc]
    end

    subgraph "The Core Engine"
        B(SplatStore in a ScratchBuffer<br/>memory / file / yours)
    end

    subgraph "Output Formats"
        C1[output.ply]
        C2[output.spz]
        C3[other_output.xyz]
    end

    A1 -->|import| B
    A2 -->|import| B
    A3 -->|import| B
    B -->|export| C1
    B -->|export| C2
    B -->|export| C3
```

### The Three Core Components

1. **Importers (The Top Funnel)**
  Each supported input format has a streaming importer. It reads the byte stream in small batches, decodes the splats and appends them to the store. It never holds the whole file (or the whole scene) in RAM.

2. **The `SplatStore` (The Narrow Waist of the Hourglass)**
  A sequence of splats saved in the scratch buffer. Every splat is a flat run of `f32` values with a fixed size, so it can be addressed by index in any byte storage:
  ```
  position[3]  scale[3] (log)  rotation[4] (w,x,y,z)  opacity (logit)  sh_dc[3]  sh_rest[3 * ((d+1)^2 - 1)]
  ```
  The **spherical harmonics degree `d` can be anything** (0, 1, 2, 3, 4, 5, ...). It is read from the source file, and the size of every splat follows from it, so low-degree scenes use less space (56 bytes per splat at degree 0, 236 at degree 3). `sh_rest` is stored coefficient-major (`[coefficient * 3 + channel]`), so converting between degrees is just truncating or zero-padding.

3. **Exporters (The Bottom Funnel)**
  An exporter reads the store back in chunks and writes the target format to the output stream. Formats that store fields in separate sections (SPZ, compressed PLY) make one sequential pass over the store per section.

`import` and `export` wrap all of this; the traits (`StreamImporter`, `StreamExporter`), `SplatStore` and `SplatBlock` are public if you need lower-level access.

## Supported Formats

| Format | Extension | Read Support | Write Support | Notes |
| :--- | :---: | :---: | :---: | :--- |
| **PLY** | `.ply` | ✅ | ✅ | `binary` (default), `ascii` and `compressed` variants on write; binary little/big endian, ASCII and compressed detected automatically on read. Any SH degree, any numeric property type. Written with the all-zero `nx ny nz` columns of the original 3DGS files; `export_with` and `ExportOptions { ply_normals: false }` leave them out (12 bytes less per splat). |
| **Compressed PLY** | `.ply` | ✅ | ✅ | [Playcanvas compressed ply format](https://blog.playcanvas.com/compressing-gaussian-splats/). Any SH degree. |
| **SOG** | `.sog` | ✅ | ✅ | [PlayCanvas SOG](https://developer.playcanvas.com/user-manual/gaussian-splatting/formats/sog-v2/) bundle (a ZIP of lossless WebP images). Reads v2 and v3; writes `sog_v2` or `sog_v3` (plain `sog` = v3). Any SH degree up to 3 (v2) or 4 (v3) is kept as a palette (visibility-weighted k-means, up to 65,536 entries for v2 and 262,144 for v3; `SogOptions` sets the effort and an optional palette size); SH that is all zero is not stored. Not kept: `extras`, `comments`, `blind` data, opacity above 1. `model: "2dgs"` files are rejected. Reading holds the compressed bundle and one set of images in memory. |
| **Streamed SOG** | `lod-meta.json` | ✅ | ✅ | Folder API only (`import_streamed_sog`, `export_streamed_sog`), not available on `import`/`export`. Reads one LOD level (0 = most detailed) plus the optional environment. Writing takes one scene per LOD level; **nothing is decimated**. Chunking is tuned with `StreamedOptions` / `LodPreset`. The index layout was written from the PlayCanvas page and has not been checked against files made by other tools. |
| **KSPLAT** | `.ksplat` | ✅ | ✅ | The compact format of [GaussianSplats3D](https://github.com/mkkellogg/GaussianSplats3D). Reads every compression level (0 = 32-bit floats, 1 = 16-bit positions and half floats, 2 = also 8-bit SH). Writes `ksplat` (level 0, also `ksplat_0`), `ksplat_1` or `ksplat_2`. **The format holds SH up to degree 2**: higher bands are dropped on write. Colour and opacity are 8 bits, and scale 0 reads back as a tiny splat. Reads and writes one section; multi-section files are read in full. |
| **glTF** | `.glb` | ✅ | ✅ | Binary glTF with the ratified [`KHR_gaussian_splatting`](https://github.com/KhronosGroup/glTF/tree/main/extensions/2.0/Khronos/KHR_gaussian_splatting) extension (`Format::Glb`, `glb`). SH up to degree 3 (higher bands are dropped on write). Written as one splat primitive with float32 attributes in a single interleaved buffer, plus a `COLOR_0` fallback so viewers without splat support show a point cloud. Read: the integer attribute types the extension allows, indexed primitives, several primitives, and node transforms that are a translation and a uniform scale. Not supported: sparse accessors, buffers outside the file, node rotations or non-uniform scales (apply them first), `.gltf` files, other kernels. glTF is Y-up and 3DGS files are Y-down, so splats are rotated 180° about Z (`x` and `y` flip, the frame other splat tools use for glTF) in both directions; this is exact, also for the SH, and a round trip gives the same splats. The `colorSpace` is not kept (written as `srgb_rec709_display`). Opacity is stored linear, so logits beyond ±13.8 saturate. Limited to 4 GiB of data per file. |
| **SPLAT** | `.splat` | ✅ | ✅ | No SH data in this format (degree 0). |
| **SPZ** | `.spz` | ✅ | ✅ | Reads v1 to v4 (`Format::Spz` detects the version). Writing always needs an explicit version: `spz_v2`, `spz_v3` or `spz_v4`; `Format::Spz` cannot be exported. v2 keeps SH up to degree 3, v3 and v4 up to degree 4. Like the reference encoder, SH is written with 5 bits (degree 1) or 4 bits (degrees 2 and 3) of each value, and positions use 12 fractional bits (more for scenes smaller than about 16 units). v2 and v3 are gzip files: `ExportOptions::spz_level` (1 to 9, default 5) trades time for size, and `SpzExporter::export_with_level` takes it directly. v4 uses a fast zstd encoder, so its files are larger than the reference's, and ignores the level. The v4 coordinate-system extension is ignored (the data is kept in the frame it is stored in, as for v1 to v3). |
| **CSV** | `.csv` | ✅ | ✅ | Useful for debugging or data analysis. Columns are matched by header name, in any order. Any SH degree. |

The SH degree is detected from the number of `f_rest_*` properties/columns (it must be a valid count: 0, 9, 24, 45, 72, 105, ...).

## Migrating from 0.x
1.0 is a breaking release compared to the 0.x versions. The in-memory `Scene` / `GaussianSplat` types and the `Importer` / `Exporter` traits are **gone**; they loaded the whole file into RAM. Use `import` and `export` instead:

```rust
// 0.x
let scene = PlyImporter::import(&mut reader)?;
SpzV2Exporter::export(&scene, &mut writer)?;

// 1.0
let scene = import(reader, Format::Ply, None)?;
export(&scene, writer, Format::SpzV2)?;
```

Notable behaviour changes:
- `Format::Spz` can no longer be exported: SPZ output needs an explicit version (`SpzV2`, `SpzV3` or `SpzV4`). 0.x always wrote v2.
- Exports use the real SH degree of the scene instead of always padding to degree 3, so files from low-degree sources are smaller.
- PLY values of any numeric type (`double`, `uchar`, `int`, ...) are now read correctly; 0.x silently read non-float values as `0`.
- Normals are not kept (they were always zero in practice); PLY and CSV exports write zeros for them.
- CSV import matches columns by name instead of by position.
- The `ply-rs`, `spz_rs`, `byteorder` and `rayon` dependencies are gone; `csv`, `flate2`, `thiserror`, `image-webp` (SOG images), `ruzstd` (SPZ v4) and `serde_json` (SOG metadata) remain. `image-webp` reads SOG images and, on `wasm32`, also writes them. On native targets the SOG writer encodes with libwebp through the `libwebp-sys` crate, which needs a C compiler to build and gives much smaller files; it is left out of the WebAssembly build. The rest is pure Rust.
