//! Command-line value parsers: paths, extensions, sizes and `LEVEL=FILE` pairs.

use std::path::Path;

/// File extensions the converter reads and writes.
const SUPPORTED_FORMATS: [&str; 7] = ["ply", "spz", "splat", "csv", "sog", "ksplat", "glb"];

/// The index file of a streamed SOG dataset. As a source it selects the streamed reader, as an
/// output it selects the streamed writer.
pub fn is_streamed_index(path: &str) -> bool {
  Path::new(path).file_name().and_then(|n| n.to_str()) == Some("lod-meta.json")
}

/// Lower-case extension of `path`, empty when there is none.
pub fn extension_of(path: &str) -> String {
  Path::new(path)
    .extension()
    .and_then(|ext| ext.to_str())
    .unwrap_or("")
    .to_lowercase()
}

fn validate_extension(s: &str) -> Result<(), String> {
  if is_streamed_index(s) {
    return Ok(());
  }
  let extension = s
    .rsplit('.')
    .next()
    .ok_or("File must have an extension")?
    .to_lowercase();

  if !SUPPORTED_FORMATS.contains(&extension.as_str()) {
    return Err(format!(
      "File must have one of the following extensions: {}",
      SUPPORTED_FORMATS
        .iter()
        .map(|ext| format!(".{}", ext))
        .collect::<Vec<_>>()
        .join(", ")
    ));
  }

  Ok(())
}

pub fn validate_input_path(s: &str) -> Result<String, String> {
  validate_extension(s)?;

  let path = Path::new(s);
  if !path.is_file() {
    return Err("Invalid input: file does not exist".to_string());
  }

  Ok(s.to_string())
}

pub fn validate_output_path(s: &str) -> Result<String, String> {
  validate_extension(s)?;

  let path = Path::new(s);
  let parent = path.parent().unwrap_or_else(|| Path::new(""));
  // a streamed SOG output is a folder that gets created, so only its parent must exist
  let parent = if is_streamed_index(s) {
    parent.parent().unwrap_or_else(|| Path::new(""))
  } else {
    parent
  };

  if !parent.as_os_str().is_empty() && !parent.exists() {
    return Err(format!(
      "Invalid output: parent folder '{}' does not exist",
      parent.display()
    ));
  }

  Ok(s.to_string())
}

pub fn validate_dir(s: &str) -> Result<String, String> {
  if Path::new(s).is_dir() {
    Ok(s.to_string())
  } else {
    Err(format!("'{s}' is not an existing folder"))
  }
}

/// Parses sizes like `1048576`, `512M`, `8G`, `1.5GB`, `2GiB` (powers of 1024).
pub fn parse_size(s: &str) -> Result<u64, String> {
  let t = s.trim().to_ascii_lowercase();
  let t = t
    .strip_suffix("ib")
    .or_else(|| t.strip_suffix('b'))
    .unwrap_or(&t);
  let (num, mult) = match t.chars().last() {
    Some('k') => (&t[..t.len() - 1], 1u64 << 10),
    Some('m') => (&t[..t.len() - 1], 1 << 20),
    Some('g') => (&t[..t.len() - 1], 1 << 30),
    Some('t') => (&t[..t.len() - 1], 1 << 40),
    _ => (t, 1),
  };
  let n: f64 = num
    .trim()
    .parse()
    .map_err(|_| format!("invalid size '{s}' (try 512M, 8G, ...)"))?;
  if !n.is_finite() || n < 0.0 {
    return Err(format!("invalid size '{s}'"));
  }
  Ok((n * mult as f64) as u64)
}

/// `LEVEL=FILE`, for `--lod-input`.
pub fn parse_lod_input(s: &str) -> Result<(u32, String), String> {
  let (level, file) = s
    .split_once('=')
    .ok_or_else(|| format!("expected LEVEL=FILE, got '{s}'"))?;
  let level: u32 = level
    .parse()
    .map_err(|_| format!("'{level}' is not a LOD level"))?;
  Ok((level, validate_input_path(file)?))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn sizes() {
    assert_eq!(parse_size("1024"), Ok(1024));
    assert_eq!(parse_size("1k"), Ok(1024));
    assert_eq!(parse_size("512M"), Ok(512 << 20));
    assert_eq!(parse_size("8g"), Ok(8 << 30));
    assert_eq!(parse_size("2GiB"), Ok(2 << 30));
    assert_eq!(parse_size("1.5G"), Ok(3 << 29));
    assert_eq!(parse_size("1T"), Ok(1 << 40));
    assert!(parse_size("abc").is_err());
    assert!(parse_size("-1G").is_err());
    assert!(parse_size("").is_err());
  }

  #[test]
  fn streamed_index_and_extensions() {
    assert!(is_streamed_index("out/lod-meta.json"));
    assert!(!is_streamed_index("out/meta.json"));
    assert_eq!(extension_of("a/b/Scene.KSPLAT"), "ksplat");
    assert_eq!(extension_of("noext"), "");
    assert!(validate_extension("x.ksplat").is_ok());
    assert!(validate_extension("x.obj").is_err());
    assert!(validate_extension("somewhere/lod-meta.json").is_ok());
  }
}
