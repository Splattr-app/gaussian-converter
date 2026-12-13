use crate::record::{SplatBlock, SplatRef, batch_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter, StreamImporter};
use std::convert::TryInto;

pub struct SplatImporter;
pub struct SplatExporter;

const SPLAT_SIZE_BYTES: usize = 32;
const SH_C0: f32 = 0.28209479177387814;

/// Helper function to read a little-endian f32 from a slice.
fn read_f32_le(slice: &[u8]) -> f32 {
  f32::from_le_bytes(slice.try_into().unwrap())
}

// --- STREAMING (scratch-buffer based) ---

fn splat_parse_err(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "SPLAT".to_string(),
    message: message.into(),
  }
}

/// Read until `buf` is full or EOF; returns bytes read.
fn read_full(r: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
  let mut n = 0;
  while n < buf.len() {
    match r.read(&mut buf[n..]) {
      Ok(0) => break,
      Ok(k) => n += k,
      Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
      Err(e) => return Err(e),
    }
  }
  Ok(n)
}

impl StreamImporter for SplatImporter {
  fn import_splats<R: std::io::Read, S: ScratchBuffer>(
    mut reader: R,
    scratch: S,
  ) -> Result<SplatStore<S>, ConversionError> {
    const BATCH: usize = 4096;
    let mut store = SplatStore::new(scratch, 0);
    let mut block = SplatBlock::new(0);
    let mut buf = vec![0u8; BATCH * SPLAT_SIZE_BYTES];
    loop {
      let n = read_full(&mut reader, &mut buf).map_err(|e| splat_parse_err(e.to_string()))?;
      if n % SPLAT_SIZE_BYTES != 0 {
        return Err(splat_parse_err(format!(
          "Invalid file size. Expected multiple of {SPLAT_SIZE_BYTES}."
        )));
      }
      block.clear();
      for chunk in buf[..n].chunks_exact(SPLAT_SIZE_BYTES) {
        let mut s = block.push_zeroed();
        s.set_position([
          read_f32_le(&chunk[0..4]),
          read_f32_le(&chunk[4..8]),
          read_f32_le(&chunk[8..12]),
        ]);
        // Scale: linear -> log
        s.set_scale([
          read_f32_le(&chunk[12..16]).ln(),
          read_f32_le(&chunk[16..20]).ln(),
          read_f32_le(&chunk[20..24]).ln(),
        ]);
        // Color: RGBA u8 -> SH DC
        let c = &chunk[24..28];
        s.set_sh_dc([
          (c[0] as f32 / 255.0 - 0.5) / SH_C0,
          (c[1] as f32 / 255.0 - 0.5) / SH_C0,
          (c[2] as f32 / 255.0 - 0.5) / SH_C0,
        ]);
        // Opacity: u8 -> logit
        let a = (c[3] as f32 / 255.0).clamp(1e-6, 1.0 - 1e-6);
        s.set_opacity((a / (1.0 - a)).ln());
        // Rotation: u8 [w,x,y,z] -> normalized [w,x,y,z]
        let r = &chunk[28..32];
        let mut q = [
          (r[0] as f32 / 255.0) * 2.0 - 1.0,
          (r[1] as f32 / 255.0) * 2.0 - 1.0,
          (r[2] as f32 / 255.0) * 2.0 - 1.0,
          (r[3] as f32 / 255.0) * 2.0 - 1.0,
        ];
        let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
        if len > 0.0 {
          q.iter_mut().for_each(|v| *v /= len);
        }
        s.set_rotation(q);
      }
      store.append_block(&block)?;
      if n < buf.len() {
        break;
      }
    }
    store.flush()?;
    Ok(store)
  }
}

fn quant_u8(v: f32) -> u8 {
  v.round().clamp(0.0, 255.0) as u8
}

fn encode_splat(s: SplatRef<'_>, out: &mut Vec<u8>) {
  for p in s.position() {
    out.extend_from_slice(&p.to_le_bytes());
  }
  for v in s.scale() {
    out.extend_from_slice(&v.exp().to_le_bytes());
  }
  let dc = s.sh_dc();
  out.extend_from_slice(&[
    quant_u8((dc[0] * SH_C0 + 0.5) * 255.0),
    quant_u8((dc[1] * SH_C0 + 0.5) * 255.0),
    quant_u8((dc[2] * SH_C0 + 0.5) * 255.0),
    quant_u8(1.0 / (1.0 + (-s.opacity()).exp()) * 255.0),
  ]);
  let mut q = s.rotation(); // [w, x, y, z]
  let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
  if len > 0.0 {
    q.iter_mut().for_each(|v| *v /= len);
  }
  out.extend_from_slice(&[
    quant_u8((q[0] + 1.0) / 2.0 * 255.0),
    quant_u8((q[1] + 1.0) / 2.0 * 255.0),
    quant_u8((q[2] + 1.0) / 2.0 * 255.0),
    quant_u8((q[3] + 1.0) / 2.0 * 255.0),
  ]);
}

impl StreamExporter for SplatExporter {
  fn export_splats<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    mut writer: W,
  ) -> Result<(), ConversionError> {
    let werr = |e: std::io::Error| ConversionError::WriteError {
      format: "SPLAT".to_string(),
      message: e.to_string(),
    };
    let mut out = Vec::new();
    store.for_each_chunk(batch_len(store.sh_degree()), |block| {
      out.clear();
      block.iter().for_each(|s| encode_splat(s, &mut out));
      writer.write_all(&out).map_err(werr)
    })?;
    writer.flush().map_err(werr)
  }
}
