//! Scratch buffers: user-chosen byte storage that holds splat data during a conversion.
//!
//! Implement [`ScratchBuffer`] to back conversions with anything seekable:
//! memory, a file, an mmap, remote storage, ...

use std::io;
use std::path::{Path, PathBuf};

/// Random-access byte storage. Offsets are absolute; the buffer grows via `set_len`.
pub trait ScratchBuffer {
  /// Bytes currently stored.
  fn len(&self) -> u64;
  fn is_empty(&self) -> bool {
    self.len() == 0
  }
  /// Fill `buf` from `off`. Reading past `len()` is an error.
  fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()>;
  /// Write `buf` at `off`. The range must lie within `len()`.
  fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<()>;
  /// Grow or truncate. Implementations with a size limit must fail with
  /// [`io::ErrorKind::StorageFull`] when it would be exceeded.
  fn set_len(&mut self, len: u64) -> io::Result<()>;
}

impl<T: ScratchBuffer + ?Sized> ScratchBuffer for Box<T> {
  fn len(&self) -> u64 {
    (**self).len()
  }
  fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
    (**self).read_at(off, buf)
  }
  fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<()> {
    (**self).write_at(off, buf)
  }
  fn set_len(&mut self, len: u64) -> io::Result<()> {
    (**self).set_len(len)
  }
}

fn full(max: u64) -> io::Error {
  io::Error::new(
    io::ErrorKind::StorageFull,
    format!("scratch buffer limit of {max} bytes exceeded"),
  )
}

fn out_of_range() -> io::Error {
  io::Error::new(io::ErrorKind::UnexpectedEof, "scratch access out of range")
}

//* --- In-memory scratch buffer ---

/// In-memory scratch buffer.
#[derive(Debug, Default)]
pub struct MemScratch {
  data: Vec<u8>,
  max: Option<u64>,
}

impl MemScratch {
  pub fn new() -> Self {
    Self::default()
  }
  pub fn with_max_size(max: u64) -> Self {
    Self {
      data: Vec::new(),
      max: Some(max),
    }
  }
  pub fn into_inner(self) -> Vec<u8> {
    self.data
  }
}

impl ScratchBuffer for MemScratch {
  fn len(&self) -> u64 {
    self.data.len() as u64
  }
  fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
    let end = off.checked_add(buf.len() as u64).ok_or_else(out_of_range)?;
    if end > self.len() {
      return Err(out_of_range());
    }
    buf.copy_from_slice(&self.data[off as usize..end as usize]);
    Ok(())
  }
  fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<()> {
    let end = off.checked_add(buf.len() as u64).ok_or_else(out_of_range)?;
    if end > self.len() {
      return Err(out_of_range());
    }
    self.data[off as usize..end as usize].copy_from_slice(buf);
    Ok(())
  }
  fn set_len(&mut self, len: u64) -> io::Result<()> {
    if let Some(max) = self.max {
      if len > max {
        return Err(full(max));
      }
    }
    let oom = || {
      io::Error::new(
        io::ErrorKind::OutOfMemory,
        format!("not enough memory for a {len} byte scratch buffer"),
      )
    };
    // Sizes past the address space (e.g. > 4 GiB on wasm32) are an error, not a wrap-around.
    let len = usize::try_from(len).map_err(|_| oom())?;
    if len > self.data.capacity() {
      // Grow geometrically; fall back to the exact size, and report failure instead of aborting.
      let mut target = len.max(self.data.capacity().saturating_mul(2));
      if let Some(max) = self.max {
        // never reserve beyond the limit (max <= usize::MAX here because len <= max)
        target = target.min(max as usize);
      }
      let want = target - self.data.len();
      if self.data.try_reserve(want).is_err() {
        self
          .data
          .try_reserve(len - self.data.len())
          .map_err(|_| oom())?;
      }
    }
    self.data.resize(len, 0);
    Ok(())
  }
}

#[cfg(unix)]
fn read_exact_at(f: &std::fs::File, buf: &mut [u8], off: u64) -> io::Result<()> {
  std::os::unix::fs::FileExt::read_exact_at(f, buf, off)
}
#[cfg(unix)]
fn write_all_at(f: &std::fs::File, buf: &[u8], off: u64) -> io::Result<()> {
  std::os::unix::fs::FileExt::write_all_at(f, buf, off)
}
#[cfg(windows)]
fn read_exact_at(f: &std::fs::File, mut buf: &mut [u8], mut off: u64) -> io::Result<()> {
  use std::os::windows::fs::FileExt;
  while !buf.is_empty() {
    match f.seek_read(buf, off) {
      Ok(0) => return Err(out_of_range()),
      Ok(n) => {
        buf = &mut buf[n..];
        off += n as u64;
      }
      Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
      Err(e) => return Err(e),
    }
  }
  Ok(())
}
#[cfg(windows)]
fn write_all_at(f: &std::fs::File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
  use std::os::windows::fs::FileExt;
  while !buf.is_empty() {
    match f.seek_write(buf, off) {
      Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write")),
      Ok(n) => {
        buf = &buf[n..];
        off += n as u64;
      }
      Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
      Err(e) => return Err(e),
    }
  }
  Ok(())
}

//* --- File-backed scratch buffer ---

#[cfg(not(any(unix, windows)))]
fn unsupported() -> io::Error {
  io::Error::new(
    io::ErrorKind::Unsupported,
    "file scratch buffers are not supported on this platform",
  )
}
#[cfg(not(any(unix, windows)))]
fn read_exact_at(_: &std::fs::File, _: &mut [u8], _: u64) -> io::Result<()> {
  Err(unsupported())
}
#[cfg(not(any(unix, windows)))]
fn write_all_at(_: &std::fs::File, _: &[u8], _: u64) -> io::Result<()> {
  Err(unsupported())
}

/// File-backed scratch buffer. A temporary one never outlives the process: on Unix the file is
/// unlinked as soon as it is opened (so even a crash or Ctrl-C leaves nothing behind); elsewhere
/// it is deleted on drop.
#[derive(Debug)]
pub struct FileScratch {
  file: std::fs::File,
  len: u64,
  max: Option<u64>,
  delete_on_drop: Option<PathBuf>,
}

impl FileScratch {
  /// Create (truncating) a scratch file at `path`; it is kept after drop.
  pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
    let file = std::fs::OpenOptions::new()
      .read(true)
      .write(true)
      .create(true)
      .truncate(true)
      .open(path)?;
    Ok(Self {
      file,
      len: 0,
      max: None,
      delete_on_drop: None,
    })
  }

  /// Create a uniquely named scratch file inside `dir`. It is removed automatically (see the type docs).
  pub fn temp_in(dir: impl AsRef<Path>) -> io::Result<Self> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map(|d| d.as_nanos())
      .unwrap_or(0);
    let name = format!(
      "gs-scratch-{}-{}-{}.tmp",
      std::process::id(),
      nanos,
      COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let path = dir.as_ref().join(name);
    let file = std::fs::OpenOptions::new()
      .read(true)
      .write(true)
      .create_new(true)
      .open(&path)?;
    // The open handle keeps working after unlinking; the OS frees the space when it closes.
    #[cfg(unix)]
    let delete_on_drop = std::fs::remove_file(&path).is_err().then_some(path);
    #[cfg(not(unix))]
    let delete_on_drop = Some(path);
    Ok(Self {
      file,
      len: 0,
      max: None,
      delete_on_drop,
    })
  }

  /// Temporary scratch file in the system temp directory.
  pub fn temp() -> io::Result<Self> {
    Self::temp_in(std::env::temp_dir())
  }

  pub fn max_size(mut self, max: u64) -> Self {
    self.max = Some(max);
    self
  }
}

impl Drop for FileScratch {
  fn drop(&mut self) {
    if let Some(p) = self.delete_on_drop.take() {
      let _ = std::fs::remove_file(p);
    }
  }
}

impl ScratchBuffer for FileScratch {
  fn len(&self) -> u64 {
    self.len
  }
  fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
    let end = off.checked_add(buf.len() as u64).ok_or_else(out_of_range)?;
    if end > self.len {
      return Err(out_of_range());
    }
    read_exact_at(&self.file, buf, off)
  }
  fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<()> {
    let end = off.checked_add(buf.len() as u64).ok_or_else(out_of_range)?;
    if end > self.len {
      return Err(out_of_range());
    }
    write_all_at(&self.file, buf, off)
  }
  fn set_len(&mut self, len: u64) -> io::Result<()> {
    if let Some(max) = self.max {
      if len > max {
        return Err(full(max));
      }
    }
    self.file.set_len(len)?;
    self.len = len;
    Ok(())
  }
}
