//! Writing SOG v2 and v3 datasets to any [`FileSink`].
//!
//! Splats are put in Morton order and every property becomes one lossless WebP image. Images are
//! built, encoded and written one at a time, so memory is the store plus the 16 bytes per splat
//! of the sort order and one image (4 bytes per pixel); the SH palette adds its training sample.

use super::kmeans::{Histogram, Palette, nearest};
use super::{Effort, Progress, codec, quat};
use crate::ConversionError;
use crate::fileset::{FileSink, join_name};
use crate::morton::morton;
use crate::record::{SplatBlock, batch_len, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use serde_json::json;

fn werr(message: impl Into<String>) -> ConversionError {
  ConversionError::WriteError {
    format: "SOG".to_string(),
    message: message.into(),
  }
}

#[derive(Clone, Debug)]
pub struct SogOptions {
  /// 2 or 3.
  pub version: u32,
  /// Effort spent fitting the SH palette.
  pub effort: Effort,
  /// One SH palette entry per this many splats (replaces the effort's default of 16, 8 or 4).
  pub palette_ratio: Option<usize>,
  /// Reorder the splats along a Morton curve (the normal case). Streamed SOG turns this off
  /// because it has already ordered each run of splats itself.
  pub sort: bool,
  /// Called as the export advances.
  pub progress: Option<Progress>,
}

impl Default for SogOptions {
  fn default() -> Self {
    Self {
      version: 3,
      effort: Effort::Balanced,
      palette_ratio: None,
      sort: true,
      progress: None,
    }
  }
}

fn fin(v: f32, lo: f32, hi: f32) -> f32 {
  if v.is_finite() { v.clamp(lo, hi) } else { 0.0 }
}

/// Position as stored: sign(x) * ln(1 + |x|).
fn pos_log(x: f32) -> f64 {
  let x = fin(x, -1e30, 1e30) as f64;
  x.signum() * x.abs().ln_1p()
}

fn sigmoid(l: f32) -> f32 {
  1.0 / (1.0 + (-fin(l, -30.0, 30.0)).exp())
}

/// Image size for `n` splats: close to square, sides rounded up to multiples of 4.
fn image_size(n: u64) -> (u32, u32) {
  let w = ((n as f64).sqrt().ceil() as u64).max(1).div_ceil(4) * 4;
  let h = n.div_ceil(w).max(1).div_ceil(4) * 4;
  (w as u32, h as u32)
}

/// Visit splats in `order`, reading them from the store.
fn in_order<S: ScratchBuffer>(
  store: &SplatStore<S>,
  order: &[(u64, u32)],
  mut f: impl FnMut(usize, &[f32]) -> Result<(), ConversionError>,
) -> Result<(), ConversionError> {
  let mut one = SplatBlock::new(store.sh_degree());
  for (p, &(_, idx)) in order.iter().enumerate() {
    store.get(idx as u64, &mut one)?;
    f(p, one.get(0).0)?;
  }
  Ok(())
}

fn put_px(img: &mut [u8], p: usize, px: [u8; 4]) {
  img[p * 4..p * 4 + 4].copy_from_slice(&px);
}

pub fn export_sog<S: ScratchBuffer>(
  store: &SplatStore<S>,
  sink: &mut dyn FileSink,
  base: &str,
  opts: &SogOptions,
) -> Result<(), ConversionError> {
  if opts.version != 2 && opts.version != 3 {
    return Err(werr(format!("cannot write SOG version {}", opts.version)));
  }
  let v3 = opts.version == 3;
  let n = store.len();
  if n == 0 {
    return Err(werr("SOG cannot store an empty scene"));
  }
  if n > super::meta::MAX_SPLATS {
    return Err(werr(format!("too many splats for SOG ({n})")));
  }
  let degree_in = store.sh_degree();
  let bands = degree_in.min(if v3 { 4 } else { 3 });
  let coeffs = ((bands + 1) * (bands + 1) - 1) as usize;
  let d = coeffs * 3;
  debug_assert_eq!(d, sh_rest_len(bands));
  let batch = batch_len(degree_in);

  let report = |f: f32, what: &str| {
    if let Some(p) = &opts.progress {
      p.report(f, what);
    }
  };
  report(0.0, "Analysing splats");
  // Pass 1: ranges.
  let (mut pmin, mut pmax) = ([f64::MAX; 3], [f64::MIN; 3]);
  let (mut rmin, mut rmax) = ([f32::MAX; 3], [f32::MIN; 3]);
  let (mut smin, mut smax) = (f32::MAX, f32::MIN);
  let (mut cmin, mut cmax) = (f32::MAX, f32::MIN);
  let mut has_sh = false;
  store.for_each_chunk(batch, |b| {
    for s in b.iter() {
      let p = s.position();
      for i in 0..3 {
        let t = pos_log(p[i]);
        pmin[i] = pmin[i].min(t);
        pmax[i] = pmax[i].max(t);
        let r = fin(p[i], -1e30, 1e30);
        rmin[i] = rmin[i].min(r);
        rmax[i] = rmax[i].max(r);
        let sc = fin(s.scale()[i], -30.0, 30.0);
        smin = smin.min(sc);
        smax = smax.max(sc);
        let c = fin(s.sh_dc()[i], -1e4, 1e4);
        cmin = cmin.min(c);
        cmax = cmax.max(c);
      }
      if !has_sh && d > 0 && s.sh_rest()[..d].iter().any(|v| v.abs() > 1e-6) {
        has_sh = true;
      }
    }
    Ok(())
  })?;
  let has_sh = has_sh && d > 0;

  // Pass 2: histograms, Morton codes and the SH training sample.
  let mut hist_s = Histogram::new(smin, smax);
  let mut hist_c = Histogram::new(cmin, cmax);
  let mut order: Vec<(u64, u32)> = Vec::with_capacity(n as usize);
  let (sample_cap, _, _) = opts.effort.palette_params();
  let stride = (n as usize / sample_cap).max(1);
  let mut sample: Vec<f32> = Vec::new();
  // per sampled splat: opacity and the log area of its two largest axes
  let mut sample_alpha: Vec<f32> = Vec::new();
  let mut sample_area: Vec<f32> = Vec::new();
  store.for_each_chunk(batch, |b| {
    for s in b.iter() {
      let i = order.len();
      order.push((morton(s.position(), &rmin, &rmax), i as u32));
      let (sc, dc) = (s.scale(), s.sh_dc());
      for k in 0..3 {
        hist_s.add(fin(sc[k], -30.0, 30.0));
        hist_c.add(fin(dc[k], -1e4, 1e4));
      }
      if has_sh && i.is_multiple_of(stride) {
        sample.extend(s.sh_rest()[..d].iter().map(|v| fin(*v, -1e4, 1e4)));
        let sc = s.scale().map(|v| fin(v, -30.0, 30.0));
        let mut sorted = sc;
        sorted.sort_by(|a, b| b.total_cmp(a));
        sample_alpha.push(sigmoid(s.opacity()));
        sample_area.push(sorted[0] + sorted[1]);
      }
    }
    Ok(())
  })?;
  if opts.sort {
    order.sort_unstable();
  } else {
    order.iter_mut().for_each(|o| o.0 = 0);
  }
  let scales_cb = hist_s.codebook(256);
  let dc_cb = hist_c.codebook(256);

  report(0.08, "Writing positions");
  // Images are encoded on worker threads while the next one is being built.
  std::thread::scope(|sc| -> Result<(), ConversionError> {
    let (w, h) = image_size(n);
    let px_count = w as usize * h as usize;
    let name = |f: &str| join_name(base, f);
    let mut img = vec![0u8; px_count * 4];
    let mut pipe = Pipe::new(sc, w, h);

    // means
    let span = |i: usize| pmax[i] - pmin[i];
    let mut img_u = vec![0u8; px_count * 4];
    img.fill(0);
    for p in 0..px_count {
      img[p * 4 + 3] = 255;
      img_u[p * 4 + 3] = 255;
    }
    in_order(store, &order, |p, s| {
      for k in 0..3 {
        let t = pos_log(s[k]);
        let q = if span(k) > 0.0 {
          (((t - pmin[k]) / span(k)) * 65535.0)
            .round()
            .clamp(0.0, 65535.0) as u32
        } else {
          0
        };
        img[p * 4 + k] = (q & 255) as u8;
        img_u[p * 4 + k] = (q >> 8) as u8;
      }
      Ok(())
    })?;
    pipe.submit(
      sink,
      &name("means_l.webp")?,
      std::mem::replace(&mut img, vec![0u8; px_count * 4]),
    )?;
    pipe.submit(
      sink,
      &name("means_u.webp")?,
      std::mem::replace(&mut img_u, Vec::new()),
    )?;
    drop(img_u);

    report(0.18, "Writing rotations");
    // quats
    img.fill(255);
    in_order(store, &order, |p, s| {
      let q = [s[6], s[7], s[8], s[9]];
      put_px(
        &mut img,
        p,
        if v3 {
          quat::encode_v3(q)
        } else {
          quat::encode_v2(q)
        },
      );
      Ok(())
    })?;
    pipe.submit(
      sink,
      &name("quats.webp")?,
      std::mem::replace(&mut img, vec![0u8; px_count * 4]),
    )?;

    report(0.26, "Writing scales");
    // scales
    img.fill(255);
    in_order(store, &order, |p, s| {
      let px = [0, 1, 2].map(|k| nearest(&scales_cb, fin(s[3 + k], -30.0, 30.0)));
      put_px(&mut img, p, [px[0], px[1], px[2], 255]);
      Ok(())
    })?;
    pipe.submit(
      sink,
      &name("scales.webp")?,
      std::mem::replace(&mut img, vec![0u8; px_count * 4]),
    )?;

    report(0.34, "Writing colours");
    // sh0 + opacity
    img.fill(255);
    in_order(store, &order, |p, s| {
      let a = sigmoid(s[10]);
      let a = if v3 {
        (a.sqrt() * 204.0).round()
      } else {
        (a * 255.0).round()
      }
      .clamp(0.0, 255.0) as u8;
      let px = [0, 1, 2].map(|k| nearest(&dc_cb, fin(s[11 + k], -1e4, 1e4)));
      put_px(&mut img, p, [px[0], px[1], px[2], a]);
      Ok(())
    })?;
    pipe.submit(
      sink,
      &name("sh0.webp")?,
      std::mem::replace(&mut img, vec![0u8; px_count * 4]),
    )?;

    // shN
    let mut shn_json = serde_json::Value::Null;
    if has_sh {
      report(0.42, "Fitting the SH palette");
      // the label image holds 16 bits (v2) or 24 bits (v3) per splat
      let max_palette = if v3 { 262_144 } else { 65_536 };
      // How much each sampled splat's colour shows on screen: opacity times the 4th root of the
      // area of its two largest axes (relative to the median). The palette is trained on these
      // weights, so the visible splats get the most accurate entries.
      let sample_w: Vec<f32> = {
        let mut sorted = sample_area.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
        let w: Vec<f32> = sample_alpha
          .iter()
          .zip(&sample_area)
          .map(|(a, area)| {
            let v = a.clamp(0.0, 1.0) * (0.25 * (area - median)).exp();
            if v.is_finite() { v } else { 0.0 }
          })
          .collect();
        if w.iter().any(|v| *v > 0.0) {
          w
        } else {
          Vec::new()
        }
      };
      let max_entries = opts
        .effort
        .palette_size(n as usize, opts.palette_ratio, max_palette);
      let palette = super::timing::time("sh palette fit", || {
        Palette::fit(&sample, &sample_w, d, max_entries, opts.effort)
      });
      drop(sample);
      let entries = palette.entries();
      let m = palette.len();
      let mut hist = Histogram::new(
        entries.iter().copied().fold(f32::MAX, f32::min),
        entries.iter().copied().fold(f32::MIN, f32::max),
      );
      entries.iter().for_each(|v| hist.add(*v));
      let cb = hist.codebook(256);

      report(0.8, "Writing the palette");
      // centroid image
      let (cw, ch) = (64 * coeffs, m.div_ceil(64).max(1));
      let mut cimg = vec![255u8; cw * ch * 4];
      for e in 0..m {
        for c in 0..coeffs {
          let p = (e / 64) * cw + (e % 64) * coeffs + c;
          for k in 0..3 {
            cimg[p * 4 + k] = nearest(&cb, entries[e * d + c * 3 + k]);
          }
        }
      }
      let bytes =
        super::timing::time("webp encode", || codec::encode(cw as u32, ch as u32, &cimg))?;
      sink.write(&name("shN_centroids.webp")?, &bytes)?;
      drop(cimg);

      report(0.84, "Labelling splats");
      // labels
      img.fill(255);
      let mut rows: Vec<f32> = Vec::new();
      let mut at: Vec<usize> = Vec::new();
      let mut labels: Vec<u32> = Vec::new();
      let mut flush = |rows: &mut Vec<f32>, at: &mut Vec<usize>, img: &mut [u8]| {
        labels.resize(at.len(), 0);
        super::timing::time("sh labelling", || palette.label(rows, &mut labels));
        for (p, l) in at.iter().zip(&labels) {
          put_px(
            img,
            *p,
            [
              (*l & 255) as u8,
              (*l >> 8 & 255) as u8,
              if v3 { (*l >> 16) as u8 } else { 0 },
              255,
            ],
          );
        }
        rows.clear();
        at.clear();
      };
      in_order(store, &order, |p, s| {
        rows.extend(s[14..14 + d].iter().map(|v| fin(*v, -1e4, 1e4)));
        at.push(p);
        if at.len() >= 4096 {
          flush(&mut rows, &mut at, &mut img);
        }
        Ok(())
      })?;
      flush(&mut rows, &mut at, &mut img);
      pipe.submit(
        sink,
        &name("shN_labels.webp")?,
        std::mem::replace(&mut img, vec![0u8; px_count * 4]),
      )?;
      shn_json = json!({
        "count": m, "bands": bands, "codebook": cb,
        "files": ["shN_centroids.webp", "shN_labels.webp"],
      });
    }

    pipe.drain(sink)?;
    report(1.0, "Done");
    let mut meta = json!({
      "version": opts.version,
      "asset": {"generator": "gs-flux"},
      "count": n,
      "means": {"mins": pmin, "maxs": pmax, "files": ["means_l.webp", "means_u.webp"]},
      "scales": {"codebook": scales_cb, "files": ["scales.webp"]},
      "quats": {"files": ["quats.webp"]},
      "sh0": {"codebook": dc_cb, "files": ["sh0.webp"]},
    });
    if has_sh {
      meta["shN"] = shn_json;
    }
    sink.write(
      &name("meta.json")?,
      serde_json::to_string(&meta).unwrap().as_bytes(),
    )?;
    Ok(())
  })
}

/// Encodes WebP images on worker threads and writes them to the sink in the order submitted.
/// At most a few images are in flight, which bounds the memory it holds.
struct Pipe<'scope, 'env> {
  scope: &'scope std::thread::Scope<'scope, 'env>,
  pending: std::collections::VecDeque<(
    String,
    std::thread::ScopedJoinHandle<'scope, Result<Vec<u8>, ConversionError>>,
  )>,
  cap: usize,
  w: u32,
  h: u32,
}

impl<'scope, 'env> Pipe<'scope, 'env> {
  fn new(scope: &'scope std::thread::Scope<'scope, 'env>, w: u32, h: u32) -> Self {
    // one more than the threads would only queue work; three images is plenty of overlap
    let cap = crate::parallel::threads().min(3);
    Self {
      scope,
      pending: Default::default(),
      cap,
      w,
      h,
    }
  }

  fn submit(
    &mut self,
    sink: &mut dyn FileSink,
    file: &str,
    img: Vec<u8>,
  ) -> Result<(), ConversionError> {
    if self.cap <= 1 {
      return sink.write(
        file,
        &super::timing::time("webp encode", || codec::encode(self.w, self.h, &img))?,
      );
    }
    while self.pending.len() >= self.cap {
      self.finish_one(sink)?;
    }
    let (w, h) = (self.w, self.h);
    let handle = self
      .scope
      .spawn(move || super::timing::time("webp encode", || codec::encode(w, h, &img)));
    self.pending.push_back((file.to_string(), handle));
    Ok(())
  }

  fn finish_one(&mut self, sink: &mut dyn FileSink) -> Result<(), ConversionError> {
    if let Some((file, handle)) = self.pending.pop_front() {
      let bytes = handle
        .join()
        .map_err(|_| werr("an image encoder thread panicked"))??;
      sink.write(&file, &bytes)?;
    }
    Ok(())
  }

  fn drain(&mut self, sink: &mut dyn FileSink) -> Result<(), ConversionError> {
    while !self.pending.is_empty() {
      self.finish_one(sink)?;
    }
    Ok(())
  }
}
