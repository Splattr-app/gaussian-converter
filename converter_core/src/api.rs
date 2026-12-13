//! The public conversion API: two functions, [`import`] and [`export`].
//!
//! ```no_run
//! use converter_core::{Format, export, import, scratch::FileScratch};
//! # fn main() -> Result<(), converter_core::ConversionError> {
//! let input = std::fs::File::open("scene.ply")?;
//! // `None` keeps splats in memory; pass a scratch buffer to keep RAM use flat on huge scenes.
//! let scene = import(input, Format::Ply, Some(Box::new(FileScratch::temp()?)))?;
//! export(&scene, std::fs::File::create("scene.spz")?, Format::SpzV2)?;
//! # Ok(()) }
//! ```

use crate::formats::csv::{CsvExporter, CsvImporter};
use crate::formats::glb::{GlbExporter, GlbImporter};
use crate::formats::ksplat::{Ksplat0Exporter, Ksplat1Exporter, Ksplat2Exporter, KsplatImporter};
use crate::formats::ply::{
  PlyASCIIExporter, PlyBinaryExporter, PlyCompressedExporter, PlyImporter,
};
use crate::formats::sog::{SogImporter, SogV2Exporter, SogV3Exporter};
use crate::formats::splat::{SplatExporter, SplatImporter};
use crate::formats::spz::{SpzImporter, SpzV2Exporter, SpzV3Exporter, SpzV4Exporter};
use crate::scratch::{MemScratch, ScratchBuffer};
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter, StreamImporter};
use std::str::FromStr;

/// A file format. For [`import`], [`Format::Ply`] auto-detects binary, ASCII and compressed PLY.
/// For [`export`] it writes binary PLY; use [`Format::PlyAscii`] or [`Format::PlyCompressed`]
/// for the others.
///
/// [`Format::Spz`] reads any SPZ version (1 to 4) but cannot be written: SPZ output always needs
/// an explicit version, [`Format::SpzV2`], [`Format::SpzV3`] or [`Format::SpzV4`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
  Ply,
  PlyAscii,
  PlyCompressed,
  Splat,
  Csv,
  /// SPZ, version detected on import. Not accepted by [`export`].
  Spz,
  SpzV2,
  SpzV3,
  SpzV4,
  /// SOG bundle (`.sog`, a ZIP). Import reads v2 and v3; export writes v3.
  Sog,
  SogV2,
  SogV3,
  /// KSPLAT (GaussianSplats3D). Import reads every compression level; export writes level 0
  /// (32-bit floats). The format holds SH up to degree 2, so higher bands are dropped.
  Ksplat,
  /// KSPLAT compression level 1: 16-bit positions, half floats.
  Ksplat1,
  /// KSPLAT compression level 2: level 1 with 8-bit SH.
  Ksplat2,
  /// Binary glTF (`.glb`) with the `KHR_gaussian_splatting` extension. The splats are rotated
  /// 180 degrees about Z between the 3DGS frame (Y down) and glTF (Y up); SH is kept up to
  /// degree 3.
  Glb,
}

impl Format {
  /// Guess from a file extension (without the dot), e.g. `"ply"`, `"spz"`.
  pub fn from_extension(ext: &str) -> Option<Self> {
    Some(match ext.to_ascii_lowercase().as_str() {
      "ply" => Self::Ply,
      "splat" => Self::Splat,
      "csv" => Self::Csv,
      "spz" => Self::Spz,
      "sog" => Self::Sog,
      "ksplat" => Self::Ksplat,
      "glb" => Self::Glb,
      _ => return None,
    })
  }
}

impl FromStr for Format {
  type Err = ConversionError;
  /// Accepts `ply`, `binary_ply`, `ascii_ply`, `compressed_ply`, `splat`, `csv`, `spz` (import
  /// only), `spz_v2`, `spz_v3`, `spz_v4`, `sog`, `sog_v2`, `sog_v3`, `ksplat` (or `ksplat_0`),
  /// `ksplat_1`, `ksplat_2`, `glb`.
  fn from_str(s: &str) -> Result<Self, Self::Err> {
    Ok(match s.to_ascii_lowercase().as_str() {
      "ply" | "binary_ply" => Self::Ply,
      "ascii_ply" | "ply_ascii" => Self::PlyAscii,
      "compressed_ply" | "ply_compressed" => Self::PlyCompressed,
      "splat" => Self::Splat,
      "csv" => Self::Csv,
      "spz" => Self::Spz,
      "sog" => Self::Sog,
      "sog_v2" => Self::SogV2,
      "sog_v3" => Self::SogV3,
      "ksplat" | "ksplat_0" => Self::Ksplat,
      "ksplat_1" => Self::Ksplat1,
      "ksplat_2" => Self::Ksplat2,
      "glb" => Self::Glb,
      "spz_v2" => Self::SpzV2,
      "spz_v3" => Self::SpzV3,
      "spz_v4" => Self::SpzV4,
      _ => return Err(ConversionError::UnsupportedFormat),
    })
  }
}

/// A loaded set of gaussian splats. The data lives in the scratch buffer given to [`import`].
pub struct SplatScene {
  store: SplatStore<Box<dyn ScratchBuffer>>,
}

impl SplatScene {
  /// Wrap a store that was filled by other means.
  pub fn from_store(store: SplatStore<Box<dyn ScratchBuffer>>) -> Self {
    Self { store }
  }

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
  /// Remove the splats that cannot be drawn: a NaN anywhere, or an infinite position, scale,
  /// rotation or SH value. An infinite opacity is kept (it is a fully opaque splat). Returns how
  /// many splats were removed; nothing is rewritten when there are none.
  pub fn remove_invalid(&mut self) -> Result<u64, ConversionError> {
    self.store.remove_invalid()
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
    Format::Ply | Format::PlyAscii | Format::PlyCompressed => {
      PlyImporter::import_splats(reader, scratch)?
    }
    Format::Splat => SplatImporter::import_splats(reader, scratch)?,
    Format::Csv => CsvImporter::import_splats(reader, scratch)?,
    Format::Sog | Format::SogV2 | Format::SogV3 => SogImporter::import_splats(reader, scratch)?,
    Format::Ksplat | Format::Ksplat1 | Format::Ksplat2 => {
      KsplatImporter::import_splats(reader, scratch)?
    }
    Format::Spz | Format::SpzV2 | Format::SpzV3 | Format::SpzV4 => {
      SpzImporter::import_splats(reader, scratch)?
    }
    Format::Glb => GlbImporter::import_splats(reader, scratch)?,
  };
  Ok(SplatScene { store })
}

/// Extra settings for [`export_with`]. The defaults are what [`export`] uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportOptions {
  /// Binary and ASCII PLY: write the `nx ny nz` columns of the original 3DGS files. They are
  /// always zero, and old tools that read fixed-layout records may expect them; most viewers do
  /// not, and leaving them out makes the file 12 bytes per splat smaller. Default `true`.
  pub ply_normals: bool,
  /// SPZ v2 and v3: gzip effort from 1 (fastest) to 9 (smallest file). Ignored for v4. Default 5.
  pub spz_level: u32,
}

impl Default for ExportOptions {
  fn default() -> Self {
    Self {
      ply_normals: true,
      spz_level: crate::formats::spz::DEFAULT_GZIP_LEVEL,
    }
  }
}

/// Write `scene` to `writer` in `format`.
pub fn export<W: std::io::Write>(
  scene: &SplatScene,
  writer: W,
  format: Format,
) -> Result<(), ConversionError> {
  export_with(scene, writer, format, &ExportOptions::default())
}

/// [`export`] with extra settings.
pub fn export_with<W: std::io::Write>(
  scene: &SplatScene,
  writer: W,
  format: Format,
  options: &ExportOptions,
) -> Result<(), ConversionError> {
  let s = &scene.store;
  match format {
    Format::Ply => PlyBinaryExporter::export_with_normals(s, writer, options.ply_normals),
    Format::PlyAscii => PlyASCIIExporter::export_with_normals(s, writer, options.ply_normals),
    Format::PlyCompressed => PlyCompressedExporter::export_splats(s, writer),
    Format::Splat => SplatExporter::export_splats(s, writer),
    Format::Csv => CsvExporter::export_splats(s, writer),
    Format::Spz => Err(ConversionError::WriteError {
      format: "SPZ".to_string(),
      message: "SPZ output needs an explicit version: use spz_v2, spz_v3 or spz_v4".to_string(),
    }),
    Format::SpzV2 => SpzV2Exporter::export_with_level(s, writer, options.spz_level),
    Format::SpzV3 => SpzV3Exporter::export_with_level(s, writer, options.spz_level),
    Format::SpzV4 => SpzV4Exporter::export_with_level(s, writer, options.spz_level),
    Format::Sog | Format::SogV3 => SogV3Exporter::export_splats(s, writer),
    Format::SogV2 => SogV2Exporter::export_splats(s, writer),
    Format::Ksplat => Ksplat0Exporter::export_splats(s, writer),
    Format::Ksplat1 => Ksplat1Exporter::export_splats(s, writer),
    Format::Ksplat2 => Ksplat2Exporter::export_splats(s, writer),
    Format::Glb => GlbExporter::export_splats(s, writer),
  }
}

/// Read one LOD level of a streamed SOG dataset from `dir` (the folder holding `lod-meta.json`).
/// Level 0 is the most detailed. The environment, when the dataset has one, is included if
/// `include_environment` is set.
pub fn import_streamed_sog(
  dir: impl AsRef<std::path::Path>,
  lod: u32,
  include_environment: bool,
  scratch: Option<Box<dyn ScratchBuffer>>,
) -> Result<SplatScene, ConversionError> {
  use crate::fileset::DirSource;
  let scratch = scratch.unwrap_or_else(|| Box::new(MemScratch::new()));
  let store = crate::formats::sog::streamed::import_streamed(
    &mut DirSource::new(dir.as_ref()),
    lod,
    include_environment,
    scratch,
  )?;
  Ok(SplatScene { store })
}

/// Write a streamed SOG dataset into the folder `dir`. `levels` pairs each LOD level with its
/// scene (level 0 is required and is the most detailed); nothing is decimated. The folder is
/// filled under a temporary name and moved into place at the end, so a failure leaves nothing
/// behind. `dir` must not exist yet, or be empty.
pub fn export_streamed_sog(
  levels: &[(u32, &SplatScene)],
  environment: Option<&SplatScene>,
  dir: impl AsRef<std::path::Path>,
  options: &crate::formats::sog::streamed::StreamedOptions,
) -> Result<(), ConversionError> {
  use crate::fileset::DirSink;
  let dir = dir.as_ref();
  if dir.is_file() || (dir.is_dir() && std::fs::read_dir(dir)?.next().is_some()) {
    return Err(ConversionError::WriteError {
      format: "streamed SOG".to_string(),
      message: format!(
        "'{}' already exists and is not an empty folder",
        dir.display()
      ),
    });
  }
  let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("out");
  let tmp = dir.with_file_name(format!(".{name}.gs-flux-{}.tmp", std::process::id()));
  let lv: Vec<(u32, &SplatStore<Box<dyn ScratchBuffer>>)> =
    levels.iter().map(|(l, s)| (*l, &s.store)).collect();
  let result = std::fs::create_dir(&tmp)
    .map_err(ConversionError::from)
    .and_then(|_| {
      crate::formats::sog::streamed::export_streamed(
        &lv,
        environment.map(|e| &e.store),
        &mut DirSink::new(&tmp),
        options,
      )
    })
    .and_then(|_| {
      if dir.is_dir() {
        std::fs::remove_dir(dir)?; // empty, checked above
      }
      std::fs::rename(&tmp, dir)?;
      Ok(())
    });
  if result.is_err() {
    let _ = std::fs::remove_dir_all(&tmp);
  }
  result
}
