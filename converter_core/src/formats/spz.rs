//! Niantic SPZ, versions 1 to 4.
//!
//! * v1 to v3: a gzip stream holding a 16-byte header and then planar sections (all positions,
//!   then all alphas, colors, scales, rotations, SH). v1 has float16 positions, v2 and later
//!   24-bit fixed point. Rotations are 3 bytes (v1, v2) or 4 bytes "smallest three" (v3).
//! * v4: a 32-byte header, an optional extension zone, a table of contents, and then one zstd
//!   frame per section.
//!
//! SPZ stores each field in its own section, so after the positions create the records, every
//! other section patches the store in place (`SplatStore::update_range`).
//!
//! The data is kept in the frame it is stored in. SPZ files normally use RUB, and a v4
//! `SPZ_ADOBE_coordinate_system` extension only labels that frame, so it is skipped like the
//! other extensions.

use crate::record::{MAX_SPZ_SH_DEGREE, SplatBlock, SplatRef, batch_len, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter, StreamImporter};
use std::io::{Read, Write};

pub struct SpzImporter;

/// SPZ writer for one explicit version (2, 3 or 4): see [`SpzV2Exporter`] and friends.
pub struct SpzExporter<const VERSION: u32>;
pub type SpzV2Exporter = SpzExporter<2>;
pub type SpzV3Exporter = SpzExporter<3>;
pub type SpzV4Exporter = SpzExporter<4>;

const MAGIC: u32 = 0x5053474e; // "NGSP"
const COLOR_SCALE: f32 = 0.15;
const SQRT1_2: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// Largest extension zone accepted in a v4 file.
const MAX_EXTENSION_ZONE: u64 = 64 << 20;

fn spz_err(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "SPZ".to_string(),
    message: message.into(),
  }
}

fn half_to_f32(h: u16) -> f32 {
  let sign = if h >> 15 == 1 { -1.0 } else { 1.0 };
  let exp = ((h >> 10) & 0x1f) as i32;
  let man = (h & 0x3ff) as f32;
  match exp {
    0 => sign * 2f32.powi(-14) * man / 1024.0,
    31 => {
      if man == 0.0 {
        sign * f32::INFINITY
      } else {
        f32::NAN
      }
    }
    _ => sign * 2f32.powi(exp - 15) * (1.0 + man / 1024.0),
  }
}

/// Number of SH rest floats per channel for a degree: 0, 3, 8, 15, 24.
fn sh_per_channel(degree: u32) -> usize {
  sh_rest_len(degree) / 3
}

/// Smallest-three rotation (v3 and v4), 4 bytes: the top 2 bits give the index of the largest
/// component (which is left out); each of the other three takes 10 bits, a sign and 9 magnitude
/// bits scaled by 1/sqrt(2). Components are in x, y, z, w order.
fn unpack_smallest_three(b: &[u8]) -> [f32; 4] {
  let mut comp = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
  let largest = (comp >> 30) as usize;
  let mut q = [0f32; 4];
  let mut sum = 0f32;
  for i in (0..4).rev() {
    if i == largest {
      continue;
    }
    let mag = (comp & 511) as f32;
    let neg = (comp >> 9) & 1 == 1;
    comp >>= 10;
    let v = SQRT1_2 * mag / 511.0;
    q[i] = if neg { -v } else { v };
    sum += v * v;
  }
  q[largest] = (1.0 - sum).max(0.0).sqrt();
  q
}

/// Inverse of [`unpack_smallest_three`]. `q` is x, y, z, w and need not be normalised.
fn pack_smallest_three(q: [f32; 4]) -> [u8; 4] {
  let q = normalized(q);
  let mut largest = 0;
  for i in 1..4 {
    if q[i].abs() > q[largest].abs() {
      largest = i;
    }
  }
  // q and -q are the same rotation: make the omitted component positive so it can be rebuilt.
  let flip = q[largest] < 0.0;
  let mut comp = largest as u32;
  for i in 0..4 {
    if i == largest {
      continue;
    }
    let mag = ((511.0 * (q[i].abs() / SQRT1_2)) + 0.5).min(511.0) as u32;
    let neg = (q[i] < 0.0) != flip;
    comp = (comp << 10) | ((neg as u32) << 9) | mag;
  }
  comp.to_le_bytes()
}

fn normalized(q: [f32; 4]) -> [f32; 4] {
  let l = q.iter().map(|v| v * v).sum::<f32>().sqrt();
  if l > 0.0 && l.is_finite() {
    q.map(|v| v / l)
  } else {
    [0.0, 0.0, 0.0, 1.0]
  }
}

// --------------------------------------------------------------------------- import

/// Hands out one reader per section, in file order. For v1 to v3 it is always the same gunzip
/// stream; for v4 it is a fresh zstd frame each time.
trait Sections {
  fn next(&mut self, expected_len: u64) -> Result<&mut dyn Read, ConversionError>;
}

struct GzSections<R: Read>(flate2::read::GzDecoder<R>);

impl<R: Read> Sections for GzSections<R> {
  fn next(&mut self, _: u64) -> Result<&mut dyn Read, ConversionError> {
    Ok(&mut self.0)
  }
}

type ZstdFrame<R> =
  ruzstd::decoding::StreamingDecoder<std::io::Take<R>, ruzstd::decoding::FrameDecoder>;

struct ZstdSections<R: Read> {
  /// The underlying reader while no frame is open.
  source: Option<R>,
  /// Open frame, owning the reader until it is finished.
  frame: Option<ZstdFrame<R>>,
  /// Compressed size of each stream, in order.
  compressed: Vec<u64>,
  next_index: usize,
}

impl<R: Read> Sections for ZstdSections<R> {
  fn next(&mut self, _: u64) -> Result<&mut dyn Read, ConversionError> {
    // Finish the previous stream: skip whatever follows its frame (e.g. extension frames
    // appended to the last stream) so the reader sits at the start of the next one.
    if let Some(frame) = self.frame.take() {
      let mut take = frame.into_inner();
      std::io::copy(&mut take, &mut std::io::sink())?;
      self.source = Some(take.into_inner());
    }
    let size = *self
      .compressed
      .get(self.next_index)
      .ok_or_else(|| spz_err("more sections than streams"))?;
    self.next_index += 1;
    let take = self.source.take().expect("reader is free").take(size);
    let frame = ruzstd::decoding::StreamingDecoder::new(take)
      .map_err(|e| spz_err(format!("invalid zstd stream: {e}")))?;
    Ok(self.frame.insert(frame))
  }
}

struct Layout {
  n: u64,
  degree: u32,
  /// 1: float16 positions; later versions: 24-bit fixed point.
  version: u32,
  fractional_bits: u8,
}

impl Layout {
  fn pos_bytes(&self) -> usize {
    if self.version == 1 { 6 } else { 9 }
  }
  fn rot_bytes(&self) -> usize {
    if self.version >= 3 { 4 } else { 3 }
  }
}

fn read_exact_section(r: &mut dyn Read, buf: &mut [u8], what: &str) -> Result<(), ConversionError> {
  r.read_exact(buf).map_err(|e| {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
      spz_err(format!("file truncated while reading {what}"))
    } else {
      e.into()
    }
  })
}

fn decode_sections<S: ScratchBuffer>(
  scratch: S,
  l: &Layout,
  src: &mut dyn Sections,
) -> Result<SplatStore<S>, ConversionError> {
  use crate::record::{OPACITY, ROTATION, SCALE, SH_DC, SH_REST};
  let (n, degree) = (l.n, l.degree);
  let batch = batch_len(degree);
  let pos_bytes = l.pos_bytes();
  let frac_scale = 2f32.powi(-(l.fractional_bits as i32));

  let mut store = SplatStore::new(scratch, degree);
  let mut block = SplatBlock::new(degree);

  // Section 1: positions create the records.
  {
    let r = src.next(n * pos_bytes as u64)?;
    let mut buf = vec![0u8; batch * pos_bytes];
    let mut done = 0u64;
    while done < n {
      let c = (n - done).min(batch as u64) as usize;
      read_exact_section(r, &mut buf[..c * pos_bytes], "positions")?;
      block.clear();
      for rec in buf[..c * pos_bytes].chunks_exact(pos_bytes) {
        let mut s = block.push_zeroed();
        let mut p = [0f32; 3];
        for i in 0..3 {
          p[i] = if l.version == 1 {
            half_to_f32(u16::from_le_bytes([rec[i * 2], rec[i * 2 + 1]]))
          } else {
            let mut v =
              rec[i * 3] as i32 | (rec[i * 3 + 1] as i32) << 8 | (rec[i * 3 + 2] as i32) << 16;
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
  }

  // Sections 2..: read a batch of the section, patch the matching splats in place.
  fn put(rec: &mut [u8], float_index: usize, v: f32) {
    rec[float_index * 4..float_index * 4 + 4].copy_from_slice(&v.to_le_bytes());
  }
  let mut section = |bytes_per: usize,
                     what: &str,
                     f: &mut dyn FnMut(&mut [u8], &[u8])|
   -> Result<(), ConversionError> {
    if bytes_per == 0 {
      return Ok(());
    }
    let r = src.next(n * bytes_per as u64)?;
    let mut buf = vec![0u8; batch * bytes_per];
    let mut done = 0u64;
    while done < n {
      let c = (n - done).min(batch as u64) as usize;
      read_exact_section(r, &mut buf[..c * bytes_per], what)?;
      store.update_range(done, c, |j, rec| {
        f(rec, &buf[j * bytes_per..(j + 1) * bytes_per])
      })?;
      done += c as u64;
    }
    Ok(())
  };

  // alpha is already a logit once unquantised, but is infinite at the extremes
  const MAX_OPACITY_LOGIT: f32 = 13.8155;
  section(1, "alphas", &mut |s, b| {
    let a = b[0] as f32 / 255.0;
    put(
      s,
      OPACITY,
      (a / (1.0 - a))
        .ln()
        .clamp(-MAX_OPACITY_LOGIT, MAX_OPACITY_LOGIT),
    );
  })?;
  section(3, "colors", &mut |s, b| {
    for i in 0..3 {
      put(s, SH_DC + i, (b[i] as f32 / 255.0 - 0.5) / COLOR_SCALE);
    }
  })?;
  section(3, "scales", &mut |s, b| {
    for i in 0..3 {
      put(s, SCALE + i, b[i] as f32 / 16.0 - 10.0);
    }
  })?;
  if l.rot_bytes() == 4 {
    section(4, "rotations", &mut |s, b| {
      let q = unpack_smallest_three(b); // x, y, z, w
      put(s, ROTATION, q[3]);
      for i in 0..3 {
        put(s, ROTATION + 1 + i, q[i]);
      }
    })?;
  } else {
    section(3, "rotations", &mut |s, b| {
      // Dividing (not multiplying by 1/127.5) matches the spz_rs reader the pinned real-file
      // values come from. The reference C++ reader multiplies; near w = 0 the two differ by a
      // few 0.001 rad, which is float rounding amplified by the square root below.
      let xyz = [
        b[0] as f32 / 127.5 - 1.0,
        b[1] as f32 / 127.5 - 1.0,
        b[2] as f32 / 127.5 - 1.0,
      ];
      put(
        s,
        ROTATION,
        (1.0 - xyz.iter().map(|v| v * v).sum::<f32>())
          .sqrt()
          .max(0.0),
      );
      for i in 0..3 {
        put(s, ROTATION + 1 + i, xyz[i]);
      }
    })?;
  }
  // SH bytes are interleaved r,g,b per coefficient, same as our coefficient-major layout.
  section(
    sh_per_channel(degree) * 3,
    "spherical harmonics",
    &mut |s, b| {
      for (i, v) in b.iter().enumerate() {
        put(s, SH_REST + i, (*v as f32 - 128.0) / 128.0);
      }
    },
  )?;

  store.flush()?;
  Ok(store)
}

fn check_degree(degree: u32) -> Result<(), ConversionError> {
  if degree > MAX_SPZ_SH_DEGREE {
    return Err(spz_err(format!(
      "SH degree {degree} is not supported (SPZ stores at most degree {MAX_SPZ_SH_DEGREE})"
    )));
  }
  Ok(())
}

/// v1 to v3: gzip, then a 16-byte header.
fn import_gzip<R: Read, S: ScratchBuffer>(
  reader: R,
  scratch: S,
) -> Result<SplatStore<S>, ConversionError> {
  let mut sections = GzSections(flate2::read::GzDecoder::new(reader));
  let mut h = [0u8; 16];
  read_exact_section(sections.next(0)?, &mut h, "header")?;
  if u32::from_le_bytes(h[0..4].try_into().unwrap()) != MAGIC {
    return Err(spz_err("header not found (bad magic)"));
  }
  let version = u32::from_le_bytes(h[4..8].try_into().unwrap());
  if !(1..=3).contains(&version) {
    return Err(spz_err(format!("unsupported SPZ version {version}")));
  }
  let degree = h[12] as u32;
  check_degree(degree)?;
  let layout = Layout {
    n: u32::from_le_bytes(h[8..12].try_into().unwrap()) as u64,
    degree,
    version,
    fractional_bits: h[13],
  };
  decode_sections(scratch, &layout, &mut sections)
}

/// v4: header, extension zone, table of contents, one zstd frame per section.
fn import_ngsp<R: Read, S: ScratchBuffer>(
  mut r: R,
  magic: [u8; 4],
  scratch: S,
) -> Result<SplatStore<S>, ConversionError> {
  let mut h = [0u8; 32];
  h[..4].copy_from_slice(&magic);
  read_exact_section(&mut r, &mut h[4..], "header")?;
  let u32_at = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap());
  let version = u32_at(4);
  if version != 4 {
    return Err(spz_err(format!("unsupported SPZ version {version}")));
  }
  let n = u32_at(8) as u64;
  if n == 0 || n > i32::MAX as u64 {
    return Err(spz_err(format!("invalid point count {n}")));
  }
  let degree = h[12] as u32;
  check_degree(degree)?;
  let num_streams = h[15] as usize;
  let toc_offset = u32_at(16) as u64;

  let per_channel = sh_per_channel(degree) as u64;
  let mut expected = vec![n * 9, n, n * 3, n * 3, n * 4];
  if per_channel > 0 {
    expected.push(n * per_channel * 3);
  }
  if num_streams != expected.len() {
    return Err(spz_err(format!(
      "expected {} streams for SH degree {degree}, the file has {num_streams}",
      expected.len()
    )));
  }
  if !(32..=32 + MAX_EXTENSION_ZONE).contains(&toc_offset) {
    return Err(spz_err(format!(
      "invalid table of contents offset {toc_offset}"
    )));
  }

  // Extension records ([u32 type][u32 length][payload]) are skipped.
  let zone = toc_offset - 32;
  let skipped = std::io::copy(&mut (&mut r).take(zone), &mut std::io::sink())?;
  if skipped != zone {
    return Err(spz_err("file truncated in the extension zone"));
  }

  let mut toc = vec![0u8; num_streams * 16];
  read_exact_section(&mut r, &mut toc, "table of contents")?;
  let mut compressed = Vec::new();
  let mut total_compressed = 0u64;
  for (i, entry) in toc.chunks_exact(16).enumerate() {
    let c = u64::from_le_bytes(entry[..8].try_into().unwrap());
    let u = u64::from_le_bytes(entry[8..].try_into().unwrap());
    if u != expected[i] {
      return Err(spz_err(format!(
        "stream {i} should hold {} bytes, the table of contents says {u}",
        expected[i]
      )));
    }
    total_compressed = total_compressed.saturating_add(c);
    compressed.push(c);
  }
  // Same sanity limit as the reference reader: no more than 1024:1 against 9 bytes per point.
  if (n as u128) * 9 > total_compressed as u128 * 1024 {
    return Err(spz_err(
      "the point count is implausibly large for this file",
    ));
  }

  let layout = Layout {
    n,
    degree,
    version: 4,
    fractional_bits: h[13],
  };
  let mut sections = ZstdSections {
    source: Some(r),
    frame: None,
    compressed,
    next_index: 0,
  };
  decode_sections(scratch, &layout, &mut sections)
}

impl StreamImporter for SpzImporter {
  /// Reads SPZ versions 1 to 4; the version is detected from the first bytes.
  fn import_splats<R: Read, S: ScratchBuffer>(
    mut reader: R,
    scratch: S,
  ) -> Result<SplatStore<S>, ConversionError> {
    let mut first = [0u8; 4];
    read_exact_section(&mut reader, &mut first, "header")?;
    if first[0] == 0x1f && first[1] == 0x8b {
      import_gzip(std::io::Cursor::new(first).chain(reader), scratch)
    } else if u32::from_le_bytes(first) == MAGIC {
      import_ngsp(reader, first, scratch)
    } else {
      Err(spz_err("header not found (bad magic)"))
    }
  }
}

// --------------------------------------------------------------------------- export

fn u8i(v: i32) -> u8 {
  v.clamp(0, 255) as u8
}
/// SH bits kept by the writer for degree 1 and for degrees 2 and 3, as in the reference encoder.
const SH1_BITS: u32 = 5;
const SH_REST_BITS: u32 = 4;

/// One SH value as a byte rounded to a multiple of `2^(8 - bits)`.
fn quantize_sh(v: f32, bits: u32) -> u8 {
  if !v.is_finite() {
    return 128;
  }
  let bucket = 1i32 << (8 - bits);
  let q = (v * 128.0).round() as i32 + 128;
  ((q + bucket / 2) / bucket * bucket).clamp(0, 255) as u8
}

fn u8f(v: f32) -> u8 {
  if v.is_finite() {
    u8i(v.round() as i32)
  } else {
    0
  }
}

/// Where the sections go: straight into a gzip stream, or collected and zstd-compressed one
/// section at a time.
enum Target<W: Write> {
  Gzip(flate2::write::GzEncoder<W>),
  Zstd {
    current: Vec<u8>,
    compressed: Vec<Vec<u8>>,
    uncompressed: Vec<u64>,
  },
}

impl<W: Write> Target<W> {
  fn write(&mut self, bytes: &[u8]) -> Result<(), ConversionError> {
    match self {
      Target::Gzip(g) => g.write_all(bytes).map_err(werr),
      Target::Zstd { current, .. } => {
        current.extend_from_slice(bytes);
        Ok(())
      }
    }
  }
  fn end_section(&mut self) {
    if let Target::Zstd {
      current,
      compressed,
      uncompressed,
    } = self
    {
      uncompressed.push(current.len() as u64);
      compressed.push(ruzstd::encoding::compress_to_vec(
        &current[..],
        ruzstd::encoding::CompressionLevel::Fastest,
      ));
      *current = Vec::new();
    }
  }
}

fn werr(e: std::io::Error) -> ConversionError {
  ConversionError::WriteError {
    format: "SPZ".to_string(),
    message: e.to_string(),
  }
}

/// Run the six section passes into `target`.
fn write_sections<S: ScratchBuffer, W: Write>(
  store: &SplatStore<S>,
  target: &mut Target<W>,
  version: u32,
  degree: u32,
  fractional_bits: u8,
) -> Result<(), ConversionError> {
  let chunk = batch_len(store.sh_degree());
  let per_channel = sh_per_channel(degree);
  let scale_pos = (1u32 << fractional_bits) as f32;
  let mut out: Vec<u8> = Vec::new();
  let mut pass = |f: &mut dyn FnMut(SplatRef<'_>, &mut Vec<u8>)| -> Result<(), ConversionError> {
    store.for_each_chunk(chunk, |b| {
      out.clear();
      b.iter().for_each(|s| f(s, &mut out));
      target.write(&out)
    })?;
    target.end_section();
    Ok(())
  };

  pass(&mut |s, o| {
    for c in s.position() {
      let fixed = (c * scale_pos).round() as i32;
      o.extend_from_slice(&[
        (fixed & 0xff) as u8,
        ((fixed >> 8) & 0xff) as u8,
        ((fixed >> 16) & 0xff) as u8,
      ]);
    }
  })?;
  pass(&mut |s, o| o.push(u8f(255.0 / (1.0 + (-s.opacity()).exp()))))?;
  pass(&mut |s, o| {
    s.sh_dc()
      .iter()
      .for_each(|&c| o.push(u8f((c * COLOR_SCALE + 0.5) * 255.0)))
  })?;
  pass(&mut |s, o| {
    s.scale()
      .iter()
      .for_each(|&v| o.push(u8i(((v + 10.0) * 16.0).round() as i32)))
  })?;
  if version >= 3 {
    pass(&mut |s, o| {
      let r = s.rotation(); // w, x, y, z
      o.extend_from_slice(&pack_smallest_three([r[1], r[2], r[3], r[0]]));
    })?;
  } else {
    pass(&mut |s, o| {
      // Only x, y, z are stored and w is rebuilt as positive, so make w non-negative first
      // (q and -q are the same rotation).
      let r = s.rotation();
      let q = normalized([r[1], r[2], r[3], r[0]]);
      let sign = if q[3] < 0.0 { -1.0 } else { 1.0 };
      (0..3).for_each(|i| o.push(u8f((q[i] * sign + 1.0) * 127.5)));
    })?;
  }
  if per_channel > 0 {
    pass(&mut |s, o| {
      // Like the reference writer, the SH values keep only the top 5 bits (degree 1) or 4 bits
      // (degrees 2 and 3). The low bits are zero, which gzip and zstd squeeze out.
      s.sh_rest()[..per_channel * 3]
        .iter()
        .enumerate()
        .for_each(|(i, &v)| o.push(quantize_sh(v, if i < 9 { SH1_BITS } else { SH_REST_BITS })))
    })?;
  }
  Ok(())
}

/// Gzip effort used for SPZ v2 and v3 unless a level is given: 1 is fastest, 9 smallest.
pub const DEFAULT_GZIP_LEVEL: u32 = 5;

impl<const VERSION: u32> StreamExporter for SpzExporter<VERSION> {
  fn export_splats<S: ScratchBuffer, W: Write>(
    store: &SplatStore<S>,
    writer: W,
  ) -> Result<(), ConversionError> {
    Self::export_with_level(store, writer, DEFAULT_GZIP_LEVEL)
  }
}

impl<const VERSION: u32> SpzExporter<VERSION> {
  /// Write the scene with a gzip effort of `level` (1 fastest to 9 smallest, clamped). SPZ v4
  /// is compressed with zstd instead and ignores the level.
  pub fn export_with_level<S: ScratchBuffer, W: Write>(
    store: &SplatStore<S>,
    mut writer: W,
    level: u32,
  ) -> Result<(), ConversionError> {
    let fail = |message: String| ConversionError::WriteError {
      format: "SPZ".to_string(),
      message,
    };
    if !(2..=4).contains(&VERSION) {
      return Err(fail(format!("cannot write SPZ version {VERSION}")));
    }
    if VERSION == 4 && store.is_empty() {
      return Err(fail("SPZ v4 cannot store an empty scene".to_string()));
    }
    let count = u32::try_from(store.len())
      .ok()
      .filter(|&c| c <= i32::MAX as u32)
      .ok_or_else(|| fail("SPZ stores at most 2^31 - 1 splats".to_string()))?;

    // v2 files are read by older tools that stop at degree 3; v3 and v4 go up to 4.
    let max_degree = if VERSION == 2 { 3 } else { MAX_SPZ_SH_DEGREE };
    let degree = store.sh_degree().min(max_degree);

    // Pick the number of fractional bits for 24-bit fixed point from the largest coordinate.
    let mut max_abs = 0f32;
    store.for_each_chunk(batch_len(store.sh_degree()), |b| {
      for s in b.iter() {
        for c in s.position() {
          max_abs = max_abs.max(c.abs());
        }
      }
      Ok(())
    })?;
    let max_val = if max_abs.is_finite() { max_abs } else { 0.0 };
    let fb_from_range = if max_val <= 1e-12 {
      20
    } else {
      ((8_388_607.0f32 / max_val).log2().floor() as i32).max(0)
    };
    // 12 fractional bits is what the reference encoder always uses (a step of 1/4096). A small
    // scene gets more, so that the step stays below 1/65536 of its size, and a very large one
    // fewer, to stay inside 24 bits.
    let relative = if max_val <= 1e-12 {
      20
    } else {
      (16.0 - max_val.log2()).floor() as i32
    };
    let fractional_bits = fb_from_range.min(relative.max(12)).clamp(4, 20) as u8;

    if VERSION < 4 {
      let mut header = [0u8; 16];
      header[0..4].copy_from_slice(&MAGIC.to_le_bytes());
      header[4..8].copy_from_slice(&VERSION.to_le_bytes());
      header[8..12].copy_from_slice(&count.to_le_bytes());
      header[12] = degree as u8;
      header[13] = fractional_bits;
      let mut enc =
        flate2::write::GzEncoder::new(writer, flate2::Compression::new(level.clamp(1, 9)));
      enc.write_all(&header).map_err(werr)?;
      let mut target = Target::Gzip(enc);
      write_sections(store, &mut target, VERSION, degree, fractional_bits)?;
      let Target::Gzip(enc) = target else {
        unreachable!()
      };
      return enc.finish().map_err(werr)?.flush().map_err(werr);
    }

    let mut target: Target<W> = Target::Zstd {
      current: Vec::new(),
      compressed: Vec::new(),
      uncompressed: Vec::new(),
    };
    write_sections(store, &mut target, VERSION, degree, fractional_bits)?;
    let Target::Zstd {
      compressed,
      uncompressed,
      ..
    } = target
    else {
      unreachable!()
    };

    let mut header = [0u8; 32];
    header[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    header[4..8].copy_from_slice(&VERSION.to_le_bytes());
    header[8..12].copy_from_slice(&count.to_le_bytes());
    header[12] = degree as u8;
    header[13] = fractional_bits;
    header[14] = 0; // flags: not antialiased, no extension zone
    header[15] = compressed.len() as u8;
    header[16..20].copy_from_slice(&32u32.to_le_bytes()); // the table of contents follows directly
    writer.write_all(&header).map_err(werr)?;
    for (c, u) in compressed.iter().zip(&uncompressed) {
      writer
        .write_all(&(c.len() as u64).to_le_bytes())
        .map_err(werr)?;
      writer.write_all(&u.to_le_bytes()).map_err(werr)?;
    }
    for c in &compressed {
      writer.write_all(c).map_err(werr)?;
    }
    writer.flush().map_err(werr)
  }
}
