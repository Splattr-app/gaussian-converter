use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter};

use super::super::header::write_vertex_header;
use super::binary::push_ply_floats;

pub struct PlyASCIIExporter;

impl StreamExporter for PlyASCIIExporter {
  fn export_splats<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    writer: W,
  ) -> Result<(), ConversionError> {
    Self::export_with_normals(store, writer, true)
  }
}

impl PlyASCIIExporter {
  /// Like `export_splats`; `normals` chooses whether the all-zero `nx ny nz` columns are written.
  pub fn export_with_normals<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    mut writer: W,
    normals: bool,
  ) -> Result<(), ConversionError> {
    use std::fmt::Write as _;
    let werr = |e: std::io::Error| ConversionError::WriteError {
      format: "PLY".to_string(),
      message: e.to_string(),
    };
    let degree = store.sh_degree();
    write_vertex_header(&mut writer, "ascii", store.len(), degree, normals).map_err(werr)?;
    let mut out = String::new();
    store.for_each_chunk(crate::record::batch_len(degree).min(1024), |block| {
      out.clear();
      for s in block.iter() {
        let mut first = true;
        push_ply_floats(s, degree, normals, |v| {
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
