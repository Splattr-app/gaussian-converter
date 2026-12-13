//! Reading SOG v2 and v3 datasets from any [`FileSource`] (a ZIP bundle or a folder).
//!
//! Every image is decoded on its own and patched into the store with `update_range`, so peak
//! memory is the images of one section (about 8 bytes per splat for positions) plus the store's
//! own buffer, whatever the scratch buffer is. Sizes are checked before anything is allocated.

use super::codec::{self, Image};
use super::meta::{self, MAX_SPLATS, Meta, serr};
use super::quat;
use crate::ConversionError;
use crate::fileset::{FileSource, join_name};
use crate::record::{OPACITY, ROTATION, SCALE, SH_DC, SH_REST, SplatBlock, batch_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;

const MAX_OPACITY_LOGIT: f32 = 13.8155;

pub fn read_meta(src: &mut dyn FileSource, base: &str) -> Result<Meta, ConversionError> {
  meta::parse(&src.read(&join_name(base, "meta.json")?)?)
}

/// Load one image, checking its size against what the file claims and what its own compressed
/// size can plausibly hold.
fn load(
  src: &mut dyn FileSource,
  base: &str,
  file: &str,
  count: u64,
  dims: &mut Option<(u32, u32)>,
) -> Result<Image, ConversionError> {
  let bytes = src.read(&join_name(base, file)?)?;
  // Lossless WebP can squeeze a constant image by thousands to one, but not by millions.
  let budget = (bytes.len() as u64 * 4096 + (4 << 20)).min(count * 2 + 65536);
  let img = codec::decode(&bytes, budget).map_err(|e| serr(format!("{file}: {e}")))?;
  let px = img.width as u64 * img.height as u64;
  if px < count {
    return Err(serr(format!(
      "{file} has {px} pixels but the file declares {count} splats"
    )));
  }
  match dims {
    Some((w, h)) if (*w, *h) != (img.width, img.height) => {
      return Err(serr(format!(
        "{file} is {}x{} but the other images are {w}x{h}",
        img.width, img.height
      )));
    }
    Some(_) => {}
    None => *dims = Some((img.width, img.height)),
  }
  Ok(img)
}

fn put(rec: &mut [u8], float_index: usize, v: f32) {
  rec[float_index * 4..float_index * 4 + 4].copy_from_slice(&v.to_le_bytes());
}

fn logit(lin: f32) -> f32 {
  let lin = lin.clamp(0.0, 1.0);
  if lin <= 0.0 {
    -MAX_OPACITY_LOGIT
  } else if lin >= 1.0 {
    MAX_OPACITY_LOGIT
  } else {
    (lin / (1.0 - lin))
      .ln()
      .clamp(-MAX_OPACITY_LOGIT, MAX_OPACITY_LOGIT)
  }
}

/// Read a whole SOG dataset into a new store.
pub fn import_sog<S: ScratchBuffer>(
  src: &mut dyn FileSource,
  base: &str,
  scratch: S,
) -> Result<SplatStore<S>, ConversionError> {
  let meta = read_meta(src, base)?;
  let mut store = SplatStore::new(scratch, meta.shn.as_ref().map_or(0, |s| s.bands));
  import_into(src, base, &meta, &mut store)?;
  Ok(store)
}

/// Append the splats of one dataset to `store`. The store's SH degree must be at least the
/// dataset's; missing bands are left at zero.
pub fn import_into<S: ScratchBuffer>(
  src: &mut dyn FileSource,
  base: &str,
  meta: &Meta,
  store: &mut SplatStore<S>,
) -> Result<(), ConversionError> {
  let bands = meta.shn.as_ref().map_or(0, |s| s.bands);
  let degree = store.sh_degree();
  if bands > degree {
    return Err(serr(format!(
      "a dataset with {bands} SH bands does not fit a store of degree {degree}"
    )));
  }
  store.flush()?;
  let first = store.len();
  let n = meta.count;
  debug_assert!(n <= MAX_SPLATS);
  let batch = batch_len(degree);
  let mut dims = None;

  // Positions create the records.
  {
    let l = load(src, base, &meta.means_files[0], n, &mut dims)?;
    let u = load(src, base, &meta.means_files[1], n, &mut dims)?;
    let mut block = SplatBlock::new(degree);
    let mut done = 0u64;
    while done < n {
      let c = (n - done).min(batch as u64);
      block.clear();
      for i in done..done + c {
        let px = i as usize * 4;
        let mut p = [0f32; 3];
        for k in 0..3 {
          let q = ((u.rgba[px + k] as u32) << 8 | l.rgba[px + k] as u32) as f64;
          let v = meta.mins[k] + (meta.maxs[k] - meta.mins[k]) * (q / 65535.0);
          p[k] = v.abs().exp_m1().copysign(v) as f32;
        }
        block.push_zeroed().set_position(p);
      }
      store.append_block(&block)?;
      done += c;
    }
    store.flush()?;
  }

  // Everything else patches the records in place.
  let mut patch =
    |img: &Image, f: &mut dyn FnMut(&mut [u8], &[u8])| -> Result<(), ConversionError> {
      let mut done = 0u64;
      while done < n {
        let c = (n - done).min(batch as u64) as usize;
        store.update_range(first + done, c, |j, rec| {
          let px = (done as usize + j) * 4;
          f(rec, &img.rgba[px..px + 4]);
        })?;
        done += c as u64;
      }
      Ok(())
    };

  let quats = load(src, base, &meta.quats_file, n, &mut dims)?;
  if meta.version == 2 {
    if let Some(i) = (0..n as usize).find(|&i| !(252..=255).contains(&quats.rgba[i * 4 + 3])) {
      return Err(serr(format!(
        "quats.webp: invalid rotation mode at splat {i}"
      )));
    }
    patch(&quats, &mut |rec, px| {
      let q = quat::decode_v2([px[0], px[1], px[2], px[3]]).unwrap_or([1.0, 0.0, 0.0, 0.0]);
      (0..4).for_each(|k| put(rec, ROTATION + k, q[k]));
    })?;
  } else {
    patch(&quats, &mut |rec, px| {
      let q = quat::decode_v3([px[0], px[1], px[2], px[3]]);
      (0..4).for_each(|k| put(rec, ROTATION + k, q[k]));
    })?;
  }
  drop(quats);

  let scales = load(src, base, &meta.scales_file, n, &mut dims)?;
  patch(&scales, &mut |rec, px| {
    (0..3).for_each(|k| put(rec, SCALE + k, meta.scales_codebook[px[k] as usize]));
  })?;
  drop(scales);

  let sh0 = load(src, base, &meta.sh0_file, n, &mut dims)?;
  let v3 = meta.version == 3;
  patch(&sh0, &mut |rec, px| {
    (0..3).for_each(|k| put(rec, SH_DC + k, meta.sh0_codebook[px[k] as usize]));
    // v2 stores opacity linearly, v3 squared (so that values up to 1.5625 fit; they are clamped)
    let a = px[3] as f32;
    put(
      rec,
      OPACITY,
      logit(if v3 { (a / 204.0).powi(2) } else { a / 255.0 }),
    );
  })?;
  drop(sh0);

  if let Some(sh) = &meta.shn {
    let coeffs = ((bands + 1) * (bands + 1) - 1) as usize;
    let cw = 64 * coeffs;
    let bytes = src.read(&join_name(base, &sh.centroids_file)?)?;
    let budget = (bytes.len() as u64 * 4096 + (4 << 20))
      .min((cw * (sh.count as usize).div_ceil(64) + 65536) as u64);
    let cent =
      codec::decode(&bytes, budget).map_err(|e| serr(format!("{}: {e}", sh.centroids_file)))?;
    if cent.width as usize != cw || (cent.height as usize) < (sh.count as usize).div_ceil(64) {
      return Err(serr(format!(
        "{} should be {cw} pixels wide and {} rows tall, not {}x{}",
        sh.centroids_file,
        (sh.count as usize).div_ceil(64),
        cent.width,
        cent.height
      )));
    }
    let labels = load(src, base, &sh.labels_file, n, &mut dims)?;
    let label_at = |px: &[u8]| -> u32 {
      px[0] as u32 | (px[1] as u32) << 8 | if v3 { (px[2] as u32) << 16 } else { 0 }
    };
    if let Some(i) = (0..n as usize).find(|&i| label_at(&labels.rgba[i * 4..i * 4 + 4]) >= sh.count)
    {
      return Err(serr(format!(
        "shN labels: splat {i} points outside the palette of {}",
        sh.count
      )));
    }
    patch(&labels, &mut |rec, px| {
      let label = label_at(px) as usize;
      let (row, col) = (label / 64, (label % 64) * coeffs);
      for c in 0..coeffs {
        let p = (row * cw + col + c) * 4;
        for k in 0..3 {
          put(
            rec,
            SH_REST + c * 3 + k,
            sh.codebook[cent.rgba[p + k] as usize],
          );
        }
      }
    })?;
  }

  store.flush()?;
  Ok(())
}
