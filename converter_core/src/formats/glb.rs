//! Binary glTF (`.glb`) with the `KHR_gaussian_splatting` extension.
//!
//! The splats are one point primitive whose attributes hold position, rotation, scale, opacity
//! and the spherical harmonics (degree 0 to 3). glTF is Y-up while 3DGS files (PLY, SPZ, SOG...)
//! are Y-down, so the splats are rotated 180 degrees about Z on the way in and out:
//! `(x, y, z) -> (-x, -y, z)`. This is the frame the splat ecosystem uses for glTF (the same
//! turn viewers apply to a 3DGS scene to stand it up), so files open the same way in other
//! tools. The rotation is exact for the rotation quaternions and for the SH, where it only
//! flips the sign of some coefficients. Reading then writing a file gives the
//! same splats back, up to float rounding.
//!
//! Reading accepts the component types the extension allows (float32, normalised integers) and
//! indexed primitives, and applies a node transform that is a translation and a uniform scale.
//! Not supported: sparse accessors, buffers outside the file, node rotations and non-uniform
//! scales. The `colorSpace` is not kept (the splats are written as `srgb_rec709_display`).

use crate::record::{SplatBlock, batch_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter, StreamImporter};
use serde_json::{Value, json};

const EXT: &str = "KHR_gaussian_splatting";
const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"
const SH_C0: f32 = 0.282_094_8;
/// Highest SH degree the extension defines.
pub const MAX_GLB_SH_DEGREE: u32 = 3;

pub struct GlbImporter;
pub struct GlbExporter;

fn perr(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "glTF".to_string(),
    message: message.into(),
  }
}

fn werr(message: impl Into<String>) -> ConversionError {
  ConversionError::WriteError {
    format: "glTF".to_string(),
    message: message.into(),
  }
}

// ------------------------------------------------------------------ coordinate frame

/// Sign of each SH coefficient (degree 1 to 3, in file order) under `(x, y, z) -> (-x, -y, z)`.
/// Every SH basis function is a polynomial in x, y, z, so its sign is `(-1)^(powers of x and y)`.
const SH_FLIP: [f32; 15] = [
  -1.0, 1.0, -1.0, // l = 1: -y, z, -x
  1.0, -1.0, 1.0, -1.0, 1.0, // l = 2: xy, yz, 2z^2-x^2-y^2, xz, x^2-y^2
  -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0, // l = 3
];

/// Rotate a `[w, x, y, z]` quaternion by 180 degrees about Z (the same map in both directions):
/// the product `(0, 0, 0, 1) * q`.
fn flip_quat(q: [f32; 4]) -> [f32; 4] {
  [-q[3], -q[2], q[1], q[0]]
}

fn normalize_quat(mut q: [f32; 4]) -> [f32; 4] {
  let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
  if len.is_finite() && len > 1e-12 {
    q.iter_mut().for_each(|v| *v /= len);
    q
  } else {
    [1.0, 0.0, 0.0, 0.0]
  }
}

// ------------------------------------------------------------------ reading

/// One glTF accessor: a typed view into the binary chunk.
struct Acc {
  /// Byte offset of element 0 in the binary chunk.
  start: usize,
  stride: usize,
  count: usize,
  ctype: u32,
  normalized: bool,
  comps: usize,
}

fn comp_size(ctype: u32) -> Option<usize> {
  Some(match ctype {
    5120 | 5121 => 1,
    5122 | 5123 => 2,
    5125 | 5126 => 4,
    _ => return None,
  })
}

fn type_comps(t: &str) -> Option<usize> {
  Some(match t {
    "SCALAR" => 1,
    "VEC2" => 2,
    "VEC3" => 3,
    "VEC4" => 4,
    _ => return None,
  })
}

impl Acc {
  fn get(&self, bin: &[u8], i: usize, c: usize) -> f32 {
    debug_assert!(c < self.comps && i < self.count);
    let size = comp_size(self.ctype).unwrap_or(4);
    let at = self.start + i * self.stride + c * size;
    let b = &bin[at..at + size];
    match self.ctype {
      5126 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
      5120 => {
        let v = b[0] as i8 as f32;
        if self.normalized {
          (v / 127.0).max(-1.0)
        } else {
          v
        }
      }
      5121 => {
        let v = b[0] as f32;
        if self.normalized { v / 255.0 } else { v }
      }
      5122 => {
        let v = i16::from_le_bytes([b[0], b[1]]) as f32;
        if self.normalized {
          (v / 32767.0).max(-1.0)
        } else {
          v
        }
      }
      5123 => {
        let v = u16::from_le_bytes([b[0], b[1]]) as f32;
        if self.normalized { v / 65535.0 } else { v }
      }
      _ => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32,
    }
  }
}

fn as_usize(v: &Value, what: &str) -> Result<usize, ConversionError> {
  v.as_u64()
    .and_then(|n| usize::try_from(n).ok())
    .ok_or_else(|| perr(format!("{what} must be a non-negative integer")))
}

fn opt_usize(v: &Value, key: &str) -> Result<Option<usize>, ConversionError> {
  match v.get(key) {
    None | Some(Value::Null) => Ok(None),
    Some(x) => as_usize(x, key).map(Some),
  }
}

/// Resolve accessor `idx` and check that all its elements lie inside the binary chunk.
fn accessor(
  json: &Value,
  bin_len: usize,
  idx: usize,
  want_type: Option<&str>,
) -> Result<Acc, ConversionError> {
  let a = json["accessors"]
    .get(idx)
    .ok_or_else(|| perr(format!("accessor {idx} does not exist")))?;
  if a.get("sparse").is_some() {
    return Err(perr("sparse accessors are not supported"));
  }
  let t = a["type"].as_str().unwrap_or("");
  if let Some(w) = want_type
    && t != w
  {
    return Err(perr(format!("accessor {idx} must be {w}, found {t}")));
  }
  let comps = type_comps(t).ok_or_else(|| perr(format!("accessor {idx} has an unknown type")))?;
  let ctype = as_usize(&a["componentType"], "componentType")? as u32;
  let csize = comp_size(ctype).ok_or_else(|| perr("unknown accessor componentType"))?;
  let count = as_usize(&a["count"], "accessor count")?;
  let normalized = a["normalized"].as_bool().unwrap_or(false);
  let view_idx = opt_usize(a, "bufferView")?.ok_or_else(|| {
    perr(format!(
      "accessor {idx} has no bufferView (all zeros is not supported)"
    ))
  })?;
  let v = json["bufferViews"]
    .get(view_idx)
    .ok_or_else(|| perr(format!("bufferView {view_idx} does not exist")))?;
  if opt_usize(v, "buffer")?.unwrap_or(0) != 0 {
    return Err(perr(
      "only the first buffer (the binary chunk) is supported",
    ));
  }
  let view_off = opt_usize(v, "byteOffset")?.unwrap_or(0);
  let view_len = as_usize(&v["byteLength"], "byteLength")?;
  let acc_off = opt_usize(a, "byteOffset")?.unwrap_or(0);
  let elem = csize * comps;
  let stride = opt_usize(v, "byteStride")?.unwrap_or(elem);
  if stride < elem {
    return Err(perr("byteStride is smaller than an element"));
  }
  let start = view_off
    .checked_add(acc_off)
    .ok_or_else(|| perr("accessor offset overflows"))?;
  // last byte used, with checked arithmetic: counts and strides come from the file
  let used = if count == 0 {
    0
  } else {
    stride
      .checked_mul(count - 1)
      .and_then(|n| n.checked_add(elem))
      .ok_or_else(|| perr("accessor size overflows"))?
  };
  let end = start
    .checked_add(used)
    .ok_or_else(|| perr("accessor size overflows"))?;
  if end > bin_len || acc_off + used > view_len {
    return Err(perr(format!(
      "accessor {idx} reaches past the end of its data"
    )));
  }
  Ok(Acc {
    start,
    stride,
    count,
    ctype,
    normalized,
    comps,
  })
}

/// `[x, y, z, w]` quaternion to a 3x3 rotation matrix (row-major).
fn quat_matrix(q: [f64; 4]) -> [[f64; 3]; 3] {
  let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
  let (x, y, z, w) = if n > 0.0 {
    (q[0] / n, q[1] / n, q[2] / n, q[3] / n)
  } else {
    (0.0, 0.0, 0.0, 1.0)
  };
  [
    [
      1.0 - 2.0 * (y * y + z * z),
      2.0 * (x * y - z * w),
      2.0 * (x * z + y * w),
    ],
    [
      2.0 * (x * y + z * w),
      1.0 - 2.0 * (x * x + z * z),
      2.0 * (y * z - x * w),
    ],
    [
      2.0 * (x * z - y * w),
      2.0 * (y * z + x * w),
      1.0 - 2.0 * (x * x + y * y),
    ],
  ]
}

type Mat4 = [[f64; 4]; 4]; // row-major

fn mat_mul(a: &Mat4, b: &Mat4) -> Mat4 {
  let mut r = [[0.0; 4]; 4];
  for i in 0..4 {
    for j in 0..4 {
      r[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
    }
  }
  r
}

fn num_array<const N: usize>(v: &Value, key: &str) -> Result<Option<[f64; N]>, ConversionError> {
  let Some(a) = v.get(key) else {
    return Ok(None);
  };
  let arr = a
    .as_array()
    .filter(|a| a.len() == N)
    .ok_or_else(|| perr(format!("node {key} must have {N} numbers")))?;
  let mut out = [0.0; N];
  for (o, x) in out.iter_mut().zip(arr) {
    *o = x
      .as_f64()
      .filter(|f| f.is_finite())
      .ok_or_else(|| perr(format!("node {key} holds a non-number")))?;
  }
  Ok(Some(out))
}

/// The local transform of a glTF node (`matrix`, or translation / rotation / scale).
fn node_matrix(node: &Value) -> Result<Mat4, ConversionError> {
  if let Some(m) = num_array::<16>(node, "matrix")? {
    // glTF matrices are column-major
    let mut r = [[0.0; 4]; 4];
    for (i, row) in r.iter_mut().enumerate() {
      for (j, v) in row.iter_mut().enumerate() {
        *v = m[j * 4 + i];
      }
    }
    return Ok(r);
  }
  let t = num_array::<3>(node, "translation")?.unwrap_or([0.0; 3]);
  let q = num_array::<4>(node, "rotation")?.unwrap_or([0.0, 0.0, 0.0, 1.0]);
  let s = num_array::<3>(node, "scale")?.unwrap_or([1.0; 3]);
  let rot = quat_matrix(q);
  let mut r = [[0.0; 4]; 4];
  for i in 0..3 {
    for j in 0..3 {
      r[i][j] = rot[i][j] * s[j];
    }
    r[i][3] = t[i];
  }
  r[3][3] = 1.0;
  Ok(r)
}

/// A node transform the splats can be moved by: a translation and a uniform scale.
#[derive(Clone, Copy)]
struct Placement {
  scale: f64,
  translation: [f64; 3],
}

fn placement(m: &Mat4) -> Result<Placement, ConversionError> {
  let col = |j: usize| (0..3).map(|i| m[i][j] * m[i][j]).sum::<f64>().sqrt();
  let s = col(0);
  let mut ok = s.is_finite() && s > 0.0;
  for j in 0..3 {
    ok &= (col(j) - s).abs() <= 1e-4 * s.max(1e-12);
    for i in 0..3 {
      let want = if i == j { s } else { 0.0 };
      ok &= (m[i][j] - want).abs() <= 1e-4 * s.max(1e-12);
    }
  }
  if !ok {
    return Err(perr(
      "a node transform with a rotation, a non-uniform scale or a mirror is not supported; \
       apply it to the splats before converting",
    ));
  }
  Ok(Placement {
    scale: s,
    translation: [m[0][3], m[1][3], m[2][3]],
  })
}

/// Every splat primitive with the placement of the node that uses it.
fn splat_primitives(json: &Value) -> Result<Vec<(Value, Placement)>, ConversionError> {
  let identity = Placement {
    scale: 1.0,
    translation: [0.0; 3],
  };
  let meshes = json["meshes"].as_array().cloned().unwrap_or_default();
  let nodes = json["nodes"].as_array().cloned().unwrap_or_default();
  let prims_of = |mesh: usize| -> Vec<Value> {
    meshes
      .get(mesh)
      .and_then(|m| m["primitives"].as_array())
      .map(|ps| {
        ps.iter()
          .filter(|p| p["extensions"].get(EXT).is_some())
          .cloned()
          .collect()
      })
      .unwrap_or_default()
  };
  let mut out = Vec::new();
  if nodes.is_empty() {
    for m in 0..meshes.len() {
      out.extend(prims_of(m).into_iter().map(|p| (p, identity)));
    }
    return Ok(out);
  }
  // world matrix of every node reachable from a scene root, depth first
  let mut is_child = vec![false; nodes.len()];
  for n in &nodes {
    for c in n["children"].as_array().into_iter().flatten() {
      if let Some(c) = c.as_u64().and_then(|c| usize::try_from(c).ok())
        && c < nodes.len()
      {
        is_child[c] = true;
      }
    }
  }
  let mut stack: Vec<(usize, Mat4)> = (0..nodes.len())
    .filter(|i| !is_child[*i])
    .map(|i| {
      let mut id = [[0.0; 4]; 4];
      (0..4).for_each(|k| id[k][k] = 1.0);
      (i, id)
    })
    .collect();
  let mut seen = vec![false; nodes.len()];
  while let Some((i, parent)) = stack.pop() {
    if std::mem::replace(&mut seen[i], true) {
      return Err(perr("the node hierarchy has a cycle or shares a node"));
    }
    let world = mat_mul(&parent, &node_matrix(&nodes[i])?);
    if let Some(mesh) = opt_usize(&nodes[i], "mesh")? {
      let prims = prims_of(mesh);
      if !prims.is_empty() {
        let p = placement(&world)?;
        out.extend(prims.into_iter().map(|pr| (pr, p)));
      }
    }
    for c in nodes[i]["children"].as_array().into_iter().flatten() {
      let c = c
        .as_u64()
        .and_then(|c| usize::try_from(c).ok())
        .filter(|c| *c < nodes.len())
        .ok_or_else(|| perr("a node has a child that does not exist"))?;
      stack.push((c, world));
    }
  }
  Ok(out)
}

/// The attributes of one splat primitive, resolved and checked.
struct Prim {
  place: Placement,
  count: usize,
  indices: Option<Acc>,
  position: Acc,
  rotation: Acc,
  scale: Acc,
  opacity: Acc,
  dc: Acc,
  /// SH coefficients of degree 1 to 3, in file order.
  sh: Vec<Acc>,
  degree: u32,
}

fn prim_from_json(
  json: &Value,
  prim: &Value,
  place: Placement,
  bin_len: usize,
) -> Result<Prim, ConversionError> {
  let ext = &prim["extensions"][EXT];
  match ext["kernel"].as_str() {
    Some("ellipse") => {}
    Some(k) => return Err(perr(format!("the splat kernel '{k}' is not supported"))),
    None => return Err(perr("KHR_gaussian_splatting needs a kernel")),
  }
  if let Some(mode) = opt_usize(prim, "mode")?
    && mode != 0
  {
    return Err(perr("a splat primitive must use mode POINTS (0)"));
  }
  let attrs = &prim["attributes"];
  let get = |name: &str, ty: &str| -> Result<Acc, ConversionError> {
    let i = attrs
      .get(name)
      .ok_or_else(|| perr(format!("the splat primitive has no {name}")))?;
    accessor(json, bin_len, as_usize(i, name)?, Some(ty))
  };
  let position = get("POSITION", "VEC3")?;
  let rotation = get("KHR_gaussian_splatting:ROTATION", "VEC4")?;
  let scale = get("KHR_gaussian_splatting:SCALE", "VEC3")?;
  let opacity = get("KHR_gaussian_splatting:OPACITY", "SCALAR")?;
  let dc = get("KHR_gaussian_splatting:SH_DEGREE_0_COEF_0", "VEC3")?;
  let indices = match opt_usize(prim, "indices")? {
    Some(i) => Some(accessor(json, bin_len, i, Some("SCALAR"))?),
    None => None,
  };
  let mut sh = Vec::new();
  let mut degree = 0;
  for l in 1..=MAX_GLB_SH_DEGREE {
    let names: Vec<String> = (0..2 * l + 1)
      .map(|n| format!("KHR_gaussian_splatting:SH_DEGREE_{l}_COEF_{n}"))
      .collect();
    let present = names
      .iter()
      .filter(|n| attrs.get(n.as_str()).is_some())
      .count();
    if present == 0 {
      break;
    }
    if present != names.len() {
      return Err(perr(format!("SH degree {l} is only partly defined")));
    }
    for n in &names {
      sh.push(get(n, "VEC3")?);
    }
    degree = l;
  }
  let count = indices.as_ref().map_or(position.count, |i| i.count);
  let vertex_count = position.count;
  for (name, a) in [
    ("ROTATION", &rotation),
    ("SCALE", &scale),
    ("OPACITY", &opacity),
    ("SH_DEGREE_0_COEF_0", &dc),
  ]
  .into_iter()
  .chain(sh.iter().map(|a| ("SH", a)))
  {
    if a.count != vertex_count {
      return Err(perr(format!("{name} has a different count than POSITION")));
    }
  }
  Ok(Prim {
    place,
    count,
    indices,
    position,
    rotation,
    scale,
    opacity,
    dc,
    sh,
    degree,
  })
}

fn logit(a: f32) -> f32 {
  let a = if a.is_finite() { a } else { 0.0 }.clamp(1e-6, 1.0 - 1e-6);
  (a / (1.0 - a)).ln()
}

impl StreamImporter for GlbImporter {
  fn import_splats<R: std::io::Read, S: ScratchBuffer>(
    mut reader: R,
    scratch: S,
  ) -> Result<SplatStore<S>, ConversionError> {
    let mut data = Vec::new();
    reader.read_to_end(&mut data)?;
    if data.len() < 12 || u32::from_le_bytes(data[0..4].try_into().unwrap()) != GLB_MAGIC {
      return Err(perr("not a binary glTF (.glb) file"));
    }
    if u32::from_le_bytes(data[4..8].try_into().unwrap()) != 2 {
      return Err(perr("only glTF version 2 is supported"));
    }
    let total = (u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize).min(data.len());
    let (mut json_chunk, mut bin_chunk): (Option<&[u8]>, Option<&[u8]>) = (None, None);
    let mut at = 12;
    while at + 8 <= total {
      let len = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
      let kind = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap());
      let body = data
        .get(at + 8..at + 8 + len)
        .filter(|_| at + 8 + len <= total)
        .ok_or_else(|| perr("a chunk reaches past the end of the file"))?;
      match kind {
        CHUNK_JSON if json_chunk.is_none() => json_chunk = Some(body),
        CHUNK_BIN if bin_chunk.is_none() => bin_chunk = Some(body),
        _ => {}
      }
      at += 8 + len.div_ceil(4) * 4;
    }
    let json: Value = serde_json::from_slice(json_chunk.ok_or_else(|| perr("no JSON chunk"))?)
      .map_err(|e| perr(format!("invalid glTF JSON: {e}")))?;
    let bin = bin_chunk.unwrap_or(&[]);
    if json["buffers"]
      .as_array()
      .is_some_and(|b| b.iter().any(|b| b.get("uri").is_some()))
    {
      return Err(perr("buffers outside the file are not supported"));
    }

    let prims: Vec<Prim> = splat_primitives(&json)?
      .iter()
      .map(|(p, place)| prim_from_json(&json, p, *place, bin.len()))
      .collect::<Result<_, _>>()?;
    if prims.is_empty() {
      return Err(perr("no KHR_gaussian_splatting primitive found"));
    }
    let degree = prims.iter().map(|p| p.degree).max().unwrap_or(0);
    let mut store = SplatStore::new(scratch, degree);
    let mut block = SplatBlock::new(degree);
    let batch = batch_len(degree);

    for p in &prims {
      let s = p.place.scale as f32;
      let t = p.place.translation.map(|v| v as f32);
      let mut i = 0;
      while i < p.count {
        let n = (p.count - i).min(batch);
        block.clear();
        for e in i..i + n {
          let v = match &p.indices {
            Some(ix) => {
              let v = ix.get(bin, e, 0);
              if !(v >= 0.0 && (v as usize) < p.position.count) {
                return Err(perr(format!("index {v} is out of range")));
              }
              v as usize
            }
            None => e,
          };
          let mut sp = block.push_zeroed();
          // glTF frame (node placement applied), then into the 3DGS frame: x and y flip
          let g = [0, 1, 2].map(|k| p.position.get(bin, v, k) * s + t[k]);
          sp.set_position([-g[0], -g[1], g[2]]);
          // glTF stores the quaternion as x y z w
          let q = [3, 0, 1, 2].map(|k| p.rotation.get(bin, v, k));
          sp.set_rotation(normalize_quat(flip_quat(q)));
          sp.set_scale([0, 1, 2].map(|k| (p.scale.get(bin, v, k) * s).max(f32::MIN_POSITIVE).ln()));
          sp.set_opacity(logit(p.opacity.get(bin, v, 0)));
          sp.set_sh_dc([0, 1, 2].map(|k| p.dc.get(bin, v, k)));
          let rest = sp.sh_rest_mut();
          for (c, acc) in p.sh.iter().enumerate() {
            for k in 0..3 {
              rest[c * 3 + k] = acc.get(bin, v, k) * SH_FLIP[c];
            }
          }
        }
        store.append_block(&block)?;
        i += n;
      }
    }
    store.flush()?;
    Ok(store)
  }
}

// ------------------------------------------------------------------ writing

fn srgb_to_linear(c: f32) -> f32 {
  if c <= 0.04045 {
    c / 12.92
  } else {
    ((c + 0.055) / 1.055).powf(2.4)
  }
}

fn fin(v: f32) -> f32 {
  if v.is_finite() { v } else { 0.0 }
}

impl StreamExporter for GlbExporter {
  fn export_splats<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    mut writer: W,
  ) -> Result<(), ConversionError> {
    let n = store.len();
    if n == 0 {
      return Err(werr("a glTF file cannot hold an empty scene"));
    }
    let degree = store.sh_degree().min(MAX_GLB_SH_DEGREE);
    let coeffs = ((degree + 1) * (degree + 1) - 1) as usize;
    // one interleaved vertex buffer: POSITION, ROTATION, SCALE, OPACITY, SH0, SH1.., COLOR_0
    let (o_pos, o_rot, o_scale, o_opacity, o_dc, o_sh) = (0usize, 12, 28, 40, 44, 56);
    let o_color = o_sh + 12 * coeffs;
    let stride = o_color + 4;
    debug_assert!(stride <= 252 && stride % 4 == 0);
    let bin_len = (n as u128) * stride as u128;
    if bin_len > (u32::MAX as u128) - 1_000_000 {
      return Err(werr(format!(
        "{n} splats are too many for one .glb file (the limit is 4 GiB of data)"
      )));
    }
    let bin_len = bin_len as usize;

    // pass 1: bounds of the (rotated) positions, which glTF requires on POSITION
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    let batch = batch_len(store.sh_degree());
    store.for_each_chunk(batch, |b| {
      for s in b.iter() {
        let p = s.position();
        let g = [fin(p[0]), -fin(p[1]), -fin(p[2])];
        for k in 0..3 {
          lo[k] = lo[k].min(g[k]);
          hi[k] = hi[k].max(g[k]);
        }
      }
      Ok(())
    })?;

    let mut attributes = json!({
      "POSITION": 0,
      "KHR_gaussian_splatting:ROTATION": 1,
      "KHR_gaussian_splatting:SCALE": 2,
      "KHR_gaussian_splatting:OPACITY": 3,
      "KHR_gaussian_splatting:SH_DEGREE_0_COEF_0": 4,
    });
    let mut accessors = vec![
      json!({"bufferView": 0, "byteOffset": o_pos, "componentType": 5126, "count": n,
             "type": "VEC3", "min": lo, "max": hi}),
      json!({"bufferView": 0, "byteOffset": o_rot, "componentType": 5126, "count": n, "type": "VEC4"}),
      json!({"bufferView": 0, "byteOffset": o_scale, "componentType": 5126, "count": n, "type": "VEC3"}),
      json!({"bufferView": 0, "byteOffset": o_opacity, "componentType": 5126, "count": n, "type": "SCALAR"}),
      json!({"bufferView": 0, "byteOffset": o_dc, "componentType": 5126, "count": n, "type": "VEC3"}),
    ];
    let mut c = 0usize;
    for l in 1..=degree {
      for k in 0..2 * l + 1 {
        attributes[format!("KHR_gaussian_splatting:SH_DEGREE_{l}_COEF_{k}")] =
          json!(accessors.len());
        accessors.push(json!({"bufferView": 0, "byteOffset": o_sh + 12 * c,
          "componentType": 5126, "count": n, "type": "VEC3"}));
        c += 1;
      }
    }
    attributes["COLOR_0"] = json!(accessors.len());
    accessors.push(
      json!({"bufferView": 0, "byteOffset": o_color, "componentType": 5121,
      "normalized": true, "count": n, "type": "VEC4"}),
    );

    let doc = json!({
      "asset": {"version": "2.0", "generator": "gs-flux"},
      "extensionsUsed": [EXT],
      "scene": 0,
      "scenes": [{"nodes": [0]}],
      "nodes": [{"mesh": 0}],
      "meshes": [{"primitives": [{
        "attributes": attributes,
        "mode": 0,
        "extensions": {EXT: {
          "kernel": "ellipse",
          "colorSpace": "srgb_rec709_display",
          "projection": "perspective",
          "sortingMethod": "cameraDistance",
        }},
      }]}],
      "accessors": accessors,
      "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": bin_len,
                       "byteStride": stride, "target": 34962}],
      "buffers": [{"byteLength": bin_len}],
    });
    let mut json_bytes = serde_json::to_vec(&doc).map_err(|e| werr(e.to_string()))?;
    while json_bytes.len() % 4 != 0 {
      json_bytes.push(b' ');
    }
    let bin_padded = bin_len.div_ceil(4) * 4;
    let total = 12 + 8 + json_bytes.len() + 8 + bin_padded;
    let total = u32::try_from(total).map_err(|_| werr("the file would be larger than 4 GiB"))?;

    writer.write_all(&GLB_MAGIC.to_le_bytes())?;
    writer.write_all(&2u32.to_le_bytes())?;
    writer.write_all(&total.to_le_bytes())?;
    writer.write_all(&(json_bytes.len() as u32).to_le_bytes())?;
    writer.write_all(&CHUNK_JSON.to_le_bytes())?;
    writer.write_all(&json_bytes)?;
    writer.write_all(&(bin_padded as u32).to_le_bytes())?;
    writer.write_all(&CHUNK_BIN.to_le_bytes())?;

    // pass 2: the vertex data
    let mut out = Vec::with_capacity(batch * stride);
    store.for_each_chunk(batch, |b| {
      out.clear();
      for s in b.iter() {
        let f = |v: f32| v.to_le_bytes();
        let p = s.position();
        for v in [-fin(p[0]), -fin(p[1]), fin(p[2])] {
          out.extend_from_slice(&f(v));
        }
        let q = flip_quat(normalize_quat(s.rotation()));
        for v in [q[1], q[2], q[3], q[0]] {
          out.extend_from_slice(&f(v)); // x y z w
        }
        for v in s.scale() {
          out.extend_from_slice(&f(fin(v).clamp(-80.0, 80.0).exp()));
        }
        let alpha = 1.0 / (1.0 + (-fin(s.opacity())).exp());
        out.extend_from_slice(&f(alpha));
        let dc = s.sh_dc();
        for v in dc {
          out.extend_from_slice(&f(fin(v)));
        }
        let rest = s.sh_rest();
        for c in 0..coeffs {
          for k in 0..3 {
            out.extend_from_slice(&f(fin(rest[c * 3 + k]) * SH_FLIP[c]));
          }
        }
        // COLOR_0: diffuse colour as linear unorm8 RGBA, for viewers without splat support
        for v in dc {
          let c = (fin(v) * SH_C0 + 0.5).clamp(0.0, 1.0);
          out.push((srgb_to_linear(c) * 255.0).round() as u8);
        }
        out.push((alpha * 255.0).round().clamp(0.0, 255.0) as u8);
      }
      writer.write_all(&out)?;
      Ok(())
    })?;
    writer.write_all(&[0u8; 3][..bin_padded - bin_len])?;
    writer.flush()?;
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::record::sh_rest_len;
  use crate::scratch::MemScratch;

  fn rnd(seed: &mut u64) -> f32 {
    *seed = seed
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    ((*seed >> 40) as f32) / (1u64 << 24) as f32
  }

  fn scene(n: usize, degree: u32) -> SplatStore<MemScratch> {
    let mut seed = 7 + degree as u64;
    let mut store = SplatStore::new(MemScratch::new(), degree);
    let mut block = SplatBlock::new(degree);
    for _ in 0..n {
      let mut s = block.push_zeroed();
      s.set_position([
        rnd(&mut seed) * 10.0 - 5.0,
        rnd(&mut seed) * 4.0,
        rnd(&mut seed) - 3.0,
      ]);
      s.set_scale([
        rnd(&mut seed) - 3.0,
        rnd(&mut seed) - 4.0,
        rnd(&mut seed) - 2.0,
      ]);
      let q = normalize_quat([
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
      ]);
      s.set_rotation(q);
      s.set_opacity(rnd(&mut seed) * 8.0 - 4.0);
      s.set_sh_dc([
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
      ]);
      s.sh_rest_mut()
        .iter_mut()
        .for_each(|v| *v = rnd(&mut seed) - 0.5);
    }
    store.append_block(&block).unwrap();
    store.flush().unwrap();
    store
  }

  fn export(store: &SplatStore<MemScratch>) -> Vec<u8> {
    let mut out = Vec::new();
    GlbExporter::export_splats(store, &mut out).unwrap();
    out
  }

  fn all(store: &SplatStore<MemScratch>) -> Vec<Vec<f32>> {
    let mut v = Vec::new();
    store
      .for_each_chunk(64, |b| {
        v.extend(b.iter().map(|s| s.0.to_vec()));
        Ok(())
      })
      .unwrap();
    v
  }

  #[test]
  fn round_trip_every_degree() {
    for degree in 0..=3 {
      let src = scene(300, degree);
      let bytes = export(&src);
      assert_eq!(bytes.len() % 4, 0);
      let back = GlbImporter::import_splats(&bytes[..], MemScratch::new()).unwrap();
      assert_eq!(back.sh_degree(), degree);
      let (a, b) = (all(&src), all(&back));
      assert_eq!(a.len(), b.len());
      for (x, y) in a.iter().zip(&b) {
        for (i, (u, v)) in x.iter().zip(y).enumerate() {
          // rotation sign is free (q and -q are the same rotation)
          if (6..10).contains(&i) {
            continue;
          }
          let tol = 1e-4 * (1.0 + u.abs());
          assert!(
            (u - v).abs() <= tol,
            "degree {degree} value {i}: {u} vs {v}"
          );
        }
        let dot: f32 = x[6..10].iter().zip(&y[6..10]).map(|(a, b)| a * b).sum();
        assert!(dot.abs() > 0.9999, "rotation differs: {dot}");
      }
    }
  }

  #[test]
  fn higher_degrees_are_cut_to_three() {
    let src = scene(20, 4);
    let back = GlbImporter::import_splats(&export(&src)[..], MemScratch::new()).unwrap();
    assert_eq!(back.sh_degree(), 3);
    let (a, b) = (all(&src), all(&back));
    let keep = crate::record::SH_REST + sh_rest_len(3);
    for (x, y) in a.iter().zip(&b) {
      for i in 11..keep {
        assert!((x[i] - y[i]).abs() < 1e-4, "{i}");
      }
    }
  }

  /// SH basis functions of degrees 1 to 3 as in the extension (with the Condon-Shortley phase),
  /// in file order.
  fn basis(d: [f32; 3]) -> [f32; 15] {
    let [x, y, z] = d;
    [
      -0.488_602_52 * y,
      0.488_602_52 * z,
      -0.488_602_52 * x,
      1.092_548_4 * x * y,
      -1.092_548_4 * y * z,
      0.315_391_57 * (2.0 * z * z - x * x - y * y),
      -1.092_548_4 * x * z,
      0.546_274_2 * (x * x - y * y),
      -0.590_043_6 * y * (3.0 * x * x - y * y),
      2.890_611_4 * x * y * z,
      -0.457_045_8 * y * (4.0 * z * z - x * x - y * y),
      0.373_176_33 * z * (2.0 * z * z - 3.0 * x * x - 3.0 * y * y),
      -0.457_045_8 * x * (4.0 * z * z - x * x - y * y),
      1.445_305_7 * z * (x * x - y * y),
      -0.590_043_6 * x * (x * x - 3.0 * y * y),
    ]
  }

  #[test]
  fn sh_signs_match_a_rotation_of_the_view_direction() {
    // colour in the 3DGS frame for direction d must equal the colour in the glTF frame for the
    // rotated direction (-x, -y, z), using the sign-flipped coefficients
    let mut seed = 99;
    for _ in 0..50 {
      let coef: Vec<f32> = (0..15).map(|_| rnd(&mut seed) - 0.5).collect();
      let d = [
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
      ];
      let dr = [-d[0], -d[1], d[2]];
      let before: f32 = basis(d).iter().zip(&coef).map(|(b, c)| b * c).sum();
      let after: f32 = basis(dr)
        .iter()
        .zip(coef.iter().zip(SH_FLIP))
        .map(|(b, (c, s))| b * c * s)
        .sum();
      assert!((before - after).abs() < 1e-5, "{before} vs {after}");
    }
  }

  #[test]
  fn rotation_flip_matches_a_matrix() {
    // rotate a vector with the quaternion before and after the flip
    fn rot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
      let [w, x, y, z] = q;
      let m = [
        [
          1.0 - 2.0 * (y * y + z * z),
          2.0 * (x * y - z * w),
          2.0 * (x * z + y * w),
        ],
        [
          2.0 * (x * y + z * w),
          1.0 - 2.0 * (x * x + z * z),
          2.0 * (y * z - x * w),
        ],
        [
          2.0 * (x * z - y * w),
          2.0 * (y * z + x * w),
          1.0 - 2.0 * (x * x + y * y),
        ],
      ];
      [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
    }
    let mut seed = 5;
    for _ in 0..50 {
      let q = normalize_quat([
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
        rnd(&mut seed) - 0.5,
      ]);
      let v = [rnd(&mut seed), rnd(&mut seed), rnd(&mut seed)];
      let a = rot(q, v);
      let b = rot(flip_quat(q), v);
      // the flipped quaternion is R * q, so it turns any vector like q does, then applies R
      assert!(
        (-a[0] - b[0]).abs() < 1e-5 && (-a[1] - b[1]).abs() < 1e-5 && (a[2] - b[2]).abs() < 1e-5
      );
    }
  }

  /// A hand-built .glb: one splat, integer attributes, node translation and scale.
  fn tiny_glb(node: Value, extra_attr: Option<(&str, usize)>) -> Vec<u8> {
    let mut bin = Vec::new();
    let mut views = Vec::new();
    let mut accs = Vec::new();
    let mut push = |bytes: Vec<u8>, ctype: u32, ty: &str, normalized: bool| {
      let off = bin.len();
      bin.extend_from_slice(&bytes);
      views.push(json!({"buffer": 0, "byteOffset": off, "byteLength": bytes.len()}));
      accs.push(
        json!({"bufferView": views.len() - 1, "componentType": ctype,
        "count": 1, "type": ty, "normalized": normalized}),
      );
    };
    let f32s = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    push(f32s(&[1.0, 2.0, 3.0]), 5126, "VEC3", false); // 0 position
    push(vec![0, 0, 0, 127], 5120, "VEC4", true); // 1 rotation: identity as snorm8
    push(vec![100, 50, 25], 5121, "VEC3", true); // 2 scale as unorm8
    push(vec![255, 255], 5123, "SCALAR", true); // 3 opacity: unorm16 (1.0 -> max)
    push(f32s(&[0.5, 0.25, -0.5]), 5126, "VEC3", false); // 4 dc
    let mut attrs = json!({
      "POSITION": 0,
      "KHR_gaussian_splatting:ROTATION": 1,
      "KHR_gaussian_splatting:SCALE": 2,
      "KHR_gaussian_splatting:OPACITY": 3,
      "KHR_gaussian_splatting:SH_DEGREE_0_COEF_0": 4,
    });
    if let Some((name, idx)) = extra_attr {
      attrs[name] = json!(idx);
    }
    let doc = json!({
      "asset": {"version": "2.0"},
      "extensionsUsed": [EXT],
      "scenes": [{"nodes": [0]}], "scene": 0,
      "nodes": [node],
      "meshes": [{"primitives": [{"attributes": attrs, "mode": 0,
        "extensions": {EXT: {"kernel": "ellipse", "colorSpace": "srgb_rec709_display"}}}]}],
      "accessors": accs, "bufferViews": views, "buffers": [{"byteLength": bin.len()}],
    });
    let mut j = serde_json::to_vec(&doc).unwrap();
    while j.len() % 4 != 0 {
      j.push(b' ');
    }
    while bin.len() % 4 != 0 {
      bin.push(0);
    }
    let total = 12 + 8 + j.len() + 8 + bin.len();
    let mut out = Vec::new();
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(j.len() as u32).to_le_bytes());
    out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
    out.extend_from_slice(&j);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
    out.extend_from_slice(&bin);
    out
  }

  #[test]
  fn reads_integer_attributes_and_node_placement() {
    let node = json!({"mesh": 0, "translation": [10.0, 0.0, 0.0], "scale": [2.0, 2.0, 2.0]});
    let store = GlbImporter::import_splats(&tiny_glb(node, None)[..], MemScratch::new()).unwrap();
    let s = &all(&store)[0];
    // position (1,2,3) * 2 + (10,0,0) = (12,4,6), then x and y flip
    assert_eq!(&s[0..3], &[-12.0, -4.0, 6.0]);
    // scale unorm8 100/255 * 2
    assert!((s[3].exp() - 100.0 / 255.0 * 2.0).abs() < 1e-5);
    // identity quaternion turned by 180 degrees about Z is [0, 0, 0, 1] (w x y z)
    assert!(
      s[6].abs() < 1e-6
        && s[7].abs() < 1e-6
        && s[8].abs() < 1e-6
        && (s[9].abs() - 1.0).abs() < 1e-6,
      "{:?}",
      &s[6..10]
    );
    assert!(s[10] > 10.0, "opacity 1.0 is a large logit, got {}", s[10]);
    assert_eq!(&s[11..14], &[0.5, 0.25, -0.5]);
  }

  #[test]
  fn rejects_what_it_cannot_do() {
    let rotated = json!({"mesh": 0, "rotation": [0.0, std::f64::consts::FRAC_1_SQRT_2, 0.0, std::f64::consts::FRAC_1_SQRT_2]});
    let e = GlbImporter::import_splats(&tiny_glb(rotated, None)[..], MemScratch::new()).err();
    assert!(e.unwrap().to_string().contains("not supported"));
    let skewed = json!({"mesh": 0, "scale": [1.0, 2.0, 1.0]});
    assert!(GlbImporter::import_splats(&tiny_glb(skewed, None)[..], MemScratch::new()).is_err());
    // an SH degree 1 attribute without the other two
    let partial = tiny_glb(
      json!({"mesh": 0}),
      Some(("KHR_gaussian_splatting:SH_DEGREE_1_COEF_0", 4)),
    );
    let e = GlbImporter::import_splats(&partial[..], MemScratch::new()).err();
    assert!(e.unwrap().to_string().contains("partly defined"));
  }

  #[test]
  fn hostile_files_fail_cleanly() {
    let good = tiny_glb(json!({"mesh": 0}), None);
    assert!(GlbImporter::import_splats(&good[..], MemScratch::new()).is_ok());
    // every truncation is an error, never a panic
    for cut in 0..good.len() {
      let _ = GlbImporter::import_splats(&good[..cut], MemScratch::new());
    }
    // an accessor that claims far more elements than the data holds
    let mut lie = good.clone();
    let text = String::from_utf8_lossy(&lie).to_string();
    let at = text.find("\"count\":1").unwrap();
    lie[at + 8] = b'9'; // count 9
    assert!(GlbImporter::import_splats(&lie[..], MemScratch::new()).is_err());
    // wrong magic
    let mut bad = good;
    bad[0] = b'x';
    assert!(GlbImporter::import_splats(&bad[..], MemScratch::new()).is_err());
  }
}
