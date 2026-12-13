//! Streamed SOG (LOD) output: one input file per LOD level, written as a `lod-meta.json` folder.

use crate::scratch::{ScratchOptions, make_scratch};
use converter_core::formats::sog::streamed::{LodPreset, StreamedOptions};
use converter_core::formats::sog::{Effort, timing};
use converter_core::{ConversionError, Format, SplatScene, export_streamed_sog, import};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

/// Everything that only matters for streamed SOG input or output.
pub struct StreamedParams {
  /// Input: which LOD level to read.
  pub lod: u32,
  /// Input: include the environment splats.
  pub include_env: bool,
  /// Output: further LOD levels as (level, file). The source file is level 0.
  pub lod_inputs: Vec<(u32, String)>,
  pub env_input: Option<String>,
  pub preset: String,
  pub count: Option<usize>,
  pub extent: Option<f32>,
  pub min: Option<usize>,
  pub files: Option<usize>,
  pub effort: Option<String>,
  pub palette_ratio: Option<usize>,
}

pub fn effort_of(s: &str) -> Effort {
  match s {
    "fast" => Effort::Fast,
    "quality" => Effort::Quality,
    _ => Effort::Balanced,
  }
}

/// Read a whole scene from `path`, picking the format from its extension.
fn load(path: &str, scratch: &ScratchOptions) -> Result<SplatScene, ConversionError> {
  let ext = Path::new(path)
    .extension()
    .and_then(|e| e.to_str())
    .unwrap_or("");
  let format = Format::from_extension(ext).ok_or(ConversionError::UnsupportedFormat)?;
  import(
    BufReader::new(File::open(path)?),
    format,
    Some(make_scratch(scratch)?),
  )
}

/// The preset's settings with the explicit flags laid over them.
fn options(sp: &StreamedParams, sog_version: &str) -> Result<StreamedOptions, ConversionError> {
  let preset: LodPreset = sp
    .preset
    .parse()
    .map_err(|m: String| ConversionError::WriteError {
      format: "streamed SOG".to_string(),
      message: m,
    })?;
  let mut opts = StreamedOptions::preset(preset);
  opts.sog_version = sog_version.parse().unwrap_or(3);
  if let Some(v) = sp.count {
    opts.chunk_count = v;
  }
  if let Some(v) = sp.extent {
    opts.chunk_extent = v;
  }
  if let Some(v) = sp.min {
    opts.chunk_min = v;
  }
  if let Some(v) = sp.files {
    opts.file_count = v;
  }
  if let Some(e) = &sp.effort {
    opts.effort = effort_of(e);
  }
  opts.palette_ratio = sp.palette_ratio;
  Ok(opts)
}

/// Build the streamed SOG folder next to `output` (the path of its `lod-meta.json`) from the
/// level-0 `source` and the files in `sp.lod_inputs`.
pub fn convert_to_streamed(
  source: &str,
  output: &str,
  sp: &StreamedParams,
  sog_version: &str,
  scratch: &ScratchOptions,
) -> Result<(), ConversionError> {
  let opts = options(sp, sog_version)?;
  eprintln!(
    "streamed SOG: preset {}, chunk count {}, extent {}, min {}, file count {}",
    sp.preset, opts.chunk_count, opts.chunk_extent, opts.chunk_min, opts.file_count
  );
  let load_start = std::time::Instant::now();
  let mut scenes = vec![(0u32, load(source, scratch)?)];
  for (level, path) in &sp.lod_inputs {
    scenes.push((*level, load(path, scratch)?));
  }
  let env = sp
    .env_input
    .as_deref()
    .map(|p| load(p, scratch))
    .transpose()?;
  timing::add("loading (wall)", load_start.elapsed());
  let refs: Vec<(u32, &SplatScene)> = scenes.iter().map(|(l, s)| (*l, s)).collect();
  let dir = Path::new(output)
    .parent()
    .filter(|p| !p.as_os_str().is_empty())
    .unwrap_or(Path::new("."));
  export_streamed_sog(&refs, env.as_ref(), dir, &opts)
}
