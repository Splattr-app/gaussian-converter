//! `meta.json` of a SOG dataset: parsing with strict validation (the file is untrusted input).

use crate::ConversionError;
use serde_json::Value;

/// Most splats a SOG file may declare.
pub const MAX_SPLATS: u64 = 1 << 27;
/// Largest `meta.json` that will be parsed.
pub const MAX_META_BYTES: usize = 16 << 20;

pub(crate) fn serr(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "SOG".to_string(),
    message: message.into(),
  }
}

pub struct ShN {
  /// Palette entries.
  pub count: u32,
  /// SH bands stored, which is the SH degree: 1 to 3 (v2) or 1 to 4 (v3).
  pub bands: u32,
  pub codebook: Vec<f32>,
  pub centroids_file: String,
  pub labels_file: String,
}

pub struct Meta {
  pub version: u32,
  pub count: u64,
  /// Position bounds, in the log-transformed space the 16-bit values are interpolated in.
  pub mins: [f64; 3],
  pub maxs: [f64; 3],
  pub means_files: [String; 2],
  pub scales_codebook: Vec<f32>,
  pub scales_file: String,
  pub quats_file: String,
  pub sh0_codebook: Vec<f32>,
  pub sh0_file: String,
  pub shn: Option<ShN>,
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value, ConversionError> {
  v.get(key)
    .ok_or_else(|| serr(format!("meta.json has no '{key}'")))
}

fn finite(v: &Value, what: &str) -> Result<f64, ConversionError> {
  v.as_f64()
    .filter(|x| x.is_finite())
    .ok_or_else(|| serr(format!("{what} must be a finite number")))
}

fn numbers(v: &Value, len: usize, what: &str) -> Result<Vec<f64>, ConversionError> {
  let a = v
    .as_array()
    .ok_or_else(|| serr(format!("{what} must be an array")))?;
  if a.len() != len {
    return Err(serr(format!(
      "{what} must have {len} entries, not {}",
      a.len()
    )));
  }
  a.iter().map(|x| finite(x, what)).collect()
}

fn codebook(v: &Value, what: &str) -> Result<Vec<f32>, ConversionError> {
  numbers(v, 256, what)?
    .into_iter()
    .map(|x| {
      let f = x as f32;
      if f.is_finite() {
        Ok(f)
      } else {
        Err(serr(format!("{what} holds a value out of range")))
      }
    })
    .collect()
}

fn files(v: &Value, len: usize, what: &str) -> Result<Vec<String>, ConversionError> {
  let a = v
    .get("files")
    .and_then(Value::as_array)
    .ok_or_else(|| serr(format!("{what} has no 'files' list")))?;
  if a.len() != len {
    return Err(serr(format!("{what} needs {len} file(s), not {}", a.len())));
  }
  a.iter()
    .map(|f| {
      f.as_str()
        .map(str::to_string)
        .ok_or_else(|| serr(format!("{what} file names must be strings")))
    })
    .collect()
}

pub fn parse(bytes: &[u8]) -> Result<Meta, ConversionError> {
  if bytes.len() > MAX_META_BYTES {
    return Err(serr("meta.json is too large"));
  }
  let root: Value =
    serde_json::from_slice(bytes).map_err(|e| serr(format!("invalid meta.json: {e}")))?;
  if !root.is_object() {
    return Err(serr("meta.json must be an object"));
  }

  let version = field(&root, "version")?
    .as_u64()
    .ok_or_else(|| serr("'version' must be an integer"))?;
  if version != 2 && version != 3 {
    return Err(serr(format!(
      "unsupported SOG version {version} (2 and 3 are supported)"
    )));
  }
  let version = version as u32;

  let count = field(&root, "count")?
    .as_u64()
    .ok_or_else(|| serr("'count' must be a non-negative integer"))?;
  if count == 0 || count > MAX_SPLATS {
    return Err(serr(format!(
      "'count' must be between 1 and {MAX_SPLATS}, not {count}"
    )));
  }

  match root.get("model").and_then(Value::as_str) {
    Some("2dgs") => {
      return Err(serr(
        "2D Gaussian Splatting (model \"2dgs\") is not supported: the data would be read as 3D gaussians",
      ));
    }
    _ => {} // "antialiased" and unknown models are read as ordinary gaussians
  }

  let means = field(&root, "means")?;
  let (mins, maxs) = (
    numbers(field(means, "mins")?, 3, "means.mins")?,
    numbers(field(means, "maxs")?, 3, "means.maxs")?,
  );
  for i in 0..3 {
    // exp() of the stored value must stay inside f32
    if mins[i].abs() > 80.0 || maxs[i].abs() > 80.0 || mins[i] > maxs[i] {
      return Err(serr("means.mins/maxs are out of range"));
    }
  }
  let m = files(means, 2, "means")?;

  let scales = field(&root, "scales")?;
  let quats = field(&root, "quats")?;
  let sh0 = field(&root, "sh0")?;

  let shn = match root.get("shN") {
    None | Some(Value::Null) => None,
    Some(s) => {
      let max_count = if version == 2 { 1u64 << 16 } else { 1 << 24 };
      let max_bands = if version == 2 { 3 } else { 4 };
      let c = field(s, "count")?
        .as_u64()
        .filter(|c| (1..=max_count).contains(c))
        .ok_or_else(|| serr(format!("shN.count must be between 1 and {max_count}")))?;
      let bands = field(s, "bands")?
        .as_u64()
        .filter(|b| (1..=max_bands).contains(b))
        .ok_or_else(|| serr(format!("shN.bands must be between 1 and {max_bands}")))?;
      let f = files(s, 2, "shN")?;
      Some(ShN {
        count: c as u32,
        bands: bands as u32,
        codebook: codebook(field(s, "codebook")?, "shN.codebook")?,
        centroids_file: f[0].clone(),
        labels_file: f[1].clone(),
      })
    }
  };

  Ok(Meta {
    version,
    count,
    mins: [mins[0], mins[1], mins[2]],
    maxs: [maxs[0], maxs[1], maxs[2]],
    means_files: [m[0].clone(), m[1].clone()],
    scales_codebook: codebook(field(scales, "codebook")?, "scales.codebook")?,
    scales_file: files(scales, 1, "scales")?.remove(0),
    quats_file: files(quats, 1, "quats")?.remove(0),
    sh0_codebook: codebook(field(sh0, "codebook")?, "sh0.codebook")?,
    sh0_file: files(sh0, 1, "sh0")?.remove(0),
    shn,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn good() -> Value {
    let cb: Vec<f64> = (0..256).map(|i| i as f64 / 10.0).collect();
    serde_json::json!({
      "version": 2, "count": 100,
      "means": {"mins": [-1, -1, -1], "maxs": [1, 1, 1], "files": ["means_l.webp", "means_u.webp"]},
      "scales": {"codebook": cb, "files": ["scales.webp"]},
      "quats": {"files": ["quats.webp"]},
      "sh0": {"codebook": cb, "files": ["sh0.webp"]},
      "shN": {"count": 10, "bands": 2, "codebook": cb, "files": ["c.webp", "l.webp"]},
      "unknown": {"anything": true}
    })
  }
  fn parse_value(v: &Value) -> Result<Meta, ConversionError> {
    parse(v.to_string().as_bytes())
  }

  #[test]
  fn accepts_a_valid_file_and_ignores_unknown_fields() {
    let m = parse_value(&good()).unwrap();
    assert_eq!((m.version, m.count), (2, 100));
    assert_eq!(m.shn.as_ref().map(|s| (s.count, s.bands)), Some((10, 2)));
    assert_eq!(m.sh0_codebook.len(), 256);
  }

  #[test]
  fn rejects_bad_values() {
    let cases: Vec<(&str, Box<dyn Fn(&mut Value)>)> = vec![
      ("version 1", Box::new(|v| v["version"] = 1.into())),
      ("version 4", Box::new(|v| v["version"] = 4.into())),
      ("count 0", Box::new(|v| v["count"] = 0.into())),
      ("huge count", Box::new(|v| v["count"] = u64::MAX.into())),
      ("negative count", Box::new(|v| v["count"] = (-5).into())),
      ("2dgs", Box::new(|v| v["model"] = "2dgs".into())),
      (
        "short codebook",
        Box::new(|v| v["scales"]["codebook"] = vec![1.0; 255].into()),
      ),
      (
        "bad mins",
        Box::new(|v| v["means"]["mins"] = serde_json::json!([5, 0, 0])),
      ),
      (
        "huge maxs",
        Box::new(|v| v["means"]["maxs"] = serde_json::json!([1e9, 1, 1])),
      ),
      (
        "missing files",
        Box::new(|v| {
          v["quats"].as_object_mut().unwrap().remove("files");
        }),
      ),
      (
        "v2 with 4 bands",
        Box::new(|v| v["shN"]["bands"] = 4.into()),
      ),
      ("0 bands", Box::new(|v| v["shN"]["bands"] = 0.into())),
      (
        "v2 huge palette",
        Box::new(|v| v["shN"]["count"] = 70000.into()),
      ),
      ("string count", Box::new(|v| v["count"] = "100".into())),
      (
        "file name type",
        Box::new(|v| v["sh0"]["files"] = serde_json::json!([5])),
      ),
    ];
    for (name, f) in cases {
      let mut v = good();
      f(&mut v);
      assert!(parse_value(&v).is_err(), "{name} should be rejected");
    }
    assert!(parse(b"[]").is_err());
    assert!(parse(b"{").is_err());
    assert!(parse(b"").is_err());
    assert!(parse(&vec![b' '; MAX_META_BYTES + 1]).is_err());
    // v3 allows more
    let mut v = good();
    v["version"] = 3.into();
    v["shN"]["bands"] = 4.into();
    v["shN"]["count"] = 70000.into();
    assert!(parse_value(&v).is_ok());
  }

  #[test]
  fn deep_nesting_does_not_overflow_the_stack() {
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    assert!(parse(deep.as_bytes()).is_err());
  }
}
