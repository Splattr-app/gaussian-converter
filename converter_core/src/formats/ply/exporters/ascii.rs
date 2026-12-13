use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, Exporter, Scene, StreamExporter};

use super::super::header::write_vertex_header;
use super::binary::push_ply_floats;

pub struct PlyASCIIExporter;

impl Exporter for PlyASCIIExporter {
  fn export(scene: &Scene, writer: &mut impl std::io::Write) -> Result<(), ConversionError> {
    // A helper closure to map I/O errors to custom ConversionError type.
    let map_io_err = |e: std::io::Error| ConversionError::WriteError {
      format: "PLY".to_string(),
      message: e.to_string(),
    };

    // Write PLY header
    writeln!(writer, "ply").map_err(map_io_err)?;
    writeln!(writer, "format ascii 1.0").map_err(map_io_err)?;
    writeln!(writer, "element vertex {}", scene.splats.len()).map_err(map_io_err)?;
    writeln!(writer, "property float x").map_err(map_io_err)?;
    writeln!(writer, "property float y").map_err(map_io_err)?;
    writeln!(writer, "property float z").map_err(map_io_err)?;
    writeln!(writer, "property float nx").map_err(map_io_err)?;
    writeln!(writer, "property float ny").map_err(map_io_err)?;
    writeln!(writer, "property float nz").map_err(map_io_err)?;
    writeln!(writer, "property float f_dc_0").map_err(map_io_err)?;
    writeln!(writer, "property float f_dc_1").map_err(map_io_err)?;
    writeln!(writer, "property float f_dc_2").map_err(map_io_err)?;
    for i in 0..45 {
      writeln!(writer, "property float f_rest_{}", i).map_err(map_io_err)?;
    }
    writeln!(writer, "property float opacity").map_err(map_io_err)?;
    writeln!(writer, "property float scale_0").map_err(map_io_err)?;
    writeln!(writer, "property float scale_1").map_err(map_io_err)?;
    writeln!(writer, "property float scale_2").map_err(map_io_err)?;
    writeln!(writer, "property float rot_0").map_err(map_io_err)?;
    writeln!(writer, "property float rot_1").map_err(map_io_err)?;
    writeln!(writer, "property float rot_2").map_err(map_io_err)?;
    writeln!(writer, "property float rot_3").map_err(map_io_err)?;
    writeln!(writer, "end_header").map_err(map_io_err)?;

    // Write body
    for splat in &scene.splats {
      // Position, Normal, DC
      write!(
        writer,
        "{} {} {} {} {} {} {} {} {} ",
        splat.position[0],
        splat.position[1],
        splat.position[2],
        splat.normal[0],
        splat.normal[1],
        splat.normal[2],
        splat.spherical_harmonics_dc[0],
        splat.spherical_harmonics_dc[1],
        splat.spherical_harmonics_dc[2]
      )
      .map_err(map_io_err)?;

      // Rest of Spherical Harmonics
      for val in &splat.spherical_harmonics_rest {
        write!(writer, "{} ", val).map_err(map_io_err)?;
      }

      // Opacity, Scale, Rotation + newline
      writeln!(
        writer,
        "{} {} {} {} {} {} {} {}",
        splat.opacity,
        splat.scale[0],
        splat.scale[1],
        splat.scale[2],
        splat.rotation[0],
        splat.rotation[1],
        splat.rotation[2],
        splat.rotation[3]
      )
      .map_err(map_io_err)?;
    }

    Ok(())
  }
}

impl StreamExporter for PlyASCIIExporter {
  fn export_splats<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    mut writer: W,
  ) -> Result<(), ConversionError> {
    use std::fmt::Write as _;
    let werr = |e: std::io::Error| ConversionError::WriteError { format: "PLY".to_string(), message: e.to_string() };
    let degree = store.sh_degree();
    write_vertex_header(&mut writer, "ascii", store.len(), degree).map_err(werr)?;
    let mut out = String::new();
    store.for_each_chunk(1024, |block| {
      out.clear();
      for s in block.iter() {
        let mut first = true;
        push_ply_floats(s, degree, |v| {
          if !first {
            out.push(' ');
          }
          first = false;
          let _ = write!(out, "{v}");
        });
        out.push('\n');
      }
      writer.write_all(out.as_bytes()).map_err(werr)
    })?;
    writer.flush().map_err(werr)
  }
}
