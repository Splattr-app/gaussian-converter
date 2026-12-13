# Gaussian splatting converter
This is a library to perform gaussian splatting conversions, written in Rust for maximum performance and safety, it serves as the core conversion engine for the [Splattr](https://splattr.app) ecosystem.

Version 2.0 is built to use **very little RAM**: splats are streamed through a **scratch buffer** that you choose (memory, a file on disk, or anything you implement), instead of being loaded into one giant in-memory structure.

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
  export(&scene, writer, Format::Spz)?;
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

### Memory use
Measured on a 99 MB PLY with 400,946 splats (SH degree 3), release build:

| | Peak RAM | Time |
| :--- | ---: | ---: |
| 1.x: PLY → compressed PLY | 3,666 MB | 10.6 s |
| 2.0: PLY → compressed PLY, in-memory scratch | 102 MB | 0.6 s |
| 2.0: PLY → compressed PLY, file scratch | 12 MB | 1.2 s |

With a file scratch buffer the RAM use stays roughly flat no matter how big the scene is. The compressed PLY exporter additionally keeps 16 bytes per splat in RAM for its spatial sort.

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
| **PLY** | `.ply` | ✅ | ✅ | `binary` (default), `ascii` and `compressed` variants on write; binary little/big endian, ASCII and compressed detected automatically on read. Any SH degree, any numeric property type. |
| **Compressed PLY** | `.ply` | ✅ | ✅ | [Playcanvas compressed ply format](https://blog.playcanvas.com/compressing-gaussian-splats/). Any SH degree. |
| **SOG** | `.ply` | ❌ | ❌ | Support is on the way. |
| **SPLAT** | `.splat` | ✅ | ✅ | No SH data in this format (degree 0). |
| **SPZ** | `.spz` | ✅ | ✅ | Reads v1 and v2, writes v2. SPZ v2 only supports SH up to degree 3, so higher degrees are truncated on export. v3 is not supported yet. |
| **CSV** | `.csv` | ✅ | ✅ | Useful for debugging or data analysis. Columns are matched by header name, in any order. Any SH degree. |

The SH degree is detected from the number of `f_rest_*` properties/columns (it must be a valid count: 0, 9, 24, 45, 72, 105, ...).

## Migrating from 1.x
The 2.0 API replaces the old in-memory `Scene` with `import` / `export` and a scratch buffer. The old `Scene`, `GaussianSplat`, `Importer` and `Exporter` are still in the crate while the CLI, desktop and WASM apps are being moved over, but they load everything into RAM and **will be removed**. New code should use `import` and `export`.

Notable behaviour changes:
- Exports use the real SH degree of the scene instead of always padding to degree 3, so files from low-degree sources are smaller.
- PLY values of any numeric type (`double`, `uchar`, `int`, ...) are now read correctly; 1.x silently read non-float values as `0`.
- Normals are not kept (they were always zero in practice); PLY and CSV exports write zeros for them.
- CSV import matches columns by name instead of by position.
