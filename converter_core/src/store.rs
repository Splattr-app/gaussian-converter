//! [`SplatStore`]: an append-only, random-access sequence of splats of one SH degree
//! living in a [`ScratchBuffer`]. Replaces the old in-memory `Scene`.

use crate::ConversionError;
use crate::record::{SplatBlock, splat_floats, splat_size};
use crate::scratch::ScratchBuffer;
use std::io;

/// Splats buffered in RAM before being flushed to the scratch buffer.
const WRITE_BATCH: usize = 4096;

fn map_err(e: io::Error) -> ConversionError {
  if e.kind() == io::ErrorKind::StorageFull {
    ConversionError::ScratchFull(e.to_string())
  } else {
    ConversionError::Io(e)
  }
}

fn out_of_range() -> ConversionError {
  ConversionError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "splat index out of range"))
}

pub struct SplatStore<S: ScratchBuffer> {
  scratch: S,
  sh_degree: u32,
  /// Serialised bytes per splat.
  stride: usize,
  /// Splats already written to the scratch buffer.
  flushed: u64,
  /// Serialised splats not yet flushed.
  pending: Vec<u8>,
}

impl<S: ScratchBuffer> SplatStore<S> {
  /// The store takes over `scratch`, which must be empty. `sh_degree` (any degree) fixes
  /// the splat size; importers know it from the file header before reading splats.
  pub fn new(scratch: S, sh_degree: u32) -> Self {
    debug_assert!(scratch.is_empty());
    let stride = splat_size(sh_degree);
    Self { scratch, sh_degree, stride, flushed: 0, pending: Vec::with_capacity(WRITE_BATCH * stride) }
  }

  pub fn len(&self) -> u64 {
    self.flushed + (self.pending.len() / self.stride) as u64
  }
  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }
  /// SH degree splats are stored with.
  pub fn sh_degree(&self) -> u32 {
    self.sh_degree
  }

  /// Append one splat given as `splat_floats(sh_degree)` floats (see [`crate::record`]).
  pub fn append(&mut self, splat: &[f32]) -> Result<(), ConversionError> {
    assert_eq!(splat.len(), splat_floats(self.sh_degree), "splat has the wrong size for SH degree");
    self.pending.reserve(self.stride);
    for v in splat {
      self.pending.extend_from_slice(&v.to_le_bytes());
    }
    if self.pending.len() >= WRITE_BATCH * self.stride {
      self.flush()?;
    }
    Ok(())
  }

  /// Append every splat of `block` (must have the store's SH degree).
  pub fn append_block(&mut self, block: &SplatBlock) -> Result<(), ConversionError> {
    assert_eq!(block.sh_degree(), self.sh_degree, "block SH degree differs from store");
    block.iter().try_for_each(|s| self.append(s.0))
  }

  /// Write buffered splats to the scratch buffer.
  pub fn flush(&mut self) -> Result<(), ConversionError> {
    if self.pending.is_empty() {
      return Ok(());
    }
    let off = self.flushed * self.stride as u64;
    self.scratch.set_len(off + self.pending.len() as u64).map_err(map_err)?;
    self.scratch.write_at(off, &self.pending).map_err(map_err)?;
    self.flushed += (self.pending.len() / self.stride) as u64;
    self.pending.clear();
    Ok(())
  }

  /// Read `count` splats starting at `start` into `out` (replacing its contents).
  pub fn read_range(&self, start: u64, count: usize, out: &mut SplatBlock) -> Result<(), ConversionError> {
    assert_eq!(out.sh_degree(), self.sh_degree, "block SH degree differs from store");
    let end = start.checked_add(count as u64).ok_or_else(out_of_range)?;
    if end > self.len() {
      return Err(out_of_range());
    }
    let mut bytes = vec![0u8; count * self.stride];
    let mut done = 0usize; // splats served from the scratch buffer
    if start < self.flushed {
      done = (self.flushed.min(end) - start) as usize;
      self.scratch.read_at(start * self.stride as u64, &mut bytes[..done * self.stride]).map_err(map_err)?;
    }
    if done < count {
      // Tail still in the write buffer.
      let from = ((start + done as u64 - self.flushed) as usize) * self.stride;
      bytes[done * self.stride..].copy_from_slice(&self.pending[from..from + (count - done) * self.stride]);
    }
    out.read_le(&bytes);
    Ok(())
  }

  /// Overwrite `block.len()` existing splats starting at `start` (used by importers whose
  /// source stores fields in separate sections).
  pub fn write_range(&mut self, start: u64, block: &SplatBlock) -> Result<(), ConversionError> {
    assert_eq!(block.sh_degree(), self.sh_degree, "block SH degree differs from store");
    let count = block.len();
    let end = start.checked_add(count as u64).ok_or_else(out_of_range)?;
    if end > self.len() {
      return Err(out_of_range());
    }
    let mut bytes = Vec::with_capacity(count * self.stride);
    block.write_le(&mut bytes);
    let mut done = 0usize;
    if start < self.flushed {
      done = (self.flushed.min(end) - start) as usize;
      self.scratch.write_at(start * self.stride as u64, &bytes[..done * self.stride]).map_err(map_err)?;
    }
    if done < count {
      let from = ((start + done as u64 - self.flushed) as usize) * self.stride;
      let rest = &bytes[done * self.stride..];
      self.pending[from..from + rest.len()].copy_from_slice(rest);
    }
    Ok(())
  }

  /// Read a single splat into `out` (replacing its contents).
  pub fn get(&self, index: u64, out: &mut SplatBlock) -> Result<(), ConversionError> {
    self.read_range(index, 1, out)
  }

  /// Visit all splats in order, `chunk` at a time, without loading everything.
  pub fn for_each_chunk(
    &self,
    chunk: usize,
    mut f: impl FnMut(&SplatBlock) -> Result<(), ConversionError>,
  ) -> Result<(), ConversionError> {
    let chunk = chunk.max(1);
    let mut block = SplatBlock::new(self.sh_degree);
    let mut pos = 0u64;
    while pos < self.len() {
      let n = ((self.len() - pos) as usize).min(chunk);
      self.read_range(pos, n, &mut block)?;
      f(&block)?;
      pos += n as u64;
    }
    Ok(())
  }

  /// Flush and give back the scratch buffer.
  pub fn into_scratch(mut self) -> Result<S, ConversionError> {
    self.flush()?;
    Ok(self.scratch)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::scratch::{FileScratch, MemScratch};

  /// Distinct values for every float so any misplacement is caught.
  fn splat(i: usize, degree: u32) -> Vec<f32> {
    (0..splat_floats(degree)).map(|k| (i * 1000 + k) as f32).collect()
  }

  fn exercise<S: ScratchBuffer>(s: S, degree: u32) {
    let mut store = SplatStore::new(s, degree);
    let n = WRITE_BATCH * 2 + 17; // crosses flush boundaries, leaves a pending tail
    for i in 0..n {
      store.append(&splat(i, degree)).unwrap();
    }
    assert_eq!(store.len(), n as u64);
    let mut b = SplatBlock::new(degree);
    store.get(0, &mut b).unwrap();
    assert_eq!(b.get(0).0, &splat(0, degree)[..]);
    store.get(n as u64 - 1, &mut b).unwrap(); // from pending
    assert_eq!(b.get(0).0, &splat(n - 1, degree)[..]);
    store.read_range(WRITE_BATCH as u64 * 2 - 50, 60, &mut b).unwrap(); // spans scratch + pending
    assert_eq!(b.len(), 60);
    for k in 0..60 {
      assert_eq!(b.get(k).0, &splat(WRITE_BATCH * 2 - 50 + k, degree)[..]);
    }
    let mut seen = 0usize;
    store
      .for_each_chunk(1000, |c| {
        c.iter().for_each(|s| {
          assert_eq!(s.0, &splat(seen, degree)[..]);
          seen += 1;
        });
        Ok(())
      })
      .unwrap();
    assert_eq!(seen, n);
    assert!(store.get(n as u64, &mut b).is_err());
  }

  #[test]
  fn mem_backend_all_degrees() {
    for d in (0..=5).chain([9]) {
      exercise(MemScratch::new(), d);
    }
  }

  #[test]
  fn file_backend_and_cleanup() {
    for d in [0, 3, 5] {
      exercise(FileScratch::temp().unwrap(), d);
    }
  }

  #[test]
  fn write_range_overwrites_flushed_and_pending() {
    let degree = 2;
    let n = WRITE_BATCH + 50; // 4096 flushed, 50 pending
    let mut store = SplatStore::new(MemScratch::new(), degree);
    for i in 0..n {
      store.append(&splat(i, degree)).unwrap();
    }
    let mut b = SplatBlock::new(degree);
    store.read_range(WRITE_BATCH as u64 - 10, 20, &mut b).unwrap(); // spans the boundary
    for k in 0..b.len() {
      b.get_mut(k).set_opacity(-1.0 * k as f32);
    }
    store.write_range(WRITE_BATCH as u64 - 10, &b).unwrap();
    let mut c = SplatBlock::new(degree);
    store.read_range(WRITE_BATCH as u64 - 10, 20, &mut c).unwrap();
    assert_eq!(c.as_floats(), b.as_floats());
    store.get(0, &mut c).unwrap(); // neighbours untouched
    assert_eq!(c.get(0).0, &splat(0, degree)[..]);
    assert!(store.write_range(n as u64 - 5, &b).is_err());
  }

  #[test]
  fn lower_degree_uses_less_scratch() {
    let fill = |d| {
      let mut st = SplatStore::new(MemScratch::new(), d);
      (0..100).for_each(|i| st.append(&splat(i, d)).unwrap());
      st.into_scratch().unwrap().len()
    };
    assert_eq!(fill(0), 100 * 56);
    assert_eq!(fill(3), 100 * 236);
    assert_eq!(fill(5), 100 * 476);
  }

  #[test]
  fn max_size_is_enforced() {
    let mut store = SplatStore::new(MemScratch::with_max_size(100), 3);
    let mut err = None;
    for i in 0..WRITE_BATCH + 1 {
      if let Err(e) = store.append(&splat(i, 3)) {
        err = Some(e);
        break;
      }
    }
    assert!(matches!(err, Some(ConversionError::ScratchFull(_))));
  }

  #[test]
  fn temp_file_removed_on_drop() {
    let dir = std::env::temp_dir().join(format!("gs-scratch-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    {
      let _s = FileScratch::temp_in(&dir).unwrap();
      assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    std::fs::remove_dir_all(&dir).unwrap();
  }
}
