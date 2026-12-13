use crate::record::{OPACITY, ROTATION, SCALE, SH_DC, SplatRef, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, Exporter, Scene, StreamExporter};

use super::super::header::write_vertex_header;

use super::super::helpers::write_f32_slice;

pub struct PlyBinaryExporter;

impl Exporter for PlyBinaryExporter {
  fn export(scene: &Scene, writer: &mut impl std::io::Write) -> Result<(), ConversionError> {
    let map_io_err = |e: std::io::Error| ConversionError::WriteError {
      format: "PLY (Binary)".to_string(),
      message: e.to_string(),
    };

    // Write header
    writeln!(writer, "ply").map_err(map_io_err)?;
    writeln!(writer, "format binary_little_endian 1.0").map_err(map_io_err)?;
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
      // Use the generic helper function instead of a closure
      write_f32_slice(writer, &splat.position).map_err(map_io_err)?;
      write_f32_slice(writer, &splat.normal).map_err(map_io_err)?;
      write_f32_slice(writer, &splat.spherical_harmonics_dc).map_err(map_io_err)?;
      write_f32_slice(writer, &splat.spherical_harmonics_rest).map_err(map_io_err)?;
      writer
        .write_all(&splat.opacity.to_le_bytes())
        .map_err(map_io_err)?;
      write_f32_slice(writer, &splat.scale).map_err(map_io_err)?;
      write_f32_slice(writer, &splat.rotation).map_err(map_io_err)?;
    }

    Ok(())
  }
}

/// Append one splat in the standard 3DGS PLY order: pos, normal(0), dc, rest (channel-major),
/// opacity, scale, rotation. Shared by the binary exporter and tests.
pub(crate) fn push_ply_floats(s: SplatRef<'_>, degree: u32, mut put: impl FnMut(f32)) {
  s.0[..3].iter().for_each(|&v| put(v));
  (0..3).for_each(|_| put(0.0));
  s.0[SH_DC..SH_DC + 3].iter().for_each(|&v| put(v));
  let per_channel = sh_rest_len(degree) / 3;
  let rest = s.sh_rest();
  for c in 0..3 {
    for k in 0..per_channel {
      put(rest[k * 3 + c]);
    }
  }
  put(s.0[OPACITY]);
  s.0[SCALE..SCALE + 3].iter().for_each(|&v| put(v));
  s.0[ROTATION..ROTATION + 4].iter().for_each(|&v| put(v));
}

impl StreamExporter for PlyBinaryExporter {
  fn export_splats<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    mut writer: W,
  ) -> Result<(), ConversionError> {
    let werr = |e: std::io::Error| ConversionError::WriteError { format: "PLY (Binary)".to_string(), message: e.to_string() };
    let degree = store.sh_degree();
    write_vertex_header(&mut writer, "binary_little_endian", store.len(), degree).map_err(werr)?;
    let mut out: Vec<u8> = Vec::new();
    store.for_each_chunk(4096, |block| {
      out.clear();
      for s in block.iter() {
        push_ply_floats(s, degree, |v| out.extend_from_slice(&v.to_le_bytes()));
      }
      writer.write_all(&out).map_err(werr)
    })?;
    writer.flush().map_err(werr)
  }
}
