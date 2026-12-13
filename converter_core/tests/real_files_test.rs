//! Checks the importers against the real files in `test_data/`. The expected numbers were
//! recorded from the 0.x importers (and matched them exactly) so any change in decoding shows up here.

use converter_core::record::SplatBlock;
use converter_core::{Format, import};
use std::fs::File;
use std::io::BufReader;

struct Expect {
  file: &'static str,
  format: Format,
  len: u64,
  degree: u32,
  first_position: [f32; 3],
  first_opacity: f32,
  first_scale: [f32; 3],
  first_rotation: [f32; 4],
  last_position: [f32; 3],
}

fn check(e: Expect) {
  let scene = import(
    BufReader::new(File::open(format!("./test_data/{}", e.file)).unwrap()),
    e.format,
    None,
  )
  .unwrap();
  assert_eq!(
    (scene.len(), scene.sh_degree()),
    (e.len, e.degree),
    "{}",
    e.file
  );
  let mut b = SplatBlock::new(e.degree);
  scene.store().get(0, &mut b).unwrap();
  let s = b.get(0);
  assert_eq!(s.position(), e.first_position, "{} first position", e.file);
  assert_eq!(s.opacity(), e.first_opacity, "{} first opacity", e.file);
  assert_eq!(s.scale(), e.first_scale, "{} first scale", e.file);
  assert_eq!(s.rotation(), e.first_rotation, "{} first rotation", e.file);
  scene.store().get(e.len - 1, &mut b).unwrap();
  assert_eq!(
    b.get(0).position(),
    e.last_position,
    "{} last position",
    e.file
  );
}

#[test]
fn ply() {
  check(Expect {
    file: "ball_refined.ply",
    format: Format::Ply,
    len: 400946,
    degree: 3,
    first_position: [-0.37904015, 0.0016934633, 0.0067018056],
    first_opacity: 14.655018,
    first_scale: [-2.8385267, -4.059616, -9.483267],
    first_rotation: [-1.0241892, -0.53246504, 0.68165195, 0.182208],
    last_position: [-0.23894693, -0.5973777, -1.1409556],
  });
}

#[test]
fn splat() {
  check(Expect {
    file: "baby_yoda.splat",
    format: Format::Splat,
    len: 165677,
    degree: 0,
    first_position: [-0.057937644, 0.20645955, -0.3024314],
    first_opacity: 2.2192035,
    first_scale: [-7.9529543, -6.7102804, -6.6226835],
    first_rotation: [-0.41828796, -0.1524601, -0.019546166, -0.8952145],
    last_position: [0.050305054, 0.018224174, -0.20479475],
  });
}

#[test]
fn csv() {
  check(Expect {
    file: "baby_yoda.csv",
    format: Format::Csv,
    len: 165677,
    degree: 3,
    first_position: [-0.057937644, 0.20645955, -0.3024314],
    first_opacity: 2.2192035,
    first_scale: [-7.9529543, -6.7102804, -6.6226835],
    first_rotation: [-0.8952145, -0.41828796, -0.1524601, -0.019546166],
    last_position: [0.050305054, 0.018224174, -0.20479475],
  });
}

#[test]
fn spz() {
  check(Expect {
    file: "hornedlizard.spz",
    format: Format::Spz,
    len: 786233,
    degree: 3,
    first_position: [-105.086426, 170.979, 1.3356934],
    first_opacity: 3.5675187,
    first_scale: [1.125, 1.125, 1.125],
    first_rotation: [0.6502476, -0.35686272, 0.62352943, 0.24705887],
    last_position: [-0.5107422, -0.40527344, 0.088378906],
  });
}

/// Every alpha byte, including both extremes, must survive an SPZ export/import.
#[test]
fn spz_opacity_round_trip() {
  use converter_core::StreamExporter;
  use converter_core::formats::spz::SpzV2Exporter;
  use converter_core::record::splat_floats;
  use converter_core::scratch::MemScratch;
  use converter_core::store::SplatStore;

  let alphas = [0u8, 1, 64, 128, 200, 254, 255];
  let mut store = SplatStore::new(MemScratch::new(), 0);
  for &byte in &alphas {
    let mut s = vec![0.0f32; splat_floats(0)];
    s[6] = 1.0; // rotation w
    let a = (byte as f32 / 255.0).clamp(1e-6, 1.0 - 1e-6);
    s[10] = (a / (1.0 - a)).ln();
    store.append(&s).unwrap();
  }
  let mut bytes = Vec::new();
  SpzV2Exporter::export_splats(&store, &mut bytes).unwrap();

  let back = import(&bytes[..], Format::Spz, None).unwrap();
  let mut b = SplatBlock::new(0);
  back.store().read_range(0, alphas.len(), &mut b).unwrap();
  for (s, &byte) in b.iter().zip(&alphas) {
    assert!(s.opacity().is_finite());
    let a = 1.0 / (1.0 + (-s.opacity()).exp());
    assert_eq!((a * 255.0).round() as u8, byte);
  }
}

/// Files written by the Niantic reference implementation (nianticlabs/spz, v3 = gzip with
/// smallest-three rotations, v4 = zstd streams), cropped to 20,000 splats of `hornedlizard.spz`.
/// The expected splats (first, middle, last) are what the reference's own decoder produces.
#[test]
fn spz_v3_and_v4_match_the_reference_decoder() {
  let expected: Vec<Vec<f32>> = std::fs::read_to_string("./test_data/lizard20k_ref.expected.txt")
    .unwrap()
    .lines()
    .map(|l| l.split(' ').map(|v| v.parse().unwrap()).collect())
    .collect();
  for file in ["lizard20k_ref_v3.spz", "lizard20k_ref_v4.spz"] {
    let scene = import(
      BufReader::new(File::open(format!("./test_data/{file}")).unwrap()),
      Format::Spz,
      None,
    )
    .unwrap();
    assert_eq!((scene.len(), scene.sh_degree()), (20000, 3), "{file}");
    let mut b = SplatBlock::new(3);
    for (idx, want) in [0u64, 7777, 19999].into_iter().zip(&expected) {
      scene.store().get(idx, &mut b).unwrap();
      let got = b.as_floats();
      assert_eq!(got.len(), want.len());
      for (k, (g, w)) in got.iter().zip(want).enumerate() {
        assert!(
          (g - w).abs() <= 1e-4 + 1e-4 * w.abs(),
          "{file} splat {idx} float {k}: {g} vs {w}"
        );
      }
    }
  }
}

fn first_last(file: &str, format: Format, n: u64) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
  let scene = import(
    BufReader::new(File::open(format!("./test_data/{file}")).unwrap()),
    format,
    None,
  )
  .unwrap();
  assert_eq!(scene.len(), n);
  let mut b = SplatBlock::new(scene.sh_degree());
  let mut get = |i: u64| {
    scene.store().get(i, &mut b).unwrap();
    b.get(0).0.to_vec()
  };
  (get(0), get(80000), get(n - 1))
}

fn assert_close(got: &[f32], want: &[f32], what: &str) {
  assert_eq!(got.len() >= want.len(), true);
  for (i, (g, w)) in got.iter().zip(want).enumerate() {
    assert!(
      (g - w).abs() <= 1e-4 + 1e-4 * w.abs(),
      "{what}[{i}]: {g} vs {w}"
    );
  }
}

/// A real SOG v3 file written by splat-transform 3.13.1 (no SH). The expected rows are what
/// splat-transform itself decodes: position, scale, rotation (w, x, y, z), opacity (logit), DC.
#[test]
fn sog_v3_from_splat_transform() {
  let (a, b, c) = first_last("baby_yoda_sh10.sog", Format::Sog, 165677);
  // x y z | scale | rot | opacity | dc
  assert_close(
    &a,
    &[
      -0.039673917,
      0.07081016,
      -0.3449597,
      -8.474995,
      -6.287428,
      -6.6231823,
      0.2360766,
      0.4149198,
      0.5141391,
      -0.7125796,
      0.7455153,
      0.3683924,
      0.27108118,
      -0.22937638,
    ],
    "first",
  );
  assert_close(
    &b,
    &[
      -0.21933578,
      0.1567434,
      -0.012811005,
      -5.78309,
      -7.8495464,
      -7.787261,
      0.74723518,
      0.35053751,
      0.30530688,
      0.47492185,
      -0.08915937,
      1.3554059,
      1.3415043,
      1.3554059,
    ],
    "middle",
  );
  assert_close(
    &c,
    &[
      0.08187057,
      0.5722928,
      0.31576818,
      -6.50988,
      -7.8726373,
      -7.0899949,
      0.33105072,
      -0.13247727,
      -0.11355194,
      0.9273409,
      0.7455153,
      1.2163899,
      1.2580946,
      1.1885864,
    ],
    "last",
  );
}

/// The same scene as `baby_yoda.splat`, made independently: positions, scales and rotations must
/// agree. This is what caught the SPLAT reader using (x, y, z, w) instead of (w, x, y, z).
#[test]
fn splat_and_sog_describe_the_same_scene() {
  let load = |file: &str, f: Format| {
    let scene = import(
      BufReader::new(File::open(format!("./test_data/{file}")).unwrap()),
      f,
      None,
    )
    .unwrap();
    let mut rows: Vec<Vec<f32>> = Vec::new();
    scene
      .store()
      .for_each_chunk(4096, |blk| {
        let per = blk.as_floats().len() / blk.len();
        rows.extend(blk.as_floats().chunks_exact(per).map(|r| r[..14].to_vec()));
        Ok(())
      })
      .unwrap();
    rows
  };
  let mut splat = load("baby_yoda.splat", Format::Splat);
  let sog = load("baby_yoda_sh10.sog", Format::Sog);
  splat.sort_by(|a, b| a[0].total_cmp(&b[0]));
  let (mut checked, mut agree) = (0, 0);
  for r in sog.iter().step_by(50) {
    // nearest splat in 3D among those with a close x
    let lo = splat.partition_point(|s| s[0] < r[0] - 1e-3);
    let mut best: Option<(&Vec<f32>, f32)> = None;
    for s in splat[lo..].iter().take_while(|s| s[0] <= r[0] + 1e-3) {
      let d = (0..3).map(|k| (s[k] - r[k]).powi(2)).sum::<f32>();
      if best.is_none_or(|b| d < b.1) {
        best = Some((s, d));
      }
    }
    let Some((s, d)) = best else { continue };
    if d.sqrt() > 1e-4 {
      continue;
    }
    checked += 1;
    let (qa, qb) = (&r[6..10], &s[6..10]);
    let dot: f32 = qa.iter().zip(qb).map(|(x, y)| x * y).sum::<f32>()
      / (qa.iter().map(|v| v * v).sum::<f32>().sqrt()
        * qb.iter().map(|v| v * v).sum::<f32>().sqrt());
    if 2.0 * dot.abs().min(1.0).acos() < 0.05 {
      agree += 1;
    }
  }
  assert!(checked > 2500, "only {checked} splats could be paired");
  assert!(
    agree as f64 > checked as f64 * 0.97,
    "rotations agree for {agree} of {checked}"
  );
}

/// `garden.ksplat` was written by GaussianSplats3D's own converter (compression level 1,
/// 3.1M splats, no SH). The expected rows (first, middle, last) are what PlayCanvas's
/// `splat-transform` decodes from the same file.
#[test]
fn ksplat_from_gaussian_splats_3d() {
  let path = "./test_data/garden.ksplat";
  let original = std::fs::read(path).unwrap();
  let scene = import(
    BufReader::new(File::open(path).unwrap()),
    Format::Ksplat,
    None,
  )
  .unwrap();
  assert_eq!((scene.len(), scene.sh_degree()), (3_135_539, 0));
  let expected: Vec<Vec<f32>> = std::fs::read_to_string("./test_data/garden_ref.expected.txt")
    .unwrap()
    .lines()
    .map(|l| l.split(' ').map(|v| v.parse().unwrap()).collect())
    .collect();
  let mut b = SplatBlock::new(0);
  for (idx, want) in [0u64, 3_135_539 / 2, 3_135_538].into_iter().zip(&expected) {
    scene.store().get(idx, &mut b).unwrap();
    for (k, (g, w)) in b.as_floats().iter().zip(want).enumerate() {
      // rotation: we renormalise after the half-float rounding, the reference decoder does not
      let tol = if (6..10).contains(&k) {
        1e-3
      } else {
        1e-5 + 1e-5 * w.abs()
      };
      assert!((g - w).abs() <= tol, "splat {idx} float {k}: {g} vs {w}");
    }
  }

  // Writing the same scene at the same level groups it into the same buckets as the reference
  // writer, so the header counts and the whole file size agree.
  let mut out = Vec::new();
  converter_core::export(&scene, &mut out, Format::Ksplat1).unwrap();
  assert_eq!(out.len(), original.len());
  let u32_at = |f: &[u8], at: usize| u32::from_le_bytes(f[at..at + 4].try_into().unwrap());
  for field in [8, 12, 32, 36] {
    assert_eq!(
      u32_at(&out, 4096 + field),
      u32_at(&original, 4096 + field),
      "section field {field}"
    );
  }
  assert_eq!(out[..22], original[..22]); // version, counts, level (not the scene centre)
}
