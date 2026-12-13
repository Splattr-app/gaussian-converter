//! KSPLAT, the compact format of [GaussianSplats3D](https://github.com/mkkellogg/GaussianSplats3D).
//!
//! Layout (all little-endian): a 4096-byte header, one 1024-byte header per section, then the
//! sections. A section is `[partial bucket lengths: u32 each][bucket centres: 3 x f32 each]`
//! (compression levels 1 and 2 only) followed by one fixed-size record per splat:
//!
//! | level | position | scale | rotation | colour | SH |
//! |-------|----------|-------|----------|--------|----|
//! | 0 | 3 x f32 | 3 x f32 | 4 x f32 | RGBA u8 | f32 |
//! | 1 | 3 x u16, relative to the bucket centre | 3 x f16 | 4 x f16 | RGBA u8 | f16 |
//! | 2 | as level 1 | f16 | f16 | RGBA u8 | u8 over the header's min/max |
//!
//! Scale is stored linear (we keep it as a log), rotation as `w x y z`, and colour as the
//! 8-bit sRGB-style value `(0.5 + C0 * dc) * 255` with opacity in the alpha byte. The format
//! stores at most SH degree 2, and the SH values of a band are grouped per colour channel.
//!
//! Reading takes any section layout the reference loader accepts. Writing makes one section,
//! and drops SH bands above 2 (the format cannot hold them).

use crate::record::{SplatBlock, SplatRef, batch_len, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter, StreamImporter};

pub struct KsplatImporter;
pub struct KsplatExporter<const LEVEL: u8>;
/// Compression level 0: 32-bit floats.
pub type Ksplat0Exporter = KsplatExporter<0>;
/// Compression level 1: 16-bit positions and half floats.
pub type Ksplat1Exporter = KsplatExporter<1>;
/// Compression level 2: as level 1, with 8-bit SH.
pub type Ksplat2Exporter = KsplatExporter<2>;

const HEADER_BYTES: usize = 4096;
const SECTION_HEADER_BYTES: usize = 1024;
/// Real files have a handful of sections; this only stops a hostile header from claiming
/// gigabytes of section headers.
const MAX_SECTIONS: u32 = 1024;
const MAX_SH_DEGREE: u32 = 2;
const SH_C0: f32 = 0.282_094_8;
const DEFAULT_SH_HALF_RANGE: f32 = 1.5;
const DEFAULT_SCALE_RANGE: u32 = 32767;
const BUCKET_BYTES: u64 = 12;
/// Writer settings, the reference tool's defaults.
const WRITE_BLOCK_SIZE: f32 = 5.0;
const WRITE_BUCKET_SIZE: u32 = 256;

fn perr(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "KSPLAT".to_string(),
    message: message.into(),
  }
}

fn werr(message: impl Into<String>) -> ConversionError {
  ConversionError::WriteError {
    format: "KSPLAT".to_string(),
    message: message.into(),
  }
}

// --- half floats ---

fn half_to_f32(h: u16) -> f32 {
  let s = ((h >> 15) & 1) as u32;
  let e = ((h >> 10) & 0x1f) as u32;
  let m = (h & 0x3ff) as u32;
  if e == 0 {
    let v = m as f32 * (1.0 / 16_777_216.0);
    return if s == 1 { -v } else { v };
  }
  if e == 31 {
    return f32::from_bits((s << 31) | 0x7f80_0000 | (m << 13));
  }
  f32::from_bits((s << 31) | ((e + 112) << 23) | (m << 13))
}

/// Round to nearest even; values beyond the half range saturate, NaN becomes 0.
fn f32_to_half(f: f32) -> u16 {
  let f = if f.is_nan() {
    0.0
  } else {
    f.clamp(-65504.0, 65504.0)
  };
  let x = f.to_bits();
  let sign = ((x >> 16) & 0x8000) as u16;
  let exp = ((x >> 23) & 0xff) as i32;
  let man = x & 0x7f_ffff;
  if exp == 0 {
    return sign;
  }
  let e = exp - 127 + 15;
  if e <= 0 {
    if e < -10 {
      return sign;
    }
    let m = man | 0x80_0000;
    let shift = (14 - e) as u32;
    let mut h = m >> shift;
    let rem = m & ((1 << shift) - 1);
    let half = 1 << (shift - 1);
    if rem > half || (rem == half && h & 1 == 1) {
      h += 1;
    }
    return sign | h as u16;
  }
  let mut h = ((e as u32) << 10) | (man >> 13);
  let rem = man & 0x1fff;
  if rem > 0x1000 || (rem == 0x1000 && h & 1 == 1) {
    h += 1;
  }
  sign | h.min(0x7bff) as u16
}

// --- layout ---

struct Layout {
  level: u8,
  degree: u32,
}

impl Layout {
  fn sh_values(&self) -> usize {
    [0, 9, 24][self.degree as usize]
  }
  fn sh_bytes_each(&self) -> usize {
    [4, 2, 1][self.level as usize]
  }
  fn scale_offset(&self) -> usize {
    if self.level == 0 { 12 } else { 6 }
  }
  fn rotation_offset(&self) -> usize {
    2 * self.scale_offset()
  }
  fn colour_offset(&self) -> usize {
    if self.level == 0 { 40 } else { 20 }
  }
  fn sh_offset(&self) -> usize {
    self.colour_offset() + 4
  }
  fn record_bytes(&self) -> usize {
    self.sh_offset() + self.sh_values() * self.sh_bytes_each()
  }
}

/// Our coefficient-major rest index for the `i`-th stored SH value. The file groups each band
/// by channel: band 1 is `[r1 r2 r3 g1 g2 g3 b1 b2 b3]`, band 2 is five per channel.
fn rest_index(i: usize) -> usize {
  if i < 9 {
    (i % 3) * 3 + i / 3
  } else {
    let t = i - 9;
    (3 + t % 5) * 3 + t / 5
  }
}

fn le_u16(b: &[u8], at: usize) -> u16 {
  u16::from_le_bytes([b[at], b[at + 1]])
}
fn le_u32(b: &[u8], at: usize) -> u32 {
  u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn le_f32(b: &[u8], at: usize) -> f32 {
  f32::from_bits(le_u32(b, at))
}

fn finite_or(v: f32, d: f32) -> f32 {
  if v.is_finite() { v } else { d }
}

// --- import ---

struct Section {
  count: u64,
  degree: u32,
  bucket_size: u32,
  bucket_count: u64,
  full_buckets: u64,
  partial_buckets: u64,
  half_block: f32,
  scale_range: u32,
}

fn read_exact_or<R: std::io::Read>(
  r: &mut R,
  buf: &mut [u8],
  what: &str,
) -> Result<(), ConversionError> {
  r.read_exact(buf).map_err(|e| {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
      perr(format!("file ends inside the {what}"))
    } else {
      perr(e.to_string())
    }
  })
}

/// Read `count` little-endian 4-byte values, growing the result with the bytes actually read so
/// a header that claims billions of entries cannot allocate them up front.
fn read_words<R: std::io::Read>(
  r: &mut R,
  count: u64,
  what: &str,
) -> Result<Vec<u32>, ConversionError> {
  let mut out = Vec::new();
  let mut buf = vec![0u8; 4 * 16384];
  let mut left = count;
  while left > 0 {
    let n = left.min(16384) as usize;
    read_exact_or(r, &mut buf[..n * 4], what)?;
    out.extend(
      buf[..n * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c)),
    );
    left -= n as u64;
  }
  Ok(out)
}

fn parse_section(b: &[u8], level: u8, index: usize) -> Result<Section, ConversionError> {
  let count = le_u32(b, 4) as u64; // maxSplatCount: what the reference loader uses
  let bucket_size = le_u32(b, 8);
  let bucket_count = le_u32(b, 12) as u64;
  let block = le_f32(b, 16);
  let bucket_storage = le_u16(b, 20);
  let scale_range = le_u32(b, 24);
  let full = le_u32(b, 32) as u64;
  let partial = le_u32(b, 36) as u64;
  let degree = le_u16(b, 40) as u32;
  let at = |m: String| perr(format!("section {index}: {m}"));
  if degree > MAX_SH_DEGREE {
    return Err(at(format!(
      "SH degree {degree} is not supported (KSPLAT stores degree 0 to {MAX_SH_DEGREE})"
    )));
  }
  if level == 0 {
    if bucket_count != 0 || partial != 0 {
      return Err(at("an uncompressed section cannot have buckets".into()));
    }
  } else {
    if bucket_storage != BUCKET_BYTES as u16 {
      return Err(at(format!("unexpected bucket size {bucket_storage}")));
    }
    if bucket_size == 0 {
      return Err(at("bucket size is 0".into()));
    }
    if bucket_count != full + partial {
      return Err(at("bucket counts do not add up".into()));
    }
    if !(block.is_finite() && block > 0.0) {
      return Err(at(format!("invalid bucket block size {block}")));
    }
  }
  Ok(Section {
    count,
    degree,
    bucket_size,
    bucket_count,
    full_buckets: full,
    partial_buckets: partial,
    half_block: block * 0.5,
    scale_range: if scale_range == 0 {
      DEFAULT_SCALE_RANGE
    } else {
      scale_range
    },
  })
}

impl StreamImporter for KsplatImporter {
  fn import_splats<R: std::io::Read, S: ScratchBuffer>(
    mut reader: R,
    scratch: S,
  ) -> Result<SplatStore<S>, ConversionError> {
    let mut head = vec![0u8; HEADER_BYTES];
    read_exact_or(&mut reader, &mut head, "header")?;
    let (major, minor) = (head[0], head[1]);
    if major != 0 || minor < 1 {
      return Err(perr(format!("unsupported KSPLAT version {major}.{minor}")));
    }
    let section_total = le_u32(&head, 4);
    let level = le_u16(&head, 20);
    if level > 2 {
      return Err(perr(format!("unknown compression level {level}")));
    }
    let level = level as u8;
    if section_total > MAX_SECTIONS {
      return Err(perr(format!("{section_total} sections is not plausible")));
    }
    // A zero in the header means "use the default", as in the reference loader.
    let sh_min = Some(le_f32(&head, 36))
      .filter(|v| *v != 0.0 && v.is_finite())
      .unwrap_or(-DEFAULT_SH_HALF_RANGE);
    let sh_max = Some(le_f32(&head, 40))
      .filter(|v| *v != 0.0 && v.is_finite())
      .unwrap_or(DEFAULT_SH_HALF_RANGE);
    let sh_range = sh_max - sh_min;

    let mut sections = Vec::new();
    let mut sec_head = vec![0u8; SECTION_HEADER_BYTES];
    for i in 0..section_total as usize {
      read_exact_or(&mut reader, &mut sec_head, "section headers")?;
      sections.push(parse_section(&sec_head, level, i)?);
    }
    let degree = sections.iter().map(|s| s.degree).max().unwrap_or(0);
    let mut store = SplatStore::new(scratch, degree);
    let mut block = SplatBlock::new(degree);
    let rest_len = sh_rest_len(degree);

    for (si, sec) in sections.iter().enumerate() {
      if sec.count == 0 {
        continue;
      }
      let lay = Layout {
        level,
        degree: sec.degree,
      };
      // bucket tables
      let (partial_lens, centres) = if level >= 1 {
        let lens = read_words(&mut reader, sec.partial_buckets, "bucket table")?;
        let mut total = sec.full_buckets * sec.bucket_size as u64;
        for &l in &lens {
          if l == 0 || l > sec.bucket_size {
            return Err(perr(format!("section {si}: invalid bucket length {l}")));
          }
          total += l as u64;
        }
        if total != sec.count {
          return Err(perr(format!(
            "section {si}: buckets hold {total} splats but the section has {}",
            sec.count
          )));
        }
        let words = read_words(&mut reader, sec.bucket_count * 3, "bucket table")?;
        let centres: Vec<f32> = words.into_iter().map(f32::from_bits).collect();
        (lens, centres)
      } else {
        (Vec::new(), Vec::new())
      };
      let mut bucket = 0usize;
      let mut left_in_bucket = if level >= 1 {
        bucket_len(sec, &partial_lens, 0)
      } else {
        0
      };

      let rec = lay.record_bytes();
      let per_batch = batch_len(degree).min(4096);
      let mut buf = vec![0u8; per_batch * rec];
      let mut remaining = sec.count;
      let mut raw = [0f32; 24];
      while remaining > 0 {
        let n = remaining.min(per_batch as u64) as usize;
        read_exact_or(&mut reader, &mut buf[..n * rec], "splat data")?;
        block.clear();
        for r in buf[..n * rec].chunks_exact(rec) {
          let mut s = block.push_zeroed();
          let pos = if level == 0 {
            [le_f32(r, 0), le_f32(r, 4), le_f32(r, 8)]
          } else {
            while left_in_bucket == 0 {
              bucket += 1;
              left_in_bucket = bucket_len(sec, &partial_lens, bucket);
            }
            left_in_bucket -= 1;
            let c = &centres[bucket * 3..bucket * 3 + 3];
            let factor = sec.half_block / sec.scale_range as f32;
            let sr = sec.scale_range as f32;
            [0, 1, 2].map(|k| (le_u16(r, k * 2) as f32 - sr) * factor + c[k])
          };
          s.set_position(pos.map(|v| finite_or(v, 0.0)));

          let so = lay.scale_offset();
          let ro = lay.rotation_offset();
          let (scale, mut q) = if level == 0 {
            (
              [0, 1, 2].map(|k| le_f32(r, so + k * 4)),
              [0, 1, 2, 3].map(|k| le_f32(r, ro + k * 4)),
            )
          } else {
            (
              [0, 1, 2].map(|k| half_to_f32(le_u16(r, so + k * 2))),
              [0, 1, 2, 3].map(|k| half_to_f32(le_u16(r, ro + k * 2))),
            )
          };
          s.set_scale(scale.map(|v| finite_or(v, 0.0).max(1e-10).ln()));
          let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
          if len.is_finite() && len > 0.0 {
            q.iter_mut().for_each(|v| *v /= len);
          } else {
            q = [1.0, 0.0, 0.0, 0.0];
          }
          s.set_rotation(q);

          let co = lay.colour_offset();
          s.set_sh_dc([0, 1, 2].map(|k| (r[co + k] as f32 / 255.0 - 0.5) / SH_C0));
          let a = (r[co + 3] as f32 / 255.0).clamp(1e-6, 1.0 - 1e-6);
          s.set_opacity((a / (1.0 - a)).ln());

          let values = lay.sh_values();
          if values > 0 {
            let at = lay.sh_offset();
            for (i, v) in raw[..values].iter_mut().enumerate() {
              *v = match level {
                0 => le_f32(r, at + i * 4),
                1 => half_to_f32(le_u16(r, at + i * 2)),
                _ => r[at + i] as f32 / 255.0 * sh_range + sh_min,
              };
            }
            let rest = s.sh_rest_mut();
            debug_assert_eq!(rest.len(), rest_len);
            for (i, v) in raw[..values].iter().enumerate() {
              rest[rest_index(i)] = finite_or(*v, 0.0);
            }
          }
        }
        store.append_block(&block)?;
        remaining -= n as u64;
      }
    }
    store.flush()?;
    Ok(store)
  }
}

fn bucket_len(sec: &Section, partial: &[u32], bucket: usize) -> u32 {
  if (bucket as u64) < sec.full_buckets {
    sec.bucket_size
  } else {
    partial
      .get(bucket - sec.full_buckets as usize)
      .copied()
      .unwrap_or(0)
  }
}

// --- export ---

fn quant_u8(v: f32) -> u8 {
  v.round().clamp(0.0, 255.0) as u8
}

struct Encoder {
  lay: Layout,
  sh_min: f32,
  sh_range: f32,
}

impl Encoder {
  /// Append one splat. `centre` and `factor` are the bucket centre and the position scale for
  /// levels 1 and 2.
  fn push(&self, s: SplatRef<'_>, centre: [f32; 3], range: f32, out: &mut Vec<u8>) {
    let level = self.lay.level;
    let pos = s.position().map(|v| finite_or(v, 0.0));
    if level == 0 {
      pos
        .iter()
        .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
    } else {
      let factor = range / (WRITE_BLOCK_SIZE * 0.5);
      for k in 0..3 {
        let q = ((pos[k] - centre[k]) * factor).round() + range;
        let q = q.clamp(0.0, range * 2.0 + 1.0) as u16;
        out.extend_from_slice(&q.to_le_bytes());
      }
    }
    let scale = s.scale().map(|v| finite_or(v, -23.0).exp());
    let mut q = s.rotation();
    let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if len.is_finite() && len > 0.0 {
      q.iter_mut().for_each(|v| *v /= len);
    } else {
      q = [1.0, 0.0, 0.0, 0.0];
    }
    if level == 0 {
      scale
        .iter()
        .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
      q.iter()
        .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
    } else {
      scale
        .iter()
        .for_each(|v| out.extend_from_slice(&f32_to_half(*v).to_le_bytes()));
      q.iter()
        .for_each(|v| out.extend_from_slice(&f32_to_half(*v).to_le_bytes()));
    }
    let dc = s.sh_dc();
    out.extend_from_slice(&[
      quant_u8((finite_or(dc[0], 0.0) * SH_C0 + 0.5) * 255.0),
      quant_u8((finite_or(dc[1], 0.0) * SH_C0 + 0.5) * 255.0),
      quant_u8((finite_or(dc[2], 0.0) * SH_C0 + 0.5) * 255.0),
      quant_u8(1.0 / (1.0 + (-finite_or(s.opacity(), 0.0)).exp()) * 255.0),
    ]);
    let values = self.lay.sh_values();
    if values > 0 {
      let rest = s.sh_rest();
      for i in 0..values {
        let v = finite_or(rest[rest_index(i)], 0.0);
        match level {
          0 => out.extend_from_slice(&v.to_le_bytes()),
          1 => out.extend_from_slice(&f32_to_half(v).to_le_bytes()),
          _ => out.push(quant_u8((v - self.sh_min) / self.sh_range * 255.0)),
        }
      }
    }
  }
}

fn write_all<W: std::io::Write>(w: &mut W, bytes: &[u8]) -> Result<(), ConversionError> {
  w.write_all(bytes).map_err(|e| werr(e.to_string()))
}

/// Splat order, bucket centres, and the lengths of the partly filled buckets.
type BucketPlan = (Vec<u32>, Vec<[f32; 3]>, Vec<u32>);

/// Bucket the splats like the reference writer: one bucket per run of up to
/// `WRITE_BUCKET_SIZE` splats inside a cube of `WRITE_BLOCK_SIZE`. Full buckets come first,
/// then the partly filled ones. Returns the splat order, the bucket centres and the lengths of
/// the partly filled buckets.
fn plan_buckets<S: ScratchBuffer>(store: &SplatStore<S>) -> Result<BucketPlan, ConversionError> {
  let batch = batch_len(store.sh_degree());
  let mut min = [f32::INFINITY; 3];
  store.for_each_chunk(batch, |b| {
    for s in b.iter() {
      let p = s.position();
      for k in 0..3 {
        if p[k].is_finite() {
          min[k] = min[k].min(p[k]);
        }
      }
    }
    Ok(())
  })?;
  min.iter_mut().for_each(|m| *m = finite_or(*m, 0.0));
  let bs = WRITE_BLOCK_SIZE as f64;
  let mut keys: Vec<([u32; 3], u32)> = Vec::with_capacity(store.len() as usize);
  store.for_each_chunk(batch, |b| {
    for s in b.iter() {
      let p = s.position().map(|v| finite_or(v, 0.0));
      let blk = [0, 1, 2].map(|k| ((p[k] as f64 - min[k] as f64) / bs).floor() as u32);
      keys.push((blk, keys.len() as u32));
    }
    Ok(())
  })?;
  keys.sort_unstable();

  let mut full: Vec<(usize, usize, [f32; 3])> = Vec::new();
  let mut partial: Vec<(usize, usize, [f32; 3])> = Vec::new();
  let mut i = 0;
  while i < keys.len() {
    let blk = keys[i].0;
    let mut j = i;
    while j < keys.len() && keys[j].0 == blk {
      j += 1;
    }
    let centre = [0, 1, 2].map(|k| (blk[k] as f64 * bs + min[k] as f64 + bs / 2.0) as f32);
    let mut start = i;
    while start < j {
      let end = (start + WRITE_BUCKET_SIZE as usize).min(j);
      let entry = (start, end - start, centre);
      if end - start == WRITE_BUCKET_SIZE as usize {
        full.push(entry);
      } else {
        partial.push(entry);
      }
      start = end;
    }
    i = j;
  }
  let mut order = Vec::with_capacity(keys.len());
  let mut centres = Vec::with_capacity(full.len() + partial.len());
  for &(start, len, c) in full.iter().chain(&partial) {
    order.extend(keys[start..start + len].iter().map(|k| k.1));
    centres.push(c);
  }
  let partial_lens = partial.iter().map(|p| p.1 as u32).collect();
  Ok((order, centres, partial_lens))
}

fn export<S: ScratchBuffer, W: std::io::Write>(
  store: &SplatStore<S>,
  mut writer: W,
  level: u8,
) -> Result<(), ConversionError> {
  let n = store.len();
  if n > u32::MAX as u64 {
    return Err(werr(format!("too many splats for KSPLAT ({n})")));
  }
  let degree = store.sh_degree().min(MAX_SH_DEGREE);
  let lay = Layout { level, degree };
  let batch = batch_len(store.sh_degree());
  let values = lay.sh_values();

  // 8-bit SH needs the value range up front. Zero would mean "default" to a reader, so keep the
  // range strictly around zero.
  let (mut sh_min, mut sh_max) = (0f32, 0f32);
  if level == 2 && values > 0 {
    store.for_each_chunk(batch, |b| {
      for s in b.iter() {
        for i in 0..values {
          let v = s.sh_rest()[rest_index(i)];
          if v.is_finite() {
            sh_min = sh_min.min(v);
            sh_max = sh_max.max(v);
          }
        }
      }
      Ok(())
    })?;
    sh_min = sh_min.min(-1e-4);
    sh_max = sh_max.max(1e-4);
  }
  let enc = Encoder {
    lay,
    sh_min,
    sh_range: (sh_max - sh_min).max(f32::MIN_POSITIVE),
  };

  let (order, centres, partial_lens) = if level >= 1 && n > 0 {
    plan_buckets(store)?
  } else {
    (Vec::new(), Vec::new(), Vec::new())
  };
  let full_buckets = centres.len() - partial_lens.len();
  let bucket_bytes = if level >= 1 {
    centres.len() as u64 * BUCKET_BYTES + partial_lens.len() as u64 * 4
  } else {
    0
  };
  let rec = enc.lay.record_bytes() as u64;

  // header
  let mut head = vec![0u8; HEADER_BYTES + SECTION_HEADER_BYTES];
  head[1] = 1; // version 0.1
  head[4..8].copy_from_slice(&1u32.to_le_bytes()); // max sections
  head[8..12].copy_from_slice(&1u32.to_le_bytes()); // sections
  head[12..16].copy_from_slice(&(n as u32).to_le_bytes());
  head[16..20].copy_from_slice(&(n as u32).to_le_bytes());
  head[20..22].copy_from_slice(&(level as u16).to_le_bytes());
  if level == 2 && values > 0 {
    head[36..40].copy_from_slice(&sh_min.to_le_bytes());
    head[40..44].copy_from_slice(&sh_max.to_le_bytes());
  }
  let sec = &mut head[HEADER_BYTES..];
  sec[0..4].copy_from_slice(&(n as u32).to_le_bytes());
  sec[4..8].copy_from_slice(&(n as u32).to_le_bytes());
  if level >= 1 {
    sec[8..12].copy_from_slice(&WRITE_BUCKET_SIZE.to_le_bytes());
    sec[12..16].copy_from_slice(&(centres.len() as u32).to_le_bytes());
    sec[16..20].copy_from_slice(&WRITE_BLOCK_SIZE.to_le_bytes());
    sec[20..22].copy_from_slice(&(BUCKET_BYTES as u16).to_le_bytes());
    sec[24..28].copy_from_slice(&DEFAULT_SCALE_RANGE.to_le_bytes());
    sec[32..36].copy_from_slice(&(full_buckets as u32).to_le_bytes());
    sec[36..40].copy_from_slice(&(partial_lens.len() as u32).to_le_bytes());
  }
  let storage = (n * rec + bucket_bytes).min(u32::MAX as u64) as u32;
  sec[28..32].copy_from_slice(&storage.to_le_bytes());
  sec[40..42].copy_from_slice(&(degree as u16).to_le_bytes());
  write_all(&mut writer, &head)?;

  let mut out: Vec<u8> = Vec::with_capacity(1 << 20);
  if level >= 1 {
    for l in &partial_lens {
      out.extend_from_slice(&l.to_le_bytes());
    }
    for c in &centres {
      c.iter()
        .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
    }
    write_all(&mut writer, &out)?;
    out.clear();
  }

  let range = DEFAULT_SCALE_RANGE as f32;
  if level == 0 {
    store.for_each_chunk(batch, |b| {
      out.clear();
      b.iter()
        .for_each(|s| enc.push(s, [0.0; 3], range, &mut out));
      write_all(&mut writer, &out)
    })?;
  } else {
    let mut one = SplatBlock::new(store.sh_degree());
    let (mut bucket, mut left) = (0usize, 0usize);
    let len_of = |b: usize| {
      if b < full_buckets {
        WRITE_BUCKET_SIZE as usize
      } else {
        partial_lens[b - full_buckets] as usize
      }
    };
    if !centres.is_empty() {
      left = len_of(0);
    }
    for &idx in &order {
      while left == 0 {
        bucket += 1;
        left = len_of(bucket);
      }
      left -= 1;
      store.get(idx as u64, &mut one)?;
      enc.push(one.get(0), centres[bucket], range, &mut out);
      if out.len() >= 1 << 20 {
        write_all(&mut writer, &out)?;
        out.clear();
      }
    }
    write_all(&mut writer, &out)?;
  }
  writer.flush().map_err(|e| werr(e.to_string()))
}

impl<const LEVEL: u8> StreamExporter for KsplatExporter<LEVEL> {
  fn export_splats<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    writer: W,
  ) -> Result<(), ConversionError> {
    export(store, writer, LEVEL)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn half_floats_round_trip_and_round_to_nearest() {
    for v in [0.0f32, 1.0, -1.0, 0.5, 65504.0, -65504.0, 6.1e-5, 1e-7, 3.2] {
      let back = half_to_f32(f32_to_half(v));
      let tol = (v.abs() * 1e-3).max(6e-8);
      assert!((back - v).abs() <= tol, "{v} -> {back}");
    }
    assert_eq!(f32_to_half(1e9), 0x7bff); // saturates, never infinity
    assert_eq!(f32_to_half(f32::NAN), 0);
    assert_eq!(half_to_f32(0x3c00), 1.0);
    assert_eq!(half_to_f32(0xc000), -2.0);
    // every half converts to itself
    for h in 0..=u16::MAX {
      let f = half_to_f32(h);
      if f.is_finite() {
        assert_eq!(f32_to_half(f), h, "{h:#06x}");
      }
    }
  }

  #[test]
  fn sh_values_map_to_coefficient_major_order() {
    // band 1 is stored per channel: [r1 r2 r3 g1 g2 g3 b1 b2 b3]
    assert_eq!(rest_index(0), 0); // r, coefficient 0
    assert_eq!(rest_index(1), 3); // r, coefficient 1
    assert_eq!(rest_index(3), 1); // g, coefficient 0
    assert_eq!(rest_index(8), 8); // b, coefficient 2
    // band 2: five per channel, coefficients 3..8
    assert_eq!(rest_index(9), 9);
    assert_eq!(rest_index(14), 10);
    assert_eq!(rest_index(23), 23);
    let mut seen = [false; 24];
    (0..24).for_each(|i| seen[rest_index(i)] = true);
    assert!(seen.iter().all(|s| *s));
  }
}
