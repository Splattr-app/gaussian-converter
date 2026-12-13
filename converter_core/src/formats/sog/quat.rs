//! The two rotation encodings of SOG, both 8 bits per channel in `quats.webp`.
//! Quaternions are `[w, x, y, z]` here, like the rest of the crate.

use super::meta::serr;
use crate::ConversionError;
use std::f64::consts::{FRAC_PI_2, SQRT_2};

fn normalized(q: [f32; 4]) -> [f64; 4] {
  let q = q.map(|v| if v.is_finite() { v as f64 } else { 0.0 });
  let l = q.iter().map(|v| v * v).sum::<f64>().sqrt();
  if l > 1e-12 {
    q.map(|v| v / l)
  } else {
    [1.0, 0.0, 0.0, 0.0]
  }
}

/// v2: "smallest three". R, G, B hold the three components other than the largest (in w, x, y, z
/// order), each quantised over [-sqrt(2)/2, sqrt(2)/2]. A holds 252 + the index of the omitted
/// (largest) component, which is rebuilt as a non-negative value.
pub fn decode_v2(px: [u8; 4]) -> Result<[f32; 4], ConversionError> {
  let mode = match px[3] {
    a @ 252..=255 => (a - 252) as usize,
    a => {
      return Err(serr(format!(
        "invalid rotation mode {a} (expected 252 to 255)"
      )));
    }
  };
  let mut q = [0f64; 4];
  let mut sum = 0.0;
  let mut next = 0;
  for (i, slot) in q.iter_mut().enumerate() {
    if i == mode {
      continue;
    }
    let v = (px[next] as f64 / 255.0 - 0.5) * SQRT_2;
    next += 1;
    *slot = v;
    sum += v * v;
  }
  q[mode] = (1.0 - sum).max(0.0).sqrt();
  Ok(q.map(|v| v as f32))
}

pub fn encode_v2(q: [f32; 4]) -> [u8; 4] {
  let mut q = normalized(q);
  let mut largest = 0;
  for i in 1..4 {
    if q[i].abs() > q[largest].abs() {
      largest = i;
    }
  }
  if q[largest] < 0.0 {
    q = q.map(|v| -v); // q and -q are the same rotation
  }
  let mut out = [0u8; 4];
  let mut next = 0;
  for (i, v) in q.iter().enumerate() {
    if i == largest {
      continue;
    }
    out[next] = (((v / SQRT_2) + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
    next += 1;
  }
  out[3] = 252 + largest as u8;
  out
}

/// v3: exponential map. With p = ((byte - 128) / 127) per channel, r = |p| and theta = pi/2 * r,
/// the rotation is [cos(theta), p * sin(theta) / r]. Identity is (128, 128, 128).
pub fn decode_v3(px: [u8; 4]) -> [f32; 4] {
  let p = [0, 1, 2].map(|i| (px[i] as f64 - 128.0) / 127.0);
  let r = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
  let theta = FRAC_PI_2 * r;
  let k = if r > 0.0 { theta.sin() / r } else { 0.0 };
  [theta.cos(), p[0] * k, p[1] * k, p[2] * k].map(|v| v as f32)
}

pub fn encode_v3(q: [f32; 4]) -> [u8; 4] {
  let mut q = normalized(q);
  if q[0] < 0.0 {
    q = q.map(|v| -v);
  }
  let v = (q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
  let k = if v > 1e-12 {
    v.atan2(q[0]) / v / FRAC_PI_2
  } else {
    0.0
  };
  let byte = |c: f64| (c * k * 127.0 + 128.0).round().clamp(0.0, 255.0) as u8;
  [byte(q[1]), byte(q[2]), byte(q[3]), 255]
}

#[cfg(test)]
mod tests {
  use super::*;

  fn angle(a: [f32; 4], b: [f32; 4]) -> f64 {
    let na = a.iter().map(|v| (*v as f64).powi(2)).sum::<f64>().sqrt();
    let nb = b.iter().map(|v| (*v as f64).powi(2)).sum::<f64>().sqrt();
    let d: f64 = a
      .iter()
      .zip(&b)
      .map(|(x, y)| *x as f64 * *y as f64)
      .sum::<f64>()
      / (na * nb);
    2.0 * d.abs().min(1.0).acos()
  }

  fn samples() -> Vec<[f32; 4]> {
    let mut s = 1u64;
    let mut r = move || {
      s = s
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
      ((s >> 40) as f32) / (1u64 << 24) as f32 * 2.0 - 1.0
    };
    let mut v: Vec<[f32; 4]> = (0..4000).map(|_| [r(), r(), r(), r()]).collect();
    let h = 0.5;
    v.extend([
      [1.0, 0.0, 0.0, 0.0],
      [-1.0, 0.0, 0.0, 0.0],
      [0.0, 1.0, 0.0, 0.0],
      [0.0, 0.0, -1.0, 0.0],
      [0.0, 0.0, 0.0, 1.0],
      [h, h, h, h],
      [-h, h, h, h],
      [h, -h, -h, -h],
      [-h, -h, -h, -h],
      [
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
        0.0,
        0.0,
      ],
      [
        0.0,
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
        0.0,
      ],
      [5.0, 0.0, 0.0, 0.0],
    ]);
    v
  }

  #[test]
  fn v2_round_trip() {
    for q in samples() {
      let back = decode_v2(encode_v2(q)).unwrap();
      // 3 x 8 bits over [-0.71, 0.71]: about a degree in the worst case
      assert!(angle(q, back) < 0.025, "{q:?} -> {back:?}");
      let len: f32 = back.iter().map(|v| v * v).sum();
      assert!((len - 1.0).abs() < 0.02, "{back:?}");
    }
  }

  #[test]
  fn v3_round_trip_stays_inside_the_documented_error() {
    let mut worst = 0f64;
    for q in samples() {
      let back = decode_v3(encode_v3(q));
      worst = worst.max(angle(q, back));
      let len: f32 = back.iter().map(|v| v * v).sum();
      assert!((len - 1.0).abs() < 0.02, "{back:?}");
    }
    // the spec quotes a maximum error of about 1.2 degrees
    assert!(
      worst < 1.3f64.to_radians(),
      "worst {} degrees",
      worst.to_degrees()
    );
  }

  #[test]
  fn identity_and_degenerate_input() {
    assert_eq!(encode_v3([1.0, 0.0, 0.0, 0.0]), [128, 128, 128, 255]);
    assert_eq!(decode_v3([128, 128, 128, 255]), [1.0, 0.0, 0.0, 0.0]);
    for q in [[0.0; 4], [f32::NAN; 4], [f32::INFINITY, 0.0, 0.0, 0.0]] {
      for back in [decode_v2(encode_v2(q)).unwrap(), decode_v3(encode_v3(q))] {
        assert!(back.iter().all(|v| v.is_finite()), "{q:?}");
        assert!((back.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 0.02);
      }
    }
    // any byte pattern decodes to something finite (v3 accepts every byte combination)
    for a in (0..=255u8).step_by(5) {
      for b in (0..=255u8).step_by(5) {
        assert!(decode_v3([a, b, 255 - a, 0]).iter().all(|v| v.is_finite()));
      }
    }
    assert!(decode_v2([1, 2, 3, 0]).is_err());
    assert!(decode_v2([1, 2, 3, 251]).is_err());
    assert!(decode_v2([1, 2, 3, 255]).is_ok());
  }
}
