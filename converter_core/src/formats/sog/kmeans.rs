//! Quantisers for the SOG writer: a 256-entry scalar codebook built from a histogram, and a
//! two-level vector palette for spherical harmonics. Both are deterministic.

use super::Effort;

use crate::parallel::threads;

/// Run `f(start_index, piece)` over contiguous pieces of `data`, in parallel when it pays off.
pub fn par_chunks_mut<T: Send, F: Fn(usize, &mut [T]) + Sync>(data: &mut [T], f: F) {
  let t = threads();
  if t <= 1 || data.len() < 4096 {
    f(0, data);
    return;
  }
  #[cfg(not(target_arch = "wasm32"))]
  std::thread::scope(|s| {
    let piece = data.len().div_ceil(t);
    for (i, part) in data.chunks_mut(piece).enumerate() {
      let f = &f;
      s.spawn(move || f(i * piece, part));
    }
  });
  #[cfg(target_arch = "wasm32")]
  f(0, data);
}

/// Run `f(index, item)` for every item, spread over the worker threads. Items are handed out one
/// at a time, so uneven jobs balance themselves.
pub fn par_each_mut<T: Send, F: Fn(usize, &mut T) + Sync>(items: &mut [T], f: F) {
  let t = threads().min(items.len());
  if t <= 1 {
    items.iter_mut().enumerate().for_each(|(i, x)| f(i, x));
    return;
  }
  #[cfg(not(target_arch = "wasm32"))]
  {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<&mut T>> =
      items.iter_mut().map(std::sync::Mutex::new).collect();
    std::thread::scope(|s| {
      for _ in 0..t {
        s.spawn(|| {
          loop {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(slot) = slots.get(i) else { break };
            f(i, &mut slot.lock().unwrap());
          }
        });
      }
    });
  }
  #[cfg(target_arch = "wasm32")]
  items.iter_mut().enumerate().for_each(|(i, x)| f(i, x));
}

// ------------------------------------------------------------------ scalar codebook

const BINS: usize = 1 << 14;

/// Fixed-range histogram that remembers the exact sum per bin, so cluster means are exact.
pub struct Histogram {
  min: f64,
  width: f64,
  count: Vec<u64>,
  sum: Vec<f64>,
}

impl Histogram {
  /// `min..=max` should cover every value that will be added; values outside are clamped.
  pub fn new(min: f32, max: f32) -> Self {
    let (min, max) = (min as f64, (max as f64).max(min as f64));
    Self {
      min,
      width: (max - min) / BINS as f64,
      count: vec![0; BINS],
      sum: vec![0.0; BINS],
    }
  }

  pub fn add(&mut self, v: f32) {
    if !v.is_finite() {
      return;
    }
    let v = v as f64;
    let bin = if self.width > 0.0 {
      (((v - self.min) / self.width) as isize).clamp(0, BINS as isize - 1) as usize
    } else {
      0
    };
    self.count[bin] += 1;
    self.sum[bin] += v;
  }

  /// `k` sorted representative values minimising the squared error (1-D k-means on the bins).
  pub fn codebook(&self, k: usize) -> Vec<f32> {
    // non-empty bins as (mean, weight), already sorted by value
    let pts: Vec<(f64, f64)> = (0..BINS)
      .filter(|&i| self.count[i] > 0)
      .map(|i| (self.sum[i] / self.count[i] as f64, self.count[i] as f64))
      .collect();
    if pts.is_empty() {
      return vec![0.0; k];
    }
    if pts.len() <= k {
      let mut out: Vec<f32> = pts.iter().map(|p| p.0 as f32).collect();
      out.resize(k, *out.last().unwrap());
      return out;
    }
    // seed at the weighted quantiles
    let total: f64 = pts.iter().map(|p| p.1).sum();
    let mut cent = Vec::with_capacity(k);
    let (mut acc, mut j) = (0.0, 0usize);
    for p in &pts {
      acc += p.1;
      while j < k && acc >= (j as f64 + 0.5) / k as f64 * total {
        cent.push(p.0);
        j += 1;
      }
    }
    cent.resize(k, pts.last().unwrap().0);

    for _ in 0..30 {
      let mut sum = vec![0.0f64; k];
      let mut wt = vec![0.0f64; k];
      let mut c = 0;
      for p in &pts {
        // centroids are sorted, so the nearest one only moves forward
        while c + 1 < k && (p.0 - cent[c + 1]).abs() < (p.0 - cent[c]).abs() {
          c += 1;
        }
        sum[c] += p.0 * p.1;
        wt[c] += p.1;
      }
      let mut moved = 0.0f64;
      for i in 0..k {
        if wt[i] > 0.0 {
          let m = sum[i] / wt[i];
          moved = moved.max((m - cent[i]).abs());
          cent[i] = m;
        }
      }
      cent.sort_by(|a, b| a.total_cmp(b));
      if moved < 1e-9 {
        break;
      }
    }
    cent.into_iter().map(|v| v as f32).collect()
  }
}

/// Index of the codebook entry closest to `v`. `codebook` must be sorted.
pub fn nearest(codebook: &[f32], v: f32) -> u8 {
  let v = if v.is_finite() { v } else { 0.0 };
  let i = codebook.partition_point(|c| *c < v);
  let best = if i == 0 {
    0
  } else if i >= codebook.len() {
    codebook.len() - 1
  } else if (v - codebook[i - 1]).abs() <= (codebook[i] - v).abs() {
    i - 1
  } else {
    i
  };
  best.min(255) as u8
}

// ------------------------------------------------------------------ vector palette

/// Squared distance. The sum runs in 8 separate lanes (always added in the same order, so the
/// result does not depend on the machine) because a single running sum cannot be vectorised.
fn dist2(a: &[f32], b: &[f32]) -> f32 {
  let (ca, cb) = (a.chunks_exact(8), b.chunks_exact(8));
  let (ra, rb) = (ca.remainder(), cb.remainder());
  let mut lanes = [0f32; 8];
  for (x, y) in ca.zip(cb) {
    for i in 0..8 {
      let t = x[i] - y[i];
      lanes[i] += t * t;
    }
  }
  let mut sum = ((lanes[0] + lanes[4]) + (lanes[1] + lanes[5]))
    + ((lanes[2] + lanes[6]) + (lanes[3] + lanes[7]));
  for (x, y) in ra.iter().zip(rb) {
    sum += (x - y) * (x - y);
  }
  sum
}

fn nearest_of(v: &[f32], centroids: &[f32], d: usize) -> usize {
  let (mut best, mut best_d) = (0, f32::MAX);
  for (i, c) in centroids.chunks_exact(d).enumerate() {
    let dd = dist2(v, c);
    if dd < best_d {
      best = i;
      best_d = dd;
    }
  }
  best
}

/// Lloyd's k-means on `points` (rows of `d` floats), each point counting `weights[i]` (an empty
/// slice means all 1). Returns `k * d` centroid floats.
fn kmeans(points: &[f32], weights: &[f32], d: usize, k: usize, iters: usize) -> Vec<f32> {
  let n = points.len() / d;
  let k = k.min(n).max(1);
  let w = |i: usize| -> f64 {
    if weights.is_empty() {
      1.0
    } else {
      weights[i] as f64
    }
  };
  // Starting centroids: points spaced evenly through the cumulative weight, so heavy points are
  // more likely to be picked (all points when the weights are equal).
  let total: f64 = (0..n).map(w).sum();
  let mut cent = Vec::with_capacity(k * d);
  if total > 0.0 {
    let (mut acc, mut next, mut i) = (0.0f64, 0usize, 0usize);
    while next < k && i < n {
      acc += w(i);
      while next < k && acc >= (next as f64 + 0.5) * total / k as f64 {
        cent.extend_from_slice(&points[i * d..(i + 1) * d]);
        next += 1;
      }
      i += 1;
    }
  }
  while cent.len() < k * d {
    let p = (cent.len() / d) * n / k;
    cent.extend_from_slice(&points[p * d..(p + 1) * d]);
  }
  let mut label = vec![0u32; n];
  for it in 0..iters {
    par_chunks_mut(&mut label, |start, part| {
      for (j, l) in part.iter_mut().enumerate() {
        let p = start + j;
        *l = nearest_of(&points[p * d..(p + 1) * d], &cent, d) as u32;
      }
    });
    let mut sum = vec![0.0f64; k * d];
    let mut cnt = vec![0.0f64; k];
    for (p, &l) in label.iter().enumerate() {
      let wp = w(p);
      cnt[l as usize] += wp;
      for (s, v) in sum[l as usize * d..(l as usize + 1) * d]
        .iter_mut()
        .zip(&points[p * d..(p + 1) * d])
      {
        *s += *v as f64 * wp;
      }
    }
    for c in 0..k {
      if cnt[c] > 0.0 {
        for j in 0..d {
          cent[c * d + j] = (sum[c * d + j] / cnt[c]) as f32;
        }
      } else {
        // an empty cluster restarts on some other point
        let p = (it * 7919 + c * 104729) % n;
        cent[c * d..(c + 1) * d].copy_from_slice(&points[p * d..(p + 1) * d]);
      }
    }
  }
  cent
}

/// A palette of up to `max_entries` vectors, searched in two levels: first a coarse centroid,
/// then the fine centroids that belong to it. This keeps labelling millions of splats against
/// 65,536 entries at about 500 distance computations each instead of 65,536.
pub struct Palette {
  d: usize,
  coarse: Vec<f32>,
  /// First label of each coarse cell.
  start: Vec<usize>,
  /// Fine centroids of each coarse cell.
  fine: Vec<Vec<f32>>,
}

impl Palette {
  /// `weights` says how much each sample row counts (how visible its splat is); empty = equal.
  pub fn fit(
    sample: &[f32],
    weights: &[f32],
    d: usize,
    max_entries: usize,
    effort: Effort,
  ) -> Self {
    let n = sample.len() / d;
    let (_, coarse_iters, fine_iters) = effort.palette_params();
    let k1 = ((max_entries as f64).sqrt() as usize)
      .clamp(1, 256)
      .min(n.max(1));
    let k_fine = (max_entries / k1).max(1);
    let weights = if weights.len() * d == sample.len() {
      weights
    } else {
      &[]
    };
    let coarse = kmeans(sample, weights, d, k1, coarse_iters);
    let k1 = coarse.len() / d;

    let mut cells: Vec<Vec<f32>> = vec![Vec::new(); k1];
    let mut cell_w: Vec<Vec<f32>> = vec![Vec::new(); k1];
    for (i, p) in sample.chunks_exact(d).enumerate() {
      let c = nearest_of(p, &coarse, d);
      cells[c].extend_from_slice(p);
      if !weights.is_empty() {
        cell_w[c].push(weights[i]);
      }
    }
    // The cells are independent, so they are trained in parallel.
    let mut fine: Vec<Vec<f32>> = vec![Vec::new(); k1];
    par_each_mut(&mut fine, |c, out| {
      let pts = &cells[c];
      *out = if pts.is_empty() {
        coarse[c * d..(c + 1) * d].to_vec()
      } else {
        kmeans(pts, &cell_w[c], d, k_fine, fine_iters)
      };
    });
    let (mut start, mut total) = (Vec::new(), 0usize);
    for f in &fine {
      start.push(total);
      total += f.len() / d;
    }
    Self {
      d,
      coarse,
      start,
      fine,
    }
  }

  /// Number of entries.
  pub fn len(&self) -> usize {
    self.fine.iter().map(|f| f.len() / self.d).sum()
  }

  /// All entries in label order, `len() * d` floats.
  pub fn entries(&self) -> Vec<f32> {
    self.fine.iter().flatten().copied().collect()
  }

  pub fn nearest(&self, v: &[f32]) -> u32 {
    let c = nearest_of(v, &self.coarse, self.d);
    (self.start[c] + nearest_of(v, &self.fine[c], self.d)) as u32
  }

  /// Label each row of `points`.
  pub fn label(&self, points: &[f32], out: &mut [u32]) {
    par_chunks_mut(out, |start, part| {
      for (j, l) in part.iter_mut().enumerate() {
        let p = start + j;
        *l = self.nearest(&points[p * self.d..(p + 1) * self.d]);
      }
    });
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn rnd(seed: &mut u64) -> f32 {
    *seed = seed
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    ((*seed >> 40) as f32) / (1u64 << 24) as f32
  }

  #[test]
  fn codebook_finds_the_clusters() {
    let mut h = Histogram::new(-2.0, 3.0);
    let mut s = 1;
    for c in [-1.0f32, 0.5, 2.0] {
      for _ in 0..1000 {
        h.add(c + (rnd(&mut s) - 0.5) * 0.02);
      }
    }
    let cb = h.codebook(3);
    for (got, want) in cb.iter().zip([-1.0, 0.5, 2.0]) {
      assert!((got - want).abs() < 0.01, "{cb:?}");
    }
    assert_eq!(nearest(&cb, 0.45), 1);
    assert_eq!(nearest(&cb, -50.0), 0);
    assert_eq!(nearest(&cb, 50.0), 2);
    assert_eq!(nearest(&cb, f32::NAN), nearest(&cb, 0.0));
  }

  #[test]
  fn codebook_error_is_small_for_smooth_data() {
    let mut h = Histogram::new(0.0, 1.0);
    let mut s = 2;
    let vals: Vec<f32> = (0..50_000).map(|_| rnd(&mut s)).collect();
    vals.iter().for_each(|v| h.add(*v));
    let cb = h.codebook(256);
    assert_eq!(cb.len(), 256);
    assert!(cb.windows(2).all(|w| w[0] <= w[1]), "sorted");
    let worst = vals
      .iter()
      .map(|v| (cb[nearest(&cb, *v) as usize] - v).abs())
      .fold(0.0, f32::max);
    assert!(worst < 1.0 / 400.0, "worst error {worst}");
  }

  #[test]
  fn heavy_points_pull_the_palette() {
    // Two groups of 1-d points: 1000 faint ones spread over 0..1, 10 heavy ones at 5.0. With two
    // entries the heavy group must get its own; without weights it is swallowed.
    let mut s = 3;
    let mut pts: Vec<f32> = (0..1000).map(|_| rnd(&mut s)).collect();
    pts.extend(std::iter::repeat_n(5.0, 10));
    let mut w = vec![0.001f32; 1000];
    w.extend(std::iter::repeat_n(1.0, 10));
    let weighted = Palette::fit(&pts, &w, 1, 2, Effort::Balanced);
    let e: Vec<f32> = weighted.entries();
    assert!(e.iter().any(|v| (v - 5.0).abs() < 0.1), "{e:?}");
    // palette fit with no weights still works
    assert_eq!(Palette::fit(&pts, &[], 1, 2, Effort::Fast).len(), 2);
  }

  #[test]
  fn codebook_degenerate_inputs() {
    assert_eq!(Histogram::new(0.0, 1.0).codebook(4), vec![0.0; 4]);
    let mut h = Histogram::new(5.0, 5.0);
    (0..10).for_each(|_| h.add(5.0));
    assert_eq!(h.codebook(4), vec![5.0; 4]);
    h.add(f32::NAN);
    h.add(f32::INFINITY);
    assert_eq!(h.codebook(2), vec![5.0; 2]);
    let mut few = Histogram::new(0.0, 10.0);
    [1.0, 9.0].iter().for_each(|v| few.add(*v));
    assert_eq!(few.codebook(4).len(), 4);
  }

  #[test]
  fn palette_recovers_blobs_and_labels_are_in_range() {
    let (d, blobs, per) = (6, 20, 300);
    let mut s = 9;
    let centres: Vec<f32> = (0..blobs * d).map(|_| rnd(&mut s) * 10.0).collect();
    let mut pts = Vec::new();
    for b in 0..blobs {
      for _ in 0..per {
        for j in 0..d {
          pts.push(centres[b * d + j] + (rnd(&mut s) - 0.5) * 0.1);
        }
      }
    }
    let pal = Palette::fit(&pts, &[], d, 64, Effort::Balanced);
    assert!(
      pal.len() <= 64 && pal.len() >= blobs,
      "{} entries",
      pal.len()
    );
    let entries = pal.entries();
    assert_eq!(entries.len(), pal.len() * d);
    let mut labels = vec![0u32; blobs * per];
    pal.label(&pts, &mut labels);
    assert!(labels.iter().all(|&l| (l as usize) < pal.len()));
    // every point must be far closer to its entry than the blobs are to each other
    let worst = (0..blobs * per)
      .map(|i| {
        dist2(
          &pts[i * d..(i + 1) * d],
          &entries[labels[i] as usize * d..][..d],
        )
        .sqrt()
      })
      .fold(0.0, f32::max);
    assert!(worst < 0.5, "worst distance {worst}");
  }

  #[test]
  fn palette_small_samples() {
    // fewer points than entries: no panic, labels valid
    let pts = [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0];
    let pal = Palette::fit(&pts, &[], 3, 100, Effort::Fast);
    assert!(pal.len() >= 1 && pal.len() <= 2);
    assert!((pal.nearest(&[1.0, 2.0, 3.0]) as usize) < pal.len());
    let one = Palette::fit(&[0.5, 0.5], &[], 2, 100, Effort::Fast);
    assert_eq!(one.len(), 1);
  }
}
