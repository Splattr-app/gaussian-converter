use crate::record::{OPACITY, ROTATION, SCALE, SH_DC, SplatRef, batch_len, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter};

use super::super::header::write_vertex_header;

pub struct PlyBinaryExporter;

/// Append one splat in the standard 3DGS PLY order: pos, normal(0), dc, rest (channel-major),
/// opacity, scale, rotation. Shared by the binary exporter and tests.
pub(crate) fn push_ply_floats(
  s: SplatRef<'_>,
  degree: u32,
  normals: bool,
  mut put: impl FnMut(f32),
) {
  s.0[..3].iter().for_each(|&v| put(v));
  if normals {
    (0..3).for_each(|_| put(0.0));
  }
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
    writer: W,
  ) -> Result<(), ConversionError> {
    Self::export_with_normals(store, writer, true)
  }
}

impl PlyBinaryExporter {
  /// Like `export_splats`; `normals` chooses whether the all-zero `nx ny nz` columns are written.
  pub fn export_with_normals<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    mut writer: W,
    normals: bool,
  ) -> Result<(), ConversionError> {
    let werr = |e: std::io::Error| ConversionError::WriteError {
      format: "PLY (Binary)".to_string(),
      message: e.to_string(),
    };
    let degree = store.sh_degree();
    write_vertex_header(
      &mut writer,
      "binary_little_endian",
      store.len(),
      degree,
      normals,
    )
    .map_err(werr)?;
    let mut out: Vec<u8> = Vec::new();
    store.for_each_chunk(batch_len(degree), |block| {
      out.clear();
      for s in block.iter() {
        push_ply_floats(s, degree, normals, |v| {
          out.extend_from_slice(&v.to_le_bytes())
        });
      }
      writer.write_all(&out).map_err(werr)
    })?;
    writer.flush().map_err(werr)
  }
}
