//! Maps source columns/properties (by name) to the destination splat layout.
//! Shared by the PLY and CSV importers.

use crate::record::{
  OPACITY, ROTATION, SCALE, SH_DC, SH_REST, exact_sh_degree_for_rest_len, splat_floats,
};
use std::collections::HashMap;

pub(crate) struct Plan {
  /// Per destination float: source column index, or `None` to use the default.
  pub slots: Vec<Option<usize>>,
  /// Defaults (identity rotation, zeros elsewhere).
  pub template: Vec<f32>,
  pub sh_degree: u32,
}

/// `names[i]` is the name of source column `i`. Uses the 3DGS names: x y z, scale_0..2,
/// rot_0..3, opacity, f_dc_0..2 and f_rest_0..n (channel-major, like PLY).
pub(crate) fn build_plan(names: &[&str]) -> Result<Plan, String> {
  let index: HashMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();

  let n_rest = names.iter().filter(|n| n.starts_with("f_rest_")).count();
  for i in 0..n_rest {
    if !index.contains_key(format!("f_rest_{i}").as_str()) {
      return Err(format!(
        "f_rest_{i} is missing; SH coefficients must be contiguous"
      ));
    }
  }
  let sh_degree = exact_sh_degree_for_rest_len(n_rest).ok_or_else(|| {
    format!(
      "{n_rest} f_rest_* columns is not a valid SH coefficient count (expected 3*((d+1)^2-1))"
    )
  })?;

  let total = splat_floats(sh_degree);
  let mut slots = vec![None; total];
  let mut template = vec![0.0f32; total];
  template[ROTATION] = 1.0;

  let mut map = |dst: usize, name: &str| slots[dst] = index.get(name).copied();
  for (i, n) in ["x", "y", "z"].iter().enumerate() {
    map(i, n);
  }
  for i in 0..3 {
    map(SCALE + i, &format!("scale_{i}"));
    map(SH_DC + i, &format!("f_dc_{i}"));
  }
  for i in 0..4 {
    map(ROTATION + i, &format!("rot_{i}"));
  }
  map(OPACITY, "opacity");

  // Source is channel-major (all R coefficients, then G, then B); we store coefficient-major.
  let per_channel = n_rest / 3;
  for c in 0..3 {
    for k in 0..per_channel {
      slots[SH_REST + k * 3 + c] = index
        .get(format!("f_rest_{}", c * per_channel + k).as_str())
        .copied();
    }
  }
  Ok(Plan {
    slots,
    template,
    sh_degree,
  })
}
