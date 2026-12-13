//! Where splats are kept while a conversion runs.

use converter_core::ConversionError;
use converter_core::scratch::{FileScratch, MemScratch, ScratchBuffer};

pub struct ScratchOptions {
  /// Keep splats in memory instead of a temporary file.
  pub memory: bool,
  /// Folder for the temporary file (default: the system temp folder).
  pub dir: Option<String>,
  /// Fail when the scratch buffer grows past this many bytes.
  pub max: Option<u64>,
}

pub fn make_scratch(opts: &ScratchOptions) -> Result<Box<dyn ScratchBuffer>, ConversionError> {
  if opts.memory {
    return Ok(Box::new(match opts.max {
      Some(max) => MemScratch::with_max_size(max),
      None => MemScratch::new(),
    }));
  }
  let file = match &opts.dir {
    Some(dir) => FileScratch::temp_in(dir)?,
    None => FileScratch::temp()?,
  };
  Ok(Box::new(match opts.max {
    Some(max) => file.max_size(max),
    None => file,
  }))
}
