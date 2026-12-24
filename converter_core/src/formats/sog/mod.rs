//! SOG (PlayCanvas) and streamed SOG.

pub mod codec;
pub mod export;
pub mod import;
pub mod kmeans;
pub mod meta;
pub mod quat;
pub mod streamed;

/// Reports how far an export has got: a fraction from 0 to 1 and a short description of the
/// current step. It may be called from any thread.
#[derive(Clone)]
pub struct Progress(std::sync::Arc<dyn Fn(f32, &str) + Send + Sync>);

impl Progress {
  pub fn new(f: impl Fn(f32, &str) + Send + Sync + 'static) -> Self {
    Self(std::sync::Arc::new(f))
  }
  pub fn report(&self, fraction: f32, stage: &str) {
    (self.0)(fraction.clamp(0.0, 1.0), stage)
  }
  /// A reporter that maps 0..1 into `start..start + span` of this one.
  pub(crate) fn sub(&self, start: f32, span: f32) -> Progress {
    let p = self.clone();
    Progress::new(move |f, s| p.report(start + f * span, s))
  }
}

impl std::fmt::Debug for Progress {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str("Progress")
  }
}

/// How much work the SOG writer spends fitting the spherical-harmonics palette, which is the
/// slowest part of an export. The palette only matters for scenes with more splats than
/// palette entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Effort {
  /// Small training sample and few iterations: quickest, coarsest palette.
  Fast,
  #[default]
  Balanced,
  /// Large sample and many iterations: slowest, best palette.
  Quality,
}

/// Accumulated time per export stage, for finding where a conversion spends its time. Stage times
/// are summed over all worker threads (CPU time), except where a stage name says "wall".
pub mod timing {
  use std::sync::Mutex;
  use std::time::Duration;

  static STAGES: Mutex<Vec<(&'static str, Duration)>> = Mutex::new(Vec::new());

  pub fn add(stage: &'static str, d: Duration) {
    let mut v = STAGES.lock().unwrap_or_else(|e| e.into_inner());
    match v.iter_mut().find(|(n, _)| *n == stage) {
      Some((_, t)) => *t += d,
      None => v.push((stage, d)),
    }
  }

  /// Run `f` and add its duration to `stage`. The browser build has no clock (`Instant::now`
  /// panics there), so it only runs `f`.
  pub fn time<T>(stage: &'static str, f: impl FnOnce() -> T) -> T {
    #[cfg(target_arch = "wasm32")]
    {
      let _ = stage;
      f()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
      let t = std::time::Instant::now();
      let r = f();
      add(stage, t.elapsed());
      r
    }
  }

  /// All stages so far, in first-use order; clears them.
  pub fn take() -> Vec<(&'static str, Duration)> {
    std::mem::take(&mut *STAGES.lock().unwrap_or_else(|e| e.into_inner()))
  }
}

impl Effort {
  /// Palette entries for a set of `n` splats: one per `ratio` splats, or by default one per 16, 8
  /// or 4 depending on the effort; at most `max` (65,536 for SOG v2, 262,144 for v3). A palette
  /// as big as the scene would cost far more to fit than it saves in quality.
  pub(crate) fn palette_size(self, n: usize, ratio: Option<usize>, max: usize) -> usize {
    let per = ratio.filter(|r| *r > 0).unwrap_or(match self {
      Effort::Fast => 16,
      Effort::Balanced => 8,
      Effort::Quality => 4,
    });
    (n / per).clamp(1, max)
  }

  /// (training sample size, coarse iterations, fine iterations)
  pub(crate) fn palette_params(self) -> (usize, usize, usize) {
    match self {
      Effort::Fast => (50_000, 4, 3),
      Effort::Balanced => (200_000, 8, 6),
      Effort::Quality => (500_000, 12, 10),
    }
  }
}

use crate::fileset::{FileSink, ZipSink, ZipSource};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter, StreamImporter};

/// Reads a `.sog` bundle (a ZIP of the dataset). The bundle is read into memory first.
pub struct SogImporter;

impl StreamImporter for SogImporter {
  fn import_splats<R: std::io::Read, S: ScratchBuffer>(
    mut reader: R,
    scratch: S,
  ) -> Result<SplatStore<S>, ConversionError> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    let mut zip = ZipSource::new(bytes)?;
    import::import_sog(&mut zip, "", scratch)
  }
}

/// Writes a `.sog` bundle of version `VERSION` (2 or 3) with the default palette effort.
pub struct SogExporter<const VERSION: u32>;
pub type SogV2Exporter = SogExporter<2>;
pub type SogV3Exporter = SogExporter<3>;

impl<const VERSION: u32> StreamExporter for SogExporter<VERSION> {
  fn export_splats<S: ScratchBuffer, W: std::io::Write>(
    store: &SplatStore<S>,
    writer: W,
  ) -> Result<(), ConversionError> {
    let mut zip = ZipSink::new(writer);
    export::export_sog(
      store,
      &mut zip as &mut dyn FileSink,
      "",
      &export::SogOptions {
        version: VERSION,
        effort: Effort::default(),
        palette_ratio: None,
        sort: true,
        progress: None,
      },
    )?;
    zip.finish()?;
    Ok(())
  }
}
