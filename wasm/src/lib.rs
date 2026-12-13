use wasm_bindgen::prelude::*;

use converter_core::{
  ConversionError, ExportOptions, Format, export_with, import, scratch::MemScratch,
};

/// Convert `input_data` from `source_format` to `target_format` (names like `ply`, `spz_v3`).
///
/// `spz_level` (1 to 9, default 5) is the gzip effort of SPZ v2 and v3 output. Splats with NaN or
/// infinite values are dropped unless `keep_invalid` is true. Both can be left out.
#[wasm_bindgen]
pub fn convert(
  input_data: &[u8],
  source_format: &str,
  target_format: &str,
  spz_level: Option<u32>,
  keep_invalid: Option<bool>,
) -> Result<Vec<u8>, JsValue> {
  run_conversion(
    input_data,
    source_format,
    target_format,
    spz_level,
    keep_invalid.unwrap_or(false),
  )
  .map_err(|err| JsValue::from_str(&err.to_string()))
}

fn run_conversion(
  input_data: &[u8],
  source_format: &str,
  target_format: &str,
  spz_level: Option<u32>,
  keep_invalid: bool,
) -> Result<Vec<u8>, ConversionError> {
  let source: Format = source_format.parse()?;
  let target: Format = target_format.parse()?;

  // `&[u8]` is a reader and `Vec<u8>` is a writer. Splats are kept in memory (there is no file
  // system in the browser), capped well below the 4 GiB wasm32 limit so a huge or hostile file
  // (e.g. a gzip bomb inside an .spz) fails with an error instead of crashing the tab.
  // Scratch + output together stay under ~3 GiB, leaving room for the input copy.
  const MAX_SCRATCH: u64 = 3 << 29; // 1.5 GiB
  const MAX_OUTPUT: usize = 3 << 29; // 1.5 GiB
  let scratch = Box::new(MemScratch::with_max_size(MAX_SCRATCH));
  let mut scene = import(input_data, source, Some(scratch))?;
  if !keep_invalid {
    scene.remove_invalid()?;
  }

  let mut writer = BoundedVec {
    buf: Vec::new(),
    max: MAX_OUTPUT,
  };
  let mut options = ExportOptions::default();
  if let Some(level) = spz_level {
    options.spz_level = level;
  }
  export_with(&scene, &mut writer, target, &options)?;
  Ok(writer.buf)
}

/// A `Vec<u8>` writer with a size cap whose allocations can fail with an error (a plain `Vec`
/// aborts the module when wasm memory runs out).
struct BoundedVec {
  buf: Vec<u8>,
  max: usize,
}

impl std::io::Write for BoundedVec {
  fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
    let too_big = || {
      std::io::Error::new(
        std::io::ErrorKind::OutOfMemory,
        "the converted file is too large to create in the browser",
      )
    };
    let new_len = self.buf.len().checked_add(data.len()).ok_or_else(too_big)?;
    if new_len > self.max {
      return Err(too_big());
    }
    if new_len > self.buf.capacity() {
      let target = new_len
        .max(self.buf.capacity().saturating_mul(2))
        .min(self.max);
      if self.buf.try_reserve(target - self.buf.len()).is_err() {
        self
          .buf
          .try_reserve_exact(data.len())
          .map_err(|_| too_big())?;
      }
    }
    self.buf.extend_from_slice(data);
    Ok(data.len())
  }
  fn flush(&mut self) -> std::io::Result<()> {
    Ok(())
  }
}
