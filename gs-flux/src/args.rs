//! Command-line arguments, and the typed [`Job`] they are turned into.

use crate::scratch::ScratchOptions;
use crate::streamed::StreamedParams;
use crate::validate::{
  parse_lod_input, parse_size, validate_dir, validate_input_path, validate_output_path,
};
use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "GS-Flux", version, about = "Convert gaussian splatting files")]
pub struct Params {
  /// Source file
  #[arg(value_parser = validate_input_path)]
  source_file: String,

  /// The target filename
  #[arg(value_parser = validate_output_path)]
  output_file: String,

  /// Output PLY variant (Valid only for .ply)
  #[arg(long, value_parser = ["ascii", "binary", "compressed"])]
  variant: Option<String>,

  /// SPZ version to write (required for .spz output; reading detects the version itself)
  #[arg(long, value_name = "N", value_parser = ["2", "3", "4"])]
  spz_version: Option<String>,

  /// Leave the all-zero nx, ny, nz columns out of PLY output (12 bytes less per splat). Some old
  /// tools built for the original 3DGS files expect them
  #[arg(long)]
  no_normals: bool,

  /// Keep splats that hold NaN or infinite values instead of dropping them. They cannot be drawn
  /// and some formats cannot store them, but this keeps the output a faithful copy
  #[arg(long)]
  keep_invalid: bool,

  /// SPZ v2/v3 gzip effort for .spz output, from 1 (fastest) to 9 (smallest file). SPZ v4 uses zstd and ignores it
  #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=9), default_value_t = 5)]
  spz_level: u32,

  /// KSPLAT compression level for .ksplat output: 0 is 32-bit floats, 1 uses 16-bit positions and
  /// half floats, 2 also stores SH in 8 bits. KSPLAT holds SH up to degree 2 and drops higher bands
  #[arg(long, value_name = "N", value_parser = ["0", "1", "2"], default_value = "0")]
  ksplat_level: String,

  /// SOG version to write for .sog output (reading detects it)
  #[arg(long, value_name = "N", value_parser = ["2", "3"], default_value = "3")]
  sog_version: String,

  /// Streamed SOG input: which LOD level to read (0 = most detailed). Use a `lod-meta.json` as the source
  #[arg(long, value_name = "N", default_value_t = 0)]
  lod: u32,

  /// Streamed SOG input: leave out the environment splats
  #[arg(long)]
  no_env: bool,

  /// Streamed SOG output: another LOD level, as LEVEL=FILE (repeatable). The SOURCE file is level 0.
  /// gs-flux never decimates: every level is a file you provide. Use a `lod-meta.json` as the output
  #[arg(long = "lod-input", value_name = "LEVEL=FILE", value_parser = parse_lod_input)]
  lod_inputs: Vec<(u32, String)>,

  /// Streamed SOG output: an environment (sky/background) file
  #[arg(long, value_name = "FILE", value_parser = validate_input_path)]
  env_input: Option<String>,

  /// Streamed SOG output strategy. fast: big chunks, quickest to build. balanced: default.
  /// quality: small chunks and a better SH palette, slowest. large-scene: for 100M+ splats
  #[arg(long, value_parser = ["fast", "balanced", "quality", "large-scene"], default_value = "balanced")]
  lod_preset: String,

  /// Streamed SOG output: split cells with more than this many splats (overrides the preset)
  #[arg(long, value_name = "N")]
  lod_chunk_count: Option<usize>,

  /// Streamed SOG output: split cells wider than this, in scene units (0 = off)
  #[arg(long, value_name = "UNITS")]
  lod_chunk_extent: Option<f32>,

  /// Streamed SOG output: never split cells with this many splats or fewer
  #[arg(long, value_name = "N")]
  lod_chunk_min: Option<usize>,

  /// Streamed SOG output: target splats per chunk file
  #[arg(long, value_name = "N")]
  lod_file_count: Option<usize>,

  /// SH palette effort for .sog output (overrides the preset's)
  #[arg(long, value_parser = ["fast", "balanced", "quality"])]
  sog_effort: Option<String>,

  /// Streamed SOG output: one SH palette entry per N splats in each chunk (replaces the
  /// effort's default of 16, 8 or 4). Larger N = smaller files
  #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
  sog_palette_ratio: Option<u32>,

  /// Print where the time went (per stage) when the conversion finishes
  #[arg(long)]
  timing: bool,

  /// Worker threads for the heavy steps (SOG export, LOD building). Default: all cores, up to 16
  #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=256))]
  threads: Option<u16>,

  /// Where splats are kept while converting: a temporary file (default, keeps RAM use low)
  /// or memory (faster for small files)
  #[arg(long, value_parser = ["file", "memory"], default_value = "file")]
  scratch: String,

  /// Folder for the temporary scratch file (default: the system temp folder)
  #[arg(long, value_name = "DIR", value_parser = validate_dir)]
  scratch_dir: Option<String>,

  /// Maximum scratch size, e.g. 512M, 8G, 1T (default: unlimited). The conversion fails when exceeded
  #[arg(long, value_name = "SIZE", value_parser = parse_size)]
  scratch_max: Option<u64>,
}

/// How the output file is written.
pub struct WriteSettings {
  /// PLY: `ascii`, `binary` or `compressed`.
  pub variant: Option<String>,
  /// SPZ: `2`, `3` or `4`, required for `.spz` output.
  pub spz_version: Option<String>,
  /// SOG: `2` or `3`.
  pub sog_version: String,
  /// SPZ v2 and v3: gzip effort, 1 to 9.
  pub spz_level: u32,
  /// KSPLAT: compression level `0`, `1` or `2`.
  pub ksplat_level: String,
  /// PLY: write the all-zero `nx ny nz` columns.
  pub normals: bool,
}

/// One conversion, fully described.
pub struct Job {
  pub source: String,
  pub output: String,
  pub threads: Option<usize>,
  pub timing: bool,
  pub write: WriteSettings,
  /// Keep splats with NaN or infinite values (the default drops them).
  pub keep_invalid: bool,
  pub streamed: StreamedParams,
  pub scratch: ScratchOptions,
}

impl Params {
  pub fn into_job(self) -> Job {
    Job {
      source: self.source_file,
      output: self.output_file,
      threads: self.threads.map(usize::from),
      timing: self.timing,
      keep_invalid: self.keep_invalid,
      write: WriteSettings {
        variant: self.variant,
        spz_version: self.spz_version,
        sog_version: self.sog_version,
        spz_level: self.spz_level,
        ksplat_level: self.ksplat_level,
        normals: !self.no_normals,
      },
      streamed: StreamedParams {
        lod: self.lod,
        include_env: !self.no_env,
        lod_inputs: self.lod_inputs,
        env_input: self.env_input,
        preset: self.lod_preset,
        count: self.lod_chunk_count,
        extent: self.lod_chunk_extent,
        min: self.lod_chunk_min,
        files: self.lod_file_count,
        effort: self.sog_effort,
        palette_ratio: self.sog_palette_ratio.map(|v| v as usize),
      },
      scratch: ScratchOptions {
        memory: self.scratch == "memory",
        dir: self.scratch_dir,
        max: self.scratch_max,
      },
    }
  }
}
