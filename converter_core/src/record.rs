//! Splat layout and in-memory blocks, for any SH degree.
//!
//! A splat is a flat run of f32 values (serialised little-endian):
//! `position[3] scale[3] rotation[4] opacity[1] sh_dc[3] sh_rest[3 * ((d+1)^2 - 1)]`.
//! Scale is log-space, opacity is a logit, rotation is `[w, x, y, z]`.
//!
//! `sh_rest` is **coefficient-major**: `sh_rest[k * 3 + channel]` for coefficient `k`
//! (0-based, excluding DC), so a lower degree is a prefix of a higher one and degree
//! conversion is just truncate / zero-pad. Channel-major sources (PLY `f_rest_*`)
//! must be converted by importers and exporters.
//!
//! The degree is not limited: any degree works the same way.

pub const POSITION: usize = 0;
pub const SCALE: usize = 3;
pub const ROTATION: usize = 6;
pub const OPACITY: usize = 10;
pub const SH_DC: usize = 11;
/// Offset of the first SH rest coefficient.
pub const SH_REST: usize = 14;

/// Number of SH rest floats (all channels) for `degree`: 0, 9, 24, 45, 72, 105, ...
pub const fn sh_rest_len(degree: u32) -> usize {
  let d = degree as usize;
  3 * ((d + 1) * (d + 1) - 1)
}

/// f32 values per splat for `degree`.
pub const fn splat_floats(degree: u32) -> usize {
  SH_REST + sh_rest_len(degree)
}

/// Serialised bytes per splat for `degree`: 56, 92, 152, 236, 344, 476, ...
pub const fn splat_size(degree: u32) -> usize {
  splat_floats(degree) * 4
}

/// How many splats to process per batch for `degree`: about 1 MiB of splat data, between 1
/// and 4096. Sizing batches in bytes keeps memory bounded even for very high SH degrees.
pub fn batch_len(degree: u32) -> usize {
  ((1usize << 20) / splat_size(degree)).clamp(1, 4096)
}

/// Highest SH degree the SPZ and compressed PLY formats can store. Their importers reject
/// anything higher (a lying header could otherwise inflate a tiny file into huge scratch use)
/// and their exporters truncate to it.
pub const MAX_PACKED_SH_DEGREE: u32 = 3;

/// Highest SH degree SPZ can store (all versions).
pub const MAX_SPZ_SH_DEGREE: u32 = 4;

/// Smallest SH degree able to hold `rest_floats` rest values (e.g. 24 -> 2, 25 -> 3).
/// Closed form, so there is no upper limit on the degree.
pub fn sh_degree_for_rest_len(rest_floats: usize) -> u32 {
  // Need (d+1)^2 >= rest_floats/3 + 1 (rounded up per channel).
  let need = rest_floats.div_ceil(3) + 1;
  let mut root = (need as f64).sqrt() as usize;
  while root * root < need {
    root += 1;
  }
  (root - 1) as u32
}

/// The exact degree for `rest_floats`, or `None` if it isn't a valid SH coefficient count.
pub fn exact_sh_degree_for_rest_len(rest_floats: usize) -> Option<u32> {
  let d = sh_degree_for_rest_len(rest_floats);
  (sh_rest_len(d) == rest_floats).then_some(d)
}

/// Read-only view of one splat.
#[derive(Clone, Copy)]
pub struct SplatRef<'a>(pub &'a [f32]);

impl<'a> SplatRef<'a> {
  pub fn position(&self) -> [f32; 3] {
    self.0[POSITION..POSITION + 3].try_into().unwrap()
  }
  pub fn scale(&self) -> [f32; 3] {
    self.0[SCALE..SCALE + 3].try_into().unwrap()
  }
  pub fn rotation(&self) -> [f32; 4] {
    self.0[ROTATION..ROTATION + 4].try_into().unwrap()
  }
  pub fn opacity(&self) -> f32 {
    self.0[OPACITY]
  }
  pub fn sh_dc(&self) -> [f32; 3] {
    self.0[SH_DC..SH_DC + 3].try_into().unwrap()
  }
  /// Coefficient-major rest coefficients; length is `sh_rest_len(degree)`.
  pub fn sh_rest(&self) -> &'a [f32] {
    &self.0[SH_REST..]
  }
}

/// Mutable view of one splat.
pub struct SplatMut<'a>(pub &'a mut [f32]);

impl SplatMut<'_> {
  pub fn set_position(&mut self, v: [f32; 3]) {
    self.0[POSITION..POSITION + 3].copy_from_slice(&v);
  }
  pub fn set_scale(&mut self, v: [f32; 3]) {
    self.0[SCALE..SCALE + 3].copy_from_slice(&v);
  }
  pub fn set_rotation(&mut self, v: [f32; 4]) {
    self.0[ROTATION..ROTATION + 4].copy_from_slice(&v);
  }
  pub fn set_opacity(&mut self, v: f32) {
    self.0[OPACITY] = v;
  }
  pub fn set_sh_dc(&mut self, v: [f32; 3]) {
    self.0[SH_DC..SH_DC + 3].copy_from_slice(&v);
  }
  pub fn sh_rest_mut(&mut self) -> &mut [f32] {
    &mut self.0[SH_REST..]
  }
}

/// A reusable batch of splats of one SH degree in a single flat buffer
/// (no per-splat allocation).
#[derive(Debug, Clone)]
pub struct SplatBlock {
  sh_degree: u32,
  stride: usize,
  data: Vec<f32>,
}

impl SplatBlock {
  pub fn new(sh_degree: u32) -> Self {
    Self {
      sh_degree,
      stride: splat_floats(sh_degree),
      data: Vec::new(),
    }
  }
  pub fn with_len(sh_degree: u32, len: usize) -> Self {
    let mut b = Self::new(sh_degree);
    b.resize(len);
    b
  }
  pub fn sh_degree(&self) -> u32 {
    self.sh_degree
  }
  pub fn len(&self) -> usize {
    self.data.len() / self.stride
  }
  pub fn is_empty(&self) -> bool {
    self.data.is_empty()
  }
  pub fn clear(&mut self) {
    self.data.clear();
  }
  /// Resize to `len` splats; new splats are zeroed.
  pub fn resize(&mut self, len: usize) {
    self.data.resize(len * self.stride, 0.0);
  }
  /// Append a zeroed splat and return a mutable view of it.
  pub fn push_zeroed(&mut self) -> SplatMut<'_> {
    let start = self.data.len();
    self.data.resize(start + self.stride, 0.0);
    SplatMut(&mut self.data[start..])
  }
  /// Append a copy of `s` (which must have this block's SH degree).
  pub fn push(&mut self, s: SplatRef<'_>) {
    assert_eq!(s.0.len(), self.stride, "splat SH degree differs from block");
    self.data.extend_from_slice(s.0);
  }
  pub fn get(&self, i: usize) -> SplatRef<'_> {
    SplatRef(&self.data[i * self.stride..(i + 1) * self.stride])
  }
  pub fn get_mut(&mut self, i: usize) -> SplatMut<'_> {
    SplatMut(&mut self.data[i * self.stride..(i + 1) * self.stride])
  }
  pub fn iter(&self) -> impl Iterator<Item = SplatRef<'_>> {
    self.data.chunks_exact(self.stride).map(SplatRef)
  }
  /// Raw floats of all splats.
  pub fn as_floats(&self) -> &[f32] {
    &self.data
  }
  pub fn as_floats_mut(&mut self) -> &mut [f32] {
    &mut self.data
  }
  /// Append the little-endian serialisation of the whole block to `out`.
  pub fn write_le(&self, out: &mut Vec<u8>) {
    let start = out.len();
    out.resize(start + self.data.len() * 4, 0);
    // Fixed-size chunk copies compile to plain memcpy on little-endian machines.
    for (dst, v) in out[start..].chunks_exact_mut(4).zip(&self.data) {
      dst.copy_from_slice(&v.to_le_bytes());
    }
  }
  /// Replace contents from little-endian bytes (length must be a multiple of the splat size).
  pub fn read_le(&mut self, bytes: &[u8]) {
    debug_assert_eq!(bytes.len() % (self.stride * 4), 0);
    self.data.resize(bytes.len() / 4, 0.0);
    for (v, src) in self.data.iter_mut().zip(bytes.chunks_exact(4)) {
      *v = f32::from_le_bytes([src[0], src[1], src[2], src[3]]);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn sizes_for_any_degree() {
    assert_eq!([0, 1, 2, 3, 4, 5].map(sh_rest_len), [0, 9, 24, 45, 72, 105]);
    assert_eq!(sh_rest_len(10), 360);
    assert_eq!(
      [0, 1, 2, 3, 4, 5].map(splat_size),
      [56, 92, 152, 236, 344, 476]
    );
    assert_eq!(sh_degree_for_rest_len(0), 0);
    assert_eq!(sh_degree_for_rest_len(24), 2);
    assert_eq!(sh_degree_for_rest_len(25), 3);
    assert_eq!(sh_degree_for_rest_len(100), 5);
    // Round trip for many degrees, including large ones.
    for d in (0..200).chain([1000, 5000]) {
      assert_eq!(exact_sh_degree_for_rest_len(sh_rest_len(d)), Some(d));
      assert_eq!(exact_sh_degree_for_rest_len(sh_rest_len(d) + 1), None);
    }
  }

  #[test]
  fn views_and_le_roundtrip() {
    for d in (0..=5).chain([8, 12]) {
      let mut b = SplatBlock::new(d);
      let mut s = b.push_zeroed();
      s.set_position([1.0, -2.0, 3.5]);
      s.set_opacity(0.25);
      s.set_rotation([1.0, 0.0, 0.0, 0.0]);
      s.sh_rest_mut()
        .iter_mut()
        .enumerate()
        .for_each(|(k, v)| *v = k as f32 + 1.0);
      let mut bytes = Vec::new();
      b.write_le(&mut bytes);
      assert_eq!(bytes.len(), splat_size(d));
      let mut c = SplatBlock::new(d);
      c.read_le(&bytes);
      assert_eq!(c.as_floats(), b.as_floats(), "degree {d}");
      assert_eq!(c.get(0).position(), [1.0, -2.0, 3.5]);
      assert_eq!(c.get(0).sh_rest().len(), sh_rest_len(d));
    }
  }
}
