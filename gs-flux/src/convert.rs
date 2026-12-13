use crate::args::{Job, WriteSettings};
use crate::scratch::make_scratch;
use crate::streamed::convert_to_streamed;
use crate::streamed::effort_of;
use crate::validate::{extension_of, is_streamed_index};
use converter_core::fileset::ZipSink;
use converter_core::formats::sog::export::{SogOptions, export_sog};
use converter_core::{
  ConversionError, ExportOptions, Format, export_with, import, import_streamed_sog,
};
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;
use std::process;

/// Run `job`. A streamed SOG output is built by [`convert_to_streamed`]; everything else is read
/// into a scene and written as one file.
pub fn run(job: &Job) -> Result<(), ConversionError> {
  if is_streamed_index(&job.output) {
    return convert_to_streamed(
      &job.source,
      &job.output,
      &job.streamed,
      &job.write.sog_version,
      &job.scratch,
    );
  }
  let output_format = output_format(&extension_of(&job.output), &job.write)?;
  let mut scene = read_scene(job)?;
  if !job.keep_invalid {
    let removed = scene.remove_invalid()?;
    if removed > 0 {
      eprintln!(
        "Dropped {removed} splat(s) with NaN or infinite values (--keep-invalid keeps them)"
      );
    }
  }
  // A single .sog honours --sog-effort and --sog-palette-ratio when given
  let sog = matches!(output_format, Format::SogV2 | Format::SogV3)
    .then(|| SogOptions {
      version: if output_format == Format::SogV2 { 2 } else { 3 },
      effort: job
        .streamed
        .effort
        .as_deref()
        .map(effort_of)
        .unwrap_or_default(),
      palette_ratio: job.streamed.palette_ratio,
      sort: true,
      progress: None,
    })
    .filter(|_| job.streamed.effort.is_some() || job.streamed.palette_ratio.is_some());
  write_file(
    &scene,
    &job.output,
    output_format,
    job.write.normals,
    job.write.spz_level,
    sog,
  )
}

/// The format to write for an output extension and the format-specific settings.
fn output_format(ext: &str, w: &WriteSettings) -> Result<Format, ConversionError> {
  Ok(match (Format::from_extension(ext), w.variant.as_deref()) {
    (Some(Format::Ply), None | Some("binary")) => Format::Ply,
    (Some(Format::Ply), Some("ascii")) => Format::PlyAscii,
    (Some(Format::Ply), Some("compressed")) => Format::PlyCompressed,
    (Some(Format::Ply), Some(other)) => {
      return Err(ConversionError::ParseError {
        format: "PLY".to_string(),
        message: format!("Unsupported PLY variant: {}", other),
      });
    }
    (Some(Format::Spz), _) => match w.spz_version.as_deref() {
      Some("2") => Format::SpzV2,
      Some("3") => Format::SpzV3,
      Some("4") => Format::SpzV4,
      _ => {
        return Err(ConversionError::WriteError {
          format: "SPZ".to_string(),
          message: "SPZ output needs a version: add --spz-version 2, 3 or 4".to_string(),
        });
      }
    },
    (Some(Format::Sog), _) => {
      if w.sog_version == "2" {
        Format::SogV2
      } else {
        Format::SogV3
      }
    }
    (Some(Format::Ksplat), _) => match w.ksplat_level.as_str() {
      "1" => Format::Ksplat1,
      "2" => Format::Ksplat2,
      _ => Format::Ksplat,
    },
    (Some(f), _) => f,
    (None, _) => return Err(ConversionError::UnsupportedFormat),
  })
}

/// Load the source: a streamed SOG dataset (one LOD level) or a single file.
fn read_scene(job: &Job) -> Result<converter_core::SplatScene, ConversionError> {
  let scratch = Some(make_scratch(&job.scratch)?);
  if is_streamed_index(&job.source) {
    let dir = Path::new(&job.source)
      .parent()
      .filter(|p| !p.as_os_str().is_empty())
      .unwrap_or(Path::new("."));
    return import_streamed_sog(dir, job.streamed.lod, job.streamed.include_env, scratch);
  }
  let format =
    Format::from_extension(&extension_of(&job.source)).ok_or(ConversionError::UnsupportedFormat)?;
  import(BufReader::new(File::open(&job.source)?), format, scratch)
}

/// Write next to the output and rename into place only on success: a failed conversion then
/// never leaves a truncated file behind and never touches an existing file at that path.
fn write_file(
  scene: &converter_core::SplatScene,
  output_path: &str,
  format: Format,
  normals: bool,
  spz_level: u32,
  sog: Option<SogOptions>,
) -> Result<(), ConversionError> {
  let output = Path::new(output_path);
  if std::fs::metadata(output).is_ok_and(|m| m.permissions().readonly()) {
    return Err(ConversionError::Io(std::io::Error::new(
      std::io::ErrorKind::PermissionDenied,
      format!("'{output_path}' is read-only"),
    )));
  }
  let file_name = output
    .file_name()
    .and_then(|n| n.to_str())
    .unwrap_or("output");
  let temp_path = output.with_file_name(format!(".{file_name}.gs-flux-{}.tmp", process::id()));
  let written = (|| -> Result<(), ConversionError> {
    let mut writer = BufWriter::new(File::create_new(&temp_path)?);
    if let Some(sog) = &sog {
      let mut zip = ZipSink::new(&mut writer);
      export_sog(scene.store(), &mut zip, "", sog)?;
      zip.finish()?;
    } else {
      export_with(
        scene,
        &mut writer,
        format,
        &ExportOptions {
          ply_normals: normals,
          spz_level,
        },
      )?;
    }
    writer.flush()?;
    drop(writer);
    std::fs::rename(&temp_path, output)?;
    Ok(())
  })();
  if written.is_err() {
    let _ = std::fs::remove_file(&temp_path);
  }
  written
}
