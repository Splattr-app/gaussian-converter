//! Formats made of several files (SOG, streamed SOG) read and write through two small traits, so
//! the same code works on a folder, on a ZIP bundle, or on anything you implement yourself
//! (e.g. a set of files picked in a browser).
//!
//! Names are always relative, `/`-separated and validated: absolute paths, `..` and backslashes
//! are rejected, so an archive or an index file can never reach outside its own folder.

mod zip;

pub use zip::{ZipSink, ZipSource};

use crate::ConversionError;
use std::path::{Path, PathBuf};

/// Largest single file that will be read into memory (1 GiB).
pub const MAX_FILE_BYTES: u64 = 1 << 30;

/// Read-only set of named files.
pub trait FileSource {
  /// Read a whole file. `name` is relative and `/`-separated, e.g. `"0_0/means_l.webp"`.
  fn read(&mut self, name: &str) -> Result<Vec<u8>, ConversionError>;
  /// Whether a file with this name exists.
  fn exists(&mut self, name: &str) -> bool;
}

/// Write-only set of named files.
pub trait FileSink {
  /// Create (or replace) a file. Missing parent folders are created.
  fn write(&mut self, name: &str, data: &[u8]) -> Result<(), ConversionError>;
}

impl<T: FileSource + ?Sized> FileSource for &mut T {
  fn read(&mut self, name: &str) -> Result<Vec<u8>, ConversionError> {
    (**self).read(name)
  }
  fn exists(&mut self, name: &str) -> bool {
    (**self).exists(name)
  }
}

impl<T: FileSink + ?Sized> FileSink for &mut T {
  fn write(&mut self, name: &str, data: &[u8]) -> Result<(), ConversionError> {
    (**self).write(name, data)
  }
}

pub(crate) fn fileset_err(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "file set".to_string(),
    message: message.into(),
  }
}

/// Split and validate a relative name. `.` components are dropped; anything that could escape the
/// root (absolute paths, `..`, drive letters, backslashes, NUL) is an error.
pub fn normalize_name(name: &str) -> Result<Vec<&str>, ConversionError> {
  let bad = |why: &str| fileset_err(format!("invalid file name '{name}': {why}"));
  if name.contains('\\') || name.contains('\0') {
    return Err(bad("backslashes and NUL are not allowed"));
  }
  if name.starts_with('/') {
    return Err(bad("absolute paths are not allowed"));
  }
  let mut parts = Vec::new();
  for p in name.split('/') {
    match p {
      "" | "." => {}
      ".." => return Err(bad("'..' is not allowed")),
      _ if p.len() >= 2 && p.as_bytes()[1] == b':' => {
        return Err(bad("drive letters are not allowed"));
      }
      _ => parts.push(p),
    }
  }
  if parts.is_empty() {
    return Err(bad("empty name"));
  }
  Ok(parts)
}

/// Join a base folder (`"scene/0_0"`, or `""`) and a name from a `meta.json`, normalised.
pub fn join_name(base: &str, name: &str) -> Result<String, ConversionError> {
  let joined = if base.is_empty() {
    name.to_string()
  } else {
    format!("{base}/{name}")
  };
  Ok(normalize_name(&joined)?.join("/"))
}

/// Files in a folder on disk.
pub struct DirSource {
  root: PathBuf,
}

impl DirSource {
  pub fn new(root: impl Into<PathBuf>) -> Self {
    Self { root: root.into() }
  }
  pub fn root(&self) -> &Path {
    &self.root
  }
  fn path(&self, name: &str) -> Result<PathBuf, ConversionError> {
    let mut p = self.root.clone();
    p.extend(normalize_name(name)?);
    Ok(p)
  }
}

impl FileSource for DirSource {
  fn read(&mut self, name: &str) -> Result<Vec<u8>, ConversionError> {
    use std::io::Read;
    let path = self.path(name)?;
    let file = std::fs::File::open(&path)
      .map_err(|e| fileset_err(format!("cannot open '{}': {e}", path.display())))?;
    let len = file.metadata()?.len();
    if len > MAX_FILE_BYTES {
      return Err(fileset_err(format!(
        "'{name}' is {len} bytes, over the {MAX_FILE_BYTES} byte limit"
      )));
    }
    // `take` guards against the file growing while we read it.
    let mut buf = Vec::with_capacity(len as usize);
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf)?;
    Ok(buf)
  }
  fn exists(&mut self, name: &str) -> bool {
    self.path(name).map(|p| p.is_file()).unwrap_or(false)
  }
}

/// Files written into a folder on disk (created on first use).
pub struct DirSink {
  root: PathBuf,
}

impl DirSink {
  pub fn new(root: impl Into<PathBuf>) -> Self {
    Self { root: root.into() }
  }
  pub fn root(&self) -> &Path {
    &self.root
  }
}

impl FileSink for DirSink {
  fn write(&mut self, name: &str, data: &[u8]) -> Result<(), ConversionError> {
    let mut path = self.root.clone();
    path.extend(normalize_name(name)?);
    if let Some(parent) = path.parent() {
      std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, data)?;
    Ok(())
  }
}

/// In-memory file set, handy for tests and for callers that already hold the files.
#[derive(Default)]
pub struct MemFiles {
  pub files: std::collections::BTreeMap<String, Vec<u8>>,
}

impl FileSource for MemFiles {
  fn read(&mut self, name: &str) -> Result<Vec<u8>, ConversionError> {
    let key = normalize_name(name)?.join("/");
    self
      .files
      .get(&key)
      .cloned()
      .ok_or_else(|| fileset_err(format!("file '{name}' not found")))
  }
  fn exists(&mut self, name: &str) -> bool {
    normalize_name(name)
      .map(|p| self.files.contains_key(&p.join("/")))
      .unwrap_or(false)
  }
}

impl FileSink for MemFiles {
  fn write(&mut self, name: &str, data: &[u8]) -> Result<(), ConversionError> {
    let key = normalize_name(name)?.join("/");
    self.files.insert(key, data.to_vec());
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn names_are_validated() {
    assert_eq!(normalize_name("a/b.webp").unwrap(), ["a", "b.webp"]);
    assert_eq!(normalize_name("./a//b").unwrap(), ["a", "b"]);
    for bad in [
      "../x",
      "a/../b",
      "/etc/passwd",
      "a\\b",
      "C:/x",
      "",
      ".",
      "a/\0",
    ] {
      assert!(normalize_name(bad).is_err(), "{bad:?} should be rejected");
    }
    assert_eq!(join_name("0_0", "meta.json").unwrap(), "0_0/meta.json");
    assert_eq!(join_name("", "meta.json").unwrap(), "meta.json");
    assert!(join_name("0_0", "../1_0/meta.json").is_err());
  }

  #[test]
  fn dir_round_trip_and_escape() {
    let dir = std::env::temp_dir().join(format!("gs-fileset-test-{}", std::process::id()));
    let mut sink = DirSink::new(&dir);
    sink.write("a/b/c.bin", &[1, 2, 3]).unwrap();
    assert!(sink.write("../escape.bin", &[0]).is_err());
    let mut src = DirSource::new(&dir);
    assert_eq!(src.read("a/b/c.bin").unwrap(), [1, 2, 3]);
    assert!(src.exists("a/b/c.bin"));
    assert!(!src.exists("a/b/missing"));
    assert!(src.read("../x").is_err());
    std::fs::remove_dir_all(&dir).unwrap();
  }
}
