
# GS-Flux

<h3 align="center">A CLI tool for Gaussian Splatting file conversion.</h3>

`gs-flux` is a command-line utility for converting 3D Gaussian Splatting files between various formats, written in Rust for maximum performance and safety.

Supported formats: PLY (binary, ASCII and compressed), SPZ, SOG (also streamed LOD), KSPLAT, glTF (`.glb` with `KHR_gaussian_splatting`), SPLAT and CSV.


## Installation

### Pre-compiled Binaries

For a specific version, you can download a pre-compiled binary for your operating system from the [**GitHub Releases**](https://todo.com) page. Just download the archive, extract it, and place the `gs-flux` executable in a directory that is in your system's `PATH`.

## Usage

The basic command structure is `gs-flux <source_file> <output_file>`. The tool infers the format from the file extensions.

### Basic Conversion

Convert a `.ply` file to a `.splat` file:
```bash
gs-flux scene.ply scene.splat
```

Convert a `.spz` file back to a `.ply` file:
```bash
gs-flux input.spz output.ply
```

### Advanced Options

#### SPZ output needs a version

SPZ output must say which version to write, there is no default: `--spz-version 2|3|4`. Reading detects the version by itself.

```bash
gs-flux scene.ply scene.spz --spz-version 4
```

SPZ versions 2 and 3 are gzip files, and `--spz-level 1..9` (default 5) trades time for size: level 1 is the fastest, 9 the smallest, and levels above 5 only save a few percent more for much longer runs. Version 4 uses zstd and ignores it. Like the reference encoder, SPZ keeps 5 bits of each degree-1 SH value and 4 bits of the rest, and 12 fractional bits for positions (more for small scenes).

#### Invalid splats

Splats that hold a NaN anywhere, or an infinite position, scale, rotation or SH value, cannot be drawn and are dropped on reading, with a note on stderr. An infinite opacity is kept: it is just a fully opaque splat. `--keep-invalid` keeps everything.

#### SOG

`.sog` files (PlayCanvas SOG bundle) can be read and written. `--sog-version 2|3` picks the version to write (default 3).

The spherical harmonics (SH) are stored as a palette of shared entries, and that is where speed and quality trade off:

- `--sog-effort fast|balanced|quality` sets how hard the palette is fitted (training sample size and iterations) and how big it may be: one entry per 16, 8 or 4 splats, up to 65,536 entries for SOG v2 and 262,144 for v3. The palette is trained with visibility weights (opacity and size), so splats that show most get the most accurate entries. Works for single files and for streamed SOG.
- `--sog-palette-ratio N` overrides the palette size with one entry per `N` splats. A smaller palette means a smaller file and faster conversion, at the cost of SH accuracy, which depends on the scene.
- `--timing` prints where the time went when the conversion finishes (loading, planning, WebP encoding, palette fit and labelling). The stage times are per call and summed, so they can add up to more than the wall time.

```bash
gs-flux scene.ply scene.sog --sog-effort quality
gs-flux scene.ply scene.sog --sog-palette-ratio 100 --timing
```

The images are encoded with libwebp, the reference WebP encoder, which gives much smaller files than a pure-Rust encoder. The browser (WASM) build can't use it and uses a pure-Rust encoder, so `.sog` files from the web app are larger than the ones from the CLI and desktop app.

On one test scene (a 911,149-splat object with SH degree 3), measured as the weighted colour error of the palette against the source PLY (lower is better; it is in 8-bit colour levels), on a 16-core CPU with no GPU:

| | Time | Size | SH error |
| :--- | :--- | :--- | :--- |
| `--sog-effort balanced` | 10 s | 16.5 MB | 11.9 |
| `--sog-effort quality` | 48 s | 19.9 MB | 4.75 |
| `--sog-effort quality --sog-palette-ratio 3` | 54 s | 20.5 MB | 3.92 |

We have not compared rendered images, and other scenes may behave differently.

#### PLY normals

PLY output includes the all-zero `nx ny nz` columns of the original 3DGS files. `--no-normals` leaves them out, which makes the file 12 bytes smaller per splat. Most viewers don't need them; some old tools built for the original files may.

```bash
gs-flux scene.ksplat scene.ply --no-normals
```

#### KSPLAT

`.ksplat` files (the GaussianSplats3D format) can be read and written. `--ksplat-level 0|1|2` picks the compression level to write (the format has levels 0, 1 and 2) (default 0: 32-bit floats; 1: 16-bit positions and half floats; 2: also 8-bit SH). KSPLAT stores SH up to degree 2, so higher bands are dropped when writing.

```bash
gs-flux scene.ply scene.ksplat --ksplat-level 1
```

#### glTF (.glb)

`.glb` files with the `KHR_gaussian_splatting` extension can be read and written. SH is kept up to degree 3 (higher bands are dropped on write). glTF is Y-up and most splat files are Y-down, so the splats are rotated 180° about Z (the same frame other splat tools use for glTF) when converting to or from glTF; the rotation is exact and a round trip gives the same splats back. Node transforms with a rotation or a non-uniform scale are not read, and `.gltf` files with separate buffers are not supported.

```bash
gs-flux scene.ply scene.glb
gs-flux scene.glb scene.spz --spz-version 3
```

#### Streamed SOG (LOD)

Use a path ending in `lod-meta.json` as input or output. gs-flux never decimates: for output, the source file is LOD 0 (most detailed) and every other level is a file you provide.

```bash
# write: level 0 is the source, add more detailed-to-coarse levels yourself
gs-flux full.ply out/lod-meta.json --lod-input 1=half.ply --lod-input 2=quarter.ply --env-input sky.ply

# read one level (default 0), optionally without the environment
gs-flux out/lod-meta.json level1.ply --lod 1 --no-env
```

The output folder must not exist or must be empty. `--lod-preset` picks a strategy: `fast` (big chunks, quickest), `balanced` (default), `quality` (small chunks, best palette, slowest) or `large-scene` (100M+ splats). `--lod-chunk-count`, `--lod-chunk-extent`, `--lod-chunk-min` and `--lod-file-count` override single values; the effective values are printed. Preset numbers are starting points, not measured or copied from another tool. Streamed SOG is not available in the desktop app or the browser.

#### PLY Variant

By default, `.ply` files are written in the `binary` variant. Use the `--variant` flag to choose another one:

- `binary` (default): standard binary PLY.
- `ascii`: human-readable text PLY.
- `compressed`: PlayCanvas-style compressed PLY (chunked and quantized, much smaller). Compressed files are detected automatically when reading.

This option is **only valid for `.ply` output files**.

```bash
gs-flux scene.splat scene.ply --variant ascii
gs-flux scene.ply scene_small.ply --variant compressed
```

#### Scratch buffer (memory use)

While converting, the splats are kept in a **scratch buffer** instead of RAM, so even huge scenes need very little memory (a 99 MB PLY with 400k splats converts with ~12 MB of RAM). By default this is an automatic temporary file in your system temp folder; it is removed when the conversion ends, even if you press Ctrl-C.

- `--scratch <file|memory>`: `file` (default) or `memory`. Memory is a bit faster for small files but uses RAM proportional to the scene.
- `--scratch-dir <DIR>`: put the temporary file in this folder (useful to use a fast or large disk).
- `--scratch-max <SIZE>`: cap the scratch size, e.g. `512M`, `8G`, `1T` (powers of 1024). The conversion stops with an error if the limit is reached. Default: unlimited.

```bash
gs-flux huge.ply huge.spz --scratch-dir /mnt/big-disk --scratch-max 50G
gs-flux small.ply small.splat --scratch memory
```

#### Getting Help

You can always see all available options by running:
```bash
gs-flux --help
```

## Building from Source

If you want to build `gs-flux` from the source code:

1.  Clone the repository:
    ```bash
    git clone https://github.com/Splattr-app/gaussian-converter
    cd gs-flux
    ```
2.  Make sure a C compiler is installed (the SOG writer builds libwebp on desktop and CLI builds), then build the release binary:
    ```bash
    cargo build --release
    ```
3.  The executable will be located at `target/release/gs-flux`.

## Contributing

Contributions are welcome! Please feel free to open an issue to report a bug or suggest a feature, or submit a pull request with your improvements.
