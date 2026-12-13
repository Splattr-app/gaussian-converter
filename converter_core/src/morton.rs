//! Morton (Z-order) codes: sorting splats by them keeps spatial neighbours close together, which
//! is what makes position images and chunks compress well.

fn spread(x: u32) -> u64 {
  let mut x = x as u64 & 0x3FF;
  x = (x | (x << 16)) & 0x030000FF;
  x = (x | (x << 8)) & 0x0300F00F;
  x = (x | (x << 4)) & 0x030C30C3;
  x = (x | (x << 2)) & 0x09249249;
  x
}

/// 30-bit Morton code of `pos` inside the box `min..max` (10 bits per axis). Axes with no extent,
/// and non-finite coordinates, map to 0.
pub fn morton(pos: [f32; 3], min: &[f32; 3], max: &[f32; 3]) -> u64 {
  let mut c = [0u32; 3];
  for i in 0..3 {
    let r = max[i] - min[i];
    let n = if r > 0.0 && pos[i].is_finite() {
      (pos[i] - min[i]) / r
    } else {
      0.0
    };
    c[i] = (n.clamp(0.0, 1.0) * 1023.0) as u32;
  }
  spread(c[0]) | (spread(c[1]) << 1) | (spread(c[2]) << 2)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn corners_and_order() {
    let (lo, hi) = ([0.0; 3], [1.0; 3]);
    assert_eq!(morton([0.0; 3], &lo, &hi), 0);
    assert_eq!(morton([1.0; 3], &lo, &hi), (1 << 30) - 1);
    assert_eq!(morton([f32::NAN, 0.0, 0.0], &lo, &hi), 0);
    assert_eq!(morton([5.0; 3], &[2.0; 3], &[2.0; 3]), 0, "no extent");
    // nearby points get nearby codes more often than far ones
    let near = morton([0.5, 0.5, 0.5], &lo, &hi).abs_diff(morton([0.5001, 0.5, 0.5], &lo, &hi));
    let far = morton([0.1, 0.1, 0.1], &lo, &hi).abs_diff(morton([0.9, 0.9, 0.9], &lo, &hi));
    assert!(near < far);
  }
}
