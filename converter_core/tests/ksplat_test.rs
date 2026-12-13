use converter_core::formats::ksplat::{
  Ksplat0Exporter, Ksplat1Exporter, Ksplat2Exporter, KsplatImporter,
};
use converter_core::record::{SplatBlock, splat_floats};
use converter_core::scratch::MemScratch;
use converter_core::store::SplatStore;
use converter_core::{Format, StreamExporter, StreamImporter};

const SH_C0: f32 = 0.28209479177387814;

/// Deterministic scene with varied, in-range values (colours inside 0..1, so 8-bit colour can
/// hold them).
fn scene(n: usize, degree: u32, spread: f32, seed: u64) -> SplatStore<MemScratch> {
  let mut s = seed;
  let mut rnd = move || {
    s = s
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    ((s >> 40) as f32) / (1u64 << 24) as f32 // [0, 1)
  };
  let mut st = SplatStore::new(MemScratch::new(), degree);
  for _ in 0..n {
    let mut f = vec![0f32; splat_floats(degree)];
    for k in 0..3 {
      f[k] = (rnd() - 0.5) * spread;
      f[3 + k] = -6.0 + rnd() * 5.0;
    }
    let q = [rnd() - 0.5, rnd() - 0.5, rnd() - 0.5, rnd() - 0.5];
    let len = q.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-3);
    for k in 0..4 {
      f[6 + k] = q[k] / len;
    }
    f[10] = rnd() * 12.0 - 6.0;
    for k in 0..3 {
      f[11 + k] = (rnd() - 0.5) / SH_C0 * 0.98;
    }
    for v in f[14..].iter_mut() {
      *v = rnd() - 0.5;
    }
    st.append(&f).unwrap();
  }
  st
}

fn export(st: &SplatStore<MemScratch>, level: u8) -> Vec<u8> {
  let mut out = Vec::new();
  match level {
    0 => Ksplat0Exporter::export_splats(st, &mut out),
    1 => Ksplat1Exporter::export_splats(st, &mut out),
    _ => Ksplat2Exporter::export_splats(st, &mut out),
  }
  .unwrap();
  out
}

fn import(bytes: &[u8]) -> Result<SplatStore<MemScratch>, converter_core::ConversionError> {
  KsplatImporter::import_splats(bytes, MemScratch::new())
}

fn rows(st: &SplatStore<MemScratch>) -> Vec<Vec<f32>> {
  let mut b = SplatBlock::new(st.sh_degree());
  (0..st.len())
    .map(|i| {
      st.get(i, &mut b).unwrap();
      b.get(0).0.to_vec()
    })
    .collect()
}

fn sigmoid(x: f32) -> f32 {
  1.0 / (1.0 + (-x).exp())
}

/// Splats sorted into bucket order differ from the input order, so pair them up by position.
fn pair_up(a: &[Vec<f32>], b: &[Vec<f32>]) -> Vec<(usize, usize)> {
  let mut used = vec![false; b.len()];
  a.iter()
    .enumerate()
    .map(|(i, x)| {
      let (j, _) = b
        .iter()
        .enumerate()
        .filter(|(j, _)| !used[*j])
        .map(|(j, y)| {
          let d: f32 = (0..3).map(|k| (x[k] - y[k]).powi(2)).sum();
          (j, d)
        })
        .min_by(|p, q| p.1.partial_cmp(&q.1).unwrap())
        .unwrap();
      used[j] = true;
      (i, j)
    })
    .collect()
}

fn check_close(level: u8, want: &[f32], got: &[f32], ctx: &str) {
  let pos_tol = if level == 0 { 0.0 } else { 6e-5 };
  for k in 0..3 {
    assert!((want[k] - got[k]).abs() <= pos_tol, "{ctx} position {k}");
  }
  let scale_tol = if level == 0 { 1e-5 } else { 1.5e-3 };
  for k in 3..6 {
    assert!(
      (want[k] - got[k]).abs() <= scale_tol,
      "{ctx} scale {k}: {} vs {}",
      want[k],
      got[k]
    );
  }
  let rot_tol = if level == 0 { 1e-6 } else { 2e-3 };
  for k in 6..10 {
    assert!((want[k] - got[k]).abs() <= rot_tol, "{ctx} rotation {k}");
  }
  // 8-bit opacity and colour
  assert!(
    (sigmoid(want[10]) - sigmoid(got[10])).abs() <= 0.0021,
    "{ctx} opacity"
  );
  for k in 11..14 {
    assert!(
      (want[k] - got[k]).abs() <= 0.5 / 255.0 / SH_C0 + 1e-4,
      "{ctx} dc {k}"
    );
  }
  let sh_tol = match level {
    0 => 0.0,
    1 => 5e-4,
    _ => 0.0031,
  };
  for k in 14..want.len() {
    assert!(
      (want[k] - got[k]).abs() <= sh_tol,
      "{ctx} sh {k}: {} vs {}",
      want[k],
      got[k]
    );
  }
}

#[test]
fn every_level_round_trips_within_its_precision() {
  for degree in 0..=2 {
    let src = scene(700, degree, 40.0, 7 + degree as u64);
    let want = rows(&src);
    for level in 0..=2u8 {
      let bytes = export(&src, level);
      let back = import(&bytes).unwrap();
      assert_eq!(
        (back.len(), back.sh_degree()),
        (700, degree),
        "L{level} d{degree}"
      );
      let got = rows(&back);
      if level == 0 {
        // level 0 keeps the order
        for (i, (w, g)) in want.iter().zip(&got).enumerate() {
          check_close(level, w, g, &format!("L0 d{degree} #{i}"));
        }
      } else {
        for (i, j) in pair_up(&want, &got) {
          check_close(
            level,
            &want[i],
            &got[j],
            &format!("L{level} d{degree} #{i}"),
          );
        }
      }
    }
  }
}

#[test]
fn sizes_follow_the_documented_record_layout() {
  let src = scene(1000, 2, 4.0, 3);
  // header + one section header + records; levels 1 and 2 add the bucket table
  assert_eq!(export(&src, 0).len(), 4096 + 1024 + 1000 * (44 + 96));
  let l1 = export(&src, 1).len();
  let l2 = export(&src, 2).len();
  assert!(
    l2 < l1 && l1 < 4096 + 1024 + 1000 * 72 + 1000 * 16,
    "{l1} {l2}"
  );
  assert_eq!(l1 - l2, 1000 * 24); // 2 vs 1 byte for each of 24 SH values
}

#[test]
fn higher_sh_bands_are_dropped_not_misread() {
  let src = scene(50, 3, 4.0, 11);
  let back = import(&export(&src, 0)).unwrap();
  assert_eq!(back.sh_degree(), 2);
  let (a, b) = (rows(&src), rows(&back));
  for (x, y) in a.iter().zip(&b) {
    // the first 24 rest values (bands 1 and 2) are identical
    assert_eq!(&x[14..14 + 24], &y[14..14 + 24]);
  }
}

#[test]
fn full_and_partial_buckets_are_laid_out_correctly() {
  // 600 splats in one 5-unit block make two full buckets of 256 and one partial of 88;
  // a few far away splats add partial buckets of their own.
  let mut st = SplatStore::new(MemScratch::new(), 0);
  let mut f = vec![0f32; splat_floats(0)];
  f[6] = 1.0;
  f[3..6].fill(-3.0);
  for i in 0..600 {
    f[0] = (i % 50) as f32 * 0.05;
    f[1] = (i / 50) as f32 * 0.05;
    f[2] = 0.25;
    st.append(&f).unwrap();
  }
  for i in 0..5 {
    f[0] = 100.0 + i as f32 * 20.0;
    f[1] = -50.0;
    f[2] = 30.0;
    st.append(&f).unwrap();
  }
  let bytes = export(&st, 1);
  // section header: bucket size, count, full, partial
  let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
  let sec = 4096;
  assert_eq!(u32_at(sec + 8), 256);
  assert_eq!(u32_at(sec + 32), 2); // full buckets
  assert_eq!(u32_at(sec + 36), 1 + 5); // 88 left over, plus one per far splat
  assert_eq!(u32_at(sec + 12), 2 + 6);
  let back = import(&bytes).unwrap();
  assert_eq!(back.len(), 605);
  let (a, b) = (rows(&st), rows(&back));
  for (i, j) in pair_up(&a, &b) {
    for k in 0..3 {
      assert!(
        (a[i][k] - b[j][k]).abs() <= 1e-4,
        "{i}: {:?} vs {:?}",
        &a[i][..3],
        &b[j][..3]
      );
    }
  }
}

#[test]
fn empty_and_non_finite_scenes_are_handled() {
  let empty = SplatStore::new(MemScratch::new(), 1);
  for level in 0..=2 {
    let back = import(&export(&empty, level)).unwrap();
    assert!(back.is_empty(), "level {level}");
  }
  let mut st = SplatStore::new(MemScratch::new(), 0);
  let mut f = vec![0f32; splat_floats(0)];
  f[6] = 1.0;
  f[0] = f32::NAN;
  f[1] = f32::INFINITY;
  f[3] = f32::NEG_INFINITY;
  f[10] = f32::NAN;
  st.append(&f).unwrap();
  f[0] = 1.0;
  f[1] = 2.0;
  f[3..6].fill(-2.0);
  f[10] = 0.0;
  st.append(&f).unwrap();
  for level in 0..=2 {
    let back = rows(&import(&export(&st, level)).unwrap());
    assert!(
      back.iter().flatten().all(|v| v.is_finite()),
      "level {level}"
    );
  }
}

#[test]
fn format_names_and_extension() {
  assert_eq!("ksplat".parse::<Format>().unwrap(), Format::Ksplat);
  assert_eq!("ksplat_0".parse::<Format>().unwrap(), Format::Ksplat);
  assert_eq!("ksplat_1".parse::<Format>().unwrap(), Format::Ksplat1);
  assert_eq!("ksplat_2".parse::<Format>().unwrap(), Format::Ksplat2);
  assert_eq!(Format::from_extension("KSPLAT"), Some(Format::Ksplat));
  assert!("ksplat_3".parse::<Format>().is_err());
}

/// Files written by our exporter from a 1,500-splat sample of `hornedlizard.spz`. The expected
/// rows (first, middle, last) are what PlayCanvas's `splat-transform` produces when it decodes
/// the same files, so this pins our reader to an independent implementation.
#[test]
fn splat_transform_decodes_our_files_the_same_way() {
  let expected: Vec<Vec<f32>> = std::fs::read_to_string("./test_data/ksplat_ref.expected.txt")
    .unwrap()
    .lines()
    .map(|l| l.split(' ').map(|v| v.parse().unwrap()).collect())
    .collect();
  assert_eq!(expected.len(), 6);
  for (file, rows_for_file) in [
    ("sub1500_l1.ksplat", &expected[..3]),
    ("sub1500_l2.ksplat", &expected[3..]),
  ] {
    let bytes = std::fs::read(format!("./test_data/{file}")).unwrap();
    let scene = import(&bytes).unwrap();
    assert_eq!((scene.len(), scene.sh_degree()), (1500, 2), "{file}");
    let mut b = SplatBlock::new(2);
    for (idx, want) in [0u64, 777, 1499].into_iter().zip(rows_for_file) {
      scene.get(idx, &mut b).unwrap();
      let got = b.as_floats();
      assert_eq!(got.len(), want.len());
      for (k, (g, w)) in got.iter().zip(want).enumerate() {
        // we renormalise the quaternion after the half-float rounding, the other decoder does not
        let tol = if (6..10).contains(&k) {
          1e-3
        } else {
          1e-5 + 1e-5 * w.abs()
        };
        assert!(
          (g - w).abs() <= tol,
          "{file} splat {idx} float {k}: {g} vs {w}"
        );
      }
    }
  }
}

fn patched(base: &[u8], at: usize, v: &[u8]) -> Vec<u8> {
  let mut b = base.to_vec();
  b[at..at + v.len()].copy_from_slice(v);
  b
}

#[test]
fn hostile_headers_and_truncations_fail_cleanly() {
  let src = scene(600, 2, 30.0, 5);
  let good = export(&src, 1);
  assert!(import(&good).is_ok());
  // every truncation point near the structure, and a spread over the data
  let mut cuts: Vec<usize> = (0..6200).step_by(7).collect();
  cuts.extend((6200..good.len()).step_by(997));
  for cut in cuts {
    assert!(import(&good[..cut]).is_err(), "cut at {cut}");
  }
  let sec = 4096;
  let huge = u32::MAX.to_le_bytes();
  let cases: Vec<(&str, Vec<u8>)> = vec![
    ("version 9", patched(&good, 0, &[9])),
    ("version 0.0", patched(&good, 1, &[0])),
    ("level 3", patched(&good, 20, &3u16.to_le_bytes())),
    (
      "a million sections",
      patched(&good, 4, &1_000_000u32.to_le_bytes()),
    ),
    ("huge splat count", patched(&good, sec + 4, &huge)),
    ("huge bucket count", patched(&good, sec + 12, &huge)),
    ("huge full bucket count", patched(&good, sec + 32, &huge)),
    ("huge partial count", patched(&good, sec + 36, &huge)),
    (
      "zero bucket size",
      patched(&good, sec + 8, &0u32.to_le_bytes()),
    ),
    ("sh degree 3", patched(&good, sec + 40, &3u16.to_le_bytes())),
    (
      "nan block size",
      patched(&good, sec + 16, &f32::NAN.to_le_bytes()),
    ),
    (
      "negative block size",
      patched(&good, sec + 16, &(-5.0f32).to_le_bytes()),
    ),
    (
      "bucket table size",
      patched(&good, sec + 20, &99u16.to_le_bytes()),
    ),
  ];
  for (name, bytes) in cases {
    assert!(import(&bytes).is_err(), "{name} was accepted");
  }
  // flipping any header byte must never panic or hang; accepting is fine
  for at in (0..64).chain(sec..sec + 64) {
    for v in [0x00u8, 0x7f, 0xff] {
      let mut b = good.clone();
      b[at] = v;
      let _ = import(&b);
    }
  }
  // zero scale, rotation and NaN payloads decode to finite values
  let l0 = export(&src, 0);
  let mut b = l0.clone();
  let first = 4096 + 1024;
  b[first + 12..first + 12 + 40].fill(0); // scale and rotation of the first splat
  b[first + 12..first + 16].copy_from_slice(&f32::NAN.to_le_bytes());
  let back = rows(&import(&b).unwrap());
  assert!(back[0].iter().all(|v| v.is_finite()), "{:?}", back[0]);
  assert_eq!(&back[0][6..10], &[1.0, 0.0, 0.0, 0.0]);
}
