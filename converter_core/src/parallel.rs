//! How many worker threads the heavy parts of the converter may use.
//!
//! The limit is process-wide: set it once at start-up. Without a limit the machine's available
//! parallelism is used (at most 16). The browser build is always single-threaded.

use std::sync::atomic::{AtomicUsize, Ordering};

static LIMIT: AtomicUsize = AtomicUsize::new(0);

/// Limit the worker threads to `n` (at least 1), or restore the automatic choice with `None`.
pub fn set_thread_limit(n: Option<usize>) {
  LIMIT.store(n.map_or(0, |n| n.clamp(1, 256)), Ordering::Relaxed);
}

/// The limit set by [`set_thread_limit`], if any.
pub fn thread_limit() -> Option<usize> {
  match LIMIT.load(Ordering::Relaxed) {
    0 => None,
    n => Some(n),
  }
}

/// Worker threads to use right now.
pub fn threads() -> usize {
  #[cfg(target_arch = "wasm32")]
  {
    1
  }
  #[cfg(not(target_arch = "wasm32"))]
  {
    thread_limit().unwrap_or_else(|| {
      std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(16)
    })
  }
}
