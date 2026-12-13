use crate::record::{SplatBlock, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, Exporter, GaussianSplat, Importer, Scene, StreamExporter, StreamImporter};
use spz_rs::{UnpackedGaussian, load_packed_gaussians_from_spz_buffer};

pub struct SpzImporter;
pub struct SpzV2Exporter;

// logit(1 - 1e-6), keeps opacity finite for alpha bytes 0 and 255
const MAX_OPACITY_LOGIT: f32 = 13.8155;

fn unpack_sh_rest(unpacked: &UnpackedGaussian) -> Vec<f32> {
  let mut sh_rest = vec![0.0f32; 45]; // preallocate all 45 slots

  for i in 0..15 {
    sh_rest[i] = unpacked.sh_r[i] as f32;
    sh_rest[i + 15] = unpacked.sh_g[i] as f32;
    sh_rest[i + 30] = unpacked.sh_b[i] as f32;
  }

  sh_rest
}

impl Importer for SpzImporter {
  fn import(reader: &mut impl std::io::Read) -> Result<Scene, ConversionError> {
    let packed_gaussians = load_packed_gaussians_from_spz_buffer(reader)?;

    let mut splats: Vec<GaussianSplat> = Vec::with_capacity(packed_gaussians.num_points);

    for i in 0..packed_gaussians.num_points {
      let unpacked_gaussian = packed_gaussians.unpack(i);

      // `alpha` is already a logit, but is infinite at the extremes
      let opacity = unpacked_gaussian
        .alpha
        .clamp(-MAX_OPACITY_LOGIT, MAX_OPACITY_LOGIT);

      let splat = GaussianSplat {
        position: [
          unpacked_gaussian.position[0],
          unpacked_gaussian.position[1],
          unpacked_gaussian.position[2],
        ],
        normal: [0f32, 0f32, 0f32],
        spherical_harmonics_dc: unpacked_gaussian.color,
        spherical_harmonics_rest: unpack_sh_rest(&unpacked_gaussian),
        opacity: opacity,
        scale: unpacked_gaussian.scale,
        rotation: unpacked_gaussian.rotation,
      };

      splats.push(splat);
    }

    Ok(Scene { splats })
  }
}

impl Exporter for SpzV2Exporter {
  fn export(scene: &Scene, writer: &mut impl std::io::Write) -> Result<(), ConversionError> {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    let map_io_err = |e: std::io::Error| ConversionError::WriteError {
      format: "SPZ".to_string(),
      message: e.to_string(),
    };

    // Header fields
    let sh_degree: u8 = 3; // 15 coeffs/channel
    let version: u32 = 2; // fixed-point 3-byte coordinates
    let flags: u8 = 0;

    let num_points = scene.splats.len();
    let num_points_u32 = num_points as u32;

    // Choose fractional_bits adaptively to maximize precision without overflow
    // Store signed 24-bit fixed-point (range [-8388608, 8388607]).
    // Need: max(|coord|) * 2^fractional_bits <= 8388607
    let mut max_abs = 0f32;
    for s in &scene.splats {
      // magnitude doesn't change with sign flips, so use raw positions
      for &c in &s.position {
        let a = c.abs();
        if a > max_abs {
          max_abs = a;
        }
      }
    }

    // If everything is at the origin, just pick a high fractional precision.
    let max_val = if max_abs.is_finite() { max_abs } else { 0.0 };
    let max_fixed_mag: f32 = 8_388_607.0; // 2^23 - 1

    // fb_max_safe = floor(log2(max_fixed_mag / max_val))
    // Clamp to a reasonable range [4..20] to avoid dumb extremes.
    let fb_from_range = if max_val <= 1e-12 {
      20i32
    } else {
      ((max_fixed_mag / max_val).log2().floor() as i32).max(0)
    };
    let fractional_bits_i32 = fb_from_range.clamp(4, 20);
    let fractional_bits: u8 = fractional_bits_i32 as u8;

    let scale_pos = (1u32 << fractional_bits) as f32; // multiplier to convert position -> fixed24

    // helpers
    #[inline]
    fn clamp_u8i(v: i32) -> u8 {
      if v < 0 {
        0
      } else if v > 255 {
        255
      } else {
        v as u8
      }
    }
    #[inline]
    fn clamp_u8f(v: f32) -> u8 {
      if !v.is_finite() {
        0
      } else {
        let r = v.round() as i32;
        clamp_u8i(r)
      }
    }

    // Preallocate component buffers (contiguous, cache-friendly)
    let mut positions: Vec<u8> = Vec::with_capacity(num_points * 9); // 3 coords * 3 bytes
    let mut alphas: Vec<u8> = Vec::with_capacity(num_points); // 1 byte
    let mut colors: Vec<u8> = Vec::with_capacity(num_points * 3); // 3 bytes
    let mut scales: Vec<u8> = Vec::with_capacity(num_points * 3); // 3 bytes
    let mut rotations: Vec<u8> = Vec::with_capacity(num_points * 3); // 3 bytes (x,y,z only)
    let mut sh: Vec<u8> = Vec::with_capacity(num_points * 45); // 15*3 bytes

    const COLOR_SCALE: f32 = 0.15;

    for splat in &scene.splats {
      // Positions
      let coords = [splat.position[0], splat.position[1], splat.position[2]];
      for &coord in &coords {
        // fixed24 = round(coord * scale_pos), then store little-endian 3 bytes
        let fixed = (coord * scale_pos).round() as i32;
        positions.push((fixed & 0xff) as u8);
        positions.push(((fixed >> 8) & 0xff) as u8);
        positions.push(((fixed >> 16) & 0xff) as u8);
      }

      // Alpha: apply sigmoid to the logit, then 0..1 -> 0..255
      let a = 1.0 / (1.0 + (-splat.opacity).exp());
      alphas.push(clamp_u8f(a * 255.0));

      // Color DC
      for &c in &splat.spherical_harmonics_dc {
        let packed = ((c * COLOR_SCALE) + 0.5) * 255.0;
        colors.push(clamp_u8f(packed));
      }

      // Scales
      for &s in &splat.scale {
        let q = ((s + 10.0) * 16.0).round() as i32;
        scales.push(clamp_u8i(q));
      }

      // Rotation: store x,y,z as bytes
      let x = splat.rotation[1];
      let y = splat.rotation[2];
      let z = splat.rotation[3];
      rotations.push(clamp_u8f((x + 1.0) * 127.5));
      rotations.push(clamp_u8f((y + 1.0) * 127.5));
      rotations.push(clamp_u8f((z + 1.0) * 127.5));

      // SH rest (15 per channel; interleaved r,g,b per coefficient)
      // inverse of: unquantize_sh(x) = (x - 128) / 128
      for i in 0..15 {
        let r = *splat.spherical_harmonics_rest.get(i).unwrap_or(&0.0);
        let g = *splat.spherical_harmonics_rest.get(i + 15).unwrap_or(&0.0);
        let b = *splat.spherical_harmonics_rest.get(i + 30).unwrap_or(&0.0);
        sh.push(clamp_u8f(r * 128.0 + 128.0));
        sh.push(clamp_u8f(g * 128.0 + 128.0));
        sh.push(clamp_u8f(b * 128.0 + 128.0));
      }
    }

    // Build header (same as before, but with our adaptive fractional_bits)
    let magic: u32 = 0x5053474e;
    let mut header_bytes: [u8; 16] = [0; 16];
    header_bytes[0..4].copy_from_slice(&magic.to_le_bytes());
    header_bytes[4..8].copy_from_slice(&version.to_le_bytes());
    header_bytes[8..12].copy_from_slice(&num_points_u32.to_le_bytes());
    header_bytes[12] = sh_degree;
    header_bytes[13] = fractional_bits;
    header_bytes[14] = flags;
    header_bytes[15] = 0; // reserved

    // Gzip
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());

    encoder.write_all(&header_bytes).map_err(map_io_err)?;
    encoder.write_all(&positions).map_err(map_io_err)?;
    encoder.write_all(&alphas).map_err(map_io_err)?;
    encoder.write_all(&colors).map_err(map_io_err)?;
    encoder.write_all(&scales).map_err(map_io_err)?;
    encoder.write_all(&rotations).map_err(map_io_err)?;
    encoder.write_all(&sh).map_err(map_io_err)?;

    let output = encoder.finish().map_err(map_io_err)?;
    writer.write_all(&output).map_err(map_io_err)?;
    Ok(())
  }
}

// --- STREAMING (scratch-buffer based) ---
//
// SPZ is a gzip stream of a 16-byte header followed by planar sections (all positions, then
// all alphas, colors, scales, rotations, SH). Sections arrive one after another, so the
// importer fills the store field-by-field: one sequential pass over the store per section.
// Supports versions 1 (float16 positions) and 2 (24-bit fixed point), any SH degree.

fn spz_err(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError { format: "SPZ".to_string(), message: message.into() }
}

fn half_to_f32(h: u16) -> f32 {
  let sign = if h >> 15 == 1 { -1.0 } else { 1.0 };
  let exp = ((h >> 10) & 0x1f) as i32;
  let man = (h & 0x3ff) as f32;
  match exp {
    0 => sign * 2f32.powi(-14) * man / 1024.0,
    31 => if man == 0.0 { sign * f32::INFINITY } else { f32::NAN },
    _ => sign * 2f32.powi(exp - 15) * (1.0 + man / 1024.0),
  }
}

/// Number of SH rest floats per channel for a degree: 0, 3, 8, 15, ...
fn sh_per_channel(degree: u32) -> usize {
  sh_rest_len(degree) / 3
}

impl StreamImporter for SpzImporter {
  fn import_splats<R: std::io::Read, S: ScratchBuffer>(reader: R, scratch: S) -> Result<SplatStore<S>, ConversionError> {
    use crate::record::{OPACITY, ROTATION, SCALE, SH_DC, SH_REST};
    const BATCH: usize = 4096;
    const COLOR_SCALE: f32 = 0.15;

    let mut r = flate2::read::GzDecoder::new(reader);
    let rd = |r: &mut dyn std::io::Read, buf: &mut [u8], what: &str| -> Result<(), ConversionError> {
      r.read_exact(buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof { spz_err(format!("file truncated while reading {what}")) } else { e.into() }
      })
    };

    let mut h = [0u8; 16];
    rd(&mut r, &mut h, "header")?;
    if u32::from_le_bytes(h[0..4].try_into().unwrap()) != 0x5053474e {
      return Err(spz_err("header not found (bad magic)"));
    }
    let version = u32::from_le_bytes(h[4..8].try_into().unwrap());
    if !(1..=2).contains(&version) {
      return Err(spz_err(format!("unsupported SPZ version {version}")));
    }
    let n = u32::from_le_bytes(h[8..12].try_into().unwrap()) as u64;
    let degree = h[12] as u32;
    let frac_scale = 2f32.powi(-(h[13] as i32));
    let pos_bytes = if version == 1 { 6 } else { 9 };
    let per_channel = sh_per_channel(degree);

    let mut store = SplatStore::new(scratch, degree);
    let mut block = SplatBlock::new(degree);
    let mut buf = vec![0u8; BATCH * pos_bytes];

    // Section 1: positions create the records.
    let mut done = 0u64;
    while done < n {
      let c = (n - done).min(BATCH as u64) as usize;
      rd(&mut r, &mut buf[..c * pos_bytes], "positions")?;
      block.clear();
      for rec in buf[..c * pos_bytes].chunks_exact(pos_bytes) {
        let mut s = block.push_zeroed();
        let mut p = [0f32; 3];
        for i in 0..3 {
          p[i] = if version == 1 {
            half_to_f32(u16::from_le_bytes([rec[i * 2], rec[i * 2 + 1]]))
          } else {
            let mut v = rec[i * 3] as i32 | (rec[i * 3 + 1] as i32) << 8 | (rec[i * 3 + 2] as i32) << 16;
            if v & 0x800000 != 0 {
              v |= 0xff000000u32 as i32;
            }
            v as f32 * frac_scale
          };
        }
        s.set_position(p);
      }
      store.append_block(&block)?;
      done += c as u64;
    }
    store.flush()?;

    // Sections 2..: read a batch, update the matching records in place.
    let mut section = |bytes_per: usize,
                       what: &str,
                       f: &mut dyn FnMut(&mut [f32], &[u8])|
     -> Result<(), ConversionError> {
      if bytes_per == 0 {
        return Ok(());
      }
      let mut buf = vec![0u8; BATCH * bytes_per];
      let mut done = 0u64;
      while done < n {
        let c = (n - done).min(BATCH as u64) as usize;
        rd(&mut r, &mut buf[..c * bytes_per], what)?;
        store.read_range(done, c, &mut block)?;
        for (j, rec) in buf[..c * bytes_per].chunks_exact(bytes_per).enumerate() {
          f(block.get_mut(j).0, rec);
        }
        store.write_range(done, &block)?;
        done += c as u64;
      }
      Ok(())
    };

    // alpha is already a logit once unquantised, but is infinite at the extremes
    const MAX_OPACITY_LOGIT: f32 = 13.8155;
    section(1, "alphas", &mut |s, b| {
      let a = b[0] as f32 / 255.0;
      s[OPACITY] = (a / (1.0 - a)).ln().clamp(-MAX_OPACITY_LOGIT, MAX_OPACITY_LOGIT);
    })?;
    section(3, "colors", &mut |s, b| {
      for i in 0..3 {
        s[SH_DC + i] = (b[i] as f32 / 255.0 - 0.5) / COLOR_SCALE;
      }
    })?;
    section(3, "scales", &mut |s, b| {
      for i in 0..3 {
        s[SCALE + i] = b[i] as f32 / 16.0 - 10.0;
      }
    })?;
    section(3, "rotations", &mut |s, b| {
      let xyz = [b[0] as f32 / 127.5 - 1.0, b[1] as f32 / 127.5 - 1.0, b[2] as f32 / 127.5 - 1.0];
      s[ROTATION] = (1.0 - xyz.iter().map(|v| v * v).sum::<f32>()).sqrt().max(0.0);
      s[ROTATION + 1..ROTATION + 4].copy_from_slice(&xyz);
    })?;
    // SH bytes are interleaved r,g,b per coefficient, same as our coefficient-major layout.
    section(per_channel * 3, "spherical harmonics", &mut |s, b| {
      for (i, v) in b.iter().enumerate() {
        s[SH_REST + i] = (*v as f32 - 128.0) / 128.0;
      }
    })?;

    store.flush()?;
    Ok(store)
  }
}

impl StreamExporter for SpzV2Exporter {
  fn export_splats<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    writer: W,
  ) -> Result<(), ConversionError> {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write as _;

    let werr = |e: std::io::Error| ConversionError::WriteError { format: "SPZ".to_string(), message: e.to_string() };
    const COLOR_SCALE: f32 = 0.15;
    const CHUNK: usize = 4096;

    fn u8i(v: i32) -> u8 {
      v.clamp(0, 255) as u8
    }
    fn u8f(v: f32) -> u8 {
      if v.is_finite() { u8i(v.round() as i32) } else { 0 }
    }

    // SPZ v2 supports SH degree <= 3; anything higher is truncated.
    let degree = store.sh_degree().min(3);
    let per_channel = sh_per_channel(degree);

    // Pick the number of fractional bits for 24-bit fixed point from the largest coordinate.
    let mut max_abs = 0f32;
    store.for_each_chunk(CHUNK, |b| {
      for s in b.iter() {
        for c in s.position() {
          max_abs = max_abs.max(c.abs());
        }
      }
      Ok(())
    })?;
    let max_val = if max_abs.is_finite() { max_abs } else { 0.0 };
    let fb_from_range = if max_val <= 1e-12 { 20 } else { ((8_388_607.0f32 / max_val).log2().floor() as i32).max(0) };
    let fractional_bits = fb_from_range.clamp(4, 20) as u8;
    let scale_pos = (1u32 << fractional_bits) as f32;

    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&0x5053474eu32.to_le_bytes());
    header[4..8].copy_from_slice(&2u32.to_le_bytes());
    header[8..12].copy_from_slice(&(store.len() as u32).to_le_bytes());
    header[12] = degree as u8;
    header[13] = fractional_bits;

    let mut enc = GzEncoder::new(writer, Compression::fast());
    enc.write_all(&header).map_err(werr)?;

    // One pass over the store per section (sections are planar in the file).
    let mut out: Vec<u8> = Vec::new();
    let mut pass = |f: &mut dyn FnMut(crate::record::SplatRef<'_>, &mut Vec<u8>)| -> Result<(), ConversionError> {
      store.for_each_chunk(CHUNK, |b| {
        out.clear();
        b.iter().for_each(|s| f(s, &mut out));
        enc.write_all(&out).map_err(werr)
      })
    };

    pass(&mut |s, o| {
      for c in s.position() {
        let fixed = (c * scale_pos).round() as i32;
        o.extend_from_slice(&[(fixed & 0xff) as u8, ((fixed >> 8) & 0xff) as u8, ((fixed >> 16) & 0xff) as u8]);
      }
    })?;
    pass(&mut |s, o| o.push(u8f(255.0 / (1.0 + (-s.opacity()).exp()))))?;
    pass(&mut |s, o| s.sh_dc().iter().for_each(|&c| o.push(u8f((c * COLOR_SCALE + 0.5) * 255.0))))?;
    pass(&mut |s, o| s.scale().iter().for_each(|&v| o.push(u8i(((v + 10.0) * 16.0).round() as i32))))?;
    pass(&mut |s, o| {
      let q = s.rotation();
      (1..4).for_each(|i| o.push(u8f((q[i] + 1.0) * 127.5)));
    })?;
    if per_channel > 0 {
      pass(&mut |s, o| s.sh_rest()[..per_channel * 3].iter().for_each(|&v| o.push(u8f(v * 128.0 + 128.0))))?;
    }

    enc.finish().map_err(werr)?.flush().map_err(werr)
  }
}
