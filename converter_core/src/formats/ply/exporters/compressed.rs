use crate::record::{MAX_PACKED_SH_DEGREE, SH_DC, SplatBlock, SplatRef, batch_len, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter};

pub struct PlyCompressedExporter;

// --- STREAMING (scratch-buffer based) ---
//
// Memory use: 16 bytes per splat for the Morton order (code + index), plus one chunk of
// 256 splats. Splat data stays in the store. Output is produced in three sequential passes
// (chunk bounds, packed vertices, SH) because the format stores them as separate elements.

mod stream {
  use super::*;
  pub const CHUNK_SIZE: usize = 256;
  const SH_C0: f32 = 0.28209479177387814;

  pub use crate::morton::morton;

  fn quantize(val: f32, min_v: f32, max_v: f32, bits: u32) -> u32 {
    if (max_v - min_v).abs() < 1e-8 {
      return 0;
    }
    let norm = (val - min_v) / (max_v - min_v);
    let m = ((1u32 << bits) - 1) as f32;
    (norm * m).round().clamp(0.0, m) as u32
  }

  /// min/max of position, (clamped log) scale and color for one chunk -> 18 floats.
  pub fn chunk_bounds(block: &SplatBlock) -> [f32; 18] {
    let (mut pmin, mut pmax) = ([f32::MAX; 3], [f32::MIN; 3]);
    let (mut smin, mut smax) = ([f32::MAX; 3], [f32::MIN; 3]);
    let (mut cmin, mut cmax) = ([f32::MAX; 3], [f32::MIN; 3]);
    for s in block.iter() {
      let (p, sc, dc) = (s.position(), s.scale(), s.sh_dc());
      for i in 0..3 {
        pmin[i] = pmin[i].min(p[i]);
        pmax[i] = pmax[i].max(p[i]);
        let l = sc[i].clamp(-20.0, 20.0);
        smin[i] = smin[i].min(l);
        smax[i] = smax[i].max(l);
        let c = dc[i] * SH_C0 + 0.5;
        cmin[i] = cmin[i].min(c);
        cmax[i] = cmax[i].max(c);
      }
    }
    let mut out = [0f32; 18];
    out[0..3].copy_from_slice(&pmin);
    out[3..6].copy_from_slice(&pmax);
    out[6..9].copy_from_slice(&smin);
    out[9..12].copy_from_slice(&smax);
    out[12..15].copy_from_slice(&cmin);
    out[15..18].copy_from_slice(&cmax);
    out
  }

  fn pack3(v: [f32; 3], min: &[f32], max: &[f32], clamp: bool) -> u32 {
    let g = |i: usize| if clamp { v[i].clamp(-20.0, 20.0) } else { v[i] };
    (quantize(g(0), min[0], max[0], 11) << 21)
      | (quantize(g(1), min[1], max[1], 10) << 11)
      | quantize(g(2), min[2], max[2], 11)
  }

  pub fn pack_position(s: SplatRef<'_>, b: &[f32; 18]) -> u32 {
    pack3(s.position(), &b[0..3], &b[3..6], false)
  }

  pub fn pack_scale(s: SplatRef<'_>, b: &[f32; 18]) -> u32 {
    pack3(s.scale(), &b[6..9], &b[9..12], true)
  }

  /// Largest-component packing: 2-bit index of the largest (w,x,y,z) component, then the other
  /// three as 10-bit values over [-1/sqrt2, 1/sqrt2], quaternion negated so the largest is positive.
  pub fn pack_rotation(rot: [f32; 4]) -> u32 {
    let mut q = rot;
    let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if len > 1e-8 {
      q.iter_mut().for_each(|v| *v /= len);
    } else {
      q = [1.0, 0.0, 0.0, 0.0];
    }
    let mut largest = 0;
    for i in 1..4 {
      if q[i].abs() > q[largest].abs() {
        largest = i;
      }
    }
    if q[largest] < 0.0 {
      q.iter_mut().for_each(|v| *v = -*v);
    }
    let sqrt2 = std::f32::consts::SQRT_2;
    let mut result = largest as u32;
    for (i, &v) in q.iter().enumerate() {
      if i != largest {
        let n = (v * sqrt2 * 0.5 + 0.5).clamp(0.0, 1.0);
        result = (result << 10) | (n * 1023.0).round() as u32;
      }
    }
    result
  }

  pub fn pack_color(s: SplatRef<'_>, b: &[f32; 18]) -> u32 {
    let q = |val: f32, min_v: f32, max_v: f32| -> u32 {
      if (max_v - min_v).abs() < 1e-8 {
        return 0;
      }
      ((val - min_v) / (max_v - min_v) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u32
    };
    let dc = s.0[SH_DC..SH_DC + 3].to_vec();
    let r = q(dc[0] * SH_C0 + 0.5, b[12], b[15]);
    let g = q(dc[1] * SH_C0 + 0.5, b[13], b[16]);
    let bl = q(dc[2] * SH_C0 + 0.5, b[14], b[17]);
    let a = ((1.0 / (1.0 + (-s.opacity()).exp())) * 255.0)
      .round()
      .clamp(0.0, 255.0) as u32;
    (r << 24) | (g << 16) | (bl << 8) | a
  }

  /// Map each coefficient from roughly [-4, +4] to [0, 255]: byte = floor((val/8 + 0.5) * 256).
  pub fn quantize_sh(v: f32) -> u8 {
    ((v / 8.0 + 0.5) * 256.0).floor().clamp(0.0, 255.0) as u8
  }
}

impl StreamExporter for PlyCompressedExporter {
  fn export_splats<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    mut writer: W,
  ) -> Result<(), ConversionError> {
    use stream::*;
    let werr = |e: std::io::Error| ConversionError::WriteError {
      format: "PLY (Compressed)".to_string(),
      message: e.to_string(),
    };

    if store.len() > u32::MAX as u64 {
      return Err(ConversionError::WriteError {
        format: "PLY (Compressed)".to_string(),
        message: "too many splats (more than u32::MAX)".to_string(),
      });
    }
    let n = store.len() as usize;
    let degree = store.sh_degree();
    // Compressed PLY stores at most degree 3; higher bands are dropped (prefix layout).
    let n_rest = sh_rest_len(degree.min(MAX_PACKED_SH_DEGREE));
    let num_chunks = n.div_ceil(CHUNK_SIZE);

    // Scan 1: position bounds (for the Morton code) and whether any SH data is non-zero.
    let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
    let mut has_sh = false;
    store.for_each_chunk(batch_len(degree), |b| {
      for s in b.iter() {
        let p = s.position();
        for i in 0..3 {
          min[i] = min[i].min(p[i]);
          max[i] = max[i].max(p[i]);
        }
        if !has_sh && s.sh_rest()[..n_rest].iter().any(|v| v.abs() > 1e-6) {
          has_sh = true;
        }
      }
      Ok(())
    })?;
    let has_sh = has_sh && n_rest > 0;

    // Scan 2: Morton codes. Ties break on index, matching a stable sort.
    let mut order: Vec<(u64, u32)> = Vec::with_capacity(n);
    store.for_each_chunk(batch_len(degree), |b| {
      for s in b.iter() {
        order.push((morton(s.position(), &min, &max), order.len() as u32));
      }
      Ok(())
    })?;
    order.sort_unstable();

    // Header.
    let mut h = String::from("ply\nformat binary_little_endian 1.0\n");
    h += &format!("element chunk {num_chunks}\n");
    for p in [
      "min_x",
      "min_y",
      "min_z",
      "max_x",
      "max_y",
      "max_z",
      "min_scale_x",
      "min_scale_y",
      "min_scale_z",
      "max_scale_x",
      "max_scale_y",
      "max_scale_z",
      "min_r",
      "min_g",
      "min_b",
      "max_r",
      "max_g",
      "max_b",
    ] {
      h += &format!("property float {p}\n");
    }
    h += &format!("element vertex {n}\n");
    for p in [
      "packed_position",
      "packed_rotation",
      "packed_scale",
      "packed_color",
    ] {
      h += &format!("property uint {p}\n");
    }
    if has_sh {
      h += &format!("element sh {n}\n");
      for i in 0..n_rest {
        h += &format!("property uchar f_rest_{i}\n");
      }
    }
    h += "end_header\n";
    writer.write_all(h.as_bytes()).map_err(werr)?;

    // Loads the splats of sorted chunk `c` (random reads from the store) into `block`.
    let mut tmp = SplatBlock::new(degree);
    let mut load = |block: &mut SplatBlock, c: usize| -> Result<(), ConversionError> {
      block.clear();
      for &(_, idx) in &order[c * CHUNK_SIZE..((c + 1) * CHUNK_SIZE).min(n)] {
        store.get(idx as u64, &mut tmp)?;
        block.push(tmp.get(0));
      }
      Ok(())
    };

    let mut block = SplatBlock::new(degree);
    let mut out: Vec<u8> = Vec::new();

    // A chunk's bounds only depend on its own splats, so up to this many splats each chunk is
    // loaded once and packed straight away. The file lists the bounds of all chunks first, then
    // all vertices, then all SH, so the packed parts wait in memory (about 60 bytes a splat).
    // Larger scenes load every chunk once per part instead.
    const ONE_LOAD_MAX_SPLATS: usize = 16_000_000;
    if n <= ONE_LOAD_MAX_SPLATS {
      let per_channel = n_rest / 3;
      let mut vertices: Vec<u8> = Vec::with_capacity(n * 16);
      let mut sh: Vec<u8> = Vec::with_capacity(if has_sh { n * n_rest } else { 0 });
      for c in 0..num_chunks {
        load(&mut block, c)?;
        let b = chunk_bounds(&block);
        b.iter()
          .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
        for s in block.iter() {
          for v in [
            pack_position(s, &b),
            pack_rotation(s.rotation()),
            pack_scale(s, &b),
            pack_color(s, &b),
          ] {
            vertices.extend_from_slice(&v.to_le_bytes());
          }
          if has_sh {
            let rest = s.sh_rest();
            for ch in 0..3 {
              for k in 0..per_channel {
                sh.push(quantize_sh(rest[k * 3 + ch]));
              }
            }
          }
        }
      }
      writer.write_all(&out).map_err(werr)?;
      writer.write_all(&vertices).map_err(werr)?;
      writer.write_all(&sh).map_err(werr)?;
      return writer.flush().map_err(werr);
    }

    // Pass A: chunk bounds.
    let mut bounds: Vec<[f32; 18]> = Vec::with_capacity(num_chunks);
    for c in 0..num_chunks {
      load(&mut block, c)?;
      let b = chunk_bounds(&block);
      b.iter()
        .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
      bounds.push(b);
    }
    writer.write_all(&out).map_err(werr)?;

    // Pass B: packed vertices.
    for c in 0..num_chunks {
      load(&mut block, c)?;
      out.clear();
      for s in block.iter() {
        let b = &bounds[c];
        for v in [
          pack_position(s, b),
          pack_rotation(s.rotation()),
          pack_scale(s, b),
          pack_color(s, b),
        ] {
          out.extend_from_slice(&v.to_le_bytes());
        }
      }
      writer.write_all(&out).map_err(werr)?;
    }

    // Pass C: SH (channel-major bytes, like the PLY f_rest_* order).
    if has_sh {
      let per_channel = n_rest / 3;
      for c in 0..num_chunks {
        load(&mut block, c)?;
        out.clear();
        for s in block.iter() {
          let rest = s.sh_rest();
          for ch in 0..3 {
            for k in 0..per_channel {
              out.push(quantize_sh(rest[k * 3 + ch]));
            }
          }
        }
        writer.write_all(&out).map_err(werr)?;
      }
    }
    writer.flush().map_err(werr)
  }
}
