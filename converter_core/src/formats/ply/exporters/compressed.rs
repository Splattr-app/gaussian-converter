use crate::record::{SH_DC, SplatBlock, SplatRef, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, Exporter, GaussianSplat, Scene, StreamExporter};

pub struct PlyCompressedExporter;

impl Exporter for PlyCompressedExporter {
  fn export(scene: &Scene, writer: &mut impl std::io::Write) -> Result<(), ConversionError> {
    const CHUNK_SIZE: usize = 256;

    let map_io_err = |e: std::io::Error| ConversionError::WriteError {
      format: "PLY (Compressed)".to_string(),
      message: e.to_string(),
    };

    let num_splats = scene.splats.len();
    if num_splats == 0 {
      return Ok(());
    }
    let num_chunks = (num_splats + CHUNK_SIZE - 1) / CHUNK_SIZE;

    // Detect whether we have SH data (same as before).
    let has_sh_data = scene
      .splats
      .iter()
      .any(|s| s.spherical_harmonics_rest.iter().any(|&v| v.abs() > 1e-6));

    // --- Stage 1: Write PLY header that advertises chunk/vertex/sh layout ---
    // The header follows the compressed PLY spec in compressed_ply_docs.md. We use a
    // binary_little_endian body and declare three elements: `chunk`, `vertex`, and
    // optional `sh` if higher-order SH data exist.
    writeln!(writer, "ply").map_err(map_io_err)?;
    writeln!(writer, "format binary_little_endian 1.0").map_err(map_io_err)?;
    writeln!(writer, "element chunk {}", num_chunks).map_err(map_io_err)?;
    writeln!(writer, "property float min_x").map_err(map_io_err)?;
    writeln!(writer, "property float min_y").map_err(map_io_err)?;
    writeln!(writer, "property float min_z").map_err(map_io_err)?;
    writeln!(writer, "property float max_x").map_err(map_io_err)?;
    writeln!(writer, "property float max_y").map_err(map_io_err)?;
    writeln!(writer, "property float max_z").map_err(map_io_err)?;
    writeln!(writer, "property float min_scale_x").map_err(map_io_err)?;
    writeln!(writer, "property float min_scale_y").map_err(map_io_err)?;
    writeln!(writer, "property float min_scale_z").map_err(map_io_err)?;
    writeln!(writer, "property float max_scale_x").map_err(map_io_err)?;
    writeln!(writer, "property float max_scale_y").map_err(map_io_err)?;
    writeln!(writer, "property float max_scale_z").map_err(map_io_err)?;
    writeln!(writer, "property float min_r").map_err(map_io_err)?;
    writeln!(writer, "property float min_g").map_err(map_io_err)?;
    writeln!(writer, "property float min_b").map_err(map_io_err)?;
    writeln!(writer, "property float max_r").map_err(map_io_err)?;
    writeln!(writer, "property float max_g").map_err(map_io_err)?;
    writeln!(writer, "property float max_b").map_err(map_io_err)?;

    writeln!(writer, "element vertex {}", num_splats).map_err(map_io_err)?;
    writeln!(writer, "property uint packed_position").map_err(map_io_err)?;
    writeln!(writer, "property uint packed_rotation").map_err(map_io_err)?;
    writeln!(writer, "property uint packed_scale").map_err(map_io_err)?;
    writeln!(writer, "property uint packed_color").map_err(map_io_err)?;

    if has_sh_data {
      writeln!(writer, "element sh {}", num_splats).map_err(map_io_err)?;
      for i in 0..45 {
        writeln!(writer, "property uchar f_rest_{}", i).map_err(map_io_err)?;
      }
    }
    writeln!(writer, "end_header").map_err(map_io_err)?;

    // --- Stage 2: Prepare contiguous binary buffers per spec ---
    // chunk_f32: num_chunks * 18 floats (bounds for position, scale, color)
    let mut chunk_f32 = vec![0f32; num_chunks * 18];
    // vertex_u32: num_splats * 4 u32 fields (packed_position, rotation, scale, color)
    let mut vertex_u32 = vec![0u32; num_splats * 4];
    // sh bytes: only if has_sh_data
    let mut sh_bytes = if has_sh_data {
      vec![0u8; num_splats * 45]
    } else {
      Vec::new()
    };

    // --- Stage 3: Iterate chunks, compute per-chunk bounds, and pack vertices ---
    // We compute min/max for position, linear-scale, and DC color per chunk. Then we
    // quantize and bit-pack vertex attributes according to the bit allocation in the
    // spec (position/scale: x=11 MSB, y=10, z=11 LSB; rotation: 2+10+10+10; color: R:G:B:A).
    let sorted = Self::morton_sorted(&scene.splats);
    for (i, chunk_splats_orig) in sorted.chunks(CHUNK_SIZE).enumerate() {
      let padded_chunk = chunk_splats_orig;

      let (min_pos, max_pos) = Self::calculate_position_bounds(padded_chunk);
      // calculate_scale_bounds should return LINEAR min/max (not log). Keep the
      // implementation you already switched to (exp of stored log values).
      let (min_scl_lin, max_scl_lin) = Self::calculate_scale_bounds(padded_chunk);
      let (min_col, max_col) = Self::calculate_color_bounds(padded_chunk);

      // --- Stage 3a: Store per-chunk bounds into `chunk_f32` ---
      let base = i * 18;
      chunk_f32[base + 0] = min_pos[0];
      chunk_f32[base + 1] = min_pos[1];
      chunk_f32[base + 2] = min_pos[2];
      chunk_f32[base + 3] = max_pos[0];
      chunk_f32[base + 4] = max_pos[1];
      chunk_f32[base + 5] = max_pos[2];
      // Scale bounds are in LOG space (as in the PlayCanvas format).
      chunk_f32[base + 6] = min_scl_lin[0];
      chunk_f32[base + 7] = min_scl_lin[1];
      chunk_f32[base + 8] = min_scl_lin[2];
      chunk_f32[base + 9] = max_scl_lin[0];
      chunk_f32[base + 10] = max_scl_lin[1];
      chunk_f32[base + 11] = max_scl_lin[2];
      chunk_f32[base + 12] = min_col[0];
      chunk_f32[base + 13] = min_col[1];
      chunk_f32[base + 14] = min_col[2];
      chunk_f32[base + 15] = max_col[0];
      chunk_f32[base + 16] = max_col[1];
      chunk_f32[base + 17] = max_col[2];

      // --- Stage 3b: Pack vertices for this chunk into `vertex_u32` ---
      let vertex_chunk_offset = i * CHUNK_SIZE * 4;
      for (j, splat) in chunk_splats_orig.iter().enumerate() {
        let write_idx = vertex_chunk_offset + j * 4;
        // Position: x=11 MSB, y=10, z=11 LSB.
        vertex_u32[write_idx + 0] =
          Self::quantize_pack_position(&splat.position, &min_pos, &max_pos);
        vertex_u32[write_idx + 1] = Self::quantize_pack_rotation(&splat.rotation);
        // Scale: inputs are log-space in the struct; exporter packs linear (exp) into x=11, y=10, z=11.
        vertex_u32[write_idx + 2] =
          Self::quantize_pack_scale(&splat.scale, &min_scl_lin, &max_scl_lin);
        // Color: pack as R:G:B:A (R is MSB, A is LSB) per spec.
        vertex_u32[write_idx + 3] = Self::pack_color_opacity(splat, &min_col, &max_col);

        if has_sh_data {
          let sh_off = (i * CHUNK_SIZE + j) * 45;
          let packed = Self::quantize_sh_rest(&splat.spherical_harmonics_rest);
          sh_bytes[sh_off..sh_off + 45].copy_from_slice(&packed);
        }
      }

      // We skip writing any padded entries beyond the real splat count. `vertex_u32` is sized
      // to exactly `num_splats * 4`, so the final chunk will not overflow.
    }

    // --- Stage 4: Write binary data in the same order as the header ---
    // First: `chunk_f32` as f32 little-endian values.
    for &f in &chunk_f32 {
      writer.write_all(&f.to_le_bytes()).map_err(map_io_err)?;
    }

    // Second: `vertex_u32` as u32 little-endian values.
    for &v in &vertex_u32 {
      writer.write_all(&v.to_le_bytes()).map_err(map_io_err)?;
    }

    // Finally: optional `sh` bytes if present.
    if has_sh_data {
      writer.write_all(&sh_bytes).map_err(map_io_err)?;
    }

    Ok(())
  }
}

// Helper implementation for PlyCompressedExporter
impl PlyCompressedExporter {
  /// Returns references to the splats ordered along a Morton curve for better chunk locality.
  fn morton_sorted(splats: &[GaussianSplat]) -> Vec<&GaussianSplat> {
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for s in splats {
      for i in 0..3 {
        min[i] = min[i].min(s.position[i]);
        max[i] = max[i].max(s.position[i]);
      }
    }
    fn spread(x: u32) -> u64 {
      // spread 10 bits so there are two zero bits between each
      let mut x = x as u64 & 0x3FF;
      x = (x | (x << 16)) & 0x030000FF;
      x = (x | (x << 8)) & 0x0300F00F;
      x = (x | (x << 4)) & 0x030C30C3;
      x = (x | (x << 2)) & 0x09249249;
      x
    }
    let code = |s: &GaussianSplat| -> u64 {
      let mut c = [0u32; 3];
      for i in 0..3 {
        let r = max[i] - min[i];
        let n = if r > 0.0 { (s.position[i] - min[i]) / r } else { 0.0 };
        c[i] = (n.clamp(0.0, 1.0) * 1023.0) as u32;
      }
      spread(c[0]) | (spread(c[1]) << 1) | (spread(c[2]) << 2)
    };
    let mut v: Vec<(u64, &GaussianSplat)> = splats.iter().map(|s| (code(s), s)).collect();
    v.sort_by_key(|(c, _)| *c);
    v.into_iter().map(|(_, s)| s).collect()
  }

  // Bounding box for position remains the same.
  fn calculate_position_bounds(splats: &[&GaussianSplat]) -> ([f32; 3], [f32; 3]) {
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for s in splats {
      for i in 0..3 {
        min[i] = min[i].min(s.position[i]);
        max[i] = max[i].max(s.position[i]);
      }
    }
    (min, max)
  }

  fn calculate_scale_bounds(splats: &[&GaussianSplat]) -> ([f32; 3], [f32; 3]) {
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for s in splats {
      for i in 0..3 {
        let scale = s.scale[i].clamp(-20.0, 20.0);
        min[i] = min[i].min(scale);
        max[i] = max[i].max(scale);
      }
    }
    (min, max)
  }

  fn calculate_color_bounds(splats: &[&GaussianSplat]) -> ([f32; 3], [f32; 3]) {
    const SH_C0: f32 = 0.28209479177387814;
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for s in splats {
      for i in 0..3 {
        let val = s.spherical_harmonics_dc[i] * SH_C0 + 0.5;
        min[i] = min[i].min(val);
        max[i] = max[i].max(val);
      }
    }
    (min, max)
  }

  fn quantize_pack_position(pos: &[f32; 3], min: &[f32; 3], max: &[f32; 3]) -> u32 {
    let quantize = |val: f32, min_v: f32, max_v: f32, bits: u32| -> u32 {
      if (max_v - min_v).abs() < 1e-8 {
        return 0;
      }
      let norm = (val - min_v) / (max_v - min_v);
      let max_quant_val = ((1 << bits) - 1) as f32;
      (norm * max_quant_val).round().clamp(0.0, max_quant_val) as u32
    };
    let ix = quantize(pos[0], min[0], max[0], 11);
    let iy = quantize(pos[1], min[1], max[1], 10);
    let iz = quantize(pos[2], min[2], max[2], 11);
    // Pack with x in the most significant 11 bits, y in the middle 10 bits, z in the least 11 bits.
    (ix << 21) | (iy << 11) | iz
  }

  fn quantize_pack_scale(log_scale: &[f32; 3], min: &[f32; 3], max: &[f32; 3]) -> u32 {
    let quantize = |val: f32, min_v: f32, max_v: f32, bits: u32| -> u32 {
      if (max_v - min_v).abs() < 1e-8 {
        return 0;
      }
      let norm = (val - min_v) / (max_v - min_v);
      let max_quant_val = ((1 << bits) - 1) as f32;
      (norm * max_quant_val).round().clamp(0.0, max_quant_val) as u32
    };
    let isx = quantize(log_scale[0].clamp(-20.0, 20.0), min[0], max[0], 11);
    let isy = quantize(log_scale[1].clamp(-20.0, 20.0), min[1], max[1], 10);
    let isz = quantize(log_scale[2].clamp(-20.0, 20.0), min[2], max[2], 11);
    // Pack with x in the most significant 11 bits, y in the middle 10 bits, z in the least 11 bits.
    (isx << 21) | (isy << 11) | isz
  }

  /// Rotation is (w, x, y, z). Largest-component packing: the largest component's index
  /// (in w,x,y,z order) goes in the top 2 bits, the remaining three (in index order, first one
  /// in the most significant position) are stored as 10-bit values mapped from
  /// [-1/sqrt(2), 1/sqrt(2)]. The quaternion is negated so the omitted component is positive.
  fn quantize_pack_rotation(rot: &[f32; 4]) -> u32 {
    let mut q = *rot;
    let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if len > 1e-8 {
      for v in &mut q {
        *v /= len;
      }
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
      for v in &mut q {
        *v = -*v;
      }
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

  fn pack_color_opacity(splat: &GaussianSplat, min: &[f32; 3], max: &[f32; 3]) -> u32 {
    const SH_C0: f32 = 0.28209479177387814;
    let quantize_color = |val: f32, min_v: f32, max_v: f32| -> u32 {
      if (max_v - min_v).abs() < 1e-8 {
        return 0;
      }
      let norm = (val - min_v) / (max_v - min_v);
      (norm * 255.0).round().clamp(0.0, 255.0) as u32
    };

    let r = quantize_color(
      splat.spherical_harmonics_dc[0] * SH_C0 + 0.5,
      min[0],
      max[0],
    );
    let g = quantize_color(
      splat.spherical_harmonics_dc[1] * SH_C0 + 0.5,
      min[1],
      max[1],
    );
    let b = quantize_color(
      splat.spherical_harmonics_dc[2] * SH_C0 + 0.5,
      min[2],
      max[2],
    );

    let sigmoid = 1.0 / (1.0 + (-splat.opacity).exp());
    let a = (sigmoid * 255.0).round().clamp(0.0, 255.0) as u32;

    // Pack as R (MSB) : G : B : A (LSB) per spec.
    (r << 24) | (g << 16) | (b << 8) | a
  }

  // SH (Rest) packing is correct.
  fn quantize_sh_rest(sh: &[f32]) -> [u8; 45] {
    // Map each coefficient from roughly [-4, +4] to [0, 255] using:
    // n = (val / 8) + 0.5; byte = floor(n * 256).
    let mut packed = [0u8; 45];
    for i in 0..45 {
      let val = sh.get(i).copied().unwrap_or(0.0);
      let nvalue = (val / 8.0) + 0.5;
      packed[i] = (nvalue * 256.0).floor().clamp(0.0, 255.0) as u8;
    }
    packed
  }
}

// --- STREAMING (scratch-buffer based) ---
//
// Memory use: 16 bytes per splat for the Morton order (code + index), plus one chunk of
// 256 splats. Splat data stays in the store. Output is produced in three sequential passes
// (chunk bounds, packed vertices, SH) because the format stores them as separate elements.

mod stream {
  use super::*;
  pub const CHUNK_SIZE: usize = 256;
  const SH_C0: f32 = 0.28209479177387814;

  pub fn spread(x: u32) -> u64 {
    let mut x = x as u64 & 0x3FF;
    x = (x | (x << 16)) & 0x030000FF;
    x = (x | (x << 8)) & 0x0300F00F;
    x = (x | (x << 4)) & 0x030C30C3;
    x = (x | (x << 2)) & 0x09249249;
    x
  }

  pub fn morton(pos: [f32; 3], min: &[f32; 3], max: &[f32; 3]) -> u64 {
    let mut c = [0u32; 3];
    for i in 0..3 {
      let r = max[i] - min[i];
      let n = if r > 0.0 { (pos[i] - min[i]) / r } else { 0.0 };
      c[i] = (n.clamp(0.0, 1.0) * 1023.0) as u32;
    }
    spread(c[0]) | (spread(c[1]) << 1) | (spread(c[2]) << 2)
  }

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
    (quantize(g(0), min[0], max[0], 11) << 21) | (quantize(g(1), min[1], max[1], 10) << 11) | quantize(g(2), min[2], max[2], 11)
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
      ((val - min_v) / (max_v - min_v) * 255.0).round().clamp(0.0, 255.0) as u32
    };
    let dc = s.0[SH_DC..SH_DC + 3].to_vec();
    let r = q(dc[0] * SH_C0 + 0.5, b[12], b[15]);
    let g = q(dc[1] * SH_C0 + 0.5, b[13], b[16]);
    let bl = q(dc[2] * SH_C0 + 0.5, b[14], b[17]);
    let a = ((1.0 / (1.0 + (-s.opacity()).exp())) * 255.0).round().clamp(0.0, 255.0) as u32;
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
    let werr = |e: std::io::Error| ConversionError::WriteError { format: "PLY (Compressed)".to_string(), message: e.to_string() };

    if store.len() > u32::MAX as u64 {
      return Err(ConversionError::WriteError {
        format: "PLY (Compressed)".to_string(),
        message: "too many splats (more than u32::MAX)".to_string(),
      });
    }
    let n = store.len() as usize;
    let degree = store.sh_degree();
    let n_rest = sh_rest_len(degree);
    let num_chunks = n.div_ceil(CHUNK_SIZE);

    // Scan 1: position bounds (for the Morton code) and whether any SH data is non-zero.
    let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
    let mut has_sh = false;
    store.for_each_chunk(4096, |b| {
      for s in b.iter() {
        let p = s.position();
        for i in 0..3 {
          min[i] = min[i].min(p[i]);
          max[i] = max[i].max(p[i]);
        }
        if !has_sh && s.sh_rest().iter().any(|v| v.abs() > 1e-6) {
          has_sh = true;
        }
      }
      Ok(())
    })?;
    let has_sh = has_sh && n_rest > 0;

    // Scan 2: Morton codes. Ties break on index, matching a stable sort.
    let mut order: Vec<(u64, u32)> = Vec::with_capacity(n);
    store.for_each_chunk(4096, |b| {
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
      "min_x", "min_y", "min_z", "max_x", "max_y", "max_z", "min_scale_x", "min_scale_y", "min_scale_z", "max_scale_x",
      "max_scale_y", "max_scale_z", "min_r", "min_g", "min_b", "max_r", "max_g", "max_b",
    ] {
      h += &format!("property float {p}\n");
    }
    h += &format!("element vertex {n}\n");
    for p in ["packed_position", "packed_rotation", "packed_scale", "packed_color"] {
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

    // Pass A: chunk bounds.
    let mut bounds: Vec<[f32; 18]> = Vec::with_capacity(num_chunks);
    for c in 0..num_chunks {
      load(&mut block, c)?;
      let b = chunk_bounds(&block);
      b.iter().for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
      bounds.push(b);
    }
    writer.write_all(&out).map_err(werr)?;

    // Pass B: packed vertices.
    for c in 0..num_chunks {
      load(&mut block, c)?;
      out.clear();
      for s in block.iter() {
        let b = &bounds[c];
        for v in [pack_position(s, b), pack_rotation(s.rotation()), pack_scale(s, b), pack_color(s, b)] {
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
