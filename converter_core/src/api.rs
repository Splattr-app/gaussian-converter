//! The public conversion API: two functions, [`import`] and [`export`].
//!
//! ```no_run
//! use converter_core::{Format, export, import, scratch::FileScratch};
//! # fn main() -> Result<(), converter_core::ConversionError> {
//! let input = std::fs::File::open("scene.ply")?;
//! // `None` keeps splats in memory; pass a scratch buffer to keep RAM use flat on huge scenes.
//! let scene = import(input, Format::Ply, Some(Box::new(FileScratch::temp()?)))?;
//! export(&scene, std::fs::File::create("scene.spz")?, Format::Spz)?;
//! # Ok(()) }
//! ```

use crate::formats::csv::{CsvExporter, CsvImporter};
use crate::formats::ply::{PlyASCIIExporter, PlyBinaryExporter, PlyCompressedExporter, PlyImporter};
use crate::formats::splat::{SplatExporter, SplatImporter};
use crate::formats::spz::{SpzImporter, SpzV2Exporter};
use crate::scratch::{MemScratch, ScratchBuffer};
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter, StreamImporter};
use std::str::FromStr;

/// A file format. For [`import`], [`Format::Ply`] auto-detects binary, ASCII and compressed PLY.
/// For [`export`] it writes binary PLY; use [`Format::PlyAscii`] or [`Format::PlyCompressed`]
/// for the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
  Ply,
  PlyAscii,
  PlyCompressed,
  Splat,
  Csv,
  Spz,
}

impl Format {
  /// Guess from a file extension (without the dot), e.g. `"ply"`, `"spz"`.
  pub fn from_extension(ext: &str) -> Option<Self> {
    Some(match ext.to_ascii_lowercase().as_str() {
      "ply" => Self::Ply,
      "splat" => Self::Splat,
      "csv" => Self::Csv,
      "spz" => Self::Spz,
      _ => return None,
    })
  }
}

impl FromStr for Format {
  type Err = ConversionError;
  /// Accepts `ply`, `binary_ply`, `ascii_ply`, `compressed_ply`, `splat`, `csv`, `spz`, `spz_v2`.
  fn from_str(s: &str) -> Result<Self, Self::Err> {
    Ok(match s.to_ascii_lowercase().as_str() {
      "ply" | "binary_ply" => Self::Ply,
      "ascii_ply" | "ply_ascii" => Self::PlyAscii,
      "compressed_ply" | "ply_compressed" => Self::PlyCompressed,
      "splat" => Self::Splat,
      "csv" => Self::Csv,
      "spz" | "spz_v2" => Self::Spz,
      _ => return Err(ConversionError::UnsupportedFormat),
    })
  }
}

/// A loaded set of gaussian splats. The data lives in the scratch buffer given to [`import`].
pub struct SplatScene {
  store: SplatStore<Box<dyn ScratchBuffer>>,
}

impl SplatScene {
  /// Number of splats.
  pub fn len(&self) -> u64 {
    self.store.len()
  }
  pub fn is_empty(&self) -> bool {
    self.store.is_empty()
  }
  /// Spherical-harmonics degree of the stored splats.
  pub fn sh_degree(&self) -> u32 {
    self.store.sh_degree()
  }
  /// Low-level access to the underlying store.
  pub fn store(&self) -> &SplatStore<Box<dyn ScratchBuffer>> {
    &self.store
  }
}

/// Read a scene from `reader`. `scratch` is where the splats are kept while converting:
/// `None` uses memory; pass e.g. a [`crate::scratch::FileScratch`] (or your own
/// [`ScratchBuffer`]) to spill to disk or anywhere else.
pub fn import<R: std::io::Read>(
  reader: R,
  format: Format,
  scratch: Option<Box<dyn ScratchBuffer>>,
) -> Result<SplatScene, ConversionError> {
  let scratch = scratch.unwrap_or_else(|| Box::new(MemScratch::new()));
  let store = match format {
    Format::Ply | Format::PlyAscii | Format::PlyCompressed => PlyImporter::import_splats(reader, scratch)?,
    Format::Splat => SplatImporter::import_splats(reader, scratch)?,
    Format::Csv => CsvImporter::import_splats(reader, scratch)?,
    Format::Spz => SpzImporter::import_splats(reader, scratch)?,
  };
  Ok(SplatScene { store })
}

/// Write `scene` to `writer` in `format`.
pub fn export<W: std::io::Write>(scene: &SplatScene, writer: W, format: Format) -> Result<(), ConversionError> {
  let s = &scene.store;
  match format {
    Format::Ply => PlyBinaryExporter::export_splats(s, writer),
    Format::PlyAscii => PlyASCIIExporter::export_splats(s, writer),
    Format::PlyCompressed => PlyCompressedExporter::export_splats(s, writer),
    Format::Splat => SplatExporter::export_splats(s, writer),
    Format::Csv => CsvExporter::export_splats(s, writer),
    Format::Spz => SpzV2Exporter::export_splats(s, writer),
  }
}
