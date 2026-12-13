//! SPZ v2, v3 and v4: round trips, quaternion edge cases, v4 container details, hostile files.

use converter_core::formats::spz::{SpzImporter, SpzV2Exporter, SpzV3Exporter, SpzV4Exporter};
use converter_core::record::{ROTATION, SH_REST, sh_rest_len, splat_floats};
use converter_core::scratch::MemScratch;
use converter_core::store::SplatStore;
use converter_core::{StreamExporter, StreamImporter};

fn rnd(seed: &mut u64) -> f32 {
  *seed = seed
    .wrapping_mul(6364136223846793005)
    .wrapping_add(1442695040888963407);
  ((*seed >> 40) as f32) / (1u64 << 24) as f32
}

/// `rotations` are used as given (they need not be normalised, and may have negative w).
fn scene(degree: u32, rotations: &[[f32; 4]]) -> SplatStore<MemScratch> {
  let mut seed = 7u64;
  let mut st = SplatStore::new(MemScratch::new(), degree);
  for (i, q) in rotations.iter().enumerate() {
    let mut s = vec![0f32; splat_floats(degree)];
    s[0] = (i % 10) as f32 * 0.7 + rnd(&mut seed);
    s[1] = ((i / 10) % 10) as f32 * 0.7 + rnd(&mut seed);
    s[2] = (i / 100) as f32 * 0.7 + rnd(&mut seed);
    (3..6).for_each(|k| s[k] = -5.0 + rnd(&mut seed) * 4.0);
    s[ROTATION..ROTATION + 4].copy_from_slice(q);
    s[10] = rnd(&mut seed) * 6.0 - 3.0;
    (11..14).for_each(|k| s[k] = rnd(&mut seed) * 2.0 - 0.5);
    for k in 0..sh_rest_len(degree) {
      s[SH_REST + k] = rnd(&mut seed) * 1.8 - 0.9;
    }
    st.append(&s).unwrap();
  }
  st
}

fn random_rotations(n: usize) -> Vec<[f32; 4]> {
  let mut seed = 99u64;
  (0..n)
    .map(|_| {
      let q = [0; 4].map(|_| rnd(&mut seed) * 2.0 - 1.0); // any sign of w
      let l = q.iter().map(|v| v * v).sum::<f32>().sqrt();
      q.map(|v| v / l)
    })
    .collect()
}

/// Rotations that stress the smallest-three encoding: axis aligned, w = 0, equal magnitudes.
fn edge_rotations() -> Vec<[f32; 4]> {
  let h = 0.5f32;
  let mut v = vec![
    [1.0, 0.0, 0.0, 0.0],
    [-1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
    [0.0, 0.0, 0.0, -1.0],
    [h, h, h, h],
    [-h, h, h, h],
    [h, -h, -h, -h],
    [-h, -h, -h, -h],
    [
      std::f32::consts::FRAC_1_SQRT_2,
      std::f32::consts::FRAC_1_SQRT_2,
      0.0,
      0.0,
    ],
    [
      -std::f32::consts::FRAC_1_SQRT_2,
      0.0,
      std::f32::consts::FRAC_1_SQRT_2,
      0.0,
    ],
  ];
  v.extend([[3.0, 0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0]]); // unnormalised and degenerate
  v
}

fn export<E: StreamExporter>(st: &SplatStore<MemScratch>) -> Vec<u8> {
  let mut out = Vec::new();
  E::export_splats(st, &mut out).unwrap();
  out
}

fn import(bytes: &[u8]) -> Result<SplatStore<MemScratch>, converter_core::ConversionError> {
  SpzImporter::import_splats(bytes, MemScratch::new())
}

fn splats(st: &SplatStore<MemScratch>) -> Vec<Vec<f32>> {
  let per = splat_floats(st.sh_degree());
  let mut v = Vec::new();
  st.for_each_chunk(100, |b| {
    b.as_floats()
      .chunks_exact(per)
      .for_each(|s| v.push(s.to_vec()));
    Ok(())
  })
  .unwrap();
  v
}

/// Angle in radians between two rotations (q and -q are the same rotation).
fn angle(a: &[f32], b: &[f32]) -> f32 {
  let na = a.iter().map(|v| v * v).sum::<f32>().sqrt();
  let nb = b.iter().map(|v| v * v).sum::<f32>().sqrt();
  let dot = a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() / (na * nb);
  2.0 * dot.abs().min(1.0).acos()
}

/// Every field within the format's quantisation error. Returns the worst rotation error.
///
/// Rotations with |w| below `min_w` are skipped: v2 rebuilds w from x, y, z, which amplifies the
/// quantisation error as w approaches 0 (the reason v3 stores smallest-three instead).
fn check(
  src: &SplatStore<MemScratch>,
  dst: &SplatStore<MemScratch>,
  degree: u32,
  min_w: f32,
) -> f32 {
  let (a, b) = (splats(src), splats(dst));
  assert_eq!(a.len(), b.len());
  assert_eq!(dst.sh_degree(), degree);
  let mut worst = 0f32;
  for (i, (x, y)) in a.iter().zip(&b).enumerate() {
    for k in 0..3 {
      assert!(
        (x[k] - y[k]).abs() < 1e-3,
        "splat {i} position {k}: {} {}",
        x[k],
        y[k]
      );
      assert!((x[3 + k] - y[3 + k]).abs() < 0.04, "splat {i} scale");
      assert!((x[11 + k] - y[11 + k]).abs() < 0.04, "splat {i} dc");
    }
    let (sx, sy) = (1.0 / (1.0 + (-x[10]).exp()), 1.0 / (1.0 + (-y[10]).exp()));
    assert!((sx - sy).abs() < 0.005, "splat {i} opacity {sx} {sy}");
    let n = sh_rest_len(degree);
    for k in 0..n {
      // 5 bits for degree 1 (the first 9 values) and 4 bits for the rest, so a value can be
      // off by half a step (4/128 and 8/128) plus the rounding of the byte (1/128)
      let tolerance = if k < 9 { 0.04 } else { 0.07 };
      assert!(
        (x[SH_REST + k] - y[SH_REST + k]).abs() < tolerance,
        "splat {i} sh {k}"
      );
    }
    let q = &x[ROTATION..ROTATION + 4];
    let nq = q.iter().map(|v| v * v).sum::<f32>();
    if nq > 0.0 && q[0].abs() / nq.sqrt() >= min_w {
      worst = worst.max(angle(q, &y[ROTATION..ROTATION + 4]));
    }
  }
  worst
}

#[test]
fn round_trip_every_version_and_degree() {
  let rots = random_rotations(300);
  for degree in 0..=4u32 {
    let src = scene(degree, &rots);
    for (name, bytes, expect_degree, min_w, max_rot) in [
      (
        "v2",
        export::<SpzV2Exporter>(&src),
        degree.min(3),
        0.35,
        0.05,
      ),
      ("v3", export::<SpzV3Exporter>(&src), degree, 0.0, 0.01),
      ("v4", export::<SpzV4Exporter>(&src), degree, 0.0, 0.01),
    ] {
      let dst = import(&bytes).unwrap_or_else(|e| panic!("{name} degree {degree}: {e}"));
      // when the format drops SH bands, compare only what it kept
      let kept = if expect_degree < degree {
        let mut cut = SplatStore::new(MemScratch::new(), expect_degree);
        for s in splats(&src) {
          let mut t = s[..SH_REST + sh_rest_len(expect_degree)].to_vec();
          t.truncate(splat_floats(expect_degree));
          cut.append(&t).unwrap();
        }
        cut
      } else {
        src_clone(&src)
      };
      let worst = check(&kept, &dst, expect_degree, min_w);
      assert!(
        worst < max_rot,
        "{name} degree {degree}: rotation error {worst} rad"
      );
    }
  }
}

fn src_clone(src: &SplatStore<MemScratch>) -> SplatStore<MemScratch> {
  let mut c = SplatStore::new(MemScratch::new(), src.sh_degree());
  for s in splats(src) {
    c.append(&s).unwrap();
  }
  c
}

/// q and -q are the same rotation, and the formats only store half of them: every sign pattern
/// must come back as the same rotation.
#[test]
fn rotation_edge_cases_and_negative_w() {
  let src = scene(0, &edge_rotations());
  for (name, bytes) in [
    ("v2", export::<SpzV2Exporter>(&src)),
    ("v3", export::<SpzV3Exporter>(&src)),
    ("v4", export::<SpzV4Exporter>(&src)),
  ] {
    let dst = import(&bytes).unwrap();
    let (a, b) = (splats(&src), splats(&dst));
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
      let q = &x[ROTATION..ROTATION + 4];
      let r = &y[ROTATION..ROTATION + 4];
      assert!(r.iter().all(|v| v.is_finite()), "{name} {i}");
      if q.iter().map(|v| v * v).sum::<f32>() > 0.0 {
        assert!(angle(q, r) < 0.02, "{name} rotation {i}: {q:?} -> {r:?}");
      } else {
        // a zero quaternion has no rotation: it comes back as some valid unit rotation
        let l = r.iter().map(|v| v * v).sum::<f32>();
        assert!((l - 1.0).abs() < 1e-2, "{name} {i}: {r:?}");
      }
    }
  }
}

#[test]
fn rotation_is_not_flipped_for_negative_w() {
  // a rotation of 120 degrees about (1,1,1), written with w < 0: q = -q'
  let q = [-0.5f32, -0.5, -0.5, -0.5];
  let src = scene(0, &[q]);
  for bytes in [
    export::<SpzV2Exporter>(&src),
    export::<SpzV3Exporter>(&src),
    export::<SpzV4Exporter>(&src),
  ] {
    let r = splats(&import(&bytes).unwrap())[0][ROTATION..ROTATION + 4].to_vec();
    assert!(angle(&q, &r) < 0.02, "{r:?}");
  }
}

#[test]
fn empty_scene() {
  let src = SplatStore::new(MemScratch::new(), 0);
  for bytes in [export::<SpzV2Exporter>(&src), export::<SpzV3Exporter>(&src)] {
    assert_eq!(import(&bytes).unwrap().len(), 0);
  }
  let mut out = Vec::new();
  assert!(SpzV4Exporter::export_splats(&src, &mut out).is_err());
}

// ------------------------------------------------------------------------- v4 container

/// Splice an extension zone and a trailing skippable frame into a v4 file, the way other tools
/// write them.
fn with_extensions(v4: &[u8], degree: u32) -> Vec<u8> {
  let streams = if degree > 0 { 6 } else { 5 };
  let toc = 32usize;
  let streams_start = toc + streams * 16;
  // one made-up vendor extension and one coordinate-system record (RDF = 6)
  let mut zone = Vec::new();
  zone.extend_from_slice(&0x1234_0001u32.to_le_bytes());
  zone.extend_from_slice(&5u32.to_le_bytes());
  zone.extend_from_slice(&[1, 2, 3, 4, 5]);
  zone.extend_from_slice(&0xADBE_0003u32.to_le_bytes());
  zone.extend_from_slice(&4u32.to_le_bytes());
  zone.extend_from_slice(&6u32.to_le_bytes());
  let mut frame = Vec::new();
  frame.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
  frame.extend_from_slice(&7u32.to_le_bytes());
  frame.extend_from_slice(&[9; 7]);

  let mut out = v4[..32].to_vec();
  out[14] |= 0x2; // has extensions
  out[16..20].copy_from_slice(&((32 + zone.len()) as u32).to_le_bytes());
  out.extend_from_slice(&zone);
  let mut table = v4[toc..streams_start].to_vec();
  let last = (streams - 1) * 16;
  let c = u64::from_le_bytes(table[last..last + 8].try_into().unwrap()) + frame.len() as u64;
  table[last..last + 8].copy_from_slice(&c.to_le_bytes());
  out.extend_from_slice(&table);
  out.extend_from_slice(&v4[streams_start..]);
  out.extend_from_slice(&frame);
  out
}

#[test]
fn v4_extension_zone_and_skippable_frames_are_skipped() {
  for degree in [0u32, 2] {
    let src = scene(degree, &random_rotations(120));
    let v4 = export::<SpzV4Exporter>(&src);
    let plain = splats(&import(&v4).unwrap());
    let extended = with_extensions(&v4, degree);
    assert_ne!(extended.len(), v4.len());
    assert_eq!(
      splats(&import(&extended).unwrap()),
      plain,
      "degree {degree}"
    );
  }
}

#[test]
fn v4_header_layout() {
  let src = scene(3, &random_rotations(50));
  let v4 = export::<SpzV4Exporter>(&src);
  assert_eq!(&v4[0..4], b"NGSP");
  assert_eq!(u32::from_le_bytes(v4[4..8].try_into().unwrap()), 4);
  assert_eq!(u32::from_le_bytes(v4[8..12].try_into().unwrap()), 50);
  assert_eq!(v4[12], 3); // SH degree
  assert_eq!(v4[15], 6); // streams
  assert_eq!(u32::from_le_bytes(v4[16..20].try_into().unwrap()), 32);
  // TOC sizes must account for the whole file
  let compressed: u64 = (0..6)
    .map(|i| u64::from_le_bytes(v4[32 + i * 16..40 + i * 16].try_into().unwrap()))
    .sum();
  assert_eq!(32 + 6 * 16 + compressed, v4.len() as u64);
  let v3 = export::<SpzV3Exporter>(&src);
  assert_eq!(&v3[..2], &[0x1f, 0x8b], "v3 stays gzip");
}

// ------------------------------------------------------------------------- hostile files

fn gz(payload: &[u8]) -> Vec<u8> {
  use std::io::Write;
  let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
  e.write_all(payload).unwrap();
  e.finish().unwrap()
}

fn header_v4(n: u32, degree: u8, streams: u8, toc: u32) -> Vec<u8> {
  let mut h = vec![0u8; 32];
  h[0..4].copy_from_slice(b"NGSP");
  h[4..8].copy_from_slice(&4u32.to_le_bytes());
  h[8..12].copy_from_slice(&n.to_le_bytes());
  h[12] = degree;
  h[15] = streams;
  h[16..20].copy_from_slice(&toc.to_le_bytes());
  h
}

#[test]
fn hostile_headers_are_rejected_cheaply() {
  let msg = |bytes: &[u8]| import(bytes).err().expect("must fail").to_string();

  // v3 (gzip) claiming SH degree 255 and a million splats
  let mut h = vec![0u8; 16];
  h[0..4].copy_from_slice(b"NGSP");
  h[4..8].copy_from_slice(&3u32.to_le_bytes());
  h[8..12].copy_from_slice(&1_000_000u32.to_le_bytes());
  h[12] = 255;
  assert!(msg(&gz(&[h.clone(), vec![0; 9000]].concat())).contains("SH degree 255"));
  h[12] = 5;
  assert!(msg(&gz(&h)).contains("SH degree 5"));
  h[12] = 0;
  h[4..8].copy_from_slice(&9u32.to_le_bytes());
  assert!(msg(&gz(&h)).contains("version 9"));

  // v4
  assert!(msg(&header_v4(0, 0, 5, 32 + 5 * 16)).contains("point count"));
  assert!(msg(&header_v4(u32::MAX, 0, 5, 112)).contains("point count"));
  assert!(msg(&header_v4(10, 9, 6, 32 + 96)).contains("SH degree 9"));
  assert!(msg(&header_v4(10, 0, 3, 80)).contains("streams")); // wrong stream count
  assert!(msg(&header_v4(10, 0, 5, 8)).contains("table of contents offset"));
  assert!(msg(&header_v4(10, 0, 5, u32::MAX)).contains("table of contents offset"));
  // extension zone longer than the file
  assert!(msg(&header_v4(10, 0, 5, 32 + (1 << 20))).contains("extension zone"));
  let mut bad_version = header_v4(10, 0, 5, 112);
  bad_version[4] = 7;
  assert!(msg(&bad_version).contains("version 7"));
  assert!(msg(b"NGSP").contains("truncated"));
  assert!(msg(b"").contains("truncated"));
  assert!(msg(b"hello world, definitely not spz").contains("bad magic"));
}

#[test]
fn v4_toc_lies_are_rejected() {
  let src = scene(1, &random_rotations(40));
  let good = export::<SpzV4Exporter>(&src);
  assert!(import(&good).is_ok());

  // a stream whose declared uncompressed size is wrong
  let mut bad = good.clone();
  bad[32 + 8..32 + 16].copy_from_slice(&1u64.to_le_bytes());
  assert!(
    import(&bad)
      .err()
      .unwrap()
      .to_string()
      .contains("table of contents")
  );

  // a point count far larger than the file could ever hold
  let mut bad = good.clone();
  bad[8..12].copy_from_slice(&i32::MAX.to_le_bytes());
  assert!(import(&bad).is_err());

  // compressed sizes pointing past the end of the file
  let mut bad = good.clone();
  bad[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
  assert!(import(&bad).is_err());
}

#[test]
fn truncated_and_corrupted_files_never_panic() {
  let src = scene(2, &random_rotations(60));
  for good in [
    export::<SpzV2Exporter>(&src),
    export::<SpzV3Exporter>(&src),
    export::<SpzV4Exporter>(&src),
  ] {
    // Cutting only a trailer (gzip CRC, zstd checksum) leaves the data complete, so a cut may
    // import fine, but then it must give the same splats. Anything else is an error.
    let full = splats(&import(&good).unwrap());
    for cut in 0..good.len() {
      if let Ok(s) = import(&good[..cut]) {
        assert_eq!(splats(&s), full, "cut at {cut} of {}", good.len());
      }
    }
    let mut seed = 5u64;
    for _ in 0..400 {
      let mut b = good.clone();
      for _ in 0..4 {
        let i = (rnd(&mut seed) * b.len() as f32) as usize % b.len();
        b[i] = (rnd(&mut seed) * 256.0) as u8;
      }
      let _ = import(&b); // an error or a (possibly garbled) scene, but no panic
    }
  }
}

#[test]
fn spz_level_changes_the_size_not_the_splats() {
  use converter_core::{ExportOptions, Format, SplatScene, export_with, import};
  let ply = std::fs::read("test_data/ball_refined.ply").expect("test file");
  let scene: SplatScene = import(&ply[..], Format::Ply, None).unwrap();
  let write = |format, spz_level| {
    let mut out = Vec::new();
    let options = ExportOptions {
      spz_level,
      ..ExportOptions::default()
    };
    export_with(&scene, &mut out, format, &options).unwrap();
    out
  };
  let fast = write(Format::SpzV3, 1);
  let small = write(Format::SpzV3, 9);
  assert!(
    small.len() < fast.len(),
    "{} vs {}",
    small.len(),
    fast.len()
  );
  // out-of-range levels are clamped instead of failing
  write(Format::SpzV3, 0);
  write(Format::SpzV2, 99);
  // the level never changes what is stored
  let a = import(&fast[..], Format::Spz, None).unwrap();
  let b = import(&small[..], Format::Spz, None).unwrap();
  let (mut x, mut y) = (Vec::new(), Vec::new());
  a.store()
    .for_each_chunk(4096, |c| Ok(x.extend_from_slice(c.as_floats())))
    .unwrap();
  b.store()
    .for_each_chunk(4096, |c| Ok(y.extend_from_slice(c.as_floats())))
    .unwrap();
  assert_eq!(x, y);
  // v4 ignores it
  assert_eq!(write(Format::SpzV4, 1), write(Format::SpzV4, 9));
}
